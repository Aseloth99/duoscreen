//! UDP hole punching for "Kodla Bağlan" (see [`crate::rdv`]). Both sides send small authenticated probes to every
//! candidate address of the other side (its LAN addresses first, then its public address from STUN) every 80 ms for
//! up to 8 s, and answer every probe they get. A probe that is answered proves the path in both directions; the
//! first such path wins (a LAN one is preferred when it answers within 300 ms of a public one: two PCs behind the
//! same router on different subnets). Packets that are not authentic (another code, another attempt) are ignored.
//!
//! Everything here is a pure state machine with the clock as a parameter: the engine drives it on real sockets,
//! the tests on a simulated network with NATs.
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use ring::hmac;
use serde::{Deserialize, Serialize};

use crate::Micros;

pub const PROBE_EVERY_US: Micros = 80_000;
pub const PUNCH_FOR_US: Micros = 8_000_000;
/// After our own path is proven we keep probing (with the "proven" flag) until the other side says its path is
/// proven too, at most this long: otherwise the side that finished first would stop answering too early.
pub const LINGER_US: Micros = 1_500_000;
/// A public path answered first: a LAN path that answers within this time is taken instead.
pub const PREFER_LOCAL_US: Micros = 300_000;
/// Keepalives on a punched socket that carries nothing else (NAT mappings live 30 s and more).
pub const KEEPALIVE_EVERY_US: Micros = 10_000_000;
pub const MAX_CANDIDATES: usize = 8;

const MAGIC: [u8; 4] = *b"DSP1";
const MAC_LEN: usize = 16;
pub const PACKET_LEN: usize = 4 + 1 + 1 + 8 + 8 + 4 + MAC_LEN;
const F_PROVEN: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CandKind {
    /// An address of the other PC's own network card (works on the same network, or across subnets behind one
    /// router).
    Local,
    /// The other PC's public address as a STUN server saw it (works across NATs that keep one mapping per socket).
    Reflexive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Candidate {
    pub addr: SocketAddr,
    pub kind: CandKind,
}

/// The other side's candidates in the order they are tried: LAN addresses in one of our own subnets, other LAN
/// addresses, then public ones. Duplicates, unusable addresses (0.0.0.0, multicast, broadcast, IPv6 on our IPv4
/// sockets) and loopback (unless we are on loopback ourselves: tests) are dropped; at most [`MAX_CANDIDATES`].
/// `own`: our addresses with their prefix length.
pub fn order(cands: &[Candidate], own: &[(Ipv4Addr, u8)]) -> Vec<Candidate> {
    let own_loopback = own.iter().any(|(ip, _)| ip.is_loopback());
    let same_subnet = |ip: Ipv4Addr| {
        own.iter().any(|&(o, plen)| {
            let mask = if plen == 0 { 0 } else { u32::MAX << (32 - plen.min(32) as u32) };
            u32::from(o) & mask == u32::from(ip) & mask
        })
    };
    let mut seen = BTreeSet::new();
    let mut out: Vec<(u8, usize, Candidate)> = vec![];
    for (i, c) in cands.iter().enumerate() {
        let IpAddr::V4(ip) = c.addr.ip() else { continue };
        if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() || c.addr.port() == 0 {
            continue;
        }
        if ip.is_loopback() && !own_loopback {
            continue;
        }
        if !seen.insert(c.addr) {
            continue;
        }
        let rank = match c.kind {
            CandKind::Local if same_subnet(ip) => 0,
            CandKind::Local => 1,
            CandKind::Reflexive => 2,
        };
        out.push((rank, i, *c));
    }
    out.sort_by_key(|x| (x.0, x.1));
    out.into_iter().take(MAX_CANDIDATES).map(|x| x.2).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Probe = 1,
    Ack = 2,
    Keepalive = 3,
}

/// One probe / answer / keepalive. 42 bytes on the wire, the last 16 a truncated HMAC-SHA256 with the code's
/// probe key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet {
    pub kind: Kind,
    /// The sender's own path is proven (it got an answer).
    pub proven: bool,
    pub from: [u8; 8],
    pub to: [u8; 8],
    /// Probe: (candidate index << 16) | sequence; an answer echoes it.
    pub txid: u32,
}

