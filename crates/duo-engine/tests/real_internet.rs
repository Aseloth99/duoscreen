//! "Kodla Bağlan" against the real services, run by hand only (it goes on the internet):
//! `cargo test --release -p duo-engine --test real_internet -- --ignored --nocapture`
//! One STUN request to stun.cloudflare.com from a throwaway port, and one sealed dummy offer published to and read
//! back from a random ntfy.sh topic. Nothing secret is printed: not the code, the topic, the key or this PC's
//! public address.
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use duo_core::config::Role;
use duo_core::punch::{CandKind, Candidate};
use duo_core::rdv::{new_code, Offer, RdvKeys, RDV_VERSION};
use duo_engine::codelink::stun_query;
use duo_engine::rendezvous::{Ntfy, Rendezvous};

#[test]
#[ignore = "goes on the internet: run by hand"]
fn real_stun_and_ntfy() {
    // STUN: one request, one server, a port the OS picks
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let t0 = Instant::now();
    let info = stun_query(&sock, &["stun.cloudflare.com:3478".to_string()], Duration::from_millis(1500));
    let stun_ms = t0.elapsed().as_millis();
    match info.mapped {
        Some(SocketAddr::V4(a)) => {
            let ip = *a.ip();
            let public = !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.octets()[0] == 100 && (ip.octets()[1] & 0xC0) == 64);
            eprintln!("STUN stun.cloudflare.com: answered in {stun_ms} ms, mapped IPv4 address (public: {public}), port kept: {}", a.port() == sock.local_addr().unwrap().port());
        }
        Some(other) => eprintln!("STUN stun.cloudflare.com: answered in {stun_ms} ms, mapped {} address", if other.is_ipv6() { "IPv6" } else { "?" }),
        None => eprintln!("STUN stun.cloudflare.com: NO answer within 1.5 s"),
    }

    // ntfy.sh: a random code's topic, a sealed dummy offer, read back through the subscription
    let keys = RdvKeys::derive(&new_code().unwrap());
    let relay = Ntfy::new("");
    let t0 = Instant::now();
    let mut sub = relay.subscribe(&keys.topic).expect("subscribe");
    std::thread::sleep(Duration::from_millis(500));
    let offer = Offer {
        v: RDV_VERSION,
        nonce: "00112233445566778899aabbccddeeff".into(),
        answer_to: String::new(),
        sent_ms: duo_engine::status::unix_ms(),
        role: Role::Sender,
        name: "dummy".into(),
        ctrl: vec![Candidate { addr: "192.0.2.1:40000".parse().unwrap(), kind: CandKind::Local }],
        media: vec![],
        stun: false,
        varies: false,
    };
    let body = keys.seal(&offer).unwrap();
    relay.publish(&keys.topic, &body).expect("publish");
    let published_ms = t0.elapsed().as_millis();
    let mut got = None;
    let end = Instant::now() + Duration::from_secs(10);
    while got.is_none() && Instant::now() < end {
        if let Some(text) = sub.next(Duration::from_millis(500)).expect("read") {
            got = keys.open(&text).ok();
        }
    }
    let back_ms = t0.elapsed().as_millis();
    eprintln!(
        "ntfy.sh: subscribe+publish in {published_ms} ms, sealed offer read back and opened: {} (after {back_ms} ms), body {} bytes",
        got.as_ref() == Some(&offer),
        body.len()
    );
    assert!(info.mapped.is_some(), "STUN answered");
    assert_eq!(got, Some(offer), "the sealed offer came back through ntfy.sh");
}
