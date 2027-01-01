//! The control connection: TCP (or, for a "Kodla Bağlan" session, a reliable stream over the punched UDP socket,
//! [`UdpStream`]), 4-byte length + frame. The four handshake messages go in the clear (they carry only public keys,
//! nonces and signatures); everything after is AES-GCM sealed with the session's control keys.
use duo_core::lang::t;
use duo_core::tf;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use duo_core::crypto::{
    Established, FrameOpener, FrameSealer, Identity, Initiator, MediaOpener, MediaSealer, ResponderWait,
};
use duo_core::proto::{Ctrl, MAX_CTRL_FRAME};

use crate::codelink::{Link, PunchedMedia};
use crate::udpstream::UdpStream;

const HANDSHAKE_MAX: usize = 4096;

/// The byte stream under the control channel: a TCP connection (the LAN) or a reliable stream over a punched UDP
/// socket ("Kodla Bağlan"). The same calls on both.
pub enum CtrlStream {
    Tcp(TcpStream),
    Udp(UdpStream),
}

impl From<TcpStream> for CtrlStream {
    fn from(s: TcpStream) -> Self {
        CtrlStream::Tcp(s)
    }
}

impl From<UdpStream> for CtrlStream {
    fn from(s: UdpStream) -> Self {
        CtrlStream::Udp(s)
    }
}

impl CtrlStream {
    pub fn try_clone(&self) -> std::io::Result<CtrlStream> {
        Ok(match self {
            CtrlStream::Tcp(s) => CtrlStream::Tcp(s.try_clone()?),
            CtrlStream::Udp(s) => CtrlStream::Udp(s.try_clone()?),
        })
    }
    pub fn set_read_timeout(&mut self, d: Option<Duration>) -> std::io::Result<()> {
        match self {
            CtrlStream::Tcp(s) => s.set_read_timeout(d),
            CtrlStream::Udp(s) => s.set_read_timeout(d),
        }
    }
    pub fn set_write_timeout(&mut self, d: Option<Duration>) -> std::io::Result<()> {
        match self {
            CtrlStream::Tcp(s) => s.set_write_timeout(d),
            CtrlStream::Udp(s) => s.set_write_timeout(d),
        }
    }
    pub fn peer_addr(&self) -> std::io::Result<SocketAddr> {
        match self {
            CtrlStream::Tcp(s) => s.peer_addr(),
            CtrlStream::Udp(s) => s.peer_addr(),
        }
    }
    /// This PC's address toward the other side.
    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        match self {
            CtrlStream::Tcp(s) => s.local_addr(),
            CtrlStream::Udp(s) => s.local_addr(),
        }
    }
    pub fn shutdown(&self, how: Shutdown) -> std::io::Result<()> {
        match self {
            CtrlStream::Tcp(s) => s.shutdown(how),
            CtrlStream::Udp(s) => s.shutdown(how),
        }
    }
}

impl Read for CtrlStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            CtrlStream::Tcp(s) => s.read(buf),
            CtrlStream::Udp(s) => s.read(buf),
        }
    }
}

impl Write for CtrlStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            CtrlStream::Tcp(s) => s.write(buf),
            CtrlStream::Udp(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            CtrlStream::Tcp(s) => s.flush(),
            CtrlStream::Udp(s) => s.flush(),
        }
    }
}

fn write_frame(s: &mut CtrlStream, data: &[u8]) -> std::io::Result<()> {
    let mut v = Vec::with_capacity(4 + data.len());
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(data);
    s.write_all(&v)
}

/// Blocking read of one frame (handshake only; the socket's read timeout applies).
fn read_frame_blocking(s: &mut CtrlStream, max: usize) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len)?;
    let n = u32::from_le_bytes(len) as usize;
    if n > max {
        bail!(tf!("çok büyük ileti ({n} bayt)", "message too large ({n} bytes)"));
    }
    let mut v = vec![0u8; n];
    s.read_exact(&mut v)?;
    Ok(v)
}

/// Accumulates bytes across read timeouts, so a timeout in the middle of a frame never loses data.
#[derive(Default)]
pub struct FrameReader {
    buf: Vec<u8>,
}

