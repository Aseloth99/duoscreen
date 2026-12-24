//! A reliable, ordered byte stream over one UDP socket: the control connection of a "Kodla Bağlan" session. Two
//! computers behind NATs can punch a hole for UDP (`duo_core::punch`) but rarely for TCP, so the session's control
//! channel (handshake, control messages, "Dosya Aktarımı") runs over this instead of a `TcpStream`; it offers the
//! same calls (`Read`, `Write`, timeouts, `try_clone`, `shutdown`), see `channel::CtrlStream`.
//!
//! Segments of at most 1200 bytes (fits any path MTU on the internet), each authenticated with the code's probe
//! key (HMAC-SHA256, truncated) and a random connection id; cumulative + selective acknowledgements; retransmission
//! after an RTO from the measured RTT (Karn) or after three later segments were acknowledged; a NewReno-like
//! congestion window (slow start, halving on loss) so a file transfer does not flood a slow link. Keepalives every
//! 5 s keep the NAT mapping open; 30 s without anything from the other side, or data unacknowledged for 20 s, ends
//! the connection with an error (the session's own silence limit is shorter).
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use duo_core::punch::is_punch_packet;
use crate::clock::now_us;
use ring::hmac;

const MAGIC: [u8; 4] = *b"DSR1";
/// Segments after the cumulative acknowledgement that the selective one covers.
const SACK_BITS: u32 = 256;
const HDR: usize = 4 + 4 + 1 + 1 + 4 + 4 + 32 + 2 + 2;
const MAC_LEN: usize = 16;
pub const SEG: usize = 1200;
/// Segments waiting to be sent or acknowledged before `write` waits (~600 KB, above the file transfer's window).
const SEND_BUF: usize = 512;
/// Bytes received and not read yet before new segments are refused (the sender retransmits them later).
const RECV_BUF: usize = 4 << 20;
/// The farthest ahead of the next expected segment one is kept.
const RECV_WINDOW: u32 = 1024;
const MAX_CWND: f64 = 512.0;
const INIT_CWND: f64 = 32.0;
const MIN_RTO_US: u64 = 200_000;
const MAX_RTO_US: u64 = 4_000_000;
const KEEPALIVE_US: u64 = 5_000_000;
const DEAD_SILENT_US: u64 = 30_000_000;
const DEAD_UNACKED_US: u64 = 20_000_000;
/// After the last handle is gone, what was written is still delivered for this long.
const LINGER_US: u64 = 3_000_000;

const T_SYN: u8 = 1;
const T_SYNACK: u8 = 2;
const T_DATA: u8 = 3;
const T_ACK: u8 = 4;
const T_FIN: u8 = 5;
const T_RST: u8 = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pkt {
    ty: u8,
    conn: u32,
    seq: u32,
    ack: u32,
    /// Bit i: segment ack + 1 + i arrived.
    sack: [u64; 4],
    wnd: u16,
    data: Vec<u8>,
}

fn sack_has(sack: &[u64; 4], i: u32) -> bool {
    i < SACK_BITS && sack[(i / 64) as usize] & (1u64 << (i % 64)) != 0
}

fn mac(key: &hmac::Key, b: &[u8]) -> [u8; MAC_LEN] {
    let t = hmac::sign(key, b);
    let mut out = [0u8; MAC_LEN];
    out.copy_from_slice(&t.as_ref()[..MAC_LEN]);
    out
}

impl Pkt {
    fn encode(&self, key: &hmac::Key) -> Vec<u8> {
        let mut v = Vec::with_capacity(HDR + self.data.len() + MAC_LEN);
        v.extend_from_slice(&MAGIC);
        v.extend_from_slice(&self.conn.to_le_bytes());
        v.push(self.ty);
        v.push(0);
        v.extend_from_slice(&self.seq.to_le_bytes());
        v.extend_from_slice(&self.ack.to_le_bytes());
        for w in self.sack {
            v.extend_from_slice(&w.to_le_bytes());
        }
        v.extend_from_slice(&self.wnd.to_le_bytes());
        v.extend_from_slice(&(self.data.len() as u16).to_le_bytes());
        v.extend_from_slice(&self.data);
        let m = mac(key, &v);
        v.extend_from_slice(&m);
        v
    }

