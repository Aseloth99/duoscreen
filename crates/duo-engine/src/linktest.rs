//! "Bağlantıyı Test Et": about ten seconds over the paired computers' own encrypted connection (the same handshake,
//! trust check and sealed media packets as a session, no picture).
//!
//! The sharing computer runs it (`run`) against a paired extra display, which answers (`respond`):
//! 1. pings every 20 ms on the media path for ~65 % of the time: round-trip time (p50, p99), jitter and loss;
//! 2. three back-to-back trains of full-size packets: how fast the narrowest link drains them (throughput);
//! 3. the verdict and the quality preset that suits it (`duo_core::link::link_verdict`), sent to the other side
//!    too so both show it. The link type (Ethernet, Wi-Fi band) comes from each side's own network card.
use duo_core::lang::t;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use duo_core::config::Role;
use duo_core::link::{analyze_probe, link_verdict, rtt_stats, verdict_reasons};
use duo_core::proto::{Ctrl, LinkTestResult, Media, PeerCaps, ProbeResult, MAX_MEDIA_PACKET};
use duo_media::clock::now_us;
use duo_media::sched::TimerResolution;

use crate::channel::{send, Secured};
use crate::sender::Target;
use crate::net::{self, LossModel};
use crate::session::{bye, bye_key, establish_trust, wait_for, Ctx, End};
use crate::status::unix_ms;
use crate::transport::{MediaIo, Recv};

pub const DEFAULT_SECONDS: u32 = 10;
const PING_EVERY_US: u64 = 20_000;
const TRAINS: u16 = 3;
const TRAIN_LEN: u16 = 400;

/// A probe train being received: (count, arrivals (index, µs, bytes), first arrival µs, answered).
type Train = (u16, Vec<(u16, u64, usize)>, u64, bool);

/// Test hooks (loss and delay on the tester's receiving side) and where the media socket binds.
#[derive(Clone, Default)]
pub struct TestOptions {
    pub seconds: u32,
    pub bind_ip: Option<IpAddr>,
    pub rx_loss: Option<LossModel>,
}

/// This side's caps for a link test (no codecs: no picture).
fn caps(local_link: String) -> PeerCaps {
    PeerCaps { app_version: env!("CARGO_PKG_VERSION").into(), os: "Windows".into(), link_test: true, link: local_link, ..Default::default() }
}

fn local_link(sec: &Secured) -> String {
    match sec.stream.local_addr().map(|a| a.ip()) {
        Ok(IpAddr::V4(ip)) if !ip.is_loopback() => net::link_kind(ip),
        _ => String::new(),
    }
}

