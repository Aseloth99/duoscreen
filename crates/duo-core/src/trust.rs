//! Paired devices (`trusted.json` in the app folder). An entry is the other side's identity public key; a later
//! connection is accepted without a code only if the peer proves it holds that key (handshake signature).
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{write_atomic, Role};
use crate::crypto::{device_id, PublicKey};

pub const MAX_TRUSTED: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedPeer {
    pub id: String,
    pub name: String,
    /// Hex of the Ed25519 public key.
    pub public_key: String,
    /// "192.168.1.50:39501": tried directly when discovery does not find the peer (another subnet, blocked broadcast).
    pub last_addr: String,
    /// Unix ms.
    pub paired_at: u64,
    pub role: Role,
    /// Its network cards' hardware addresses (receivers tell them in a session): "Uyandır" sends to these.
    #[serde(default)]
    pub macs: Vec<String>,
}

impl TrustedPeer {
    pub fn public(&self) -> Option<PublicKey> {
        let h = self.public_key.as_bytes();
        if h.len() != 64 {
            return None;
        }
        let mut out = [0u8; 32];
        for (i, o) in out.iter_mut().enumerate() {
            let s = std::str::from_utf8(&h[i * 2..i * 2 + 2]).ok()?;
            *o = u8::from_str_radix(s, 16).ok()?;
        }
        Some(out)
    }
}

pub fn key_hex(k: &PublicKey) -> String {
    k.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    devices: Vec<TrustedPeer>,
}

#[derive(Debug, Default)]
pub struct TrustStore {
    path: Option<PathBuf>,
    peers: Vec<TrustedPeer>,
}

impl TrustStore {
    /// In-memory only (tests).
    pub fn memory() -> TrustStore {
        TrustStore::default()
    }

    /// A corrupt file is kept as `.bad` and the list starts empty (the user pairs again).
    pub fn load(path: &Path) -> TrustStore {
        let mut peers = match std::fs::read(path) {
            Ok(b) => match serde_json::from_slice::<File>(&b) {
                Ok(f) => f.devices,
                Err(_) => {
                    let _ = std::fs::rename(path, path.with_extension("json.bad"));
                    vec![]
                }
            },
            Err(_) => vec![],
        };
        // entries whose key does not parse or whose id does not match the key are dropped
        peers.retain(|p| p.public().is_some_and(|k| device_id(&k) == p.id));
        peers.truncate(MAX_TRUSTED);
        TrustStore { path: Some(path.to_path_buf()), peers }
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(p) = &self.path else { return Ok(()) };
        let json = serde_json::to_vec_pretty(&File { devices: self.peers.clone() }).map_err(std::io::Error::other)?;
        write_atomic(p, &json)
    }

    pub fn list(&self) -> &[TrustedPeer] {
        &self.peers
    }

    pub fn find_key(&self, k: &PublicKey) -> Option<&TrustedPeer> {
        let hexk = key_hex(k);
        self.peers.iter().find(|p| p.public_key == hexk)
    }

    pub fn find_id(&self, id: &str) -> Option<&TrustedPeer> {
        self.peers.iter().find(|p| p.id == id)
    }

    pub fn is_trusted(&self, k: &PublicKey) -> bool {
        self.find_key(k).is_some()
    }

    /// Adds or refreshes a device; the oldest pairing is dropped when the list is full.
    pub fn add(&mut self, k: &PublicKey, name: &str, addr: &str, role: Role, now_ms: u64) -> std::io::Result<()> {
        let id = device_id(k);
        self.peers.retain(|p| p.id != id);
        if self.peers.len() >= MAX_TRUSTED {
            self.peers.sort_by_key(|p| p.paired_at);
            self.peers.remove(0);
        }
        self.peers.push(TrustedPeer {
            id,
            name: crate::wire::clip_utf8(name, 64).to_string(),
            public_key: key_hex(k),
            last_addr: addr.to_string(),
            paired_at: now_ms,
            role,
            macs: vec![],
        });
        self.save()
    }