    fn parse(b: &[u8], key: &hmac::Key) -> Option<Pkt> {
        if b.len() < HDR + MAC_LEN || b[..4] != MAGIC || b.len() > HDR + SEG + MAC_LEN {
            return None;
        }
        let (body, tag) = b.split_at(b.len() - MAC_LEN);
        let want = mac(key, body);
        if want.iter().zip(tag).fold(0u8, |a, (x, y)| a | (x ^ y)) != 0 {
            return None;
        }
        let u32_at = |i: usize| u32::from_le_bytes([body[i], body[i + 1], body[i + 2], body[i + 3]]);
        let len = u16::from_le_bytes([body[HDR - 2], body[HDR - 1]]) as usize;
        if HDR + len != body.len() {
            return None;
        }
        let mut sack = [0u64; 4];
        for (i, w) in sack.iter_mut().enumerate() {
            let mut b = [0u8; 8];
            b.copy_from_slice(&body[18 + i * 8..26 + i * 8]);
            *w = u64::from_le_bytes(b);
        }
        Some(Pkt {
            conn: u32_at(4),
            ty: body[8],
            seq: u32_at(10),
            ack: u32_at(14),
            sack,
            wnd: u16::from_le_bytes([body[50], body[51]]),
            data: body[HDR..].to_vec(),
        })
    }
}

struct Seg {
    seq: u32,
    data: Vec<u8>,
    fin: bool,
    /// Last time it went out (None: not sent yet).
    sent_at: Option<u64>,
    first_sent: u64,
    tx: u32,
    sacked: bool,
}

struct State {
    peer: SocketAddr,
    established: bool,
    next_seq: u32,
    unacked: VecDeque<Seg>,
    fin_queued: bool,
    cwnd: f64,
    ssthresh: f64,
    srtt: Option<f64>,
    rttvar: f64,
    rto: u64,
    /// Fast recovery runs until this sequence is acknowledged (one halving per window).
    recover: Option<u32>,
    peer_wnd: u32,
    rcv_next: u32,
    ooo: BTreeMap<u32, (Vec<u8>, bool)>,
    readbuf: VecDeque<u8>,
    fin_received: bool,
    /// Why the connection is over (reads and writes fail with it; EOF is `fin_received`).
    error: Option<ErrorKind>,
    read_closed: bool,
    last_recv: u64,
    last_send: u64,
    /// Our advertised window was 0: tell the other side when the reader made room.
    zero_wnd: bool,
    /// Tests: every n-th outgoing data packet is dropped (0 = none).
    drop_every: u32,
    drop_count: u32,
    pub_stats: StreamStats,
}

/// Counters (tests, diagnostics).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamStats {
    pub sent: u64,
    pub retransmits: u64,
    pub received: u64,
}

struct Shared {
    sock: UdpSocket,
    key: hmac::Key,
    conn: u32,
    local: SocketAddr,
    state: Mutex<State>,
    readable: Condvar,
    writable: Condvar,
    handles: AtomicUsize,
    stop: AtomicBool,
}

/// One end of the stream. Cheap to clone with `try_clone` (the connection ends when the last handle is dropped).
pub struct UdpStream {
    sh: Arc<Shared>,
    read_timeout: Option<Duration>,
    write_timeout: Option<Duration>,
}

