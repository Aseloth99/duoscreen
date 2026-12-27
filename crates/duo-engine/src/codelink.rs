//! "Kodla Bağlan" on the wire: from a code to a working direct path between the two computers.
//!
//! One attempt ([`find`]):
//! 1. two UDP sockets on free ports: one for the control stream, one for the media packets;
//! 2. STUN from both (the same sockets the session will use), to learn their public addresses; two servers are
//!    asked at once, and different answers mean a NAT that maps every destination anew;
//! 3. our candidates (LAN addresses + public ones) sealed with the code's key onto the relay, the other side's read
//!    back from it ([`duo_core::rdv::Exchange`] picks the right one);
//! 4. hole punching on both sockets at once ([`duo_core::punch`]); LAN candidates first;
//! 5. the control stream over the punched control socket ([`UdpStream`]): the sharing computer connects, the extra
//!    display accepts. The session then runs the normal handshake (bound to the code) and trust check on it.
//!
//! When nothing gets through, the failure carries the probable cause (`rdv::hint`) for the UI.
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use duo_core::config::Role;
use duo_core::lang::t;
use duo_core::punch::{self, CandKind, Candidate, PunchState, PunchStats, Puncher};
use duo_core::rdv::{self, Attempt, Exchange, Offer, RdvKeys, Step};
use duo_core::stun;
use duo_core::tf;
use crate::clock::now_us;
use ring::hmac;

use crate::net;
use crate::rendezvous::{Rendezvous, Subscription};
use crate::status::unix_ms;
use crate::udpstream::UdpStream;

/// How long STUN servers get (all asked at once).
pub const STUN_WAIT: Duration = Duration::from_millis(1500);
/// A STUN request with no answer yet is sent again this often within [`STUN_WAIT`].
pub const STUN_RESEND: Duration = Duration::from_millis(400);
/// So long the names of the STUN servers may take; what is not found by then is left out.
const NAME_WAIT: Duration = Duration::from_secs(2);
/// A side that typed the code waits this long for the other side's offer before it says "not found".
pub const JOIN_WAIT_MS: u64 = 20_000;
/// Our offer goes out again this often while waiting (the other side reads the last two minutes)...
const REPUBLISH_US: u64 = 60_000_000;
/// ...and STUN is asked again this often (it keeps the NAT mappings open and notices a changed one).
const RESTUN_US: u64 = 25_000_000;
/// After the first usable offer, offers that arrive this soon are still considered (a newer one may follow).
const SETTLE_US: u64 = 300_000;
const STREAM_WAIT: Duration = Duration::from_secs(6);

/// What an attempt needs from the app.
#[derive(Clone)]
pub struct CodeEnv {
    pub rdv: Arc<dyn Rendezvous>,
    /// "host:port" of the STUN servers, in order of preference.
    pub stun: Vec<String>,
    /// 0.0.0.0 in the app, 127.0.0.1 in tests.
    pub bind_ip: IpAddr,
    pub name: String,
    pub role: Role,
}

impl CodeEnv {
    pub fn default_stun() -> Vec<String> {
        stun::SERVERS.iter().map(|s| s.to_string()).collect()
    }
}

/// Where an attempt is (the UI shows it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Sockets and STUN.
    Starting,
    /// Our offer is on the relay; waiting for the other side.
    Published,
    /// The other side's offer arrived (its name is given).
    Found,
    /// Punching / connecting.
    Trying,
}

impl Stage {
    pub fn key(self) -> &'static str {
        match self {
            Stage::Starting => "starting",
            Stage::Published => "published",
            Stage::Found => "found",
            Stage::Trying => "trying",
        }
    }
}

/// Which way the session found: a LAN address of the other side or its public one through the NATs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    Local,
    Direct,
}

impl PathKind {
    /// The `session.path` value (src/lib/api.ts): "codeLocal" | "codeDirect".
    pub fn key(self) -> &'static str {
        match self {
            PathKind::Local => "codeLocal",
            PathKind::Direct => "codeDirect",
        }
    }
}

