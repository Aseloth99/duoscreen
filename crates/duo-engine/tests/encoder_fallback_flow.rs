//! The fallback to the software encoder with the real service: the graphics card's encoder never opens (a test hook
//! in the sender; a session reopens it 3 times before it ends with errEncoder), two sessions end like that in a row,
//! then the sender connects again on Microsoft's software H.264 by itself and the picture flows. Two services in this process over 127.0.0.1, synthetic picture, offscreen target.
//! Ports: receiver 39643-39645, sender discovery 39650, sender media 39649 (as service_flow.rs; test binaries run one
//! after another).
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use duo_core::config::Role;
use duo_engine::sender::{SourceSpec, TEST_FAIL_HARDWARE_OPENS};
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
    let d = std::env::temp_dir().join(format!("duoscreen-fallback-{tag}-{}", std::process::id()));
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
        query_port: 39650,
        source_override: Some(SourceSpec::Synthetic { width: 1280, height: 720 }),
        sender_media_port: Some(39649),
        extra_targets: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 39643)],
        global_hotkey: false,
        display: std::sync::Arc::new(duo_media::vdisplay::ReadOnlyDisplay),
        driver_modes: std::sync::Arc::new(duo_media::vdisplay::OfferedModesOnly),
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

#[test]
fn two_failed_graphics_card_encoders_in_a_row_bring_the_software_one() {
    duo_media::crashlog::install(None);
    // a graphics card's H.264 encoder and the software one must both be there
    let all = duo_media::init().ok().and_then(|_| duo_media::gfx::Gfx::best().ok()).map(|g| duo_media::caps::encoders(&g)).unwrap_or_default();
    if !all.iter().any(|e| e.hardware) || !all.iter().any(|e| !e.hardware) {
        eprintln!("no hardware + software encoder pair: fallback flow test skipped");
        return;
    }
    let (dr, ds) = (dir("rx"), dir("tx"));
    let rx = Service::start(opts(dr.clone()), Box::new(FakeAutostart(Mutex::new(false)))).unwrap();
    let tx = Service::start(opts(ds.clone()), Box::new(FakeAutostart(Mutex::new(false)))).unwrap();
    for (svc, name) in [(&rx, "Salon"), (&tx, "Kasa")] {
        let mut s = svc.settings();
        s.base_port = 39643;
        s.device_name = name.into();
        // H.264 on both ends: the software encoder only does H.264
        s.codec = duo_core::config::CodecPref::H264;
        svc.save_settings(s);
    }
    rx.set_role(Role::Receiver);
    tx.set_role(Role::Sender);
    let mut peer = Value::Null;
    wait("discovery", 10, || {
        peer = tx.state()["peers"].as_array().and_then(|p| p.first().cloned()).unwrap_or(Value::Null);
        !peer.is_null()
    });
    let id = peer["id"].as_str().unwrap().to_string();

    // the graphics card's encoder will not open (any number of times: the software one is not affected)
    TEST_FAIL_HARDWARE_OPENS.store(1_000, Ordering::Relaxed);
    tx.pair_device(&id);
    wait("pairing dialog on both", 10, || rx.state()["pairing"]["active"] == true && tx.state()["pairing"]["active"] == true);
    tx.confirm_pairing(true);
    rx.confirm_pairing(true);

    // two sessions that end with errEncoder, then the software encoder
    let t0 = Instant::now();
    let mut seen = vec![];
    loop {
        let s = tx.state();
        let line = format!("{} {} {} {} fallback={}", s["session"]["phase"], s["session"]["error"], s["session"]["encoder"], s["session"]["errorDetail"], s["caps"]["encoderFallback"]);
        if seen.last() != Some(&line) {
            seen.push(line);
        }
        if phase(&tx) == "streaming" && s["session"]["encoderSoftware"] == true && s["link"]["fps"].as_f64().unwrap_or(0.0) > 10.0 {
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(40), "no software session; the sender went through:\n{}", seen.join("\n"));
        std::thread::sleep(Duration::from_millis(50));
    }
    let used = 1_000 - TEST_FAIL_HARDWARE_OPENS.swap(0, Ordering::Relaxed);
    assert_eq!(used, 8, "two sessions of 4 failing opens each (the first and 3 reopens), no more after the fallback");
    assert!(seen.iter().any(|l| l.contains("errEncoder")), "{seen:?}");
    let s = tx.state();
    assert_eq!(s["session"]["codec"], "H.264 4:2:0");
    assert!(s["session"]["encoder"].as_str().unwrap_or("").contains("Microsoft"), "{}", s["session"]["encoder"]);
    assert_eq!(phase(&rx), "streaming");
    // the fallback is reported (Ayarlar shows it), and it holds for the rest of the run
    assert_eq!(s["caps"]["encoderFallback"], true, "Ayarlar is told");

    tx.disconnect();
    wait("both idle", 10, || phase(&tx) == "idle" && phase(&rx) == "idle");
    tx.shutdown();
    rx.shutdown();
    drop((tx, rx));
    let _ = std::fs::remove_dir_all(&dr);
    let _ = std::fs::remove_dir_all(&ds);
}
