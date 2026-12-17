//! LAN discovery (UDP broadcast on the base port, unauthenticated: it only says "a DuoScreen is here").
//!
//! The sender broadcasts a `Query` every few seconds from an ephemeral port; receivers answer with an
//! `Announce` sent back to that port (a reply to a broadcast passes the Windows firewall without a rule on the
//! sender). Receivers also announce themselves when they start. Who the device really is gets proven by the
//! handshake, never by these packets, so the table is bounded and the names are only hints.
use crate::lang::t;
use std::collections::HashMap;

use crate::config::Role;
use crate::wire::{Reader, WireError, WireResult, Writer};
use crate::{Micros, PROTOCOL_VERSION};

const MAGIC_QUERY: [u8; 4] = *b"DSQ1";
const MAGIC_ANNOUNCE: [u8; 4] = *b"DSA1";
const NAME_MAX: usize = 64;
pub const MAX_PEERS: usize = 64;
pub const PEER_TTL_US: Micros = 12_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discovery {
    Query { version: u16, nonce: u32, id: String, name: String },
    Announce { version: u16, nonce: u32, id: String, name: String, role: Role, control_port: u16, busy: bool },
}

impl Discovery {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(96);
        match self {
            Discovery::Query { version, nonce, id, name } => {
                w.bytes(&MAGIC_QUERY).u16(*version).u32(*nonce).str(id, 32).str(name, NAME_MAX);
            }
            Discovery::Announce { version, nonce, id, name, role, control_port, busy } => {
                w.bytes(&MAGIC_ANNOUNCE).u16(*version).u32(*nonce).str(id, 32).str(name, NAME_MAX);
                w.u8(role.code()).u16(*control_port).u8(*busy as u8);
            }
        }
        w.into_vec()
    }

    pub fn parse(b: &[u8]) -> WireResult<Discovery> {
        if b.len() > 512 {
            return Err(WireError(t("keşif paketi çok büyük", "discovery packet too big")));
        }
        let mut r = Reader::new(b);
        let magic: [u8; 4] = r.array()?;
        let version = r.u16()?;
        let nonce = r.u32()?;
        let id = r.str(32)?;
        let name = r.str(NAME_MAX)?;
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(WireError(t("bozuk cihaz kimliği", "bad device id")));
        }
        match magic {
            MAGIC_QUERY => Ok(Discovery::Query { version, nonce, id, name }),
            MAGIC_ANNOUNCE => Ok(Discovery::Announce {
                version,
                nonce,
                id,
                name,
                role: Role::from_code(r.u8()?),
                control_port: r.u16()?,
                busy: r.u8()? != 0,
            }),
            _ => Err(WireError(t("DuoScreen keşif paketi değil", "not a DuoScreen discovery packet"))),
        }
    }

    pub fn query(nonce: u32, id: &str, name: &str) -> Discovery {
        Discovery::Query { version: PROTOCOL_VERSION, nonce, id: id.into(), name: name.into() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundPeer {
    pub id: String,
    pub name: String,
    /// "192.168.1.23:39501": the control address.
    pub addr: String,
    pub role: Role,
    pub busy: bool,
    pub version: u16,
    pub last_seen_us: Micros,
}

/// Devices heard from recently. Bounded: at most [`MAX_PEERS`], names cleaned of control characters.
#[derive(Debug, Default)]
pub struct PeerTable {
    peers: HashMap<String, FoundPeer>,
}

impl PeerTable {
    /// Records an announce from `ip`; our own id is ignored. Returns true if something visible changed.
    pub fn on_announce(&mut self, msg: &Discovery, ip: &str, own_id: &str, now: Micros) -> bool {
        let Discovery::Announce { version, id, name, role, control_port, busy, .. } = msg else { return false };
        if id == own_id {
            return false;
        }
        let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
        let addr = format!("{ip}:{control_port}");
        if !self.peers.contains_key(id) && self.peers.len() >= MAX_PEERS {
            // full: forget the stalest entry
            if let Some(old) = self.peers.values().min_by_key(|p| p.last_seen_us).map(|p| p.id.clone()) {
                self.peers.remove(&old);
            }
        }
        let new = FoundPeer { id: id.clone(), name, addr, role: *role, busy: *busy, version: *version, last_seen_us: now };
        let changed = self.peers.get(id).is_none_or(|p| (&p.name, &p.addr, p.role, p.busy) != (&new.name, &new.addr, new.role, new.busy));
        self.peers.insert(id.clone(), new);
        changed
    }

    /// Drops devices not heard from for [`PEER_TTL_US`]. Returns true if any went away.
    pub fn expire(&mut self, now: Micros) -> bool {
        let before = self.peers.len();
        self.peers.retain(|_, p| now.saturating_sub(p.last_seen_us) <= PEER_TTL_US);
        before != self.peers.len()
    }

    pub fn get(&self, id: &str) -> Option<&FoundPeer> {
        self.peers.get(id)
    }

    /// Sorted by name for a stable list in the UI.
    pub fn list(&self) -> Vec<FoundPeer> {
        let mut v: Vec<FoundPeer> = self.peers.values().cloned().collect();
        v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn announce(id: &str, name: &str, busy: bool) -> Discovery {
        Discovery::Announce {
            version: PROTOCOL_VERSION,
            nonce: 1,
            id: id.into(),
            name: name.into(),
            role: Role::Receiver,
            control_port: 39501,
            busy,
        }
    }

    #[test]
    fn roundtrip() {
        let q = Discovery::query(42, "a1b2c3d4e5f60718", "Masaüstü-PC");
        assert_eq!(Discovery::parse(&q.encode()).unwrap(), q);
        let a = announce("0011223344556677", "Salon-Laptop", true);
        assert_eq!(Discovery::parse(&a.encode()).unwrap(), a);
    }

    #[test]
    fn junk_is_refused() {
        assert!(Discovery::parse(b"hello").is_err());
        assert!(Discovery::parse(&[0u8; 600]).is_err());
        let mut b = announce("zz", "x", false).encode();
        assert!(Discovery::parse(&b).is_err(), "non-hex id");
        b[0] = b'X';
        assert!(Discovery::parse(&b).is_err());
        let a = announce("0011223344556677", "x", false).encode();
        assert!(Discovery::parse(&a[..a.len() - 1]).is_err(), "truncated");
    }

    #[test]
    fn table_tracks_expires_and_ignores_self() {
        let mut t = PeerTable::default();
        assert!(!t.on_announce(&announce("aaaa", "Ben", false), "192.168.1.5", "aaaa", 0), "own announce");
        assert!(t.on_announce(&announce("bbbb", "Salon\u{7}-Laptop", false), "192.168.1.23", "aaaa", 0));
        assert!(!t.on_announce(&announce("bbbb", "Salon-Laptop", false), "192.168.1.23", "aaaa", 1_000_000), "same again");
        assert!(t.on_announce(&announce("bbbb", "Salon-Laptop", true), "192.168.1.23", "aaaa", 2_000_000), "busy changed");
        let p = t.get("bbbb").unwrap();
        assert_eq!(p.name, "Salon-Laptop", "control characters removed");
        assert_eq!(p.addr, "192.168.1.23:39501");
        assert!(!t.expire(10_000_000));
        assert!(t.expire(15_000_000));
        assert!(t.list().is_empty());
    }

    #[test]
    fn table_is_bounded() {
        let mut t = PeerTable::default();
        for i in 0..(MAX_PEERS as u64 + 10) {
            t.on_announce(&announce(&format!("{i:016x}"), "x", false), "10.0.0.1", "ffff", i);
        }
        assert_eq!(t.list().len(), MAX_PEERS);
        assert!(t.get(&format!("{:016x}", 0)).is_none(), "the stalest went first");
    }
}