fn lock(sh: &Shared) -> MutexGuard<'_, State> {
    sh.state.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn wnd(st: &State) -> u16 {
        let free = RECV_BUF.saturating_sub(st.readbuf.len()) / SEG;
        free.min(RECV_WINDOW as usize).saturating_sub(st.ooo.len()).min(u16::MAX as usize) as u16
    }

    fn sack(st: &State) -> [u64; 4] {
        let mut s = [0u64; 4];
        for (&seq, _) in st.ooo.range(st.rcv_next + 1..st.rcv_next + 1 + SACK_BITS) {
            let i = seq - st.rcv_next - 1;
            s[(i / 64) as usize] |= 1u64 << (i % 64);
        }
        s
    }

    fn send_raw(&self, st: &mut State, ty: u8, seq: u32, data: Vec<u8>) {
        let wnd = Self::wnd(st);
        if wnd == 0 {
            st.zero_wnd = true;
        }
        let p = Pkt { ty, conn: self.conn, seq, ack: st.rcv_next, sack: Self::sack(st), wnd, data };
        if (ty == T_DATA || ty == T_FIN) && st.drop_every > 0 {
            st.drop_count += 1;
            if st.drop_count.is_multiple_of(st.drop_every) {
                st.last_send = now_us();
                return;
            }
        }
        let _ = self.sock.send_to(&p.encode(&self.key), st.peer);
        st.last_send = now_us();
    }

    fn ack_now(&self, st: &mut State) {
        self.send_raw(st, T_ACK, 0, vec![]);
    }

    /// Sends the segments the windows allow that never went out.
    fn pump(&self, st: &mut State) {
        if !st.established {
            return;
        }
        let limit = (st.cwnd as usize).min(st.peer_wnd.max(1) as usize);
        let mut in_flight = st.unacked.iter().filter(|s| s.sent_at.is_some() && !s.sacked).count();
        let now = now_us();
        let mut out = vec![];
        for s in st.unacked.iter_mut() {
            if in_flight >= limit {
                break;
            }
            if s.sent_at.is_none() {
                s.sent_at = Some(now);
                s.first_sent = now;
                s.tx = 1;
                in_flight += 1;
                out.push((s.seq, s.data.clone(), s.fin));
            }
        }
        for (seq, data, fin) in out {
            st.pub_stats.sent += 1;
            self.send_raw(st, if fin { T_FIN } else { T_DATA }, seq, data);
        }
    }

    fn retransmit(&self, st: &mut State, idx: usize) {
        let now = now_us();
        let Some(s) = st.unacked.get_mut(idx) else { return };
        s.sent_at = Some(now);
        s.tx += 1;
        let (seq, data, fin) = (s.seq, s.data.clone(), s.fin);
        st.pub_stats.retransmits += 1;
        self.send_raw(st, if fin { T_FIN } else { T_DATA }, seq, data);
    }

    fn on_ack(&self, st: &mut State, ack: u32, sack: [u64; 4], wnd: u16) {
        st.peer_wnd = wnd as u32;
        let now = now_us();
        let mut newly = 0usize;
        while st.unacked.front().is_some_and(|s| s.seq < ack) {
            let Some(s) = st.unacked.pop_front() else { break };
            if s.sent_at.is_none() {
                continue;
            }
            newly += 1;
            // Karn: only segments sent once give an RTT sample
            if s.tx == 1 {
                let r = now.saturating_sub(s.first_sent) as f64;
                match st.srtt {
                    None => {
                        st.srtt = Some(r);
                        st.rttvar = r / 2.0;
                    }
                    Some(srtt) => {
                        st.rttvar = 0.75 * st.rttvar + 0.25 * (srtt - r).abs();
                        st.srtt = Some(0.875 * srtt + 0.125 * r);
                    }
                }
                let srtt = st.srtt.unwrap_or(r);
                st.rto = ((srtt + 4.0 * st.rttvar) as u64).clamp(MIN_RTO_US, MAX_RTO_US);
            }
        }
        for s in st.unacked.iter_mut() {
            if s.seq > ack && sack_has(&sack, s.seq - ack - 1) {
                s.sacked = true;
            }
        }
        if newly > 0 {
            if st.recover.is_some_and(|r| ack > r) {
                st.recover = None;
            }
            if st.cwnd < st.ssthresh {
                st.cwnd += newly as f64;
            } else {
                st.cwnd += newly as f64 / st.cwnd;
            }
            st.cwnd = st.cwnd.min(MAX_CWND);
            self.writable.notify_all();
        }
        // fast retransmit: a hole with three acknowledged segments after it, at most once per RTT for each
        let srtt = st.srtt.unwrap_or(st.rto as f64) as u64;
        let mut later_sacked = 0;
        let mut lost = vec![];
        for (i, s) in st.unacked.iter().enumerate().rev() {
            if s.sacked {
                later_sacked += 1;
            } else if later_sacked >= 3 && s.sent_at.is_some_and(|t| now.saturating_sub(t) > srtt) {
                lost.push(i);
            }
        }
        if !lost.is_empty() && st.recover.is_none() {
            st.ssthresh = (st.cwnd / 2.0).max(4.0);
            st.cwnd = st.ssthresh;
            st.recover = Some(st.next_seq);
        }
        for i in lost.into_iter().rev().take(16) {
            self.retransmit(st, i);
        }
        self.pump(st);
    }

    fn on_data(&self, st: &mut State, seq: u32, data: Vec<u8>, fin: bool) {
        if seq == st.rcv_next {
            if st.readbuf.len() + data.len() > RECV_BUF {
                // no room: dropped, the sender tries again after the reader made room
                self.ack_now(st);
                return;
            }
            st.readbuf.extend(&data);
            st.rcv_next += 1;
            st.fin_received |= fin;
            while let Some((d, f)) = st.ooo.remove(&st.rcv_next) {
                st.readbuf.extend(&d);
                st.rcv_next += 1;
                st.fin_received |= f;
            }
            st.pub_stats.received += 1;
            self.readable.notify_all();
        } else if seq > st.rcv_next && seq - st.rcv_next < RECV_WINDOW && !st.fin_received {
            st.ooo.entry(seq).or_insert((data, fin));
        }
        self.ack_now(st);
    }

    fn handle(&self, from: SocketAddr, b: &[u8]) {
        let Some(p) = Pkt::parse(b, &self.key) else { return };
        if p.conn != self.conn {
            return;
        }
        let mut st = lock(self);
        st.last_recv = now_us();
        match p.ty {
            T_SYN => {
                // the initiator did not hear our SYNACK yet (or this is the first one)
                if !st.established {
                    st.peer = from;
                    st.established = true;
                }
                self.send_raw(&mut st, T_SYNACK, 0, vec![]);
                self.pump(&mut st);
            }
            T_SYNACK => {
                if !st.established {
                    st.established = true;
                    self.writable.notify_all();
                    self.readable.notify_all();
                }
                self.on_ack(&mut st, p.ack, p.sack, p.wnd);
            }
            T_ACK => self.on_ack(&mut st, p.ack, p.sack, p.wnd),
            T_DATA | T_FIN => {
                st.established = true;
                self.on_ack(&mut st, p.ack, p.sack, p.wnd);
                self.on_data(&mut st, p.seq, p.data, p.ty == T_FIN);
            }
            T_RST => {
                st.error.get_or_insert(ErrorKind::ConnectionReset);
                self.readable.notify_all();
                self.writable.notify_all();
            }
            _ => {}
        }
    }

    /// Timers: retransmission, keepalive, a dead peer. Returns false when the connection thread can end.
    fn tick(&self) -> bool {
        let now = now_us();
        let mut st = lock(self);
        if st.error.is_some() {
            return false;
        }
        if st.established {
            // the oldest outstanding segment timed out: it and the others sent as long ago go again
            let rto = st.rto;
            if let Some(i) = st.unacked.iter().position(|s| s.sent_at.is_some() && !s.sacked) {
                let s = &st.unacked[i];
                if now.saturating_sub(s.first_sent) > DEAD_UNACKED_US {
                    st.error = Some(ErrorKind::TimedOut);
                } else if s.sent_at.is_some_and(|t| now.saturating_sub(t) > rto) {
                    st.ssthresh = (st.cwnd / 2.0).max(4.0);
                    st.cwnd = st.ssthresh.min(16.0);
                    st.rto = (st.rto * 2).min(MAX_RTO_US);
                    st.recover = Some(st.next_seq);
                    let late: Vec<usize> = st
                        .unacked
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| !s.sacked && s.sent_at.is_some_and(|t| now.saturating_sub(t) > rto))
                        .map(|(j, _)| j)
                        .take(st.cwnd as usize)
                        .collect();
                    for j in late {
                        self.retransmit(&mut st, j);
                    }
                }
            }
            if st.error.is_none() && now.saturating_sub(st.last_recv) > DEAD_SILENT_US {
                st.error = Some(ErrorKind::TimedOut);
            }
            if st.error.is_none() && (now.saturating_sub(st.last_send) > KEEPALIVE_US || (st.zero_wnd && Self::wnd(&st) > 0)) {
                st.zero_wnd = false;
                self.ack_now(&mut st);
            }
            self.pump(&mut st);
        }
        if st.error.is_some() {
            self.readable.notify_all();
            self.writable.notify_all();
            return false;
        }
        true
    }

    fn reset(&self) {
        let mut st = lock(self);
        if st.established {
            self.send_raw(&mut st, T_RST, 0, vec![]);
        }
        st.error.get_or_insert(ErrorKind::ConnectionAborted);
        self.readable.notify_all();
        self.writable.notify_all();
    }
}

