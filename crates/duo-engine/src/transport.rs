//! The media socket of a session (sealed UDP packets to one peer) and the video sender (packetize + FEC + pacing +
//! retransmission buffer). The receiving half (assembly, NACKs) is `duo_core::frame::Assembler`.
use duo_core::lang::t;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, Result};
use duo_core::crypto::{MediaOpener, MediaSealer, MEDIA_OVERHEAD};
use duo_core::frame::{packetize, FrameMeta, RetxBuffer};
use duo_core::pacing::Pacer;
use duo_core::proto::{Codec, Media, Nack, MAX_MEDIA_PACKET};
use crate::clock::{now_us, PreciseSleeper};

use crate::net::LossModel;

/// IPv4 + UDP header bytes on the wire (pacing counts them).
const IP_UDP: usize = 28;

/// Retransmissions are paced like the frames; what would leave later than this is not sent (it would come too
/// late, and the receiver asks again if it still needs it).
pub const RETX_HORIZON_US: u64 = 60_000;

/// One end of the media path. `send` is safe from several threads (the sealer's counter is atomic).
pub struct MediaIo {
    sock: UdpSocket,
    sealer: Arc<MediaSealer>,
    peer: Mutex<Option<SocketAddr>>,
    /// Test injection: packets dropped on receive (they still used a counter on the other side, so they count as
    /// lost exactly like on a real network).
    rx_loss: Mutex<Option<LossModel>>,
    /// Tests: delay variation (jitter) on received packets.
    rx_delay: Mutex<Option<crate::net::DelayLine>>,
    pub sent_bytes: AtomicU64,
    pub sent_pkts: AtomicU64,
    pub recv_bytes: AtomicU64,
    pub recv_pkts: AtomicU64,
    pub rejected: AtomicU64,
    /// Packets the network stack refused to send (counted as lost, see `send`).
    pub send_errors: AtomicU64,
}

pub enum Recv<'a> {
    Timeout,
    /// Something arrived that is not an authentic packet of this session (ignored).
    Rejected,
    Packet { from: SocketAddr, counter: u64, media: Media<'a>, len: usize },
}

impl MediaIo {
    pub fn new(sock: UdpSocket, sealer: Arc<MediaSealer>, peer: Option<SocketAddr>) -> MediaIo {
        MediaIo {
            sock,
            sealer,
            peer: Mutex::new(peer),
            rx_loss: Mutex::new(None),
            rx_delay: Mutex::new(None),
            sent_bytes: AtomicU64::new(0),
            sent_pkts: AtomicU64::new(0),
            recv_bytes: AtomicU64::new(0),
            recv_pkts: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            send_errors: AtomicU64::new(0),
        }
    }

    pub fn set_peer(&self, a: SocketAddr) {
        if let Ok(mut p) = self.peer.lock() {
            *p = Some(a);
        }
    }

    pub fn peer(&self) -> Option<SocketAddr> {
        self.peer.lock().ok().and_then(|p| *p)
    }

    pub fn set_rx_loss(&self, m: Option<LossModel>) {
        if let Ok(mut l) = self.rx_loss.lock() {
            *l = m;
        }
    }

    /// Tests: received packets are held back a random 0..`max_us` (and so arrive out of order).
    pub fn set_rx_jitter(&self, max_us: u64, seed: u64) {
        if let Ok(mut d) = self.rx_delay.lock() {
            *d = (max_us > 0).then(|| crate::net::DelayLine::new(max_us, seed));
        }
    }