/// The sharing computer's side, toward a receiver's address or over a code's path. `progress` gets 0..1.
pub fn run(ctx: &Ctx, target: impl Into<Target>, opt: &TestOptions, progress: &dyn Fn(f64)) -> Result<LinkTestResult, End> {
    let seconds = if opt.seconds == 0 { DEFAULT_SECONDS } else { opt.seconds.clamp(3, 30) };
    let mut sec = crate::sender::dial(ctx, target.into(), false, false)?;
    if sec.peer.busy {
        return Err(End::err("errPeerBusy", t("alıcı başka bir bilgisayarın ekranını gösteriyor", "the receiver is showing another computer's screen"), false));
    }
    if Role::from_code(sec.peer.role) != Role::Receiver {
        bye(&sec, "rejected");
        crate::channel::close_gracefully(&mut sec);
        return Err(End::err("errUnknown", t("karşıdaki bilgisayar alıcı modunda değil", "the other computer is not set to be an extra display"), false));
    }
    establish_trust(ctx, &mut sec, false, false)?;
    let link_local = local_link(&sec);
    send(&sec.writer, &Ctrl::Caps(caps(link_local.clone()))).map_err(End::net)?;
    let peer = wait_for(&mut sec, ctx, Duration::from_secs(10), |m| if let Ctrl::Caps(c) = m { Some(c.clone()) } else { None }, |_| {})?;
    if !peer.link_test {
        bye(&sec, "stopped");
        crate::channel::close_gracefully(&mut sec);
        return Err(End::err("errPeerOld", t("diğer bilgisayarda DuoScreen 1.1 ya da sonrası gerekli", "the other computer needs DuoScreen 1.1 or later"), false));
    }
    send(&sec.writer, &Ctrl::LinkTest { seconds }).map_err(End::net)?;
    let port = wait_for(
        &mut sec,
        ctx,
        Duration::from_secs(10),
        |m| match m {
            Ctrl::StreamAccept { media_port } => Some(Ok(*media_port)),
            Ctrl::StreamReject { reason } => Some(Err(reason.clone())),
            _ => None,
        },
        |_| {},
    )?
    .map_err(|reason| {
        let (key, retry) = bye_key(&reason);
        End::err(if key.is_empty() { "errUnknown" } else { key }, reason, retry)
    })?;

    let bind = SocketAddr::new(opt.bind_ip.unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)), 0);
    let (sock, peer_media) = sec.media_socket(bind, port).map_err(|e| End::err("errPortInUse", format!("{e:#}"), false))?;
    let io = MediaIo::new(sock, sec.media_send.clone(), peer_media);
    io.set_rx_loss(opt.rx_loss.clone());
    io.set_read_timeout_ms(2);
    let _timer = TimerResolution::one_ms();
    // the control connection is read between packets: it must not hold the loop up
    sec.reader.set_wait(Duration::from_millis(1));
    for _ in 0..3 {
        let _ = io.send_media(&Media::Hello { session_id: sec.session_id });
    }

    // 1. pings
    let t0 = now_us();
    let total_us = seconds as u64 * 1_000_000;
    let ping_end = t0 + total_us * 65 / 100;
    let mut buf = vec![0u8; 2048];
    let (mut seq, mut next_ping, mut sent) = (0u32, t0, 0u32);
    let mut answered: HashMap<u32, u64> = HashMap::new();
    let mut last_ctrl = t0;
    let mut collect = |io: &MediaIo, sec: &mut Secured, answered: &mut HashMap<u32, u64>| -> Result<(), End> {
        if let Recv::Packet { media: Media::Pong { seq, t_echo, .. }, .. } = io.recv(&mut buf, &mut sec.media_recv) {
            let now = now_us();
            if t_echo <= now {
                answered.entry(seq).or_insert(now - t_echo);
            }
        }
        Ok(())
    };
    while now_us() < ping_end {
        if ctx.stopping() {
            bye(&sec, "stopped");
            return Err(End::Stopped);
        }
        let now = now_us();
        if now >= next_ping {
            seq += 1;
            sent += 1;
            let _ = io.send_media(&Media::Ping { seq, t: now });
            next_ping += PING_EVERY_US;
        }
        collect(&io, &mut sec, &mut answered)?;
        if now - last_ctrl > 100_000 {
            last_ctrl = now;
            poll_ctrl(&mut sec)?;
            progress(((now - t0) as f64 / total_us as f64).min(0.95));
        }
    }
    // late answers still count (not as lost)
    let grace = now_us() + 300_000;
    while now_us() < grace {
        collect(&io, &mut sec, &mut answered)?;
    }
    let mut rtts: Vec<(u32, u64)> = answered.into_iter().collect();
    rtts.sort_unstable();
    let rtt_us: Vec<u64> = rtts.iter().map(|r| r.1).collect();
    let loss_pct = if sent > 0 { 100.0 * (1.0 - rtt_us.len() as f64 / sent as f64) } else { 0.0 };

    // 2. trains
    let mut caps_bps = vec![];
    for train in 1..=TRAINS {
        let ts = now_us();
        for i in 0..TRAIN_LEN {
            let m = Media::Probe { train, idx: i, count: TRAIN_LEN, t: now_us() };
            let _ = io.send(&m.encode(MAX_MEDIA_PACKET - duo_core::crypto::MEDIA_OVERHEAD));
        }
        let r: Result<ProbeResult, End> = wait_for(&mut sec, ctx, Duration::from_millis(1500), |m| if let Ctrl::ProbeResult(p) = m { Some(*p) } else { None }, |_| {});
        match r {
            Ok(p) if p.received >= 2 => caps_bps.push(p.capacity_bps),
            Ok(_) | Err(End::Error { key: "errTimeout", .. }) => caps_bps.push(0),
            Err(e) => return Err(e),
        }
        progress((0.65 + 0.1 * train as f64).min(0.98));
        // the queues drain before the next train
        while now_us() < ts + 150_000 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    caps_bps.sort_unstable();
    let throughput_mbps = caps_bps[caps_bps.len() / 2] as f64 / 1e6;

    let (p50, p99, jitter) = rtt_stats(&rtt_us);
    let (grade, preset) = link_verdict(throughput_mbps, loss_pct, p99, jitter);
    let result = LinkTestResult {
        rtt_p50_ms: p50,
        rtt_p99_ms: p99,
        jitter_ms: jitter,
        loss_pct,
        throughput_mbps,
        link_local,
        link_remote: peer.link.clone(),
        grade: grade.into(),
        preset: preset.into(),
        reasons: verdict_reasons(throughput_mbps, loss_pct, p99, jitter).into_iter().map(String::from).collect(),
        peer_name: sec.peer.name.clone(),
        at: unix_ms(),
        path: sec.path.to_string(),
    };
    // the other side shows it too, from its point of view
    let theirs = LinkTestResult {
        link_local: result.link_remote.clone(),
        link_remote: result.link_local.clone(),
        peer_name: ctx.name.clone(),
        ..result.clone()
    };
    let _ = send(&sec.writer, &Ctrl::LinkTestResult(theirs));
    bye(&sec, "stopped");
    crate::channel::close_gracefully(&mut sec);
    progress(1.0);
    Ok(result)
}