/// The connection's thread: receives, acknowledges, retransmits; ends on an error, a reset, or after the last
/// handle is gone and what was written got through (or the linger time passed).
fn run(sh: Arc<Shared>) {
    let mut buf = vec![0u8; 2048];
    let mut orphaned_at: Option<u64> = None;
    loop {
        if sh.stop.load(Ordering::Relaxed) {
            sh.reset();
            return;
        }
        match sh.sock.recv_from(&mut buf) {
            Ok((n, from)) if !is_punch_packet(&buf[..n]) => sh.handle(from, &buf[..n]),
            _ => {}
        }
        if !sh.tick() {
            return;
        }
        if sh.handles.load(Ordering::Relaxed) == 0 {
            let now = now_us();
            let t0 = *orphaned_at.get_or_insert(now);
            let drained = lock(&sh).unacked.is_empty();
            if drained || now.saturating_sub(t0) > LINGER_US {
                sh.reset();
                return;
            }
        }
    }
}

fn start(sock: UdpSocket, key: hmac::Key, conn: u32, peer: SocketAddr, established: bool) -> io::Result<UdpStream> {
    sock.set_read_timeout(Some(Duration::from_millis(5)))?;
    let port = sock.local_addr()?.port();
    let local_ip = match (sock.local_addr()?.ip(), peer.ip()) {
        (std::net::IpAddr::V4(l), std::net::IpAddr::V4(p)) if l.is_unspecified() => crate::net::local_ip_toward(p).unwrap_or(l),
        (l, _) => match l {
            std::net::IpAddr::V4(v) => v,
            _ => std::net::Ipv4Addr::UNSPECIFIED,
        },
    };
    let now = now_us();
    let st = State {
        peer,
        established,
        next_seq: 0,
        unacked: VecDeque::new(),
        fin_queued: false,
        cwnd: INIT_CWND,
        ssthresh: MAX_CWND,
        srtt: None,
        rttvar: 0.0,
        rto: 1_000_000,
        recover: None,
        peer_wnd: 64,
        rcv_next: 0,
        ooo: BTreeMap::new(),
        readbuf: VecDeque::new(),
        fin_received: false,
        error: None,
        read_closed: false,
        last_recv: now,
        last_send: now,
        zero_wnd: false,
        drop_every: 0,
        drop_count: 0,
        pub_stats: StreamStats::default(),
    };
    let sh = Arc::new(Shared {
        sock,
        key,
        conn,
        local: SocketAddr::new(std::net::IpAddr::V4(local_ip), port),
        state: Mutex::new(st),
        readable: Condvar::new(),
        writable: Condvar::new(),
        handles: AtomicUsize::new(1),
        stop: AtomicBool::new(false),
    });
    let sh2 = sh.clone();
    std::thread::Builder::new().name("duo-udpstream".into()).spawn(move || run(sh2))?;
    Ok(UdpStream { sh, read_timeout: None, write_timeout: None })
}