/// The punched media socket of a code session: the session's media packets use it (a clone), and while the
/// session lives a keepalive goes every 10 s to the other side's addresses so the NAT mappings stay open (before
/// the picture starts, during the pairing dialog, while paused).
pub struct PunchedMedia {
    sock: UdpSocket,
    pub peer: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PunchedMedia {
    fn start(sock: UdpSocket, peer: SocketAddr, mut targets: Vec<SocketAddr>, key: hmac::Key, own: [u8; 8], peer_nonce: [u8; 8]) -> PunchedMedia {
        targets.retain(|t| *t != peer);
        targets.insert(0, peer);
        targets.truncate(4);
        let stop = Arc::new(AtomicBool::new(false));
        let thread = sock.try_clone().ok().and_then(|s| {
            let stop2 = stop.clone();
            std::thread::Builder::new()
                .name("duo-punch-keepalive".into())
                .spawn(move || {
                    let ka = punch::keepalive(&key, own, peer_nonce);
                    let mut next = 0u64;
                    while !stop2.load(Ordering::Relaxed) {
                        let now = now_us();
                        if now >= next {
                            for t in &targets {
                                let _ = s.send_to(&ka, t);
                            }
                            next = now + punch::KEEPALIVE_EVERY_US;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                })
                .ok()
        });
        PunchedMedia { sock, peer, stop, thread }
    }

    /// A handle of the punched socket for a media path (the same port, so the same NAT mapping).
    pub fn socket(&self) -> std::io::Result<UdpSocket> {
        self.sock.try_clone()
    }
}

impl Drop for PunchedMedia {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A direct path to the other computer, ready for a session.
pub struct Link {
    pub stream: UdpStream,
    pub media: Arc<PunchedMedia>,
    pub path: PathKind,
    /// What the other side calls itself on the relay (the handshake says who it really is).
    pub peer_name: String,
    /// Goes into the handshake transcript (`crypto::Initiator::start_bound`).
    pub bind: [u8; 32],
}

/// Why an attempt did not give a path.
#[derive(Debug, Clone)]
pub struct Failure {
    /// i18n key of the hint ("codeHintBlocked", ...); "" when stopped.
    pub hint: &'static str,
    pub detail: String,
    pub stopped: bool,
    pub attempt: Attempt,
}

impl Failure {
    fn stopped() -> Failure {
        Failure { hint: "", detail: String::new(), stopped: true, attempt: Attempt::default() }
    }

    fn from(attempt: Attempt, detail: String) -> Failure {
        Failure { hint: rdv::hint(&attempt), detail, stopped: false, attempt }
    }
}

/// What STUN told about one socket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StunInfo {
    pub mapped: Option<SocketAddr>,
    /// Two servers saw different addresses (a NAT that maps each destination anew).
    pub varies: bool,
    pub answers: usize,
}

/// The addresses of the servers whose names were found within `wait`, in the list's order. All names are looked up at
/// the same time: Windows can take many seconds over one while the name server does not answer, and nobody can stop it
/// (a late thread ends by itself, its answer is not used).
fn find_servers(servers: &[String], wait: Duration, look_up: fn(&str) -> Option<SocketAddr>) -> Vec<(usize, SocketAddr)> {
    let (tell, told) = std::sync::mpsc::channel();
    for (i, s) in servers.iter().enumerate() {
        let (tell, name) = (tell.clone(), s.clone());
        let work = move || {
            if let Some(a) = look_up(&name) {
                let _ = tell.send((i, a));
            }
        };
        let _ = std::thread::Builder::new().name("stun name".into()).spawn(work);
    }
    drop(tell);
    let t_end = std::time::Instant::now() + wait;
    let mut found = vec![];
    // ends early when every thread is done (the channel closes)
    while let Ok(one) = told.recv_timeout(t_end.saturating_duration_since(std::time::Instant::now())) {
        found.push(one);
    }
    found.sort_by_key(|f| f.0);
    found
}

/// Asks every server at once from `sock` and waits up to `wait` for the answers (after at most [`NAME_WAIT`] for their
/// names). The first server's answer is the one used (the list is in order of preference); IPv4 only (our sockets are
/// IPv4).
pub fn stun_query(sock: &UdpSocket, servers: &[String], wait: Duration) -> StunInfo {
    let mut asked: Vec<(usize, SocketAddr, [u8; 12])> = vec![];
    for (i, a) in find_servers(servers, NAME_WAIT, |s| s.to_socket_addrs().ok()?.find(SocketAddr::is_ipv4)) {
        let Ok(txid) = duo_core::crypto::random_bytes::<12>() else { continue };
        if sock.send_to(&stun::binding_request(&txid), a).is_ok() {
            asked.push((i, a, txid));
        }
    }
    let mut got: Vec<(usize, SocketAddr)> = vec![];
    let t_end = now_us() + wait.as_micros() as u64;
    // a request or its answer lost on the way (Wi-Fi, a busy PC): asked again, with the same transaction id, every
    // STUN_RESEND until the wait is over (RFC 5389 retransmits too)
    let mut next_resend = now_us() + STUN_RESEND.as_micros() as u64;
    let mut buf = [0u8; 1500];
    while !asked.is_empty() && got.len() < asked.len() {
        let now = now_us();
        if now >= t_end {
            break;
        }
        if now >= next_resend {
            for (i, a, txid) in &asked {
                if !got.iter().any(|g| g.0 == *i) {
                    let _ = sock.send_to(&stun::binding_request(txid), *a);
                }
            }
            next_resend = now + STUN_RESEND.as_micros() as u64;
        }
        let _ = sock.set_read_timeout(Some(Duration::from_micros((t_end - now).min(next_resend - now).clamp(1_000, 50_000))));
        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
        for (i, a, txid) in &asked {
            if *a == from && !got.iter().any(|g| g.0 == *i) {
                if let Some(m) = stun::parse_response(&buf[..n], txid).filter(|m| m.is_ipv4()) {
                    got.push((*i, m));
                }
            }
        }
    }
    got.sort_by_key(|g| g.0);
    StunInfo { mapped: got.first().map(|g| g.1), varies: got.windows(2).any(|w| w[0].1 != w[1].1), answers: got.len() }
}

/// This PC's addresses with their prefix length (for the candidate order), without loopback and link-local.
fn own_subnets(bind_ip: IpAddr) -> Vec<(Ipv4Addr, u8)> {
    match bind_ip {
        IpAddr::V4(ip) if !ip.is_unspecified() => vec![(ip, 32)],
        _ => net::adapters().iter().flat_map(|a| a.addrs.clone()).filter(|(ip, _)| !ip.is_loopback() && !ip.is_link_local()).collect(),
    }
}

/// Our candidates for one socket: its port on each of our addresses, plus the public address STUN saw.
fn candidates(sock: &UdpSocket, bind_ip: IpAddr, stun: &StunInfo) -> Vec<Candidate> {
    let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
    let mut out: Vec<Candidate> =
        own_subnets(bind_ip).into_iter().map(|(ip, _)| Candidate { addr: SocketAddr::new(IpAddr::V4(ip), port), kind: CandKind::Local }).collect();
    out.truncate(6);
    if let Some(m) = stun.mapped {
        if !out.iter().any(|c| c.addr == m) {
            out.push(Candidate { addr: m, kind: CandKind::Reflexive });
        }
    }
    out
}

fn clean_name(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(40).collect()
}

fn retry<T>(mut f: impl FnMut() -> anyhow::Result<T>, stop: &dyn Fn() -> bool) -> anyhow::Result<T> {
    let mut last = None;
    // a DNS blip or a dropped connection: again after 1 s and 3 s (the app's update check does the same)
    for wait in [0u64, 1_000, 3_000] {
        if stop() {
            break;
        }
        std::thread::sleep(Duration::from_millis(wait));
        match f() {
            Ok(v) => return Ok(v),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("stopped")))
}

/// Drives one socket's punch to its end (or until `abort`).
fn drive(sock: &UdpSocket, mut p: Puncher, abort: &AtomicBool) -> (PunchState, PunchStats, Vec<SocketAddr>) {
    let mut buf = [0u8; 1500];
    loop {
        let now = now_us();
        for (to, b) in p.poll(now) {
            let _ = sock.send_to(&b, to);
        }
        match p.state(now) {
            PunchState::Running => {}
            s => return (s, p.stats, p.heard_from.clone()),
        }
        if abort.load(Ordering::Relaxed) {
            return (PunchState::Failed, p.stats, p.heard_from.clone());
        }
        let wait = p.next_wake().saturating_sub(now_us()).clamp(1_000, 20_000);
        let _ = sock.set_read_timeout(Some(Duration::from_micros(wait)));
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if let Some((to, reply)) = p.on_packet(now_us(), from, &buf[..n]) {
                let _ = sock.send_to(&reply, to);
            }
        }
    }
}

/// One attempt: publish, wait for the other side until `wait_until_ms` (unix ms), punch, connect.
/// `stage` is told where the attempt is (and the other side's name once known).
pub fn find(env: &CodeEnv, keys: &RdvKeys, wait_until_ms: u64, stop: &dyn Fn() -> bool, stage: &dyn Fn(Stage, &str)) -> Result<Link, Failure> {
    let mut attempt = Attempt::default();
    stage(Stage::Starting, "");
    let sock_err = |e: anyhow::Error| Failure { hint: "codeHintUdp", detail: format!("{e:#}"), stopped: false, attempt: Attempt::default() };
    let ctrl = net::punch_socket(env.bind_ip).map_err(sock_err)?;
    let media = net::punch_socket(env.bind_ip).map_err(sock_err)?;
    let query = |c: &UdpSocket, m: &UdpSocket| {
        std::thread::scope(|s| {
            let a = s.spawn(|| stun_query(c, &env.stun, STUN_WAIT));
            let b = s.spawn(|| stun_query(m, &env.stun, STUN_WAIT));
            (a.join().unwrap_or_default(), b.join().unwrap_or_default())
        })
    };
    let (mut sc, mut sm) = query(&ctrl, &media);
    attempt.stun_ok = sc.mapped.is_some();
    attempt.varies = sc.varies || sm.varies;
    if stop() {
        return Err(Failure::stopped());
    }
    let nonce = rdv::hex(&duo_core::crypto::random_bytes::<16>().map_err(|e| Failure::from(attempt, e.to_string()))?);
    let offer = |answer_to: &str, sc: &StunInfo, sm: &StunInfo, attempt: &Attempt| Offer {
        v: rdv::RDV_VERSION,
        nonce: nonce.clone(),
        answer_to: answer_to.to_string(),
        sent_ms: unix_ms(),
        role: env.role,
        name: clean_name(&env.name),
        ctrl: candidates(&ctrl, env.bind_ip, sc),
        media: candidates(&media, env.bind_ip, sm),
        stun: attempt.stun_ok,
        varies: attempt.varies,
    };
    let relay = env.rdv.label();
    let relay_fail = |attempt: Attempt, e: anyhow::Error| {
        // the error text never carries the topic (it would point at the code): the relay's name and the cause only
        let msg = format!("{e:#}").replace(&keys.topic, "…");
        Failure::from(attempt, tf!("aracı sunucuya ({}) ulaşılamadı: {}", "the relay ({}) could not be reached: {}", relay, msg))
    };
    let publish = |o: &Offer| -> anyhow::Result<()> {
        let sealed = keys.seal(o).map_err(|e| anyhow::anyhow!("{e}"))?;
        env.rdv.publish(&keys.topic, &sealed)
    };
    let mut sub: Box<dyn Subscription> = retry(|| env.rdv.subscribe(&keys.topic), stop).map_err(|e| relay_fail(attempt, e))?;
    retry(|| publish(&offer("", &sc, &sm, &attempt)), stop).map_err(|e| relay_fail(attempt, e))?;
    attempt.relay_ok = true;
    stage(Stage::Published, "");

    let mut ex = Exchange::new(&nonce, env.role);
    let (mut last_pub, mut last_stun) = (now_us(), now_us());
    let mut settle_until: Option<u64> = None;
    let mut sub_errors = 0u32;
    let peer: Offer = loop {
        if stop() {
            return Err(Failure::stopped());
        }
        let now = now_us();
        if let (Some(t), Some(p)) = (settle_until, ex.peer()) {
            if now >= t {
                break p.clone();
            }
        }
        if unix_ms() > wait_until_ms {
            let detail = if attempt.same_role {
                t("diğer bilgisayar da aynı rolde", "the other computer has the same role").to_string()
            } else {
                t("diğer bilgisayar bu kodla bulunamadı", "no computer answered with this code").to_string()
            };
            return Err(Failure::from(attempt, detail));
        }
        match sub.next(Duration::from_millis(200)) {
            Ok(Some(text)) => {
                let Ok(o) = keys.open(&text) else { continue };
                for step in ex.on_offer(o, unix_ms()) {
                    match step {
                        Step::Answer(n) => {
                            let _ = retry(|| publish(&offer(&n, &sc, &sm, &attempt)), stop);
                            last_pub = now_us();
                        }
                        Step::Punch(_) => {
                            attempt.peer_found = true;
                            settle_until.get_or_insert(now_us() + SETTLE_US);
                        }
                        Step::SameRole(_) => attempt.same_role = true,
                    }
                }
            }
            Ok(None) => {}
            Err(_) => {
                // the relay dropped the stream: read again (what was missed is in its last two minutes)
                sub_errors += 1;
                std::thread::sleep(Duration::from_millis(if sub_errors > 3 { 3_000 } else { 1_000 }));
                if let Ok(s) = env.rdv.subscribe(&keys.topic) {
                    sub = s;
                }
            }
        }
        let now = now_us();
        if now.saturating_sub(last_stun) > RESTUN_US {
            last_stun = now;
            let (c2, m2) = query(&ctrl, &media);
            let moved = c2.mapped.is_some() && (c2.mapped != sc.mapped || m2.mapped != sm.mapped);
            if c2.mapped.is_some() {
                (sc, sm) = (c2, m2);
                attempt.stun_ok = true;
            }
            if moved {
                last_pub = 0;
            }
        }
        if now_us().saturating_sub(last_pub) > REPUBLISH_US {
            let answer = ex.peer().map(|p| p.nonce.clone()).unwrap_or_default();
            let _ = publish(&offer(&answer, &sc, &sm, &attempt));
            last_pub = now_us();
        }
    };
    drop(sub);

    // the other side is known: punch both sockets at once
    let peer_name = clean_name(&peer.name);
    stage(Stage::Found, &peer_name);
    stage(Stage::Trying, &peer_name);
    attempt.peer_stun_ok = peer.stun;
    attempt.peer_varies = peer.varies;
    let own = own_subnets(env.bind_ip);
    let (own_s, peer_s) = (punch::short_nonce(&nonce), punch::short_nonce(&peer.nonce));
    let key = || punch::probe_key(&keys.probe);
    let now = now_us();
    let pc = Puncher::new(key(), own_s, peer_s, punch::order(&peer.ctrl, &own), now);
    let pm = Puncher::new(key(), own_s, peer_s, punch::order(&peer.media, &own), now);
    let abort = AtomicBool::new(false);
    let ((rc, stc, _), (rm, stm, heard_m)) = std::thread::scope(|s| {
        let a = s.spawn(|| {
            let r = drive(&ctrl, pc, &abort);
            if r.0 == PunchState::Failed {
                abort.store(true, Ordering::Relaxed);
            }
            r
        });
        let b = s.spawn(|| {
            let r = drive(&media, pm, &abort);
            if r.0 == PunchState::Failed {
                abort.store(true, Ordering::Relaxed);
            }
            r
        });
        let failed = (PunchState::Failed, PunchStats::default(), vec![]);
        (a.join().unwrap_or_else(|_| failed.clone()), b.join().unwrap_or(failed))
    });
    attempt.heard = stc.heard > 0 || stm.heard > 0;
    attempt.answered = stc.answered > 0 && stm.answered > 0;
    let stats = tf!(
        "{} deneme paketi gönderildi, {} geldi, {} yanıtlandı",
        "{} probes sent, {} arrived, {} answered",
        stc.sent + stm.sent,
        stc.heard + stm.heard,
        stc.answered + stm.answered
    );
    if stop() {
        return Err(Failure::stopped());
    }
    let (PunchState::Done { peer: peer_ctrl, kind }, PunchState::Done { peer: peer_media, .. }) = (rc, rm) else {
        return Err(Failure::from(attempt, stats));
    };
    let stream = match env.role {
        Role::Sender => UdpStream::connect(ctrl, peer_ctrl, key(), STREAM_WAIT),
        _ => UdpStream::accept(ctrl, key(), STREAM_WAIT),
    }
    .map_err(|e| Failure::from(attempt, tf!("{} ({})", "{} ({})", stats, e)))?;
    let media = Arc::new(PunchedMedia::start(media, peer_media, heard_m, key(), own_s, peer_s));
    let path = if kind == CandKind::Local { PathKind::Local } else { PathKind::Direct };
    Ok(Link { stream, media, path, peer_name, bind: keys.bind })
}

// ------------------------------------------------------------------ tests: a STUN server on this PC

/// A STUN server for tests: answers Binding requests on 127.0.0.1 with the address it saw (or, with `fixed`, a
/// made-up public one). Nothing leaves this PC.
pub struct FakeStun {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FakeStun {
    pub fn start(fixed: Option<SocketAddr>) -> std::io::Result<FakeStun> {
        Self::start_lossy(fixed, 0)
    }

    /// The first `drop_first` requests go unanswered (lost on the way).
    pub fn start_lossy(fixed: Option<SocketAddr>, mut drop_first: u32) -> std::io::Result<FakeStun> {
        let sock = UdpSocket::bind("127.0.0.1:0")?;
        sock.set_read_timeout(Some(Duration::from_millis(50)))?;
        let addr = sock.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new().name("duo-fake-stun".into()).spawn(move || {
            let mut buf = [0u8; 1500];
            while !stop2.load(Ordering::Relaxed) {
                let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
                if n < 20 || buf[..2] != [0, 1] {
                    continue;
                }
                if drop_first > 0 {
                    drop_first -= 1;
                    continue;
                }
                let mut txid = [0u8; 12];
                txid.copy_from_slice(&buf[8..20]);
                let _ = sock.send_to(&binding_success(&txid, fixed.unwrap_or(from)), from);
            }
        })?;
        Ok(FakeStun { addr, stop, thread: Some(thread) })
    }
}

impl Drop for FakeStun {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A Binding success response with XOR-MAPPED-ADDRESS (IPv4).
pub fn binding_success(txid: &[u8; 12], mapped: SocketAddr) -> Vec<u8> {
    let mut b = vec![0x01, 0x01, 0x00, 0x0c];
    b.extend_from_slice(&stun::MAGIC_COOKIE.to_be_bytes());
    b.extend_from_slice(txid);
    let port = mapped.port() ^ (stun::MAGIC_COOKIE >> 16) as u16;
    let ip = match mapped.ip() {
        IpAddr::V4(v) => u32::from(v) ^ stun::MAGIC_COOKIE,
        IpAddr::V6(_) => 0,
    };
    b.extend_from_slice(&[0x00, 0x20, 0x00, 0x08, 0x00, 0x01]);
    b.extend_from_slice(&port.to_be_bytes());
    b.extend_from_slice(&ip.to_be_bytes());
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rendezvous::MemoryRendezvous;
    use std::io::{Read, Write};

    #[test]
    fn stun_from_the_session_socket_and_two_servers_that_disagree() {
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let a = FakeStun::start(None).unwrap();
        let b = FakeStun::start(None).unwrap();
        let sock = net::punch_socket(lo).unwrap();
        let info = stun_query(&sock, &[a.addr.to_string(), b.addr.to_string()], STUN_WAIT);
        // both saw this very socket
        assert_eq!(info.mapped, Some(sock.local_addr().unwrap()));
        assert_eq!((info.answers, info.varies), (2, false));
        // two servers that report different public ports: a NAT mapping per destination
        let c = FakeStun::start(Some("203.0.113.9:40000".parse().unwrap())).unwrap();
        let info = stun_query(&sock, &[c.addr.to_string(), a.addr.to_string()], STUN_WAIT);
        assert_eq!(info.mapped, Some("203.0.113.9:40000".parse().unwrap()), "the first server's answer is used");
        assert!(info.varies);
        // a request lost on the way: asked again within the wait
        let lossy = FakeStun::start_lossy(None, 2).unwrap();
        let t0 = now_us();
        let info = stun_query(&sock, &[lossy.addr.to_string()], STUN_WAIT);
        assert_eq!((info.mapped, info.answers), (Some(sock.local_addr().unwrap()), 1));
        assert!(now_us() - t0 >= 2 * STUN_RESEND.as_micros() as u64, "answered only the third time");
        // nobody answers: within the wait, nothing mapped
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let t0 = now_us();
        let info = stun_query(&sock, &[silent.local_addr().unwrap().to_string(), "no-such-host.invalid:3478".into()], Duration::from_millis(300));
        assert_eq!(info, StunInfo::default());
        assert!(now_us() - t0 < 3_000_000);
    }

    #[test]
    fn a_name_server_that_does_not_answer_holds_nothing_up() {
        fn look_up(s: &str) -> Option<SocketAddr> {
            if s == "slow" {
                std::thread::sleep(Duration::from_secs(4));
            }
            match s {
                "slow" | "one" => Some("192.0.2.1:3478".parse().unwrap()),
                "two" => Some("192.0.2.2:3478".parse().unwrap()),
                _ => None,
            }
        }
        let names = |all: &[&str]| all.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let two: SocketAddr = "192.0.2.2:3478".parse().unwrap();
        let t0 = now_us();
        assert_eq!(find_servers(&names(&["slow", "two"]), Duration::from_millis(500), look_up), [(1, two)]);
        assert!((400_000..3_000_000).contains(&(now_us() - t0)));
        // nothing left to wait for: back at once, in the list's order
        let t0 = now_us();
        let found = find_servers(&names(&["one", "none", "two"]), Duration::from_secs(20), look_up);
        assert_eq!(found.iter().map(|f| f.0).collect::<Vec<_>>(), [0, 2]);
        assert!(now_us() - t0 < 5_000_000);
    }

    fn env(rdv: &MemoryRendezvous, stun: &FakeStun, role: Role, name: &str) -> CodeEnv {
        CodeEnv { rdv: Arc::new(rdv.clone()), stun: vec![stun.addr.to_string()], bind_ip: "127.0.0.1".parse().unwrap(), name: name.into(), role }
    }

    /// Two sides on this PC find each other through an in-process relay and a STUN server on loopback, punch, and
    /// get a working control stream (both ways) and media sockets that reach each other.
    #[test]
    fn two_sides_find_each_other_by_code_on_loopback() {
        // bulk traffic on loopback: not beside the timing-sensitive network tests
        let _ports = crate::port_lock();
        let relay = MemoryRendezvous::default();
        let stun = FakeStun::start(None).unwrap();
        let code = duo_core::rdv::new_code().unwrap();
        let keys = Arc::new(RdvKeys::derive(&code));
        let (k2, e2) = (keys.clone(), env(&relay, &stun, Role::Receiver, "Alıcı"));
        let host = std::thread::spawn(move || find(&e2, &k2, unix_ms() + 20_000, &|| false, &|_, _| {}));
        std::thread::sleep(Duration::from_millis(300));
        let stages = std::sync::Mutex::new(vec![]);
        let joined = find(&env(&relay, &stun, Role::Sender, "Gönderici"), &keys, unix_ms() + 10_000, &|| false, &|s, n| {
            stages.lock().unwrap().push((s, n.to_string()))
        });
        let (mut a, mut b) = (joined.map_err(|f| f.detail).unwrap(), host.join().unwrap().map_err(|f| f.detail).unwrap());
        assert_eq!(a.peer_name, "Alıcı");
        assert_eq!(b.peer_name, "Gönderici");
        assert_eq!((a.path, b.path), (PathKind::Local, PathKind::Local));
        assert_eq!(a.bind, b.bind);
        let st = stages.lock().unwrap().clone();
        assert_eq!(st.iter().map(|s| s.0).collect::<Vec<_>>(), [Stage::Starting, Stage::Published, Stage::Found, Stage::Trying]);
        // the control stream both ways
        a.stream.write_all(b"hello").unwrap();
        b.stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut x = [0u8; 5];
        b.stream.read_exact(&mut x).unwrap();
        assert_eq!(&x, b"hello");
        b.stream.write_all(b"world").unwrap();
        a.stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        a.stream.read_exact(&mut x).unwrap();
        assert_eq!(&x, b"world");
        // the media sockets reach each other on the punched addresses
        let (ma, mb) = (a.media.socket().unwrap(), b.media.socket().unwrap());
        ma.send_to(b"media", a.media.peer).unwrap();
        mb.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut buf = [0u8; 64];
        let (n, from) = loop {
            let (n, from) = mb.recv_from(&mut buf).unwrap();
            // keepalives arrive on the same socket; the media path skips them
            if !punch::is_punch_packet(&buf[..n]) {
                break (n, from);
            }
        };
        assert_eq!(&buf[..n], b"media");
        assert_eq!(from, b.media.peer, "each side sends to where the other's packets come from");
        assert!(relay.published.load(Ordering::Relaxed) >= 2);
    }

    #[test]
    fn a_code_nobody_shows_a_relay_that_is_down_and_two_senders() {
        // bulk traffic on loopback: not beside the timing-sensitive network tests
        let _ports = crate::port_lock();
        let relay = MemoryRendezvous::default();
        let stun = FakeStun::start(None).unwrap();
        let keys = RdvKeys::derive("111222333");
        let t0 = now_us();
        let f = find(&env(&relay, &stun, Role::Sender, "A"), &keys, unix_ms() + 600, &|| false, &|_, _| {}).err().unwrap();
        assert_eq!(f.hint, "codeHintNotFound");
        assert!(now_us() - t0 < 3_000_000);
        // stopping ends an attempt at once
        let f = find(&env(&relay, &stun, Role::Sender, "A"), &keys, unix_ms() + 60_000, &|| true, &|_, _| {}).err().unwrap();
        assert!(f.stopped);
        // the other side is a sender too
        let k2 = Arc::new(RdvKeys::derive("444555666"));
        let (k3, e3) = (k2.clone(), env(&relay, &stun, Role::Sender, "B"));
        let other = std::thread::spawn(move || find(&e3, &k3, unix_ms() + 1_500, &|| false, &|_, _| {}));
        let f = find(&env(&relay, &stun, Role::Sender, "A"), &k2, unix_ms() + 1_500, &|| false, &|_, _| {}).err().unwrap();
        assert_eq!(f.hint, "codeHintSameRole");
        let _ = other.join();
        // the relay is down
        relay.fail.store(true, Ordering::Relaxed);
        let f = find(&env(&relay, &stun, Role::Sender, "A"), &keys, unix_ms() + 600, &|| false, &|_, _| {}).err().unwrap();
        assert_eq!(f.hint, "codeHintRelay");
        assert!(!f.detail.contains(&keys.topic), "the topic never shows");
    }
}