/// A punch packet (probe, answer, keepalive) by its look, without checking it: the media path skips these.
pub fn is_punch_packet(b: &[u8]) -> bool {
    b.len() == PACKET_LEN && b[..4] == MAGIC
}

fn mac(key: &hmac::Key, body: &[u8]) -> [u8; MAC_LEN] {
    let tag = hmac::sign(key, body);
    let mut out = [0u8; MAC_LEN];
    out.copy_from_slice(&tag.as_ref()[..MAC_LEN]);
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn probe_key(probe: &[u8; 32]) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, probe)
}

impl Packet {
    pub fn encode(&self, key: &hmac::Key) -> Vec<u8> {
        let mut v = Vec::with_capacity(PACKET_LEN);
        v.extend_from_slice(&MAGIC);
        v.push(self.kind as u8);
        v.push(if self.proven { F_PROVEN } else { 0 });
        v.extend_from_slice(&self.from);
        v.extend_from_slice(&self.to);
        v.extend_from_slice(&self.txid.to_le_bytes());
        let m = mac(key, &v);
        v.extend_from_slice(&m);
        v
    }

    /// An authentic packet (right key), whatever its nonces say.
    pub fn parse(b: &[u8], key: &hmac::Key) -> Option<Packet> {
        if !is_punch_packet(b) {
            return None;
        }
        let (body, tag) = b.split_at(PACKET_LEN - MAC_LEN);
        if !ct_eq(&mac(key, body), tag) {
            return None;
        }
        let kind = match body[4] {
            1 => Kind::Probe,
            2 => Kind::Ack,
            3 => Kind::Keepalive,
            _ => return None,
        };
        let mut from = [0u8; 8];
        let mut to = [0u8; 8];
        from.copy_from_slice(&body[6..14]);
        to.copy_from_slice(&body[14..22]);
        let txid = u32::from_le_bytes([body[22], body[23], body[24], body[25]]);
        Some(Packet { kind, proven: body[5] & F_PROVEN != 0, from, to, txid })
    }
}