fn random_conn() -> u32 {
    u32::from_le_bytes(duo_core::crypto::random_bytes::<4>().unwrap_or([0x5a, 0x17, 0x93, 0x2c])) | 1
}

impl UdpStream {
    /// The initiator (the sharing computer): SYN to `peer` until it answers (within `timeout`).
    pub fn connect(sock: UdpSocket, peer: SocketAddr, key: hmac::Key, timeout: Duration) -> io::Result<UdpStream> {
        let conn = random_conn();
        let s = start(sock, key, conn, peer, false)?;
        let t_end = now_us() + timeout.as_micros() as u64;
        let mut next_syn = 0u64;
        loop {
            let now = now_us();
            let mut st = lock(&s.sh);
            if st.established {
                drop(st);
                return Ok(s);
            }
            if let Some(e) = st.error {
                return Err(e.into());
            }
            if now >= t_end {
                drop(st);
                s.sh.stop.store(true, Ordering::Relaxed);
                return Err(io::Error::new(ErrorKind::TimedOut, "no answer from the other computer"));
            }
            if now >= next_syn {
                s.sh.send_raw(&mut st, T_SYN, 0, vec![]);
                next_syn = now + 250_000;
            }
            let _ = s.sh.writable.wait_timeout(st, Duration::from_millis(20));
        }
    }