fn poll_ctrl(sec: &mut Secured) -> Result<(), End> {
    match sec.reader.poll() {
        Ok(Some(Ctrl::Bye { reason })) => {
            let (key, retry) = bye_key(&reason);
            Err(if key.is_empty() { End::Stopped } else { End::err(key, reason, retry) })
        }
        Ok(Some(Ctrl::Ping { t })) => {
            let _ = send(&sec.writer, &Ctrl::Pong { t });
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) => Err(End::net(e)),
    }
}

/// The extra display's side, after the tester's `Ctrl::LinkTest`. Answers pings, measures the trains, keeps the
/// result the tester sends at the end. `rx_loss` / `rx_jitter_us`: test hooks on this side's receiving path.
pub fn respond(ctx: &Ctx, sec: &mut Secured, seconds: u32, media_bind: SocketAddr, rx_loss: Option<LossModel>, rx_jitter_us: u64) -> End {
    let st = &ctx.status;
    st.update_link_test(|l| {
        l.running = true;
        l.progress = 0.0;
        l.peer_name = sec.peer.name.clone();
        l.error.clear();
        l.error_detail.clear();
    });
    let end = respond_inner(ctx, sec, seconds, media_bind, rx_loss, rx_jitter_us);
    st.update_link_test(|l| {
        l.running = false;
        if let End::Error { key, detail, .. } = &end {
            l.error = key.to_string();
            l.error_detail = detail.clone();
        }
    });
    end
}