    pub fn rx_loss_dropped(&self) -> u64 {
        self.rx_loss.lock().ok().and_then(|l| l.as_ref().map(|m| m.dropped)).unwrap_or(0)
    }

    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.sock.local_addr().ok()
    }

    pub fn set_read_timeout_ms(&self, ms: u64) {
        let _ = self.sock.set_read_timeout(Some(std::time::Duration::from_millis(ms.max(1))));
    }

    /// Seals and sends one plaintext packet to the peer.
    pub fn send(&self, plain: &[u8]) -> Result<()> {
        let peer = self.peer().ok_or_else(|| anyhow!(t("karşı adres bilinmiyor", "the other side's address is not known")))?;
        let mut out = Vec::with_capacity(plain.len() + MEDIA_OVERHEAD);
        self.sealer.seal(plain, &mut out).map_err(|e| anyhow!("{e}"))?;
        match self.sock.send_to(&out, peer) {
            Ok(n) => {
                self.sent_bytes.fetch_add(n as u64, Ordering::Relaxed);
                self.sent_pkts.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            // Any refusal is a lost packet, never the end of the session: a full send buffer, an ICMP "port
            // unreachable" from an earlier packet, and on Wi-Fi "host / network unreachable" or "no buffer space"
            // while the other PC's link is down for a moment (a roam, a scan, its address not answering for a few
            // seconds). Those used to end the sending thread and so the session ("errNetwork"), which then came
            // back as a new one. The loss repair handles the packet; the session's own silence limit
            // (`session::quiet_limit_us`) decides whether the other side is really gone.
            Err(_) => {
                self.send_errors.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        }
    }

    pub fn send_media(&self, m: &Media) -> Result<()> {
        self.send(&m.encode(0))
    }

    /// One datagram into `buf`: straight from the socket, or through the test delay line when one is set.
    fn recv_raw(&self, buf: &mut [u8]) -> Option<(usize, SocketAddr)> {
        let mut delay = self.rx_delay.lock().ok()?;
        let Some(line) = delay.as_mut() else {
            drop(delay);
            return self.sock.recv_from(buf).ok();
        };
        let now = crate::clock::now_us();
        if let Some((d, from)) = line.pop(now) {
            let n = d.len().min(buf.len());
            buf[..n].copy_from_slice(&d[..n]);
            return Some((n, from));
        }
        drop(delay);
        let (n, from) = self.sock.recv_from(buf).ok()?;
        let mut delay = self.rx_delay.lock().ok()?;
        let line = delay.as_mut()?;
        let now = crate::clock::now_us();
        line.push(now, &buf[..n], from);
        let (d, from) = line.pop(now)?;
        let n = d.len().min(buf.len());
        buf[..n].copy_from_slice(&d[..n]);
        Some((n, from))
    }

    /// Waits (up to the socket's read timeout) for one packet and opens it.
    pub fn recv<'a>(&self, buf: &'a mut [u8], opener: &mut MediaOpener) -> Recv<'a> {
        let (n, from) = match self.recv_raw(buf) {
            Some(x) => x,
            None => return Recv::Timeout,
        };
        // a "Kodla Bağlan" keepalive or a late hole-punching probe on the punched socket: not media, not an attack
        if duo_core::punch::is_punch_packet(&buf[..n]) {
            return Recv::Timeout;
        }
        if let Ok(mut l) = self.rx_loss.lock() {
            if let Some(m) = l.as_mut() {
                if m.drop_next() {
                    return Recv::Timeout;
                }
            }
        }
        self.recv_bytes.fetch_add(n as u64, Ordering::Relaxed);
        self.recv_pkts.fetch_add(1, Ordering::Relaxed);
        if n > MAX_MEDIA_PACKET + 64 {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            return Recv::Rejected;
        }
        let Ok((counter, plain)) = opener.open(&mut buf[..n]) else {
            self.rejected.fetch_add(1, Ordering::Relaxed);
            return Recv::Rejected;
        };
        match Media::parse(plain) {
            Ok(media) => Recv::Packet { from, counter, media, len: n },
            Err(_) => {
                self.rejected.fetch_add(1, Ordering::Relaxed);
                Recv::Rejected
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SendStats {
    pub frames: u64,
    pub keyframes: u64,
    pub packets: u64,
    pub parity: u64,
    pub bytes: u64,
    pub retransmits: u64,
    /// Asked for, but would have left later than `RETX_HORIZON_US`: not sent.
    pub retransmits_dropped: u64,
}

/// Packetizes encoded frames, paces them onto the wire and keeps them for retransmission.
pub struct VideoSender {
    io: Arc<MediaIo>,
    /// One pacer for frames and retransmissions: together they never go faster than the paced rate, so a burst of
    /// NACKs on Wi-Fi cannot flood the link and cause the next losses (reviewer finding #13).
    pacer: Arc<Mutex<Pacer>>,
    retx: Arc<Mutex<RetxBuffer>>,
    sleeper: PreciseSleeper,
    next_id: u32,
    pub stats: Arc<Mutex<SendStats>>,
}

impl VideoSender {
    pub fn new(io: Arc<MediaIo>, rate_bps: u64) -> VideoSender {
        VideoSender {
            io,
            // a burst of ~12 packets may go back to back; after that the GCRA spreads them
            pacer: Arc::new(Mutex::new(Pacer::new(rate_bps, 12 * (MAX_MEDIA_PACKET + IP_UDP)))),
            // about a quarter second of frames at 60 fps, at most 24 MB
            retx: Arc::new(Mutex::new(RetxBuffer::new(16, 24 << 20))),
            sleeper: PreciseSleeper::new(),
            next_id: 1,
            stats: Arc::new(Mutex::new(SendStats::default())),
        }
    }

    /// The retransmission side, for the thread that handles NACKs.
    pub fn retransmitter(&self) -> Retransmitter {
        Retransmitter { io: self.io.clone(), retx: self.retx.clone(), stats: self.stats.clone(), pacer: self.pacer.clone(), sleeper: PreciseSleeper::new() }
    }

    pub fn set_rate(&mut self, rate_bps: u64) {
        if let Ok(mut p) = self.pacer.lock() {
            p.set_rate(rate_bps);
        }
    }

    /// Sends one frame; returns its id. Blocks while pacing (the frame leaves within ~60 % of a frame interval
    /// at the planned rate).
    #[allow(clippy::too_many_arguments)]
    pub fn send_frame(&mut self, data: &[u8], key: bool, t_cap: u64, codec: Codec, w: u32, h: u32, fec_ratio: f32) -> Result<u32> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let meta = FrameMeta { frame_id: id, key, codec, t_cap, width: w as u16, height: h as u16 };
        let pk = packetize(&meta, data, fec_ratio).map_err(|e| anyhow!("{e}"))?;
        let lens: Vec<usize> = pk.iter().map(|p| p.bytes.len() + MEDIA_OVERHEAD + IP_UDP).collect();
        // planned under the lock, slept outside it: a NACK arriving meanwhile is planned after these packets
        let times = match self.pacer.lock() {
            Ok(mut p) => p.plan(now_us(), &lens),
            Err(_) => vec![0; lens.len()],
        };
        let parity = pk.iter().filter(|p| p.bytes.get(1).is_some_and(|f| f & duo_core::proto::F_PARITY != 0)).count();
        for (p, t) in pk.iter().zip(times) {
            if t > now_us() + 50 {
                self.sleeper.sleep_until(t);
            }
            self.io.send(&p.bytes)?;
        }
        if let Ok(mut s) = self.stats.lock() {
            s.frames += 1;
            s.keyframes += key as u64;
            s.packets += pk.len() as u64;
            s.parity += parity as u64;
            s.bytes += lens.iter().sum::<usize>() as u64;
        }
        if let Ok(mut r) = self.retx.lock() {
            r.push(id, pk);
        }
        Ok(id)
    }
}

/// Answers NACKs from the retransmission buffer (another thread than the frame sender), through the frames' pacer.
pub struct Retransmitter {
    io: Arc<MediaIo>,
    retx: Arc<Mutex<RetxBuffer>>,
    stats: Arc<Mutex<SendStats>>,
    pacer: Arc<Mutex<Pacer>>,
    sleeper: PreciseSleeper,
}

impl Clone for Retransmitter {
    /// Each clone sleeps on a timer of its own.
    fn clone(&self) -> Self {
        Retransmitter { io: self.io.clone(), retx: self.retx.clone(), stats: self.stats.clone(), pacer: self.pacer.clone(), sleeper: PreciseSleeper::new() }
    }
}

impl Retransmitter {
    /// Resends what the receiver asked for (at most 400 packets per NACK), paced together with the frames; packets
    /// that would leave later than `RETX_HORIZON_US` are dropped. Blocks while pacing. Returns the number sent.
    pub fn on_nack(&self, n: &Nack) -> usize {
        let mut pkts = vec![];
        if let Ok(r) = self.retx.lock() {
            for it in &n.items {
                pkts.extend(r.lookup(it));
                if pkts.len() >= 400 {
                    break;
                }
            }
        }
        pkts.truncate(400);
        let now = now_us();
        let mut times = Vec::with_capacity(pkts.len());
        if let Ok(mut p) = self.pacer.lock() {
            for pk in &pkts {
                let t = p.next_send(now, pk.len() + MEDIA_OVERHEAD + IP_UDP);
                times.push(t);
                if t > now + RETX_HORIZON_US {
                    break;
                }
            }
        }
        let mut sent = 0;
        for (p, &t) in pkts.iter().zip(&times) {
            if t > now + RETX_HORIZON_US {
                break;
            }
            if t > now_us() + 50 {
                self.sleeper.sleep_until(t);
            }
            if self.io.send(p).is_ok() {
                sent += 1;
            }
        }
        if let Ok(mut s) = self.stats.lock() {
            s.retransmits += sent as u64;
            s.retransmits_dropped += (pkts.len() - sent.min(pkts.len())) as u64;
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use duo_core::crypto::{Identity, Initiator, ResponderWait};
    use duo_core::frame::{Assembler, AssemblerConfig, Event};
    use std::time::Duration;

    /// Two media ends with real session keys.
    fn pair(port_a: u16, port_b: u16) -> (Arc<MediaIo>, MediaOpener, Arc<MediaIo>, MediaOpener) {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let (i, m1) = Initiator::start(&a, 1, "a", false).unwrap();
        let (r, m2) = ResponderWait::start(&b, 2, "b", false, &m1).unwrap();
        let (iw, m3) = i.on_server_hello(&a, &m2).unwrap();
        let (eb, m4) = r.on_reveal(&b, &m3).unwrap();
        let ea = iw.on_finish(&m4).unwrap();
        let sa = crate::net::media_socket(format!("127.0.0.1:{port_a}").parse().unwrap()).unwrap();
        let sb = crate::net::media_socket(format!("127.0.0.1:{port_b}").parse().unwrap()).unwrap();
        let (aa, ab) = (sa.local_addr().unwrap(), sb.local_addr().unwrap());
        let ka = ea.keys;
        let kb = eb.keys;
        let io_a = Arc::new(MediaIo::new(sa, Arc::new(MediaSealer::new(ka.media_send, ka.session_id)), Some(ab)));
        let io_b = Arc::new(MediaIo::new(sb, Arc::new(MediaSealer::new(kb.media_send, kb.session_id)), Some(aa)));
        io_a.set_read_timeout_ms(2);
        io_b.set_read_timeout_ms(2);
        (io_a, MediaOpener::new(ka.media_recv, ka.session_id), io_b, MediaOpener::new(kb.media_recv, kb.session_id))
    }

    /// Reviewer finding #13: retransmissions go through the frames' pacer. A frame of 120 packets at 20 Mbps leaves
    /// over ~60 ms; a NACK for all of it right after must not leave back to back (it did: the whole answer hit the
    /// wire within a millisecond, on top of the frame, which on Wi-Fi turns into more loss and more NACKs). It is
    /// spread at the same rate after the frame, and what would leave too late is dropped.
    #[test]
    fn retransmissions_are_paced_with_the_frames() {
        // a timing measurement: on a machine busy with the other tests one attempt can come out slow (a packet
        // late, the pacer starved), so up to eight; what every packet must be is checked in each
        let mut last = String::new();
        for _ in 0..8 {
            match paced_retransmission_attempt() {
                Ok(()) => return,
                Err(e) => last = e,
            }
        }
        panic!("{last}");
    }

    fn paced_retransmission_attempt() -> Result<(), String> {
        let _ports = crate::port_lock();
        let _timer = crate::clock::TimerResolution::one_ms();
        let (tx_io, _tx_open, rx_io, mut rx_open) = pair(39646, 39647);
        // arrival times on the wire, taken as the packets come in
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (stop2, count2) = (stop.clone(), count.clone());
        let reader = std::thread::spawn(move || {
            let mut buf = vec![0u8; 2048];
            let mut arrivals = vec![];
            while !stop2.load(Ordering::Relaxed) {
                if let Recv::Packet { .. } = rx_io.recv(&mut buf, &mut rx_open) {
                    arrivals.push(now_us());
                    count2.fetch_add(1, Ordering::Relaxed);
                }
            }
            arrivals
        });
        let rate = 20_000_000u64;
        let mut vs = VideoSender::new(tx_io.clone(), rate);
        let rt = vs.retransmitter();
        // ~120 data packets
        let data: Vec<u8> = (0..150_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        let t0 = now_us();
        let id = vs.send_frame(&data, true, t0, Codec::H264, 1920, 1080, 0.0).unwrap();
        let frame_us = now_us() - t0;
        let frame_pkts = vs.stats.lock().unwrap().packets;
        assert!(frame_pkts >= 100, "{frame_pkts}");
        let t1 = now_us();
        let sent = rt.on_nack(&Nack { items: vec![duo_core::proto::NackItem { frame_id: id, block: 0, idx: duo_core::proto::NACK_WHOLE_FRAME }] });
        let retx_us = now_us() - t1;
        let s = *vs.stats.lock().unwrap();
        assert_eq!(sent as u64 + s.retransmits_dropped, frame_pkts, "every data packet was asked for");
        // the reader gets every packet before the timing is looked at (up to 2 s, not a fixed wait)
        let want = frame_pkts + sent as u64;
        let t2 = now_us();
        while count.load(Ordering::Relaxed) < want && now_us() - t2 < 2_000_000 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        stop.store(true, Ordering::Relaxed);
        let arrivals = reader.join().unwrap();
        // at 20 Mbps a ~1.3 KB packet takes ~0.53 ms: the answer is spread, up to the horizon, the rest dropped
        let per_pkt_us = ((MAX_MEDIA_PACKET + IP_UDP) * 8) as f64 * 1e6 / rate as f64;
        let check = |ok: bool, what: String| if ok { Ok(()) } else { Err(what) };
        check(sent > 20 && s.retransmits_dropped > 0, format!("sent {sent}, dropped {}", s.retransmits_dropped))?;
        check(retx_us as f64 >= (sent as f64 - 13.0) * per_pkt_us * 0.8, format!("paced: {sent} packets in {retx_us} µs (frame took {frame_us} µs)"))?;
        check(retx_us <= RETX_HORIZON_US + 15_000, format!("bounded: {retx_us} µs"))?;
        // on the wire: frame + answer never faster than the rate (burst allowance of 12 packets, timer slack)
        check(arrivals.len() as u64 == want, format!("{} of {want} packets arrived", arrivals.len()))?;
        let span = (arrivals[arrivals.len() - 1] - arrivals[0]) as f64;
        let min_span = (arrivals.len() as f64 - 24.0) * per_pkt_us * 0.8;
        check(span >= min_span, format!("{} packets arrived within {span:.0} µs (at least {min_span:.0} expected)", arrivals.len()))
    }

    /// Frames of pseudo-random bytes over real sockets with 5 % random loss plus bursts on the video path and
    /// 5 % loss on the NACK path. FEC and retransmission must repair almost everything; a frame that still cannot
    /// be repaired makes the receiver ask for a keyframe, exactly like the real pipeline. Every delivered frame
    /// must be byte-exact.
    /// The repair is timed (deadlines of 25-150 ms), so a machine busy with other heavy work can miss one: the
    /// threads run as MMCSS tasks like the real ones, and a second run decides then. A real fault fails both.
    /// A packet the network stack refuses (here: an IPv6 address on the IPv4 socket, turned down at once without
    /// anything leaving this PC) is a lost packet, not an error that would end the sending thread and the session.
    #[test]
    fn a_refused_packet_is_lost_not_the_end_of_the_session() {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let (i, m1) = Initiator::start(&a, 1, "a", false).unwrap();
        let (r, m2) = ResponderWait::start(&b, 2, "b", false, &m1).unwrap();
        let (iw, m3) = i.on_server_hello(&a, &m2).unwrap();
        let (_eb, m4) = r.on_reveal(&b, &m3).unwrap();
        let k = iw.on_finish(&m4).unwrap().keys;
        let sock = crate::net::media_socket("127.0.0.1:0".parse().unwrap()).unwrap();
        let io = MediaIo::new(sock, Arc::new(MediaSealer::new(k.media_send, k.session_id)), Some("[::1]:9".parse().unwrap()));
        for _ in 0..3 {
            assert!(io.send(b"x").is_ok(), "a refused packet must not be an error");
        }
        assert_eq!(io.send_errors.load(Ordering::Relaxed), 3, "and it is counted");
        assert_eq!(io.sent_pkts.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn frames_survive_loss_with_fec_and_nacks() {
        let first = loss_run();
        if let Err(e) = first {
            eprintln!("first run: {e}; once more");
            loss_run().unwrap();
        }
    }

    fn loss_run() -> Result<(), String> {
        let _ports = crate::port_lock();
        let _timer = crate::clock::TimerResolution::one_ms();
        let (tx_io, mut tx_open, rx_io, mut rx_open) = pair(39646, 39647);
        rx_io.set_rx_loss(Some(LossModel::new(0.05, 0.002, 6.0, 0x5eed)));
        tx_io.set_rx_loss(Some(LossModel::new(0.05, 0.0, 1.0, 0xbeef)));
        const N: u32 = 150;
        let make = |i: u32| -> Vec<u8> {
            let len = if i.is_multiple_of(30) { 120_000 } else { 9_000 + (i as usize * 977) % 30_000 };
            let mut x = i.wrapping_mul(2654435761) | 1;
            (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect()
        };
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let want_key = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // sender: frames every ~8 ms; NACKs and keyframe requests handled on a second thread
        let mut vs = VideoSender::new(tx_io.clone(), 200_000_000);
        let rt = vs.retransmitter();
        let (stop2, key2) = (stop.clone(), want_key.clone());
        let fb = std::thread::spawn(move || {
            let _mm = crate::clock::MmcssGuard::join("Games");
            let mut buf = vec![0u8; 2048];
            while !stop2.load(Ordering::Relaxed) {
                match tx_io.recv(&mut buf, &mut tx_open) {
                    Recv::Packet { media: Media::Nack(n), .. } => {
                        rt.on_nack(&n);
                    }
                    Recv::Packet { media: Media::KeyRequest { .. }, .. } => key2.store(true, Ordering::Relaxed),
                    _ => {}
                }
            }
        });
        let key3 = want_key.clone();
        let tx = std::thread::spawn(move || {
            let _mm = crate::clock::MmcssGuard::join("Games");
            // frame id i+1 carries make(i); "keyframes" every 30 frames and on request
            for i in 0..N {
                let key = i.is_multiple_of(30) || key3.swap(false, Ordering::Relaxed);
                vs.send_frame(&make(i), key, now_us(), Codec::H264, 1920, 1080, 0.1).unwrap();
                std::thread::sleep(Duration::from_millis(8));
            }
            let s = *vs.stats.lock().unwrap();
            s
        });
        // the media threads run as MMCSS tasks, like the real sender and receiver (sender.rs, receiver.rs)
        let _mm = crate::clock::MmcssGuard::join("Games");
        let mut asm = Assembler::new(AssemblerConfig::default());
        let mut got: Vec<(u32, Vec<u8>)> = vec![];
        let mut buf = vec![0u8; 2048];
        let t_end = now_us() + 20_000_000;
        let (mut fec_frames, mut retx_frames, mut lost) = (0, 0, 0);
        let mut last_shard = now_us();
        while now_us() < t_end && !(tx.is_finished() && now_us() - last_shard > 300_000) {
            let mut ev = vec![];
            if let Recv::Packet { media: Media::Shard(h, p), .. } = rx_io.recv(&mut buf, &mut rx_open) {
                last_shard = now_us();
                ev.extend(asm.on_shard(&h, p, now_us()));
            }
            ev.extend(asm.poll(now_us(), 1_000));
            for e in ev {
                match e {
                    Event::Frame(f) => {
                        fec_frames += f.fec_used as u32;
                        retx_frames += f.retx_used as u32;
                        got.push((f.frame_id, f.data));
                    }
                    Event::Nack(items) => rx_io.send_media(&Media::Nack(Nack { items })).unwrap(),
                    Event::Lost(_) => lost += 1,
                    Event::KeyRequest { frame_id, reason } => rx_io.send_media(&Media::KeyRequest { frame_id, reason }).unwrap(),
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        let s = tx.join().unwrap();
        fb.join().unwrap();
        for (id, data) in &got {
            assert!(*data == make(id - 1), "frame {id} differs");
        }
        let ids: Vec<u32> = got.iter().map(|g| g.0).collect();
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "in order");
        let delivered = got.len() as f64 / N as f64;
        assert!(rx_io.rx_loss_dropped() > 50, "loss really happened: {}", rx_io.rx_loss_dropped());
        assert!(fec_frames > 0 && retx_frames > 0, "both repairs were used: FEC {fec_frames}, retx {retx_frames}");
        assert!(s.retransmits > 0 && s.parity > 0);
        if lost <= 3 && delivered >= 0.9 {
            return Ok(());
        }
        Err(format!(
            "lost {lost}, delivered {:.1} % (FEC {fec_frames}, retx {retx_frames}; first {:?}, assembler {:?})",
            delivered * 100.0,
            ids.first(),
            asm.stats
        ))
    }
}
