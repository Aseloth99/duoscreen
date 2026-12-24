//! LAN discovery. The receiver answers queries on the discovery port; the sender asks by broadcast every few
//! seconds (plus unicast to the last known address of each paired receiver, which also works where broadcasts are
//! filtered or across subnets). Answers are hints only: the handshake proves who is who.
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Result;
use duo_core::config::Role;
use duo_core::discovery::{Discovery, FoundPeer, PeerTable};
use duo_core::PROTOCOL_VERSION;
use crate::clock::now_us;

use crate::net::{discovery_socket, local_addrs};

/// What this PC says about itself.
#[derive(Debug, Clone)]
pub struct SelfInfo {
    pub id: String,
    pub name: String,
    pub control_port: u16,
    pub busy: bool,
}

pub struct DiscoveryService {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    me: Arc<Mutex<SelfInfo>>,
    peers: Arc<Mutex<PeerTable>>,
    /// Extra unicast targets for queries (paired receivers' last addresses, tests).
    targets: Arc<Mutex<Vec<SocketAddr>>>,
    wake: Arc<AtomicBool>,
    pub version: Arc<AtomicU64>,
    pub error: Arc<Mutex<Option<String>>>,
}

impl DiscoveryService {
    /// Receiver: answers queries on `bind` (0.0.0.0:discovery port).
    pub fn responder(bind: SocketAddr, me: SelfInfo) -> Result<DiscoveryService> {
        let sock = discovery_socket(bind)?;
        sock.set_read_timeout(Some(Duration::from_millis(300)))?;
        let mut s = Self::empty(me);
        let (stop, me) = (s.stop.clone(), s.me.clone());
        let t = std::thread::Builder::new().name("duo-disc-resp".into()).spawn(move || {
            let mut buf = [0u8; 512];
            while !stop.load(Ordering::Relaxed) {
                let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
                let Ok(Discovery::Query { version, nonce, .. }) = Discovery::parse(&buf[..n]) else { continue };
                if version != PROTOCOL_VERSION {
                    // an answer still goes out: the other side then shows "different version" instead of nothing
                }
                let m = me.lock().map(|m| m.clone()).unwrap_or_else(|e| e.into_inner().clone());
                let a = Discovery::Announce {
                    version: PROTOCOL_VERSION,
                    nonce,
                    id: m.id,
                    name: m.name,
                    role: Role::Receiver,
                    control_port: m.control_port,
                    busy: m.busy,
                };
                let _ = sock.send_to(&a.encode(), from);
            }
        })?;
        s.thread = Some(t);
        Ok(s)
    }