/// The first 8 bytes of an attempt's nonce (the probes carry these).
pub fn short_nonce(hex_nonce: &str) -> [u8; 8] {
    let mut out = [0u8; 8];
    for (i, o) in out.iter_mut().enumerate() {
        *o = hex_nonce.get(i * 2..i * 2 + 2).and_then(|s| u8::from_str_radix(s, 16).ok()).unwrap_or(0);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PunchState {
    Running,
    /// Send to `peer` from now on.
    Done { peer: SocketAddr, kind: CandKind },
    Failed,
}

/// What a punch saw (for the hint and the diagnostics).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PunchStats {
    pub sent: u32,
    /// Authentic packets of the other side that arrived.
    pub heard: u32,
    /// Answers to our probes.
    pub answered: u32,
}

/// One socket's punch toward the other side's candidates.
pub struct Puncher {
    key: hmac::Key,
    own: [u8; 8],
    peer: [u8; 8],
    cands: Vec<Candidate>,
    deadline: Micros,
    next_send: Micros,
    seq: u16,
    /// The first answered candidate (index) and when.
    first: Option<(usize, Micros)>,
    /// The candidate we send to from now on, and when that was decided.
    chosen: Option<(usize, Micros)>,
    peer_proven: bool,
    /// Addresses authentic packets of the other side came from (its mappings toward us).
    pub heard_from: Vec<SocketAddr>,
    pub stats: PunchStats,
}

impl Puncher {
    pub fn new(key: hmac::Key, own: [u8; 8], peer: [u8; 8], cands: Vec<Candidate>, now: Micros) -> Puncher {
        Puncher {
            key,
            own,
            peer,
            cands,
            deadline: now + PUNCH_FOR_US,
            next_send: now,
            seq: 0,
            first: None,
            chosen: None,
            peer_proven: false,
            heard_from: vec![],
            stats: PunchStats::default(),
        }
    }

    pub fn candidates(&self) -> &[Candidate] {
        &self.cands
    }

    fn packet(&self, kind: Kind, txid: u32) -> Vec<u8> {
        Packet { kind, proven: self.chosen.is_some(), from: self.own, to: self.peer, txid }.encode(&self.key)
    }

    /// Probes due now (all candidates, or only the chosen one while lingering).
    pub fn poll(&mut self, now: Micros) -> Vec<(SocketAddr, Vec<u8>)> {
        if now < self.next_send || !matches!(self.state(now), PunchState::Running) {
            return vec![];
        }
        self.next_send = now + PROBE_EVERY_US;
        self.seq = self.seq.wrapping_add(1);
        let targets: Vec<usize> = match self.chosen {
            Some((i, _)) => vec![i],
            None => (0..self.cands.len()).collect(),
        };
        let out: Vec<(SocketAddr, Vec<u8>)> =
            targets.into_iter().map(|i| (self.cands[i].addr, self.packet(Kind::Probe, ((i as u32) << 16) | self.seq as u32))).collect();
        self.stats.sent += out.len() as u32;
        out
    }

    /// A datagram from `from`: the answer to send back, if any.
    pub fn on_packet(&mut self, now: Micros, from: SocketAddr, b: &[u8]) -> Option<(SocketAddr, Vec<u8>)> {
        let p = Packet::parse(b, &self.key)?;
        if p.to != self.own || p.from != self.peer {
            return None;
        }
        self.stats.heard += 1;
        if !self.heard_from.contains(&from) && self.heard_from.len() < 8 {
            self.heard_from.push(from);
        }
        if p.proven {
            self.peer_proven = true;
        }
        // a "peer reflexive" address: the other side's NAT gave it a mapping we were not told about (one that maps
        // every destination anew); answers and probes toward it can still get through
        if p.kind != Kind::Keepalive && !self.cands.iter().any(|c| c.addr == from) && self.cands.len() < MAX_CANDIDATES + 4 {
            self.cands.push(Candidate { addr: from, kind: CandKind::Reflexive });
        }
        match p.kind {
            Kind::Probe => Some((from, self.packet(Kind::Ack, p.txid))),
            Kind::Ack => {
                let i = (p.txid >> 16) as usize;
                if i < self.cands.len() {
                    self.stats.answered += 1;
                    self.on_answer(i, now);
                }
                None
            }
            Kind::Keepalive => None,
        }
    }

    fn on_answer(&mut self, i: usize, now: Micros) {
        if self.chosen.is_some() {
            return;
        }
        let local = self.cands[i].kind == CandKind::Local;
        match self.first {
            None if local || !self.cands.iter().any(|c| c.kind == CandKind::Local) => self.chosen = Some((i, now)),
            None => self.first = Some((i, now)),
            Some(_) if local => self.chosen = Some((i, now)),
            Some(_) => {}
        }
    }

    fn settle(&mut self, now: Micros) {
        if self.chosen.is_none() {
            if let Some((i, t)) = self.first {
                if now >= t + PREFER_LOCAL_US || now >= self.deadline {
                    self.chosen = Some((i, now));
                }
            }
        }
    }

    pub fn state(&mut self, now: Micros) -> PunchState {
        self.settle(now);
        match self.chosen {
            Some((i, t)) if self.peer_proven || now >= t + LINGER_US => PunchState::Done { peer: self.cands[i].addr, kind: self.cands[i].kind },
            Some(_) => PunchState::Running,
            None if now >= self.deadline => PunchState::Failed,
            None => PunchState::Running,
        }
    }

    /// When the driver must call `poll` / `state` again at the latest.
    pub fn next_wake(&self) -> Micros {
        let mut t = self.next_send.min(self.deadline);
        if let Some((_, f)) = self.first {
            t = t.min(f + PREFER_LOCAL_US);
        }
        if let Some((_, c)) = self.chosen {
            t = t.min(c + LINGER_US);
        }
        t
    }
}

/// A keepalive for a punched socket (the other side ignores it; it keeps the NAT mappings open).
pub fn keepalive(key: &hmac::Key, own: [u8; 8], peer: [u8; 8]) -> Vec<u8> {
    Packet { kind: Kind::Keepalive, proven: true, from: own, to: peer, txid: 0 }.encode(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashSet, VecDeque};

    fn key(b: u8) -> hmac::Key {
        probe_key(&[b; 32])
    }
    fn a(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }
    fn local(s: &str) -> Candidate {
        Candidate { addr: a(s), kind: CandKind::Local }
    }
    fn refl(s: &str) -> Candidate {
        Candidate { addr: a(s), kind: CandKind::Reflexive }
    }

    #[test]
    fn packets_are_authenticated_and_recognised() {
        let k = key(1);
        let p = Packet { kind: Kind::Probe, proven: true, from: [1; 8], to: [2; 8], txid: 0x0003_0007 };
        let b = p.encode(&k);
        assert_eq!(b.len(), PACKET_LEN);
        assert!(is_punch_packet(&b));
        assert_eq!(Packet::parse(&b, &k), Some(p));
        assert_eq!(Packet::parse(&b, &key(2)), None, "another code");
        for i in 0..b.len() {
            let mut x = b.clone();
            x[i] ^= 0x10;
            assert_eq!(Packet::parse(&x, &k), None, "byte {i} changed");
        }
        assert!(!is_punch_packet(b"DS\x01\x00 media packet of some length that is long enough...."));
        assert_eq!(short_nonce("0102030405060708ffff"), [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn candidates_lan_first_same_subnet_first_then_public() {
        let own = [(Ipv4Addr::new(192, 168, 1, 10), 24)];
        let c = vec![
            refl("203.0.113.7:41000"),
            local("10.0.0.5:50000"),
            local("192.168.1.23:50000"),
            local("192.168.1.23:50000"),
            local("0.0.0.0:50000"),
            local("127.0.0.1:50000"),
            local("224.0.0.1:50000"),
            local("[fe80::1]:50000"),
            local("192.168.1.24:0"),
            refl("198.51.100.1:1000"),
        ];
        let o = order(&c, &own);
        let addrs: Vec<String> = o.iter().map(|c| c.addr.to_string()).collect();
        assert_eq!(addrs, ["192.168.1.23:50000", "10.0.0.5:50000", "203.0.113.7:41000", "198.51.100.1:1000"]);
        // tests run on loopback: then loopback is a candidate
        let o = order(&c, &[(Ipv4Addr::LOCALHOST, 8)]);
        assert_eq!(o[0].addr, a("127.0.0.1:50000"));
        let many: Vec<Candidate> = (0..20).map(|i| local(&format!("10.0.0.{i}:5000"))).collect();
        assert_eq!(order(&many, &own).len(), MAX_CANDIDATES);
    }

    // ------------------------------------------------------------------ a simulated network

    /// Who owns an address: side 0 or 1. NAT rules: a side's packets to `to` leave from its mapping (`map`); a
    /// packet arriving at a side's public address passes only if that side sent to its source before (address-
    /// dependent filtering), unless the NAT is open. `reach` decides which LAN addresses are reachable directly.
    struct Net {
        /// side -> (local addr, public addr or None = no NAT / same LAN only)
        sides: [(SocketAddr, Option<SocketAddr>); 2],
        /// symmetric NAT on this side: each destination gets a new port
        symmetric: [bool; 2],
        same_lan: bool,
        /// client isolation: nothing between the two
        isolated: bool,
        /// packets from side 1 to side 0 are dropped (a firewall on side 0)
        drop_1_to_0: bool,
        holes: HashSet<(usize, SocketAddr)>,
        sym_ports: Vec<(usize, SocketAddr, u16)>,
        queue: VecDeque<(Micros, usize, SocketAddr, Vec<u8>)>,
    }

    impl Net {
        fn mapping(&mut self, side: usize, to: SocketAddr) -> SocketAddr {
            let (local, public) = self.sides[side];
            let Some(public) = public else { return local };
            if self.same_lan && to == self.sides[1 - side].0 {
                return local;
            }
            if !self.symmetric[side] {
                return public;
            }
            if let Some(p) = self.sym_ports.iter().find(|x| x.0 == side && x.1 == to) {
                return SocketAddr::new(public.ip(), p.2);
            }
            let port = 41_000 + self.sym_ports.len() as u16 * 7;
            self.sym_ports.push((side, to, port));
            SocketAddr::new(public.ip(), port)
        }

        fn send(&mut self, now: Micros, side: usize, to: SocketAddr, data: Vec<u8>) {
            // the packet leaves this side's NAT (and opens its hole) before the network or the far side drops it
            let from = self.mapping(side, to);
            self.holes.insert((side, to));
            if self.isolated || (side == 1 && self.drop_1_to_0) {
                return;
            }
            let other = 1 - side;
            let (o_local, o_public) = self.sides[other];
            let reaches = if to == o_local {
                // a side without a NAT is reachable on its own address
                self.same_lan || o_public.is_none()
            } else if Some(to) == o_public || (self.symmetric[other] && o_public.is_some_and(|p| p.ip() == to.ip())) {
                // through the other side's NAT: only where it punched toward us
                let mapped_ok = !self.symmetric[other] || self.sym_ports.iter().any(|x| x.0 == other && x.2 == to.port());
                mapped_ok && self.holes.contains(&(other, from))
            } else {
                false
            };
            if reaches {
                self.queue.push_back((now + 15_000, other, from, data));
            }
        }
    }

    /// Runs both punchers to the end; returns their states, stats and the time it took.
    fn run(net: &mut Net, cands: [Vec<Candidate>; 2]) -> ([PunchState; 2], [PunchStats; 2], Micros) {
        let k = || key(7);
        let n = [[1u8; 8], [2u8; 8]];
        let [c0, c1] = cands;
        let mut p = [Puncher::new(k(), n[0], n[1], c0, 0), Puncher::new(k(), n[1], n[0], c1, 3_000)];
        let mut now: Micros = 0;
        let mut done: [Option<PunchState>; 2] = [None, None];
        while now < PUNCH_FOR_US + LINGER_US + 1_000_000 && done.iter().any(|d| d.is_none()) {
            // deliveries due
            while net.queue.front().is_some_and(|q| q.0 <= now) {
                let (_, side, from, data) = net.queue.pop_front().unwrap();
                if done[side].is_some() {
                    continue;
                }
                if let Some((to, reply)) = p[side].on_packet(now, from, &data) {
                    net.send(now, side, to, reply);
                }
            }
            for side in 0..2 {
                if done[side].is_some() || (side == 1 && now < 3_000) {
                    continue;
                }
                for (to, data) in p[side].poll(now) {
                    net.send(now, side, to, data);
                }
                match p[side].state(now) {
                    PunchState::Running => {}
                    s => done[side] = Some(s),
                }
                assert!(p[side].next_wake() > 0);
            }
            now += 1_000;
        }
        ([done[0].unwrap_or(PunchState::Running), done[1].unwrap_or(PunchState::Running)], [p[0].stats, p[1].stats], now)
    }

    fn net(same_lan: bool) -> Net {
        Net {
            sides: [(a("192.168.1.10:50000"), Some(a("203.0.113.5:40000"))), (a("10.0.0.7:60000"), Some(a("198.51.100.9:50000")))],
            symmetric: [false, false],
            same_lan,
            isolated: false,
            drop_1_to_0: false,
            holes: HashSet::new(),
            sym_ports: vec![],
            queue: VecDeque::new(),
        }
    }

    fn cands(n: &Net) -> [Vec<Candidate>; 2] {
        let c = |side: usize| {
            let (l, p) = n.sides[side];
            let mut v = vec![Candidate { addr: l, kind: CandKind::Local }];
            if let Some(p) = p {
                v.push(Candidate { addr: p, kind: CandKind::Reflexive });
            }
            v
        };
        // each side gets the *other* side's candidates
        [c(1), c(0)]
    }

    #[test]
    fn two_nats_meet_on_their_public_addresses() {
        let mut n = net(false);
        let c = cands(&n);
        let (s, st, t) = run(&mut n, c);
        assert_eq!(s[0], PunchState::Done { peer: a("198.51.100.9:50000"), kind: CandKind::Reflexive });
        assert_eq!(s[1], PunchState::Done { peer: a("203.0.113.5:40000"), kind: CandKind::Reflexive });
        assert!(st[0].answered > 0 && st[1].answered > 0);
        assert!(t < 2_000_000, "took {t} µs");
    }

    #[test]
    fn the_same_network_uses_the_lan_address_even_when_the_public_one_also_works() {
        let mut n = net(true);
        // both behind one router: the LAN path and the hairpin through the public address both work
        n.sides[1].1 = Some(a("203.0.113.5:40001"));
        let c = cands(&n);
        let (s, _, _) = run(&mut n, c);
        assert_eq!(s[0], PunchState::Done { peer: a("10.0.0.7:60000"), kind: CandKind::Local });
        assert_eq!(s[1], PunchState::Done { peer: a("192.168.1.10:50000"), kind: CandKind::Local });
    }

    #[test]
    fn client_isolation_fails_after_the_deadline_with_nothing_heard() {
        let mut n = net(true);
        n.isolated = true;
        let c = cands(&n);
        let (s, st, t) = run(&mut n, c);
        assert_eq!(s, [PunchState::Failed, PunchState::Failed]);
        assert_eq!((st[0].heard, st[1].heard), (0, 0));
        assert!(st[0].sent > 150, "probed all the time: {}", st[0].sent);
        assert!((PUNCH_FOR_US..PUNCH_FOR_US + 50_000).contains(&t), "{t}");
    }

    #[test]
    fn a_one_way_firewall_fails_and_shows_what_was_heard() {
        let mut n = net(false);
        n.drop_1_to_0 = true;
        let c = cands(&n);
        let (s, st, _) = run(&mut n, c);
        assert_eq!(s, [PunchState::Failed, PunchState::Failed]);
        // side 1 hears side 0's probes, side 0 never hears an answer
        assert!(st[1].heard > 0 && st[1].answered == 0);
        assert_eq!(st[0].heard, 0);
        let a = crate::rdv::Attempt {
            relay_ok: true,
            peer_found: true,
            stun_ok: true,
            peer_stun_ok: true,
            heard: st[1].heard > 0,
            answered: st[1].answered > 0,
            ..Default::default()
        };
        assert_eq!(crate::rdv::hint(&a), "codeHintOneWay");
    }

    #[test]
    fn symmetric_nat_on_both_sides_cannot_be_punched() {
        let mut n = net(false);
        n.symmetric = [true, true];
        let c = cands(&n);
        let (s, _, _) = run(&mut n, c);
        assert_eq!(s, [PunchState::Failed, PunchState::Failed]);
    }

    #[test]
    fn one_symmetric_side_still_works_when_the_other_is_open() {
        let mut n = net(false);
        n.symmetric = [true, false];
        // side 1 has no NAT at all (a public address on its card)
        n.sides[1] = (a("198.51.100.9:50000"), None);
        let c = cands(&n);
        let (s, _, _) = run(&mut n, c);
        assert!(matches!(s[0], PunchState::Done { .. }), "{s:?}");
        assert!(matches!(s[1], PunchState::Done { .. }), "{s:?}");
    }

    #[test]
    fn foreign_packets_are_ignored() {
        let mut p = Puncher::new(key(1), [1; 8], [2; 8], vec![refl("198.51.100.9:50000")], 0);
        let other_code = Packet { kind: Kind::Ack, proven: true, from: [2; 8], to: [1; 8], txid: 0 }.encode(&key(9));
        assert_eq!(p.on_packet(0, a("198.51.100.9:50000"), &other_code), None);
        let other_attempt = Packet { kind: Kind::Ack, proven: true, from: [3; 8], to: [1; 8], txid: 0 }.encode(&key(1));
        assert_eq!(p.on_packet(0, a("198.51.100.9:50000"), &other_attempt), None);
        let not_for_us = Packet { kind: Kind::Probe, proven: false, from: [2; 8], to: [4; 8], txid: 0 }.encode(&key(1));
        assert_eq!(p.on_packet(0, a("198.51.100.9:50000"), &not_for_us), None);
        assert_eq!(p.stats.heard, 0);
        // a real answer from the right side
        let ok = Packet { kind: Kind::Ack, proven: true, from: [2; 8], to: [1; 8], txid: 0 }.encode(&key(1));
        assert_eq!(p.on_packet(10, a("198.51.100.9:50000"), &ok), None);
        assert_eq!(p.state(10), PunchState::Done { peer: a("198.51.100.9:50000"), kind: CandKind::Reflexive }, "peer already proven: no linger");
        // keepalives are recognised by the media path and carry the code's MAC
        let k = keepalive(&key(1), [2; 8], [1; 8]);
        assert!(is_punch_packet(&k));
        assert_eq!(Packet::parse(&k, &key(1)).unwrap().kind, Kind::Keepalive);
    }
}
