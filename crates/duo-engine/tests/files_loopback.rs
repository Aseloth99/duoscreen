//! "Dosya Aktarımı" end to end: a real sender and a real receiver session in this process over 127.0.0.1 (ports
//! 39553-39555 and 39559, apart from the app's 39500-39510), synthetic picture, offscreen target, hardware encoder
//! and decoder, and files both ways over the session's encrypted control channel while the picture streams. Every
//! file is checked by its SHA-256 on arrival. Nothing is shown on screen and nothing goes to Downloads.
//!
//! The same session carries touch and pen from the receiver (which says its screen has them): the sender writes down
//! what it would play (never injected here) and lifts what is still down when the session ends.
use std::path::{Path, PathBuf};

use duo_core::proto::{InputEvent, PointerPhase};

use duo_engine::loopback::{run, LoopbackConfig, LoopbackFiles};

fn sha(p: &Path) -> String {
    let d = ring::digest::digest(&ring::digest::SHA256, &std::fs::read(p).unwrap());
    d.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn write(p: &Path, len: usize, seed: u32) -> PathBuf {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let mut x = seed | 1;
    let data: Vec<u8> = (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
    std::fs::write(p, data).unwrap();
    p.to_path_buf()
}

#[test]
fn files_go_both_ways_and_touch_and_pen_reach_the_sender_during_a_real_session() {
    duo_media::crashlog::install(None);
    let has_encoder = duo_media::init().is_ok()
        && duo_media::gfx::Gfx::best().map(|g| !duo_media::caps::encoders(&g).is_empty()).unwrap_or(false);
    if !has_encoder {
        eprintln!("no hardware encoder on this PC: end-to-end test skipped");
        return;
    }
    let root = std::env::temp_dir().join(format!("duo-files-loopback-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (src, s_dir, r_dir) = (root.join("kaynak"), root.join("gönderici-gelen"), root.join("alıcı-gelen"));
    let big = write(&src.join("büyük 50MB.bin"), 50 * 1024 * 1024, 7);
    let small = write(&src.join("not.txt"), 1234, 8);
    let empty = write(&src.join("boş.dat"), 0, 9);
    let folder = src.join("Proje");
    write(&folder.join("a.rs"), 40_000, 10);
    write(&folder.join("alt/b.png"), 300_000, 11);
    std::fs::create_dir_all(folder.join("boş klasör")).unwrap();
    let back = write(&src.join("geri/laptop çizimi.svg"), 2 * 1024 * 1024 + 17, 12);

    let cfg = LoopbackConfig {
        seconds: 2.0,
        base_port: 39553,
        sender_media_port: 39559,
        files: Some(LoopbackFiles {
            to_receiver: vec![big.clone(), small.clone(), empty.clone(), folder.clone()],
            to_sender: vec![back.clone()],
            sender_dir: s_dir.clone(),
            receiver_dir: r_dir.clone(),
        }),
        // two fingers and the pen, left down: the end of the session must lift them
        input_script: vec![
            InputEvent::Touch { id: 0, phase: PointerPhase::Down, x: 16384, y: 16384 },
            InputEvent::Touch { id: 0, phase: PointerPhase::Move, x: 20000, y: 16384 },
            InputEvent::Touch { id: 1, phase: PointerPhase::Down, x: 32768, y: 32768 },
            InputEvent::Pen { phase: PointerPhase::Hover, x: 100, y: 100, pressure: 0, tilt_x: 0, tilt_y: 0, rotation: 0, buttons: 0 },
            InputEvent::Pen { phase: PointerPhase::Down, x: 100, y: 100, pressure: 700, tilt_x: 10, tilt_y: -5, rotation: 90, buttons: 1 },
            InputEvent::Pen { phase: PointerPhase::Move, x: 200, y: 120, pressure: 800, tilt_x: 10, tilt_y: -5, rotation: 90, buttons: 1 },
        ],
        touch_pen: true,
        ..Default::default()
    };
    let r = run(&cfg).unwrap_or_else(|e| panic!("run: {e:#}"));
    eprintln!(
        "[files] {} {}x{} | {:.1} fps | {:.1} s | outcomes {:?}",
        r.codec,
        r.width,
        r.height,
        r.fps_avg,
        r.seconds,
        r.file_outcomes.iter().map(|(s, o)| format!("{s}: in={} ok={} files={} bytes={} {}", o.incoming, o.ok, o.files, o.bytes, o.reason)).collect::<Vec<_>>()
    );
    assert_eq!(r.sender_end, "stopped");
    assert_eq!(r.files_on, (true, true), "both status cards show the file transfer");
    // four outcomes: each transfer ended once on each side, all of them well
    assert_eq!(r.file_outcomes.len(), 4, "{:?}", r.file_outcomes);
    for (side, o) in &r.file_outcomes {
        assert!(o.ok, "{side}: {o:?}");
    }
    let to_r = r.file_outcomes.iter().find(|(s, o)| s == "receiver" && o.incoming).unwrap();
    assert_eq!((to_r.1.items, to_r.1.files), (4, 5));
    assert_eq!(to_r.1.bytes, 50 * 1024 * 1024 + 1234 + 40_000 + 300_000);
    // every file arrived whole (the hash is checked on arrival too; this checks the copies on disk)
    assert_eq!(sha(&r_dir.join("büyük 50MB.bin")), sha(&big));
    assert_eq!(sha(&r_dir.join("not.txt")), sha(&small));
    assert_eq!(std::fs::metadata(r_dir.join("boş.dat")).unwrap().len(), 0);
    assert_eq!(sha(&r_dir.join("Proje/a.rs")), sha(&folder.join("a.rs")));
    assert_eq!(sha(&r_dir.join("Proje/alt/b.png")), sha(&folder.join("alt/b.png")));
    assert!(r_dir.join("Proje/boş klasör").is_dir());
    assert_eq!(sha(&s_dir.join("laptop çizimi.svg")), sha(&back));
    // touch and pen: agreed on both sides, every frame reached the sender in order, and what was still down was let go
    assert_eq!(r.touch_pen_on, ((true, true), (true, true)));
    let frames: Vec<&String> = r.input_played.iter().filter(|o| o.starts_with("Pointer(")).collect();
    assert_eq!(frames.len(), 6 + 1 + 2, "{frames:#?}");
    assert!(frames[0].contains("pen: false") && frames[3].contains("pen: true"), "{frames:#?}");
    assert!(frames[6].contains("id: 0") && frames[6].contains("id: 1"), "both fingers lifted together: {}", frames[6]);
    assert!(frames[8].contains("pen: true"), "the pen taken away last: {}", frames[8]);
    // the picture kept coming meanwhile
    assert!(r.frames_presented > 60, "pictures shown: {}", r.frames_presented);
    let _ = std::fs::remove_dir_all(&root);
}
