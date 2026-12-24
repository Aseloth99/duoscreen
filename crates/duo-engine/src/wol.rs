//! "Uyandır" (Wake-on-LAN): the receiver tells the sender its network cards' hardware addresses during a session;
//! later, while it sleeps, the sender can send the standard "magic packet" (6 x FF, then the address 16 times) as a
//! UDP broadcast on the local network. Only the local network: no internet relay, no router changes. Whether the
//! PC wakes is up to its network card and BIOS (usually wired Ethernet with Wake-on-LAN on; rarely Wi-Fi).
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};

use anyhow::{bail, Result};

/// The usual Wake-on-LAN port (the "discard" service).
pub const PORT: u16 = 9;
/// Hardware addresses kept per device at most.
pub const MAX_MACS: usize = 4;

/// "AA:BB:CC:DD:EE:FF" (also with '-'; any case) -> the six bytes.
pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let parts: Vec<&str> = s.trim().split([':', '-']).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut out = [0u8; 6];
    for (o, p) in out.iter_mut().zip(parts) {
        if p.len() != 2 {
            return None;
        }
        *o = u8::from_str_radix(p, 16).ok()?;
    }
    // all zero / broadcast / multicast addresses are no network card's
    if out == [0; 6] || out[0] & 1 == 1 {
        return None;
    }
    Some(out)
}

pub fn format_mac(m: &[u8; 6]) -> String {
    m.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

pub fn magic_packet(mac: &[u8; 6]) -> [u8; 102] {
    let mut p = [0xFFu8; 102];
    for i in 0..16 {
        p[6 + i * 6..12 + i * 6].copy_from_slice(mac);
    }
    p
}

/// The device's last address as the pairing list keeps it ("192.168.1.23", or with a port) -> the IPv4 address a
/// directed packet goes to.
pub fn last_ip(last_addr: &str) -> Option<Ipv4Addr> {
    match crate::net::parse_addr(last_addr, PORT)?.ip() {
        std::net::IpAddr::V4(v) if !v.is_unspecified() => Some(v),
        _ => None,
    }
}

/// Where the packets go: the general broadcast, each local network's own broadcast address, and the device's last
/// address (some routers pass a directed packet to a sleeping PC they still know).
pub fn targets(local_broadcasts: &[Ipv4Addr], last_ip: Option<Ipv4Addr>, port: u16) -> Vec<SocketAddr> {
    let mut out = vec![SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, port))];
    for b in local_broadcasts.iter().chain(last_ip.as_ref()) {
        let a = SocketAddr::V4(SocketAddrV4::new(*b, port));
        if !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

/// Sends a magic packet for every address to every target, three times (UDP may lose one). Returns how many went
/// out.
pub fn send(macs: &[String], to: &[SocketAddr]) -> Result<usize> {
    let macs: Vec<[u8; 6]> = macs.iter().filter_map(|m| parse_mac(m)).collect();
    if macs.is_empty() {
        bail!(duo_core::lang::t("ağ kartı adresi bilinmiyor", "no hardware address known"));
    }
    let s = UdpSocket::bind("0.0.0.0:0")?;
    s.set_broadcast(true)?;
    let mut sent = 0;
    for _ in 0..3 {
        for m in &macs {
            let p = magic_packet(m);
            for t in to {
                if s.send_to(&p, t).is_ok() {
                    sent += 1;
                }
            }
        }
    }
    if sent == 0 {
        bail!(duo_core::lang::t("ağ, uyandırma paketlerini göndermedi", "the network did not take the packets"));
    }
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn hardware_addresses() {
        assert_eq!(parse_mac("aa:bb:cc:dd:ee:0f"), Some([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x0F]));
        assert_eq!(parse_mac(" 00-1A-2B-3C-4D-5E "), Some([0x00, 0x1A, 0x2B, 0x3C, 0x4D, 0x5E]));
        for bad in ["", "00:1A:2B:3C:4D", "00:1A:2B:3C:4D:5E:6F", "0:1A:2B:3C:4D:5E", "zz:1A:2B:3C:4D:5E", "00:00:00:00:00:00", "01:00:5E:00:00:01"] {
            assert_eq!(parse_mac(bad), None, "{bad}");
        }
        assert_eq!(format_mac(&[0, 0x1A, 0x2B, 0x3C, 0x4D, 0x5E]), "00:1A:2B:3C:4D:5E");
    }

    #[test]
    fn the_magic_packet() {
        let mac = [1, 2, 3, 4, 5, 6];
        let p = magic_packet(&mac);
        assert_eq!(&p[..6], &[0xFF; 6]);
        assert!(p[6..].chunks(6).all(|c| c == mac));
        assert_eq!(p.len(), 6 + 16 * 6);
    }

    #[test]
    fn the_last_address_is_read_as_the_pairing_list_keeps_it() {
        // stored as a bare address (session.rs / sender.rs): it used to be parsed as "ip:port" and never matched
        assert_eq!(last_ip("192.168.1.23"), Some(Ipv4Addr::new(192, 168, 1, 23)));
        assert_eq!(last_ip("192.168.1.23:39501"), Some(Ipv4Addr::new(192, 168, 1, 23)));
        assert_eq!(last_ip(""), None);
        assert_eq!(last_ip("salon-laptop"), None);
        let t = targets(&[], last_ip("192.168.1.23"), PORT);
        assert!(t.contains(&"192.168.1.23:9".parse().unwrap()), "the directed packet: {t:?}");
    }

    #[test]
    fn targets_have_no_duplicates() {
        let b = Ipv4Addr::new(192, 168, 1, 255);
        let t = targets(&[b, b], Some(Ipv4Addr::new(192, 168, 1, 50)), 9);
        assert_eq!(t.len(), 3);
        assert_eq!(t[0], "255.255.255.255:9".parse().unwrap());
    }

    #[test]
    fn packets_arrive() {
        // to this PC only, on a test port: nothing goes out on the network
        let rx = UdpSocket::bind("127.0.0.1:39648").unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let n = send(&["00:1A:2B:3C:4D:5E".into(), "junk".into()], &["127.0.0.1:39648".parse().unwrap()]).unwrap();
        assert_eq!(n, 3);
        let mut buf = [0u8; 200];
        let (len, _) = rx.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..len], &magic_packet(&[0x00, 0x1A, 0x2B, 0x3C, 0x4D, 0x5E])[..]);
        assert!(send(&["junk".into()], &["127.0.0.1:39648".parse().unwrap()]).is_err(), "no address, nothing sent");
    }
}
