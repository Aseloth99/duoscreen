//! The whole app flow with two services in this process over 127.0.0.1 — what the two users do with the UI:
//! pick roles, find the receiver, pair (both confirm the code), share, stop, share again, the receiver ends it.
//! Synthetic picture and offscreen target: nothing is captured from or shown on this desktop. Autostart is a fake
//! (never the registry). Ports: receiver 39643-39645, sender discovery 39650, sender media 39649.
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use duo_core::config::Role;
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
    let d = std::env::temp_dir().join(format!("duoscreen-flow-{tag}-{}", std::process::id()));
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
fn pair_share_stop_reconnect_and_receiver_ends() {
    duo_media::crashlog::install(None);
    let ok = duo_media::init().is_ok() && duo_media::gfx::Gfx::best().map(|g| !duo_media::caps::encoders(&g).is_empty()).unwrap_or(false);
    if !ok {
        eprintln!("no hardware encoder: flow test skipped");
        return;
    }
    let (dr, ds) = (dir("rx"), dir("tx"));
    let rx = Service::start(opts(dr.clone()), Box::new(FakeAutostart(Mutex::new(false)))).unwrap();
    let tx = Service::start(opts(ds.clone()), Box::new(FakeAutostart(Mutex::new(false)))).unwrap();
    for (svc, name) in [(&rx, "Salon"), (&tx, "Kasa")] {
        let mut s = svc.settings();
        s.base_port = 39643;
        s.device_name = name.into();
        svc.save_settings(s);
    }
    rx.set_role(Role::Receiver);
    let st = tx.set_role(Role::Sender);
    assert_eq!(st["autostartActive"], true, "role pick switches autostart on (fake)");

    // the sender finds the receiver
    let mut peer = Value::Null;
    wait("discovery", 10, || {
        peer = tx.state()["peers"].as_array().and_then(|p| p.first().cloned()).unwrap_or(Value::Null);
        !peer.is_null()
    });
    assert_eq!(peer["name"], "Salon");
    assert_eq!(peer["paired"], false);
    let id = peer["id"].as_str().unwrap().to_string();

    // pairing: both PCs show the same code, both users confirm
    tx.pair_device(&id);
    wait("pairing dialog on both", 10, || rx.state()["pairing"]["active"] == true && tx.state()["pairing"]["active"] == true);
    let (a, b) = (rx.state()["pairing"]["code"].clone(), tx.state()["pairing"]["code"].clone());
    assert_eq!(a, b, "same code on both sides");
    assert_eq!(rx.state()["pairing"]["incoming"], true);
    tx.confirm_pairing(true);
    assert_eq!(tx.state()["pairing"]["localConfirmed"], true);
    rx.confirm_pairing(true);
    wait("streaming on both", 20, || phase(&tx) == "streaming" && phase(&rx) == "streaming");
    assert_eq!(tx.state()["trusted"].as_array().unwrap().len(), 1);
    assert_eq!(rx.state()["trusted"].as_array().unwrap().len(), 1);
    // a few seconds of link numbers
    wait("link numbers", 10, || tx.state()["link"]["fps"].as_f64().unwrap_or(0.0) > 20.0 && rx.state()["link"]["latencyMs"].as_f64().unwrap_or(0.0) > 0.0);
    let s = tx.state();
    assert_eq!(s["session"]["peerName"], "Salon");
    // "Automatic": Keskin Yazı when both sides do HEVC 4:4:4 in hardware (this GPU on both ends), else H.264
    let (codec, note) = (s["session"]["codec"].as_str().unwrap(), s["session"]["codecNote"].as_str().unwrap());
    assert!((codec == "HEVC 4:4:4" && note == "sharpAuto") || (codec == "H.264 4:2:0" && note == "sharpOff"), "{codec} / {note}");
    assert!(s["session"]["sourceName"].as_str().is_some_and(|n| !n.is_empty()), "the shared screen is named");
    assert_eq!(rx.state()["session"]["width"], 1280);

    // the sender stops: no automatic reconnection until asked
    tx.disconnect();
    wait("both idle", 10, || phase(&tx) == "idle" && phase(&rx) == "idle");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(phase(&tx), "idle", "stays stopped");
    // "Son Oturumlar": one line on each side, with the other PC's name and real numbers
    let (h, hr) = (tx.session_history(), rx.session_history());
    let t = &h[0];
    assert!(t.role == "sender" && t.peer_name == "Salon" && t.end.is_empty() && t.fps > 20.0 && t.seconds >= 1, "{h:?}");
    assert!(hr[0].role == "receiver" && hr[0].peer_name == "Kasa" && hr[0].latency_ms > 0.0, "{hr:?}");
    assert!(ds.join("sessions.json").exists() && dr.join("sessions.json").exists());
    // "Uyandır": the receiver told its network card addresses (here: this PC's own); nothing is sent in the test
    let can_wake = tx.state()["trusted"][0]["canWake"].as_bool();
    assert_eq!(can_wake, Some(!duo_engine::net::local_macs(None).is_empty()));

    // again with the shortcut (Ctrl+Alt+D does the same as the tray's "start sharing"): no pairing dialog this time
    tx.hotkey_pressed();
    wait("streaming again", 20, || phase(&tx) == "streaming" && phase(&rx) == "streaming");
    assert_eq!(tx.state()["pairing"]["active"], false);

    // "Bağlantıyı Test Et" while sharing: the session pauses, both sides show the same numbers, sharing comes back
    // (asked for again: automatic connection is off here)
    let mut st = tx.settings();
    st.auto_connect = false;
    tx.save_settings(st);
    assert_eq!(phase(&tx), "streaming", "turning automatic connection off leaves the session alone");
    tx.test_link(&id);
    assert_eq!(tx.state()["linkTest"]["running"], true);
    wait("the link test ends", 30, || tx.state()["linkTest"]["running"] == false);
    let lt = tx.state()["linkTest"].clone();
    eprintln!("link test: {lt}");
    assert_eq!(lt["error"], "", "{lt}");
    let r = &lt["result"];
    assert!(r["rttP50Ms"].as_f64().unwrap_or(0.0) > 0.0 && r["throughputMbps"].as_f64().unwrap_or(0.0) > 20.0, "{lt}");
    assert_eq!(r["peerName"], "Salon");
    wait("the receiver shows the same result", 5, || rx.state()["linkTest"]["result"]["peerName"] == "Kasa");
    assert_eq!(rx.state()["linkTest"]["result"]["grade"], r["grade"]);
    assert_eq!(rx.state()["linkTest"]["running"], false);
    wait("streaming after the test", 20, || phase(&tx) == "streaming" && phase(&rx) == "streaming");

    // settings a running session takes over: the very same session goes on, with the new bitrate cap
    let since = |s: &Service| s.state()["session"]["since"].clone();
    wait("a picture", 10, || rx.present_stats().is_some_and(|p| p.presented > 0));
    let (same_r, same_t, n) = (since(&rx), since(&tx), tx.session_history().len());
    let mut st = tx.settings();
    st.max_bitrate_mbps = 8;
    st.fec = duo_core::config::FecPref::High;
    st.high_priority = !st.high_priority;
    st.battery_saver = !st.battery_saver;
    tx.save_settings(st);
    let mut st = rx.settings();
    st.battery_saver = !st.battery_saver;
    rx.save_settings(st);
    wait("the new bitrate cap and error correction", 6, || {
        let l = tx.state()["link"].clone();
        l["targetMbps"].as_f64().is_some_and(|m| m > 0.0 && m <= 8.01) && l["fecPct"].as_f64().is_some_and(|f| f >= 15.0)
    });
    assert_eq!((since(&rx), since(&tx), tx.session_history().len()), (same_r, same_t, n), "no new session");
    assert!(!rx.holds_picture());

    // settings that need a new session: the last picture stays on the other screen until the new one is there
    // (automatic connection is off: the sender comes back for the change all the same)
    type Change = (&'static str, bool, fn(&mut duo_core::config::Settings));
    let changes: [Change; 3] = [
        ("the sender's frame rate", true, |s| s.max_fps = 30),
        ("the receiver's clipboard", false, |s| s.clipboard = !s.clipboard),
        ("the sender's frame rate back", true, |s| s.max_fps = 60),
    ];
    for (what, on_sender, change) in changes {
        let svc = if on_sender { &tx } else { &rx };
        wait("a picture before the change", 10, || phase(&rx) == "streaming" && rx.present_stats().is_some_and(|p| p.presented > 0) && !rx.holds_picture());
        let before = since(&rx);
        let mut st = svc.settings();
        change(&mut st);
        let t0 = Instant::now();
        svc.save_settings(st);
        wait(what, 10, || rx.holds_picture());
        let (t_held, mut t_new) = (t0.elapsed(), None);
        // held without a break until the new session shows a picture of its own
        while rx.holds_picture() {
            assert!(t0.elapsed() < Duration::from_secs(8), "{what}: the picture is still held: {}", rx.state()["session"]);
            if t_new.is_none() && since(&rx) != before && phase(&rx) == "streaming" {
                t_new = Some(t0.elapsed());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let t_free = t0.elapsed();
        eprintln!("{what}: held after {t_held:?}, new session after {t_new:?}, its picture after {t_free:?}");
        assert!(phase(&rx) == "streaming" && since(&rx) != before, "{what}: let go before the new picture: {}", rx.state()["session"]);
        assert!(t_free < Duration::from_secs(4), "{what}: {t_free:?}");
    }
    // a second change while the session is on its way back (an impatient hand in Settings), here or there, at any moment
    // of it: it comes back all the same, with both changes (automatic connection is still off)
    for (i, ms) in [0u64, 15, 40, 90, 160, 220, 260, 300, 340, 380, 430, 520, 650].into_iter().enumerate() {
        for second_on_sender in [true, false] {
            wait("a picture before the changes", 10, || phase(&rx) == "streaming" && rx.present_stats().is_some_and(|p| p.presented > 0) && !rx.holds_picture());
            let fps = if i % 2 == 0 { 30 } else { 60 };
            let mut st = tx.settings();
            st.max_fps = fps;
            st.allow_input = !st.allow_input;
            tx.save_settings(st);
            std::thread::sleep(Duration::from_millis(ms));
            let svc = if second_on_sender { &tx } else { &rx };
            let mut st = svc.settings();
            st.clipboard = !st.clipboard;
            svc.save_settings(st);
            let t0 = Instant::now();
            // streaming with its own picture, and staying so
            let mut good = 0;
            while good < 8 {
                let ok = phase(&rx) == "streaming" && phase(&tx) == "streaming" && !rx.holds_picture() && rx.present_stats().is_some_and(|p| p.presented > 0);
                good = if ok { good + 1 } else { 0 };
                assert!(
                    t0.elapsed() < Duration::from_secs(7),
                    "the second change after {ms} ms (sender: {second_on_sender}): {} / {}, held: {}",
                    tx.state()["session"],
                    rx.state()["session"],
                    rx.holds_picture()
                );
                std::thread::sleep(Duration::from_millis(60));
            }
        }
    }
    // the receiver's user ends it while it is on its way back: it stays ended, and nothing stays on the screen
    for ms in [20u64, 120, 230, 300, 450] {
        let mut st = tx.settings();
        st.allow_input = !st.allow_input;
        tx.save_settings(st);
        std::thread::sleep(Duration::from_millis(ms));
        rx.disconnect();
        let t0 = Instant::now();
        while rx.holds_picture() || phase(&rx) != "idle" || phase(&tx) != "idle" {
            assert!(t0.elapsed() < Duration::from_secs(6), "ended after {ms} ms: {} / {}, held: {}", tx.state()["session"], rx.state()["session"], rx.holds_picture());
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!((phase(&rx), phase(&tx)), ("idle".into(), "idle".into()), "stays ended ({ms} ms)");
        tx.connect_device(&id);
        wait("streaming after the end", 20, || phase(&tx) == "streaming" && phase(&rx) == "streaming");
        wait("with a picture", 10, || rx.present_stats().is_some_and(|p| p.presented > 0) && !rx.holds_picture());
    }
    // a real end is none of these: nothing stays on the screen
    wait("a picture", 10, || rx.present_stats().is_some_and(|p| p.presented > 0));
    tx.disconnect();
    wait("the receiver is idle", 10, || phase(&rx) == "idle");
    assert!(!rx.holds_picture(), "stopped for good");
    tx.connect_device(&id);
    wait("streaming once more", 20, || phase(&tx) == "streaming" && phase(&rx) == "streaming");
    let mut st = tx.settings();
    st.auto_connect = true;
    tx.save_settings(st);

    // Esc on the receiver's picture: it closes and the sender pauses
    let hidden = |s: &Service| s.state()["session"]["streamHidden"] == true;
    // how the picture opened so far: (on a fresh frame, without one)
    let opened = |s: &Service| s.present_stats().map(|p| (p.opened_on_frame, p.opened_without_frame)).unwrap_or_default();
    // when the receiver's phase last changed: the same value while one session goes on
    let since = |s: &Service| s.state()["session"]["since"].clone();
    wait("the picture opened on its first frame", 5, || opened(&rx).0 >= 1);
    assert_eq!(opened(&rx).1, 0, "never on an empty window");
    rx.hide_stream();
    wait("the picture closed, the sender paused", 10, || hidden(&rx) && phase(&tx) == "paused");
    // a closed picture is a quiet session, not a dead one: the same session goes on well past every limit of a
    // shown one (6 s without packets, the encoder's 6 s heartbeat), with no frames at all
    let same = since(&rx);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(14) {
        let (r, t) = (rx.state()["session"].clone(), tx.state()["session"].clone());
        assert!(r["phase"] == "streaming" && r["streamHidden"] == true && t["phase"] == "paused", "the paused session ended: {r} / {t}");
        assert_eq!(r["since"], same, "no new session");
        std::thread::sleep(Duration::from_millis(250));
    }
    // reopened ("Görüntüyü Yeniden Aç"): the window waits for the sender's new keyframe, it never shows black
    let before = opened(&rx);
    rx.show_stream();
    wait("the picture open again", 10, || !hidden(&rx) && phase(&tx) == "streaming");
    wait("on a fresh frame", 5, || opened(&rx).0 > before.0);
    assert_eq!(opened(&rx).1, before.1, "not on an empty window");
    // closed again; the sessions that come back by themselves keep it closed, with no time limit: a receiver
    // setting, a sender setting (the same for the connection test or a dropped connection)
    rx.hide_stream();
    wait("closed again", 10, || hidden(&rx) && phase(&tx) == "paused");
    // a new session on the receiver: streaming again with a new "since" (a sender restart can be quicker than one
    // look at the phase)
    let restarted = |what: &str, before: Value| {
        wait(what, 20, || phase(&rx) == "streaming" && since(&rx) != before && phase(&tx) != "idle");
    };
    let before = since(&rx);
    let mut st = rx.settings();
    st.clipboard = !st.clipboard;
    rx.save_settings(st);
    restarted("a new session (receiver setting)", before);
    wait("it starts with the picture closed", 5, || hidden(&rx) && phase(&tx) == "paused");
    let before = since(&rx);
    let mut st = tx.settings();
    st.max_fps = if st.max_fps == 60 { 30 } else { 60 };
    tx.save_settings(st);
    restarted("a new session (sender setting)", before);
    wait("it starts with the picture closed", 5, || hidden(&rx) && phase(&tx) == "paused");
    std::thread::sleep(Duration::from_millis(1500));
    assert!(hidden(&rx) && phase(&tx) == "paused", "stays closed: {}", rx.state()["session"]);
    // the sender's user stops and starts sharing on purpose: that is a new start, the picture opens
    tx.disconnect();
    wait("both idle", 10, || phase(&tx) == "idle" && phase(&rx) == "idle");
    tx.connect_device(&id);
    wait("the sender's own start opens the picture", 20, || phase(&rx) == "streaming" && !hidden(&rx) && phase(&tx) == "streaming");
    // closed, then opened by the user here: the next session that comes back by itself shows it
    rx.hide_stream();
    wait("closed once more", 10, || hidden(&rx) && phase(&tx) == "paused");
    rx.show_stream();
    wait("open again", 10, || !hidden(&rx) && phase(&tx) == "streaming");
    let before = since(&rx);
    let mut st = rx.settings();
    st.clipboard = !st.clipboard;
    rx.save_settings(st);
    restarted("another new session", before);
    wait("the sender streams", 10, || phase(&tx) == "streaming");
    assert!(!hidden(&rx));
    wait("the new window opened on a frame", 5, || opened(&rx).0 >= 1);
    assert_eq!(opened(&rx).1, 0, "never on an empty window");

    // the receiver's user ends it: the sender does not come back by itself
    rx.disconnect();
    wait("sender idle after the receiver ended it", 10, || phase(&tx) == "idle");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(phase(&tx), "idle");
    assert_eq!(phase(&rx), "idle");

    // forgetting on the receiver side: a plain connect is refused with "not paired"
    rx.forget_device(tx.state()["identity"]["id"].as_str().unwrap());
    tx.connect_device(&id);
    let mut last = Value::Null;
    let t0 = Instant::now();
    while tx.state()["session"]["error"] != "errNotPaired" {
        last = tx.state()["session"].clone();
        assert!(t0.elapsed() < Duration::from_secs(15), "not paired: the sender's session stayed {last}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = last;

    tx.shutdown();
    rx.shutdown();
    drop((tx, rx));
    let _ = std::fs::remove_dir_all(dr);
    let _ = std::fs::remove_dir_all(ds);
}