impl FrameReader {
    /// One complete frame if available now; Ok(None) on timeout; Err on EOF / socket error / oversize frame.
    pub fn poll(&mut self, s: &mut impl Read) -> Result<Option<Vec<u8>>> {
        loop {
            if self.buf.len() >= 4 {
                let n = u32::from_le_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
                if n > MAX_CTRL_FRAME {
                    bail!(tf!("çok büyük denetim iletisi ({n} bayt)", "control message too large ({n} bytes)"));
                }
                if self.buf.len() >= 4 + n {
                    let frame = self.buf[4..4 + n].to_vec();
                    self.buf.drain(..4 + n);
                    return Ok(Some(frame));
                }
            }
            let mut tmp = [0u8; 16 * 1024];
            match s.read(&mut tmp) {
                Ok(0) => bail!(t("bağlantı kapandı", "the connection was closed")),
                Ok(n) => self.buf.extend_from_slice(&tmp[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// Sends sealed control messages; shared by the threads of a session.
pub struct CtrlWriter {
    s: CtrlStream,
    sealer: FrameSealer,
}

impl CtrlWriter {
    pub fn send(&mut self, m: &Ctrl) -> Result<()> {
        let sealed = self.sealer.seal(&m.to_bytes()).map_err(|e| anyhow!("{e}"))?;
        write_frame(&mut self.s, &sealed)?;
        Ok(())
    }
}

pub type SharedWriter = Arc<Mutex<CtrlWriter>>;

pub fn send(w: &SharedWriter, m: &Ctrl) -> Result<()> {
    w.lock().map_err(|_| anyhow!(t("yazıcı kilidi bozuk", "writer lock poisoned")))?.send(m)
}

/// Receives sealed control messages (one thread).
pub struct CtrlReader {
    s: CtrlStream,
    opener: FrameOpener,
    frames: FrameReader,
}

impl CtrlReader {
    /// How long `poll` waits for a message (200 ms after the handshake).
    pub fn set_wait(&mut self, d: Duration) {
        let _ = self.s.set_read_timeout(Some(d));
    }

    /// A message, None on timeout; Err when the connection is gone or a frame does not authenticate.
    pub fn poll(&mut self) -> Result<Option<Ctrl>> {
        let Some(f) = self.frames.poll(&mut self.s)? else { return Ok(None) };
        let plain = self.opener.open(f).map_err(|e| anyhow!(tf!("denetim iletisi doğrulanamadı: {e}", "control message could not be verified: {e}")))?;
        Ok(Some(Ctrl::from_bytes(&plain).map_err(|e| anyhow!(tf!("bozuk denetim iletisi: {e}", "malformed control message: {e}")))?))
    }
}

/// Who the other side is (from the handshake; the identity key is proven by its signature).
#[derive(Debug, Clone)]
pub struct PeerInfo {
    pub public: duo_core::crypto::PublicKey,
    pub name: String,
    pub role: u8,
    pub busy: bool,
    pub want_pair: bool,
}

impl PeerInfo {
    pub fn id(&self) -> String {
        duo_core::crypto::device_id(&self.public)
    }
}

/// A finished handshake: who the peer is, the two halves of the control channel and the media keys.
pub struct Secured {
    pub peer: PeerInfo,
    pub writer: SharedWriter,
    pub reader: CtrlReader,
    pub media_send: Arc<MediaSealer>,
    pub media_recv: MediaOpener,
    pub sas: u32,
    pub session_id: u32,
    pub peer_addr: SocketAddr,
    pub stream: CtrlStream,
    /// How the two computers reach each other: "lan" (TCP on the network), "codeLocal" / "codeDirect" (found by a
    /// code: a LAN address, or the public ones through the NATs).
    pub path: &'static str,
    /// A code session's punched media socket (None: the media socket is opened on the configured port).
    pub media_path: Option<Arc<PunchedMedia>>,
    /// The other side said goodbye only to start again at once (`BYE_AGAIN`), before the session was running.
    pub again: bool,
    /// It knows that goodbye (`PeerCaps::comes_back`; false until its capabilities are here).
    pub peer_comes_back: bool,
}

impl Secured {
    /// The session was found by a code (its addresses are not LAN addresses to remember).
    pub fn via_code(&self) -> bool {
        self.media_path.is_some()
    }

    /// The media socket of this session and where its packets go: the punched one for a code session, otherwise a
    /// new one on `bind` (or any free port) toward the other side's control address with `port`.
    pub fn media_socket(&self, bind: SocketAddr, port: u16) -> Result<(std::net::UdpSocket, Option<SocketAddr>)> {
        match &self.media_path {
            Some(m) => Ok((m.socket()?, Some(m.peer))),
            None => {
                let sock = crate::net::media_socket(bind).or_else(|_| crate::net::media_socket(SocketAddr::new(bind.ip(), 0)))?;
                Ok((sock, (port != 0).then(|| SocketAddr::new(self.peer_addr.ip(), port))))
            }
        }
    }
}

fn finish(est: Established, mut stream: CtrlStream) -> Result<Secured> {
    let peer_addr = stream.peer_addr()?;
    stream.set_read_timeout(Some(Duration::from_millis(200)))?;
    let w = stream.try_clone()?;
    let mut r = stream.try_clone()?;
    r.set_read_timeout(Some(Duration::from_millis(200)))?;
    let Established { keys, peer_public, peer_name, peer_role, peer_busy, want_pair } = est;
    let (sas, sid) = (keys.sas, keys.session_id);
    let writer = Arc::new(Mutex::new(CtrlWriter { s: w, sealer: FrameSealer::new(keys.ctrl_send) }));
    let reader = CtrlReader { s: r, opener: FrameOpener::new(keys.ctrl_recv), frames: FrameReader::default() };
    let media_send = Arc::new(MediaSealer::new(keys.media_send, sid));
    let media_recv = MediaOpener::new(keys.media_recv, sid);
    let peer = PeerInfo { public: peer_public, name: peer_name, role: peer_role, busy: peer_busy, want_pair };
    Ok(Secured { peer, writer, reader, media_send, media_recv, sas, session_id: sid, peer_addr, stream, path: "lan", media_path: None, again: false, peer_comes_back: false })
}

/// Ends the control connection without losing the last message: half-close (our FIN goes after `Bye`), then
/// read until the peer closes too (at most 500 ms). Closing with unread data would make Windows send a reset,
/// which can overtake the `Bye` at the other end.
pub fn close_gracefully(sec: &mut Secured) {
    let _ = sec.stream.shutdown(Shutdown::Write);
    let t_end = std::time::Instant::now() + Duration::from_millis(500);
    while std::time::Instant::now() < t_end {
        if sec.reader.poll().is_err() {
            break;
        }
    }
    let _ = sec.stream.shutdown(Shutdown::Both);
}

/// Sender side: runs messages 1-4. `want_pair`: ask for the pairing code if the receiver does not know us.
pub fn handshake_initiator(s: impl Into<CtrlStream>, id: &Identity, role: u8, name: &str, want_pair: bool) -> Result<Secured> {
    handshake_initiator_bound(s.into(), id, role, name, want_pair, None)
}

/// A "Kodla Bağlan" session: the handshake over the punched path, bound to the code; the media path goes with it.
pub fn handshake_link_initiator(link: Link, id: &Identity, role: u8, name: &str, want_pair: bool) -> Result<Secured> {
    let Link { stream, media, path, bind, .. } = link;
    let mut sec = handshake_initiator_bound(CtrlStream::Udp(stream), id, role, name, want_pair, Some(bind))?;
    sec.path = path.key();
    sec.media_path = Some(media);
    Ok(sec)
}

/// See [`handshake_link_initiator`].
pub fn handshake_link_responder(link: Link, id: &Identity, role: u8, name: &str, busy: bool) -> Result<Secured> {
    let Link { stream, media, path, bind, .. } = link;
    let mut sec = handshake_responder_bound(CtrlStream::Udp(stream), id, role, name, busy, Some(bind))?;
    sec.path = path.key();
    sec.media_path = Some(media);
    Ok(sec)
}

fn handshake_initiator_bound(mut s: CtrlStream, id: &Identity, role: u8, name: &str, want_pair: bool, bind: Option<[u8; 32]>) -> Result<Secured> {
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let (init, m1) = Initiator::start_bound(id, role, name, want_pair, bind).map_err(|e| anyhow!("{e}"))?;
    write_frame(&mut s, &m1)?;
    let m2 = read_frame_blocking(&mut s, HANDSHAKE_MAX)?;
    let (wait, m3) = init.on_server_hello(id, &m2).map_err(|e| anyhow!("{e}"))?;
    write_frame(&mut s, &m3)?;
    let m4 = read_frame_blocking(&mut s, HANDSHAKE_MAX)?;
    let est = wait.on_finish(&m4).map_err(|e| anyhow!("{e}"))?;
    finish(est, s)
}

/// Receiver side.
pub fn handshake_responder(s: impl Into<CtrlStream>, id: &Identity, role: u8, name: &str, busy: bool) -> Result<Secured> {
    handshake_responder_bound(s.into(), id, role, name, busy, None)
}

fn handshake_responder_bound(mut s: CtrlStream, id: &Identity, role: u8, name: &str, busy: bool, bind: Option<[u8; 32]>) -> Result<Secured> {
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let m1 = read_frame_blocking(&mut s, HANDSHAKE_MAX)?;
    let (wait, m2) = ResponderWait::start_bound(id, role, name, busy, &m1, bind).map_err(|e| anyhow!("{e}"))?;
    write_frame(&mut s, &m2)?;
    let m3 = read_frame_blocking(&mut s, HANDSHAKE_MAX)?;
    let (est, m4) = wait.on_reveal(id, &m3).map_err(|e| anyhow!("{e}"))?;
    write_frame(&mut s, &m4)?;
    let mut sec = finish(est, s)?;
    sec.peer.busy = busy;
    Ok(sec)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn handshake_and_sealed_messages_over_tcp() {
        let _ports = crate::port_lock();
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let l = TcpListener::bind("127.0.0.1:39646").unwrap();
        let bpub = *b.public();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut sec = handshake_responder(s, &b, 2, "Alıcı", false).unwrap();
            // wait for a message, answer it
            let m = loop {
                if let Some(m) = sec.reader.poll().unwrap() {
                    break m;
                }
            };
            assert_eq!(m, Ctrl::Ping { t: 42 });
            send(&sec.writer, &Ctrl::Pong { t: 42 }).unwrap();
            (sec.sas, sec.peer.name.clone())
        });
        let s = TcpStream::connect("127.0.0.1:39646").unwrap();
        let mut sec = handshake_initiator(s, &a, 1, "Gönderici", true).unwrap();
        assert_eq!(sec.peer.public, bpub);
        send(&sec.writer, &Ctrl::Ping { t: 42 }).unwrap();
        let reply = loop {
            if let Some(m) = sec.reader.poll().unwrap() {
                break m;
            }
        };
        assert_eq!(reply, Ctrl::Pong { t: 42 });
        let (sas_b, name_seen_by_b) = t.join().unwrap();
        assert_eq!(sas_b, sec.sas, "both sides show the same code");
        assert_eq!(name_seen_by_b, "Gönderici");
    }

    #[test]
    fn frame_reader_survives_split_frames() {
        let _ports = crate::port_lock();
        let l = TcpListener::bind("127.0.0.1:39647").unwrap();
        let (gave_up, waited) = std::sync::mpsc::channel::<()>();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let payload = vec![7u8; 1000];
            let mut v = (payload.len() as u32).to_le_bytes().to_vec();
            v.extend_from_slice(&payload);
            // in three pieces, each only after the reader has given up waiting once
            for piece in [&v[..2], &v[2..500], &v[500..]] {
                s.write_all(piece).unwrap();
                let _ = waited.recv();
            }
        });
        let mut c = TcpStream::connect("127.0.0.1:39647").unwrap();
        c.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let mut r = FrameReader::default();
        let mut timeouts = 0;
        let f = loop {
            match r.poll(&mut c).unwrap() {
                Some(f) => break f,
                None => {
                    timeouts += 1;
                    gave_up.send(()).unwrap();
                }
            }
        };
        drop(gave_up);
        assert_eq!(f, vec![7u8; 1000]);
        assert!(timeouts >= 2, "the frame really arrived in pieces");
        t.join().unwrap();
    }
}
