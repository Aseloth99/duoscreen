//! A minimal STUN client message set (RFC 5389): the Binding request and its success response, enough to learn the
//! public address ("server reflexive") a NAT gives a UDP socket. No authentication (public servers do not use it).
//! The engine sends the request from the same socket the session will use (`duo_engine::codelink`).
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub const MAGIC_COOKIE: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
/// Some old servers send XOR-MAPPED-ADDRESS under its pre-RFC number.
const ATTR_XOR_MAPPED_ADDRESS_OLD: u16 = 0x8020;
const ATTR_FINGERPRINT: u16 = 0x8028;
const FINGERPRINT_XOR: u32 = 0x5354_554e;
const HEADER: usize = 20;

/// The public servers tried, in order (all answered at once; the first one's answer is used).
pub const SERVERS: [&str; 2] = ["stun.cloudflare.com:3478", "stun.l.google.com:19302"];

/// A Binding request with no attributes (20 bytes).
pub fn binding_request(txid: &[u8; 12]) -> [u8; HEADER] {
    let mut b = [0u8; HEADER];
    b[..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    // length 0
    b[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    b[8..].copy_from_slice(txid);
    b
}

/// CRC-32 (IEEE), as the FINGERPRINT attribute uses it.
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &x in data {
        c ^= x as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

fn parse_addr(v: &[u8], xor: bool, txid: &[u8; 12]) -> Option<SocketAddr> {
    if v.len() < 4 {
        return None;
    }
    let family = v[1];
    let mut port = u16::from_be_bytes([v[2], v[3]]);
    let cookie = MAGIC_COOKIE.to_be_bytes();
    if xor {
        port ^= (MAGIC_COOKIE >> 16) as u16;
    }
    match family {
        1 if v.len() >= 8 => {
            let mut ip = [v[4], v[5], v[6], v[7]];
            if xor {
                for (i, b) in ip.iter_mut().enumerate() {
                    *b ^= cookie[i];
                }
            }
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port))
        }
        2 if v.len() >= 20 => {
            let mut ip = [0u8; 16];
            ip.copy_from_slice(&v[4..20]);
            if xor {
                let mut mask = [0u8; 16];
                mask[..4].copy_from_slice(&cookie);
                mask[4..].copy_from_slice(txid);
                for (b, m) in ip.iter_mut().zip(mask) {
                    *b ^= m;
                }
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip)), port))
        }
        _ => None,
    }
}