    /// The responder (the extra display): waits for the initiator's SYN on `sock` (within `timeout`). Packets are
    /// authenticated with `key`; the connection id comes from the SYN.
    pub fn accept(sock: UdpSocket, key: hmac::Key, timeout: Duration) -> io::Result<UdpStream> {
        sock.set_read_timeout(Some(Duration::from_millis(20)))?;
        let t_end = now_us() + timeout.as_micros() as u64;
        let mut buf = vec![0u8; 2048];
        loop {
            if now_us() >= t_end {
                return Err(io::Error::new(ErrorKind::TimedOut, "the other computer did not connect"));
            }
            let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
            let Some(p) = Pkt::parse(&buf[..n], &key) else { continue };
            if p.ty != T_SYN {
                continue;
            }
            let s = start(sock, key, p.conn, from, true)?;
            {
                let mut st = lock(&s.sh);
                s.sh.send_raw(&mut st, T_SYNACK, 0, vec![]);
            }
            return Ok(s);
        }
    }

    pub fn try_clone(&self) -> io::Result<UdpStream> {
        self.sh.handles.fetch_add(1, Ordering::Relaxed);
        Ok(UdpStream { sh: self.sh.clone(), read_timeout: self.read_timeout, write_timeout: self.write_timeout })
    }

    pub fn set_read_timeout(&mut self, d: Option<Duration>) -> io::Result<()> {
        self.read_timeout = d;
        Ok(())
    }

    pub fn set_write_timeout(&mut self, d: Option<Duration>) -> io::Result<()> {
        self.write_timeout = d;
        Ok(())
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        Ok(lock(&self.sh).peer)
    }

    /// This PC's address toward the other side (the socket is bound to 0.0.0.0) and the port.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.sh.local)
    }

    pub fn stats(&self) -> StreamStats {
        lock(&self.sh).pub_stats
    }

    /// Tests: drop every `n`-th data segment this side sends (0 = none).
    pub fn set_drop_every(&self, n: u32) {
        lock(&self.sh).drop_every = n;
    }

    /// `Write`: our FIN after what was written (the other side reads to the end, then EOF). `Read`: nothing more is
    /// read here. `Both`: both, and the connection is dropped right away.
    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        match how {
            Shutdown::Write => {
                let mut st = lock(&self.sh);
                if !st.fin_queued {
                    st.fin_queued = true;
                    let seq = st.next_seq;
                    st.next_seq += 1;
                    st.unacked.push_back(Seg { seq, data: vec![], fin: true, sent_at: None, first_sent: 0, tx: 0, sacked: false });
                    self.sh.pump(&mut st);
                }
            }
            Shutdown::Read => {
                let mut st = lock(&self.sh);
                st.read_closed = true;
                self.sh.readable.notify_all();
            }
            Shutdown::Both => self.sh.reset(),
        }
        Ok(())
    }
}

impl Read for UdpStream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let t_end = self.read_timeout.map(|d| now_us() + d.as_micros() as u64);
        let mut st = lock(&self.sh);
        loop {
            if !st.readbuf.is_empty() {
                let n = out.len().min(st.readbuf.len());
                for (o, b) in out.iter_mut().zip(st.readbuf.drain(..n)) {
                    *o = b;
                }
                return Ok(n);
            }
            if st.fin_received || st.read_closed {
                return Ok(0);
            }
            if let Some(e) = st.error {
                return Err(e.into());
            }
            let wait = match t_end {
                Some(t) => {
                    let now = now_us();
                    if now >= t {
                        return Err(io::Error::new(ErrorKind::TimedOut, "read timed out"));
                    }
                    Duration::from_micros(t - now)
                }
                None => Duration::from_millis(500),
            };
            st = self.sh.readable.wait_timeout(st, wait).map(|x| x.0).unwrap_or_else(|e| e.into_inner().0);
        }
    }
}