fn respond_inner(ctx: &Ctx, sec: &mut Secured, seconds: u32, media_bind: SocketAddr, rx_loss: Option<LossModel>, rx_jitter_us: u64) -> End {
    let (sock, media_peer) = match sec.media_socket(media_bind, 0) {
        Ok(s) => s,
        Err(e) => {
            let _ = send(&sec.writer, &Ctrl::StreamReject { reason: "port".into() });
            return End::err("errPortInUse", format!("{e:#}"), false);
        }
    };
    let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
    let io = MediaIo::new(sock, sec.media_send.clone(), media_peer);
    io.set_rx_loss(rx_loss);
    io.set_rx_jitter(rx_jitter_us, 0x11e5_7e57);
    io.set_read_timeout_ms(2);
    let _timer = TimerResolution::one_ms();
    sec.reader.set_wait(Duration::from_millis(1));
    if send(&sec.writer, &Ctrl::StreamAccept { media_port: port }).is_err() {
        return End::err("errNetwork", t("bağlantı koptu", "the connection dropped"), false);
    }
    let t0 = now_us();
    let t_end = t0 + (seconds.clamp(3, 30) as u64 + 15) * 1_000_000;
    let mut buf = vec![0u8; 2048];
    // train -> (count, arrivals, first arrival, answered)
    let mut trains: HashMap<u16, Train> = HashMap::new();
    let mut last_ctrl = t0;
    loop {
        if ctx.stopping() {
            bye(sec, "stopped");
            return End::Stopped;
        }
        let now = now_us();
        if now > t_end {
            return End::err("errTimeout", t("test bitmedi", "the test did not finish"), false);
        }
        match io.recv(&mut buf, &mut sec.media_recv) {
            Recv::Packet { from, media: Media::Ping { seq, t }, .. } => {
                if io.peer() != Some(from) {
                    io.set_peer(from);
                }
                let _ = io.send_media(&Media::Pong { seq, t_echo: t, t_peer: now_us() });
            }
            Recv::Packet { from, media: Media::Hello { .. }, .. } => io.set_peer(from),
            Recv::Packet { media: Media::Probe { train, idx, count, .. }, len, .. } => {
                let e = trains.entry(train).or_insert((count, vec![], now, false));
                e.1.push((idx, now_us(), len));
            }
            _ => {}
        }
        let now = now_us();
        for (count, arrivals, first, answered) in trains.values_mut() {
            if !*answered && (arrivals.len() >= *count as usize || now - *first > 300_000) {
                *answered = true;
                let a = analyze_probe(*count as u32, arrivals);
                let _ = send(&sec.writer, &Ctrl::ProbeResult(ProbeResult { sent: a.sent, received: a.received, capacity_bps: a.capacity_bps, jitter_us: a.jitter_us }));
            }
        }
        if now - last_ctrl > 20_000 {
            last_ctrl = now;
            ctx.status.update_link_test(|l| l.progress = ((now - t0) as f64 / (seconds as f64 * 1e6)).min(0.95));
            match sec.reader.poll() {
                Ok(Some(Ctrl::LinkTestResult(r))) => {
                    ctx.status.update_link_test(|l| {
                        l.result = Some(r);
                        l.progress = 1.0;
                    });
                }
                Ok(Some(Ctrl::Bye { .. })) => return End::Stopped,
                Ok(Some(Ctrl::Ping { t })) => {
                    let _ = send(&sec.writer, &Ctrl::Pong { t });
                }
                Ok(_) => {}
                Err(_) => {
                    // closed after the result: done; before it: the tester went away
                    return if ctx.status.link_test().progress >= 1.0 { End::Stopped } else { End::net(t("bağlantı koptu", "the connection dropped")) };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::receiver::{Listener, PresentSpec, ReceiverControl, ReceiverOptions};
    use crate::status::Status;
    use duo_core::config::Settings;
    use duo_core::crypto::Identity;
    use duo_core::trust::TrustStore;
    use std::net::Ipv4Addr;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    /// A paired sender and receiver over 127.0.0.1 (ports 39643-39644); `loss` / `jitter_us` on the receiver's
    /// incoming media (pings and trains), like Wi-Fi.
    fn test_link(port: u16, seconds: u32, loss: f64, jitter_us: u64) -> (Result<LinkTestResult, End>, Arc<Status>, Vec<f64>) {
        let ids = (Arc::new(Identity::generate().unwrap()), Arc::new(Identity::generate().unwrap()));
        let mut ts = TrustStore::memory();
        ts.add(ids.1.public(), "Alıcı", "127.0.0.1", Role::Receiver, 0).unwrap();
        let mut tr = TrustStore::memory();
        tr.add(ids.0.public(), "Gönderici", "127.0.0.1", Role::Sender, 0).unwrap();
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let ctx_s = Ctx { identity: ids.0.clone(), name: "Gönderici".into(), trust: Arc::new(Mutex::new(ts)), status: Arc::new(Status::default()), stop: Arc::new(AtomicBool::new(false)) };
        let ctx_r = Ctx { identity: ids.1.clone(), name: "Alıcı".into(), trust: Arc::new(Mutex::new(tr)), status: Arc::new(Status::default()), stop: Arc::new(AtomicBool::new(false)) };
        let ropt = ReceiverOptions {
            settings: Settings::default(),
            present: PresentSpec::Offscreen { width: 640, height: 360 },
            media_bind: SocketAddr::new(lo, port + 1),
            rx_loss: (loss > 0.0).then(|| LossModel::new(loss, 0.0, 1.0, 0x7e57)),
            rx_jitter_us: jitter_us,
            input_script: vec![],
            files: None,
            digitizers: None,
            clip_board: None,
            decoders: vec![],
            gpu: String::new(),
            snapshot: None,
            audio_out: crate::audio::AudioOut::Off,
            live: None,
        };
        let mut listener = Listener::start(SocketAddr::new(lo, port), ctx_r.clone(), Arc::new(move || ropt.clone()), Arc::new(ReceiverControl::default()), Arc::new(|_| {})).unwrap();
        let steps = Mutex::new(vec![]);
        let opt = TestOptions { seconds, bind_ip: Some(lo), rx_loss: None };
        let r = run(&ctx_s, SocketAddr::new(lo, port), &opt, &|p| steps.lock().unwrap().push(p));
        // the receiver keeps the result the tester sent
        let t0 = now_us();
        while listener.has_session() && now_us() - t0 < 3_000_000 {
            std::thread::sleep(Duration::from_millis(20));
        }
        listener.stop();
        (r, ctx_r.status.clone(), steps.into_inner().unwrap())
    }

    #[test]
    fn a_clean_link_is_measured_and_both_sides_show_it() {
        let _ports = crate::port_lock();
        // the PC's own load loses packets too: the best of up to four measurements counts
        let mut m = test_link(39643, 3, 0.0, 0);
        for _ in 0..3 {
            if m.0.as_ref().is_ok_and(|r| r.loss_pct < 3.0 && r.rtt_p50_ms < 20.0) {
                break;
            }
            m = test_link(39643, 3, 0.0, 0);
        }
        let (r, rstatus, steps) = m;
        let r = r.expect("test ran");
        eprintln!("{r:?}");
        assert!(r.loss_pct < 3.0, "{r:?}");
        assert!(r.rtt_p50_ms > 0.0 && r.rtt_p50_ms < 20.0, "{r:?}");
        assert!(r.throughput_mbps > 100.0, "{r:?}");
        assert_eq!(r.peer_name, "Alıcı");
        assert!(!r.grade.is_empty() && !r.preset.is_empty());
        assert_eq!(r.reasons.is_empty(), matches!(r.grade.as_str(), "good" | "excellent"), "{r:?}");
        assert!(steps.windows(2).all(|w| w[0] <= w[1]) && steps.last() == Some(&1.0), "progress {steps:?}");
        let theirs = rstatus.link_test();
        assert!(!theirs.running);
        let t = theirs.result.expect("the receiver has it too");
        assert_eq!((t.peer_name.as_str(), t.grade.as_str(), t.rtt_p50_ms), ("Gönderici", r.grade.as_str(), r.rtt_p50_ms));
        assert_eq!(rstatus.session().phase, crate::status::Phase::Idle, "the receiver's card is back to waiting");
    }

    #[test]
    fn a_lossy_jittery_link_gets_a_worse_verdict() {
        let _ports = crate::port_lock();
        // 6 % loss and 0-30 ms delay variation on the receiving side: pings and trains suffer
        let (r, _, _) = test_link(39643, 3, 0.06, 30_000);
        let r = r.expect("test ran");
        eprintln!("{r:?}");
        assert!(r.loss_pct > 2.0, "{r:?}");
        assert!(r.jitter_ms > 3.0, "{r:?}");
        assert_eq!((r.grade.as_str(), r.preset.as_str()), ("poor", "text"), "{r:?}");
        assert!(!r.reasons.is_empty() && r.reasons[0].ends_with("Poor"), "the verdict says why: {r:?}");
    }

    #[test]
    fn an_unpaired_receiver_refuses() {
        let _ports = crate::port_lock();
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let ctx_s = Ctx { identity: Arc::new(Identity::generate().unwrap()), name: "x".into(), trust: Arc::new(Mutex::new(TrustStore::memory())), status: Arc::new(Status::default()), stop: Arc::new(AtomicBool::new(false)) };
        let ctx_r = Ctx { identity: Arc::new(Identity::generate().unwrap()), name: "y".into(), trust: Arc::new(Mutex::new(TrustStore::memory())), status: Arc::new(Status::default()), stop: Arc::new(AtomicBool::new(false)) };
        let ropt = ReceiverOptions {
            settings: Settings::default(),
            present: PresentSpec::Offscreen { width: 64, height: 64 },
            media_bind: SocketAddr::new(lo, 39644),
            rx_loss: None,
            rx_jitter_us: 0,
            input_script: vec![],
            files: None,
            digitizers: None,
            clip_board: None,
            decoders: vec![],
            gpu: String::new(),
            snapshot: None,
            audio_out: crate::audio::AudioOut::Off,
            live: None,
        };
        let mut l = Listener::start(SocketAddr::new(lo, 39643), ctx_r, Arc::new(move || ropt.clone()), Arc::new(ReceiverControl::default()), Arc::new(|_| {})).unwrap();
        let r = run(&ctx_s, SocketAddr::new(lo, 39643), &TestOptions { seconds: 3, bind_ip: Some(lo), rx_loss: None }, &|_| {});
        l.stop();
        assert!(matches!(r, Err(End::Error { key: "errNotPaired", .. })), "{r:?}");
    }
}