    /// Sender: queries `port` on every LAN broadcast address (and the extra targets) every 2.5 s and collects
    /// the answers. `bind` = local address of the query socket (port 0 = any free port). `broadcast` = false
    /// queries only the extra targets (tests on 127.0.0.1 never put packets on the LAN).
    pub fn browser(bind: SocketAddr, port: u16, me: SelfInfo, broadcast: bool) -> Result<DiscoveryService> {
        let sock = discovery_socket(bind)?;
        sock.set_read_timeout(Some(Duration::from_millis(100)))?;
        let mut s = Self::empty(me);
        let (stop, me, peers, targets, wake, version) =
            (s.stop.clone(), s.me.clone(), s.peers.clone(), s.targets.clone(), s.wake.clone(), s.version.clone());
        let t = std::thread::Builder::new().name("duo-disc-browse".into()).spawn(move || {
            let mut buf = [0u8; 512];
            let mut last_query = 0u64;
            let mut nonce = 1u32;
            while !stop.load(Ordering::Relaxed) {
                let now = now_us();
                if wake.swap(false, Ordering::Relaxed) || now.saturating_sub(last_query) >= 2_500_000 {
                    last_query = now;
                    nonce = nonce.wrapping_add(1);
                    let m = me.lock().map(|m| m.clone()).unwrap_or_else(|e| e.into_inner().clone());
                    send_queries(&sock, port, &Discovery::query(nonce, &m.id, &m.name), &targets, broadcast);
                }
                if let Ok((n, from)) = sock.recv_from(&mut buf) {
                    if let Ok(msg @ Discovery::Announce { .. }) = Discovery::parse(&buf[..n]) {
                        let own = me.lock().map(|m| m.id.clone()).unwrap_or_default();
                        let changed = peers.lock().map(|mut p| p.on_announce(&msg, &from.ip().to_string(), &own, now_us())).unwrap_or(false);
                        if changed {
                            version.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                if peers.lock().map(|mut p| p.expire(now_us())).unwrap_or(false) {
                    version.fetch_add(1, Ordering::Relaxed);
                }
            }
        })?;
        s.thread = Some(t);
        Ok(s)
    }

    fn empty(me: SelfInfo) -> DiscoveryService {
        DiscoveryService {
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            me: Arc::new(Mutex::new(me)),
            peers: Arc::new(Mutex::new(PeerTable::default())),
            targets: Arc::new(Mutex::new(vec![])),
            wake: Arc::new(AtomicBool::new(false)),
            version: Arc::new(AtomicU64::new(0)),
            error: Arc::new(Mutex::new(None)),
        }
    }

    pub fn peers(&self) -> Vec<FoundPeer> {
        self.peers.lock().map(|p| p.list()).unwrap_or_default()
    }

    pub fn find(&self, id: &str) -> Option<FoundPeer> {
        self.peers.lock().ok().and_then(|p| p.get(id).cloned())
    }

    pub fn set_busy(&self, busy: bool) {
        if let Ok(mut m) = self.me.lock() {
            m.busy = busy;
        }
    }

    pub fn set_name(&self, name: &str) {
        if let Ok(mut m) = self.me.lock() {
            m.name = name.to_string();
        }
    }

    pub fn set_targets(&self, t: Vec<SocketAddr>) {
        if let Ok(mut x) = self.targets.lock() {
            *x = t;
        }
    }

    /// Ask again now (the user opened the list or pressed refresh).
    pub fn refresh(&self) {
        self.wake.store(true, Ordering::Relaxed);
    }
}

fn send_queries(sock: &UdpSocket, port: u16, q: &Discovery, targets: &Mutex<Vec<SocketAddr>>, broadcast: bool) {
    let bytes = q.encode();
    let mut dests: Vec<SocketAddr> = vec![];
    if broadcast {
        dests.push(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, port)));
        for a in local_addrs() {
            dests.push(SocketAddr::V4(SocketAddrV4::new(a.broadcast, port)));
        }
    }
    if let Ok(t) = targets.lock() {
        dests.extend(t.iter().copied());
    }
    dests.dedup();
    for d in dests {
        let _ = sock.send_to(&bytes, d);
    }
}

impl Drop for DiscoveryService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sender_finds_a_receiver_on_loopback() {
        let _ports = crate::port_lock();
        let r = DiscoveryService::responder(
            "127.0.0.1:39646".parse().unwrap(),
            SelfInfo { id: "aaaa".into(), name: "Alıcı PC".into(), control_port: 39501, busy: false },
        )
        .unwrap();
        let b = DiscoveryService::browser(
            "127.0.0.1:39647".parse().unwrap(),
            39646,
            SelfInfo { id: "bbbb".into(), name: "Gönderici".into(), control_port: 0, busy: false },
            false,
        )
        .unwrap();
        b.set_targets(vec!["127.0.0.1:39646".parse().unwrap()]);
        b.refresh();
        let t0 = now_us();
        while b.peers().is_empty() && now_us() - t0 < 3_000_000 {
            std::thread::sleep(Duration::from_millis(20));
        }
        let p = b.peers();
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].id.as_str(), p[0].name.as_str(), p[0].role), ("aaaa", "Alıcı PC", Role::Receiver));
        assert_eq!(p[0].addr, "127.0.0.1:39501");
        r.set_busy(true);
        b.refresh();
        let t0 = now_us();
        while !b.find("aaaa").is_some_and(|p| p.busy) && now_us() - t0 < 3_000_000 {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(b.find("aaaa").unwrap().busy);
        assert!(b.version.load(Ordering::Relaxed) >= 2);
    }
}