impl Write for UdpStream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let t_end = self.write_timeout.map(|d| now_us() + d.as_micros() as u64);
        let mut st = lock(&self.sh);
        loop {
            if let Some(e) = st.error {
                return Err(e.into());
            }
            if st.fin_queued {
                return Err(ErrorKind::BrokenPipe.into());
            }
            if st.unacked.len() < SEND_BUF {
                break;
            }
            let wait = match t_end {
                Some(t) => {
                    let now = now_us();
                    if now >= t {
                        return Err(io::Error::new(ErrorKind::TimedOut, "write timed out"));
                    }
                    Duration::from_micros(t - now)
                }
                None => Duration::from_millis(500),
            };
            st = self.sh.writable.wait_timeout(st, wait).map(|x| x.0).unwrap_or_else(|e| e.into_inner().0);
        }
        // as much as fits in the send buffer now (`write_all` comes back for the rest)
        let room = (SEND_BUF - st.unacked.len()) * SEG;
        let take = data.len().min(room);
        for chunk in data[..take].chunks(SEG) {
            let seq = st.next_seq;
            st.next_seq += 1;
            st.unacked.push_back(Seg { seq, data: chunk.to_vec(), fin: false, sent_at: None, first_sent: 0, tx: 0, sacked: false });
        }
        self.sh.pump(&mut st);
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for UdpStream {
    fn drop(&mut self) {
        if self.sh.handles.fetch_sub(1, Ordering::Relaxed) == 1 {
            // the last handle: our FIN goes after what was written; the thread delivers it, then ends
            let _ = self.shutdown(Shutdown::Write);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, &[3; 32])
    }

    fn pair() -> (UdpStream, UdpStream) {
        let a = crate::net::punch_socket("127.0.0.1".parse().unwrap()).unwrap();
        let b = crate::net::punch_socket("127.0.0.1".parse().unwrap()).unwrap();
        let bl = b.local_addr().unwrap();
        let t = std::thread::spawn(move || UdpStream::accept(b, key(), Duration::from_secs(5)).unwrap());
        let ca = UdpStream::connect(a, bl, key(), Duration::from_secs(5)).unwrap();
        (ca, t.join().unwrap())
    }

    #[test]
    fn packets_are_authenticated() {
        let p = Pkt { ty: T_DATA, conn: 7, seq: 3, ack: 2, sack: [0b101, 0, 1 << 63, 7], wnd: 9, data: b"hello".to_vec() };
        assert!(sack_has(&p.sack, 0) && !sack_has(&p.sack, 1) && sack_has(&p.sack, 2) && sack_has(&p.sack, 191) && sack_has(&p.sack, 194));
        assert!(!sack_has(&p.sack, 256));
        let b = p.encode(&key());
        assert_eq!(Pkt::parse(&b, &key()), Some(p));
        assert_eq!(Pkt::parse(&b, &hmac::Key::new(hmac::HMAC_SHA256, &[4; 32])), None);
        let mut x = b.clone();
        x[20] ^= 1;
        assert_eq!(Pkt::parse(&x, &key()), None);
        assert_eq!(Pkt::parse(&b[..b.len() - 1], &key()), None);
        assert!(!is_punch_packet(&b));
    }

    /// Bytes arrive whole and in order both ways; a big write is split into segments; EOF after the FIN.
    #[test]
    fn a_stream_in_both_directions_then_eof() {
        // bulk traffic on loopback: not beside the timing-sensitive network tests
        let _ports = crate::port_lock();
        let (mut a, mut b) = pair();
        b.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        a.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2654435761) >> 7) as u8).collect();
        let d2 = data.clone();
        let mut w = a.try_clone().unwrap();
        let writer = std::thread::spawn(move || {
            w.write_all(&d2).unwrap();
            w.write_all(b"end").unwrap();
        });
        let mut got = vec![0u8; data.len() + 3];
        b.read_exact(&mut got).unwrap();
        writer.join().unwrap();
        assert!(got[..data.len()] == data[..] && &got[data.len()..] == b"end");
        b.write_all(b"pong").unwrap();
        let mut p = [0u8; 4];
        a.read_exact(&mut p).unwrap();
        assert_eq!(&p, b"pong");
        // a times out on an empty stream like a socket with a read timeout
        a.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let e = a.read(&mut p).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::TimedOut);
        a.shutdown(Shutdown::Write).unwrap();
        assert_eq!(b.read(&mut p).unwrap(), 0, "EOF after the FIN");
        assert!(a.local_addr().unwrap().ip().is_loopback());
        assert_eq!(b.peer_addr().unwrap().port(), a.local_addr().unwrap().port());
    }

    /// Every 7th data segment lost (both ways): retransmissions repair everything, in order.
    #[test]
    fn loss_is_repaired() {
        // the time bound is a measurement (a retransmission that backs off without end takes far longer): on a
        // machine busy with the other tests one attempt can be slow, so up to three; the bytes are checked in each
        let mut took = 0;
        for _ in 0..3 {
            took = loss_repair_attempt();
            if took < 8_000_000 {
                return;
            }
        }
        panic!("took {} ms", took / 1000);
    }

    fn loss_repair_attempt() -> u64 {
        // bulk traffic on loopback: not beside the timing-sensitive network tests
        let _ports = crate::port_lock();
        let (mut a, mut b) = pair();
        a.set_drop_every(7);
        b.set_drop_every(5);
        b.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        a.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let data: Vec<u8> = (0..500_000u32).map(|i| (i ^ (i >> 9)) as u8).collect();
        let (d2, mut w) = (data.clone(), a.try_clone().unwrap());
        let t0 = now_us();
        let writer = std::thread::spawn(move || w.write_all(&d2).unwrap());
        let mut got = vec![0u8; data.len()];
        b.read_exact(&mut got).unwrap();
        writer.join().unwrap();
        assert!(got == data, "bytes differ");
        let back: Vec<u8> = (0..100_000u32).map(|i| (i * 7) as u8).collect();
        b.write_all(&back).unwrap();
        let mut got = vec![0u8; back.len()];
        a.read_exact(&mut got).unwrap();
        assert!(got == back);
        let s = a.stats();
        assert!(s.retransmits > 0, "{s:?}");
        now_us() - t0
    }

    /// The other side goes away: its last handle resets the connection, reads and writes here fail.
    #[test]
    fn a_reset_ends_both_sides() {
        let (mut a, b) = pair();
        b.shutdown(Shutdown::Both).unwrap();
        a.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut x = [0u8; 4];
        let e = a.read(&mut x).unwrap_err();
        assert_eq!(e.kind(), ErrorKind::ConnectionReset);
        assert!(a.write(b"x").is_err());
    }

    #[test]
    fn nobody_answers_the_connect() {
        let a = crate::net::punch_socket("127.0.0.1".parse().unwrap()).unwrap();
        let silent = crate::net::punch_socket("127.0.0.1".parse().unwrap()).unwrap();
        let t0 = now_us();
        let e = UdpStream::connect(a, silent.local_addr().unwrap(), key(), Duration::from_millis(600)).err().unwrap();
        assert_eq!(e.kind(), ErrorKind::TimedOut);
        assert!(now_us() - t0 < 1_500_000);
        // and a connect with another key is never accepted
        let a = crate::net::punch_socket("127.0.0.1".parse().unwrap()).unwrap();
        let b = crate::net::punch_socket("127.0.0.1".parse().unwrap()).unwrap();
        let bl = b.local_addr().unwrap();
        let t = std::thread::spawn(move || UdpStream::accept(b, key(), Duration::from_millis(800)).is_err());
        let other = hmac::Key::new(hmac::HMAC_SHA256, &[9; 32]);
        assert!(UdpStream::connect(a, bl, other, Duration::from_millis(600)).is_err());
        assert!(t.join().unwrap(), "the responder never accepted a stranger");
    }
}