    /// Remember where a paired device was last reached and its current name. No write when nothing changed.
    pub fn touch(&mut self, k: &PublicKey, name: &str, addr: &str) -> std::io::Result<()> {
        let hexk = key_hex(k);
        let Some(p) = self.peers.iter_mut().find(|p| p.public_key == hexk) else { return Ok(()) };
        let name = crate::wire::clip_utf8(name, 64);
        if p.last_addr == addr && p.name == name {
            return Ok(());
        }
        p.last_addr = addr.to_string();
        p.name = name.to_string();
        self.save()
    }

    /// The hardware addresses a paired receiver told in a session (written only when they changed).
    pub fn set_macs(&mut self, k: &PublicKey, macs: &[String]) -> std::io::Result<()> {
        let hexk = key_hex(k);
        let Some(p) = self.peers.iter_mut().find(|p| p.public_key == hexk) else { return Ok(()) };
        let macs: Vec<String> = macs.iter().take(4).map(|m| crate::wire::clip_utf8(m, 17).to_string()).collect();
        if macs.is_empty() || p.macs == macs {
            return Ok(());
        }
        p.macs = macs;
        self.save()
    }

    pub fn remove(&mut self, id: &str) -> std::io::Result<bool> {
        let before = self.peers.len();
        self.peers.retain(|p| p.id != id);
        if self.peers.len() == before {
            return Ok(false);
        }
        self.save().map(|_| true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::testdir::TempDir;
    use crate::crypto::Identity;

    #[test]
    fn add_find_touch_remove_persist() {
        let d = TempDir::new("trust");
        let path = d.0.join("trusted.json");
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let mut t = TrustStore::load(&path);
        assert!(t.list().is_empty());
        t.add(a.public(), "Salon-Laptop", "192.168.1.23:39501", Role::Receiver, 1000).unwrap();
        assert!(t.is_trusted(a.public()));
        assert!(!t.is_trusted(b.public()));
        t.touch(a.public(), "Salon-Laptop", "192.168.1.40:39501").unwrap();
        let t2 = TrustStore::load(&path);
        let p = t2.find_id(&a.device_id()).unwrap();
        assert_eq!(p.last_addr, "192.168.1.40:39501");
        assert_eq!(p.public().unwrap(), *a.public());
        assert_eq!(p.role, Role::Receiver);
        let mut t3 = t2;
        assert!(t3.remove(&a.device_id()).unwrap());
        assert!(!t3.remove(&a.device_id()).unwrap());
        assert!(TrustStore::load(&path).list().is_empty());
    }

    #[test]
    fn pairing_again_replaces_the_entry_and_the_list_is_bounded() {
        let mut t = TrustStore::memory();
        let a = Identity::generate().unwrap();
        t.add(a.public(), "A", "", Role::Sender, 1).unwrap();
        t.add(a.public(), "A2", "", Role::Sender, 2).unwrap();
        assert_eq!(t.list().len(), 1);
        assert_eq!(t.list()[0].name, "A2");
        let first = Identity::generate().unwrap();
        t.add(first.public(), "first", "", Role::Sender, 0).unwrap();
        for i in 0..MAX_TRUSTED {
            t.add(Identity::generate().unwrap().public(), "x", "", Role::Sender, 10 + i as u64).unwrap();
        }
        assert_eq!(t.list().len(), MAX_TRUSTED);
        assert!(!t.is_trusted(first.public()), "the oldest pairing made room");
    }

    #[test]
    fn tampered_entries_and_corrupt_files_are_dropped() {
        let d = TempDir::new("trust2");
        let path = d.0.join("trusted.json");
        let a = Identity::generate().unwrap();
        let mut t = TrustStore::load(&path);
        t.add(a.public(), "A", "", Role::Sender, 1).unwrap();
        // someone edits the id to look like another device: the entry no longer matches its key
        let txt = std::fs::read_to_string(&path).unwrap().replace(&a.device_id(), "0000000000000000");
        std::fs::write(&path, txt).unwrap();
        assert!(TrustStore::load(&path).list().is_empty());
        std::fs::write(&path, b"garbage").unwrap();
        assert!(TrustStore::load(&path).list().is_empty());
        assert!(path.with_extension("json.bad").exists());
    }
}