/// The mapped address of a Binding success response to `txid`; None for anything else (another transaction, an
/// error response, a broken or forged message, a wrong FINGERPRINT).
pub fn parse_response(b: &[u8], txid: &[u8; 12]) -> Option<SocketAddr> {
    if b.len() < HEADER || b.len() > 1500 {
        return None;
    }
    let ty = u16::from_be_bytes([b[0], b[1]]);
    let len = u16::from_be_bytes([b[2], b[3]]) as usize;
    if ty != BINDING_SUCCESS || b[4..8] != MAGIC_COOKIE.to_be_bytes() || &b[8..20] != txid || !len.is_multiple_of(4) || HEADER + len != b.len() {
        return None;
    }
    let (mut xor_mapped, mut mapped) = (None, None);
    let mut i = HEADER;
    while i + 4 <= b.len() {
        let at = u16::from_be_bytes([b[i], b[i + 1]]);
        let alen = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        let start = i + 4;
        let end = start + alen;
        if end > b.len() {
            return None;
        }
        let v = &b[start..end];
        match at {
            ATTR_XOR_MAPPED_ADDRESS | ATTR_XOR_MAPPED_ADDRESS_OLD if xor_mapped.is_none() => xor_mapped = parse_addr(v, true, txid),
            ATTR_MAPPED_ADDRESS if mapped.is_none() => mapped = parse_addr(v, false, txid),
            ATTR_FINGERPRINT => {
                // the CRC covers the message up to this attribute, with the length field as it is (it includes the
                // fingerprint itself, which is the last attribute)
                if alen != 4 || end != b.len() {
                    return None;
                }
                let want = u32::from_be_bytes([v[0], v[1], v[2], v[3]]);
                if crc32(&b[..i]) ^ FINGERPRINT_XOR != want {
                    return None;
                }
            }
            _ => {}
        }
        // attributes are padded to 4 bytes
        i = start + alen.div_ceil(4) * 4;
    }
    xor_mapped.or(mapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TXID: [u8; 12] = [0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae];

    /// RFC 5769 2.2 "Sample IPv4 Response".
    const IPV4_RESPONSE: [u8; 80] = [
        0x01, 0x01, 0x00, 0x3c, 0x21, 0x12, 0xa4, 0x42, 0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
        0x80, 0x22, 0x00, 0x0b, 0x74, 0x65, 0x73, 0x74, 0x20, 0x76, 0x65, 0x63, 0x74, 0x6f, 0x72, 0x20, 0x00, 0x20, 0x00, 0x08,
        0x00, 0x01, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43, 0x00, 0x08, 0x00, 0x14, 0x2b, 0x91, 0xf5, 0x99, 0xfd, 0x9e, 0x90, 0xc3,
        0x8c, 0x74, 0x89, 0xf9, 0x2a, 0xf9, 0xba, 0x53, 0xf0, 0x6b, 0xe7, 0xd7, 0x80, 0x28, 0x00, 0x04, 0xc0, 0x7d, 0x4c, 0x96,
    ];

    /// RFC 5769 2.3 "Sample IPv6 Response".
    const IPV6_RESPONSE: [u8; 92] = [
        0x01, 0x01, 0x00, 0x48, 0x21, 0x12, 0xa4, 0x42, 0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
        0x80, 0x22, 0x00, 0x0b, 0x74, 0x65, 0x73, 0x74, 0x20, 0x76, 0x65, 0x63, 0x74, 0x6f, 0x72, 0x20, 0x00, 0x20, 0x00, 0x14,
        0x00, 0x02, 0xa1, 0x47, 0x01, 0x13, 0xa9, 0xfa, 0xa5, 0xd3, 0xf1, 0x79, 0xbc, 0x25, 0xf4, 0xb5, 0xbe, 0xd2, 0xb9, 0xd9,
        0x00, 0x08, 0x00, 0x14, 0xa3, 0x82, 0x95, 0x4e, 0x4b, 0xe6, 0x7b, 0xf1, 0x17, 0x84, 0xc9, 0x7c, 0x82, 0x92, 0xc2, 0x75,
        0xbf, 0xe3, 0xed, 0x41, 0x80, 0x28, 0x00, 0x04, 0xc8, 0xfb, 0x0b, 0x4c,
    ];

    #[test]
    fn the_request_is_a_bare_binding_request() {
        let r = binding_request(&TXID);
        // the header of RFC 5769 2.1 (whose request carries attributes; ours has none, so length 0)
        assert_eq!(&r[..4], &[0x00, 0x01, 0x00, 0x00]);
        assert_eq!(&r[4..8], &[0x21, 0x12, 0xa4, 0x42]);
        assert_eq!(&r[8..], &TXID);
    }

    #[test]
    fn rfc5769_ipv4_and_ipv6_responses() {
        assert_eq!(parse_response(&IPV4_RESPONSE, &TXID), Some("192.0.2.1:32853".parse().unwrap()));
        assert_eq!(parse_response(&IPV6_RESPONSE, &TXID), Some("[2001:db8:1234:5678:11:2233:4455:6677]:32853".parse().unwrap()));
    }

    #[test]
    fn the_fingerprint_is_checked() {
        // the vectors' FINGERPRINT values are right (this also checks the CRC)
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(&IPV4_RESPONSE[..72]) ^ FINGERPRINT_XOR, 0xc07d_4c96);
        assert_eq!(crc32(&IPV6_RESPONSE[..84]) ^ FINGERPRINT_XOR, 0xc8fb_0b4c);
        let mut bad = IPV4_RESPONSE;
        bad[79] ^= 1;
        assert_eq!(parse_response(&bad, &TXID), None);
        // a changed address byte breaks the fingerprint too
        let mut bad = IPV4_RESPONSE;
        bad[47] ^= 1;
        assert_eq!(parse_response(&bad, &TXID), None);
    }

    #[test]
    fn other_transactions_errors_and_junk_are_refused() {
        let mut other = TXID;
        other[0] ^= 1;
        assert_eq!(parse_response(&IPV4_RESPONSE, &other), None, "another transaction");
        let mut err = IPV4_RESPONSE;
        err[1] = 0x11; // Binding error response
        assert_eq!(parse_response(&err, &TXID), None);
        assert_eq!(parse_response(&IPV4_RESPONSE[..40], &TXID), None, "truncated");
        assert_eq!(parse_response(b"", &TXID), None);
        assert_eq!(parse_response(&binding_request(&TXID), &TXID), None, "a request is not a response");
        // an attribute that runs past the end
        let mut over = [0u8; 28];
        over[..20].copy_from_slice(&IPV4_RESPONSE[..20]);
        over[3] = 8;
        over[20..24].copy_from_slice(&[0x00, 0x20, 0x00, 0x40]);
        assert_eq!(parse_response(&over, &TXID), None);
    }

    #[test]
    fn plain_mapped_address_from_old_servers() {
        // header + MAPPED-ADDRESS 198.51.100.7:4242 (no XOR)
        let mut m = vec![0x01, 0x01, 0x00, 0x0c, 0x21, 0x12, 0xa4, 0x42];
        m.extend_from_slice(&TXID);
        m.extend_from_slice(&[0x00, 0x01, 0x00, 0x08, 0x00, 0x01, 0x10, 0x92, 198, 51, 100, 7]);
        assert_eq!(parse_response(&m, &TXID), Some("198.51.100.7:4242".parse().unwrap()));
    }
}
