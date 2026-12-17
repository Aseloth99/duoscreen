//! "Kodla Bağlan" end to end with two services in this process over 127.0.0.1: the extra display shows a code, the
//! sharing computer types it, they find each other through an in-process relay and a STUN server on loopback (no
//! internet), punch, pair (both confirm the 6-digit code) and stream. Discovery never sees the receiver (no
//! broadcast, no targets), so only the code can bring them together. Synthetic picture, offscreen target.
//! Ports: receiver 39583-39585, sender discovery 39590, sender media 39589 (the code's own sockets take free ports);
//! never the 39500-39510 a running DuoScreen uses.
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use duo_core::config::Role;
use duo_engine::codelink::FakeStun;
use duo_engine::rendezvous::MemoryRendezvous;
use duo_engine::sender::SourceSpec;
use duo_engine::service::{Autostart, Service, ServiceOptions};
use serde_json::Value;

struct FakeAutostart(Mutex<bool>);

impl Autostart for FakeAutostart {
    fn is_enabled(&self) -> bool {
        *self.0.lock().unwrap()
    }
    fn set_enabled(&self, on: bool) -> Result<bool, String> {
        *self.0.lock().unwrap() = on;
        Ok(on)
    }
}

fn dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("duoscreen-code-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn opts(d: PathBuf) -> ServiceOptions {
    ServiceOptions {
        dir: d.clone(),
        bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        broadcast: false,
        probe_caps: true,
        offscreen: true,
        query_port: 39590,
        source_override: Some(SourceSpec::Synthetic { width: 1280, height: 720 }),
        sender_media_port: Some(39589),
        extra_targets: vec![],
        global_hotkey: false,
        display: Arc::new(duo_media::vdisplay::ReadOnlyDisplay),
        driver_modes: Arc::new(duo_media::vdisplay::OfferedModesOnly),
        files_dir: d.join("received"),
    }
}

fn wait(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(secs), "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn phase(s: &Service) -> String {
    s.state()["session"]["phase"].as_str().unwrap_or("").to_string()
}

fn code(s: &Service) -> Value {
    s.state()["code"].clone()
}

#[test]
fn a_code_brings_two_computers_together_pairs_and_streams() {
    duo_media::crashlog::install(None);
    let ok = duo_media::init().is_ok() && duo_media::gfx::Gfx::best().map(|g| !duo_media::caps::encoders(&g).is_empty()).unwrap_or(false);
    if !ok {
        eprintln!("no hardware encoder: code flow test skipped");
        return;
    }
    let relay = MemoryRendezvous::default();
    let stun = FakeStun::start(None).unwrap();
    let (dr, ds) = (dir("rx"), dir("tx"));
    let rx = Service::start(opts(dr.clone()), Box::new(FakeAutostart(Mutex::new(false)))).unwrap();
    let tx = Service::start(opts(ds.clone()), Box::new(FakeAutostart(Mutex::new(false)))).unwrap();
    for (svc, name) in [(&rx, "Yurt-Laptop"), (&tx, "Kasa")] {
        svc.set_code_env(Arc::new(relay.clone()), vec![stun.addr.to_string()]);
        let mut s = svc.settings();
        s.base_port = 39583;
        s.device_name = name.into();
        svc.save_settings(s);
    }
    rx.set_role(Role::Receiver);
    tx.set_role(Role::Sender);
    // no role yet would refuse a code; with one, the receiver shows a code with its countdown
    let st = rx.code_new();
    let shown = st["code"]["code"].as_str().unwrap().to_string();
    assert!(shown.len() == 11 && shown.as_bytes()[3] == b'-' && shown.as_bytes()[7] == b'-', "{shown}");
    assert_eq!(st["code"]["mine"], true);
    let left = st["code"]["expiresAt"].as_u64().unwrap() as i64 - duo_engine::status::unix_ms() as i64;
    assert!((590_000..=600_000).contains(&left), "valid ~10 minutes: {left} ms");
    wait("the code is on the relay", 10, || code(&rx)["stage"] == "published");
    assert!(tx.state()["peers"].as_array().unwrap().is_empty(), "discovery does not see the receiver");

    // a mistyped code is said so at once
    let st = tx.code_join("482-913-27");
    assert_eq!((st["code"]["stage"].as_str(), st["code"]["hint"].as_str()), (Some("failed"), Some("codeHintFormat")));

    // the sender types it (with spaces instead of dashes); both find each other and the pairing dialog opens
    tx.code_join(&shown.replace('-', " "));
    assert_eq!(code(&tx)["code"], "", "a typed code is not shown back");
    wait("pairing dialog on both", 20, || rx.state()["pairing"]["active"] == true && tx.state()["pairing"]["active"] == true);
    assert_eq!(code(&rx)["peerName"], "Kasa");
    assert_eq!(code(&tx)["peerName"], "Yurt-Laptop");
    assert_eq!(code(&tx)["stage"], "connected");
    let (a, b) = (rx.state()["pairing"]["code"].clone(), tx.state()["pairing"]["code"].clone());
    assert_eq!(a, b, "same 6-digit code on both sides: the handshake did its job over the punched path");
    tx.confirm_pairing(true);
    rx.confirm_pairing(true);
    wait("streaming on both", 30, || phase(&tx) == "streaming" && phase(&rx) == "streaming");
    for s in [&tx, &rx] {
        assert_eq!(s.state()["session"]["path"], "codeLocal", "loopback is a LAN path");
        assert_eq!(s.state()["trusted"].as_array().unwrap().len(), 1);
        assert_eq!(s.state()["trusted"][0]["lastAddr"], "", "a code path is not remembered as a LAN address");
    }
    wait("link numbers", 15, || tx.state()["link"]["fps"].as_f64().unwrap_or(0.0) > 20.0 && rx.state()["link"]["latencyMs"].as_f64().unwrap_or(0.0) > 0.0);
    assert_eq!(rx.state()["session"]["width"], 1280);

    // the diagnostics never carry the code
    let clean = duo_engine::diagnostics::without_secrets(rx.state());
    assert_eq!(clean["code"]["code"], "");

    // the sender stops sharing: the session ends on both sides and the code is over on the sender
    tx.disconnect();
    wait("both idle", 15, || phase(&tx) == "idle" && phase(&rx) == "idle");
    assert_eq!(code(&tx)["active"], false);
    // the receiver's user ends its code too
    rx.code_cancel();
    assert_eq!(code(&rx)["active"], false);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(phase(&tx), "idle", "nothing comes back by itself");
    assert!(relay.published.load(std::sync::atomic::Ordering::Relaxed) >= 2);

    rx.shutdown();
    tx.shutdown();
    let _ = std::fs::remove_dir_all(&dr);
    let _ = std::fs::remove_dir_all(&ds);
}
