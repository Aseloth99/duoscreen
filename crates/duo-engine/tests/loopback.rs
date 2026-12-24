//! End-to-end: a real sender and a real receiver in this process over 127.0.0.1 (ports 39503-39505 and 39509),
//! synthetic picture, offscreen target, hardware encoder and decoder, injected loss. Nothing is shown on screen.
//!
//! The frame rates and delays are timed: a PC busy with other heavy work (a full CPU) can miss one, so a scenario
//! that fails runs once more and the second run decides. A real fault fails both.
use duo_engine::loopback::{run, LoopbackConfig, LoopbackResult};

fn show(name: &str, r: &LoopbackResult) {
    eprintln!(
        "[{name}] {} {}x{} | {:.1} fps | latency avg {:.1} ms p95 <= {:.0} ms | loss {:.2} % | FEC {} retx {} lost {} skipped {} | keyreq {} | {:.1} Mbps | max gap {:.0} ms | end {} / {}",
        r.codec,
        r.width,
        r.height,
        r.fps_avg,
        r.latency_avg_ms,
        r.latency_p95_ms,
        r.wire_loss_pct,
        r.frames_repaired_fec,
        r.frames_repaired_retx,
        r.frames_lost,
        r.frames_skipped,
        r.key_requests,
        r.bitrate_avg_mbps,
        r.max_gap_ms,
        r.sender_end,
        r.receiver_end
    );
    if let Some(s) = r.receiver_seconds.iter().rev().find(|l| l.stages.known).map(|l| l.stages) {
        eprintln!("[{name}] delay: prepare {:.1} + network {:.1} + decode {:.1} + screen {:.1} ms", s.prepare_ms, s.network_ms, s.decode_ms, s.show_ms);
    }
}

/// `assert!` that lets the scenario run once more.
macro_rules! check {
    ($cond:expr, $($msg:tt)+) => {
        let ok: bool = $cond;
        if !ok {
            return Err(format!($($msg)+));
        }
    };
}

/// Runs `cfg`, shows the numbers and checks them; once more if the checks fail.
fn scenario(name: &str, cfg: LoopbackConfig, checks: impl Fn(&LoopbackResult) -> Result<(), String>) {
    for attempt in 1..=2 {
        let r = run(&cfg).unwrap_or_else(|e| panic!("{name} run: {e:#}"));
        show(name, &r);
        match checks(&r) {
            Ok(()) => return,
            Err(e) if attempt == 1 => eprintln!("[{name}] first run: {e}; once more"),
            Err(e) => panic!("[{name}] {e}"),
        }
    }
}

#[test]
fn loopback_clean_lossy_and_bursty() {
    duo_media::crashlog::install(None);
    let has_encoder = duo_media::init().is_ok()
        && duo_media::gfx::Gfx::best().map(|g| !duo_media::caps::encoders(&g).is_empty()).unwrap_or(false);
    if !has_encoder {
        eprintln!("no hardware encoder on this PC: end-to-end test skipped");
        return;
    }

    // 1. clean link
    scenario("clean", LoopbackConfig { seconds: 3.0, ..Default::default() }, |r| {
        check!(r.sender_end == "stopped" && r.receiver_end == "stopped", "ends {} / {}", r.sender_end, r.receiver_end);
        check!(r.fps_avg > 40.0, "fps {}", r.fps_avg);
        check!(r.latency_avg_ms > 0.0 && r.latency_avg_ms < 60.0, "latency {}", r.latency_avg_ms);
        check!(r.frames_lost == 0, "lost {}", r.frames_lost);
        check!(r.width == 1920, "width {}", r.width);
        check!(r.resizes == 0 && r.sizes_seen.len() == 1, "a 1080p stream keeps its size: {:?}", r.sizes_seen);
        check!(r.opened_on_frame == 1 && r.opened_without_frame == 0, "opened on its first frame: {} / {}", r.opened_on_frame, r.opened_without_frame);
        // where the delay comes from: both sides know the four parts, and they add up to the whole delay
        for (side, secs) in [("sender", &r.sender_seconds), ("receiver", &r.receiver_seconds)] {
            let known: Vec<_> = secs.iter().filter(|l| l.stages.known && l.latency_ms > 0.0).collect();
            check!(!known.is_empty(), "the {side} knows the parts of the delay");
            for l in known {
                let s = l.stages;
                check!(s.prepare_ms > 0.0 && s.decode_ms > 0.0 && s.network_ms >= 0.0 && s.show_ms >= 0.0, "{side}: {s:?}");
                check!((s.total_ms() - l.latency_ms).abs() < 0.35 * l.latency_ms + 3.0, "{side}: {s:?} of {:.1} ms", l.latency_ms);
            }
        }
        Ok(())
    });

    // 1b. Esc on the receiver, then the link goes completely quiet both ways for 9 s while the picture is closed
    // (a Wi-Fi stall, longer than the 6 s a shown picture waits): the same session goes on. Opened again, the
    // picture waits for the sender's new keyframe and never opens on an empty window
    let paused = LoopbackConfig { seconds: 15.0, pause: Some((1.0, 12.0)), stall: Some((2.0, 9.0)), ..Default::default() };
    scenario("paused", paused, |r| {
        check!(r.sender_end == "stopped" && r.receiver_end == "stopped", "the paused session went on: {} / {}", r.sender_end, r.receiver_end);
        check!(r.seconds >= 14.5, "for the whole time: {:.1} s", r.seconds);
        check!(r.packets_dropped_by_test > 50, "the link was quiet: {} dropped", r.packets_dropped_by_test);
        check!(!r.ended_hidden, "open again at the end");
        check!(r.opened_on_frame == 2 && r.opened_without_frame == 0, "opened on fresh frames: {} / {}", r.opened_on_frame, r.opened_without_frame);
        Ok(())
    });

    // 2. 4 % random loss + bursts on the video path, 3 % on the feedback path: repaired, nothing visible
    let lossy = LoopbackConfig { seconds: 4.0, loss: 0.04, burst_prob: 0.002, burst_len: 8.0, feedback_loss: 0.03, ..Default::default() };
    scenario("lossy", lossy, |r| {
        check!(r.sender_end == "stopped", "end {}", r.sender_end);
        check!(r.wire_loss_pct > 3.0, "loss was injected: {}", r.wire_loss_pct);
        check!(r.frames_repaired_fec > 0, "FEC repaired frames");
        check!(r.frames_lost as f64 <= 0.02 * r.frames_done as f64, "lost {} of {}", r.frames_lost, r.frames_done);
        check!(r.fps_avg > 35.0, "fps {}", r.fps_avg);
        check!(r.latency_p95_ms < 100.0, "p95 {}", r.latency_p95_ms);
        Ok(())
    });

    // 3. heavy bursts (Wi-Fi at its worst): frames get lost, the receiver asks for keyframes and the picture
    // keeps coming; the session must not fall apart
    let bursty = LoopbackConfig { seconds: 4.0, loss: 0.08, burst_prob: 0.01, burst_len: 25.0, feedback_loss: 0.05, ..Default::default() };
    scenario("bursty", bursty, |r| {
        check!(r.sender_end == "stopped", "the session survived: {}", r.sender_end);
        check!(r.frames_presented > 30, "pictures kept coming: {}", r.frames_presented);
        check!(r.frames_repaired_fec + r.frames_repaired_retx > 0, "repairs happened");
        Ok(())
    });

    // 3b. Wi-Fi-like delay variation (0-15 ms, packets arrive out of order) with 3 % loss: reordering is not loss,
    // the picture stays smooth
    let jitter =
        LoopbackConfig { seconds: 4.0, loss: 0.03, jitter_ms: 15.0, feedback_loss: 0.02, codec: duo_core::config::CodecPref::H264, ..Default::default() };
    scenario("jitter", jitter, |r| {
        check!(r.sender_end == "stopped", "end {}", r.sender_end);
        check!(r.fps_avg > 35.0, "fps {}", r.fps_avg);
        check!(r.frames_lost as f64 <= 0.03 * r.frames_done as f64, "lost {} of {}", r.frames_lost, r.frames_done);
        check!(r.latency_avg_ms < 80.0, "latency {}", r.latency_avg_ms);
        Ok(())
    });

    // 3c. control from the receiver: its mouse and keys reach the sender (written down, never played here), and a
    // key still held when the session ends is let go. With the clipboard shared (in memory; this PC's clipboard is
    // never touched): a copy on each side reaches the other once and nothing bounces back
    use duo_core::proto::InputEvent;
    let script = vec![
        InputEvent::Move { x: 16384, y: 16384 },
        InputEvent::Move { x: 32768, y: 32768 },
        InputEvent::Button { b: 0, down: true, x: 32768, y: 32768 },
        InputEvent::Button { b: 0, down: false, x: 32768, y: 32768 },
        InputEvent::Wheel { delta: -120, h: false },
        InputEvent::Key { scan: 0x1D, ext: false, down: true },
    ];
    scenario("control", LoopbackConfig { seconds: 3.5, input_script: script, clipboard: true, ..Default::default() }, |r| {
        check!(r.sender_end == "stopped", "end {}", r.sender_end);
        // the two moves usually wait together and only where the pointer ends up is sent; if the input thread was
        // quicker than the script, both go (both are right). A press and a wheel turn put the pointer back where the
        // other side points first (this PC's own mouse may have moved it in between)
        let want = [
            "MoveAbs { x: 32768, y: 32768 }",
            "MoveAbs { x: 32768, y: 32768 }",
            "Button { b: 0, down: true }",
            "Button { b: 0, down: false }",
            "MoveAbs { x: 32768, y: 32768 }",
            "Wheel { delta: -120, h: false }",
            "Key { scan: 29, ext: false, down: true }",
            "Key { scan: 29, ext: false, down: false }",
        ];
        let both_moves: Vec<&str> = std::iter::once("MoveAbs { x: 16384, y: 16384 }").chain(want).collect();
        check!(r.input_played == want || r.input_played == both_moves, "played {}", r.input_played.join(" | "));
        check!(r.clipboard_on == (true, true), "both status cards show the clipboard row: {:?}", r.clipboard_on);
        check!(r.clipboard_to_receiver == [duo_engine::loopback::CLIP_FROM_SENDER], "to the receiver {:?}", r.clipboard_to_receiver);
        check!(r.clipboard_to_sender == [duo_engine::loopback::CLIP_FROM_RECEIVER], "to the sender {:?}", r.clipboard_to_sender);
        Ok(())
    });

    // 3d. a bad link lowers the stream's size and room brings it back (forced here, at 4K: 2160p -> 1440p -> 1080p ->
    // 2160p): each change is one keyframe at the new size, the receiver follows it without a decode error, keeps
    // showing the last picture meanwhile (no long gap) and pictures keep coming at every size. Both scaling paths:
    // "Automatic" (HEVC 4:4:4 here when the GPU can, its shader path) and H.264 (the video processor)
    for codec in [duo_core::config::CodecPref::Auto, duo_core::config::CodecPref::H264] {
        let resize = LoopbackConfig {
            seconds: 8.0,
            width: 3840,
            height: 2160,
            codec,
            size_steps: vec![(1.5, 1), (3.5, 2), (5.5, 0)],
            ..Default::default()
        };
        scenario(&format!("resize {codec:?}"), resize, |r| {
            check!(r.sender_end == "stopped" && r.receiver_end == "stopped", "ends {} / {}", r.sender_end, r.receiver_end);
            let sizes: Vec<(u32, u32)> = r.sizes_seen.iter().map(|s| (s.1, s.2)).collect();
            check!(sizes == [(3840, 2160), (2560, 1440), (1920, 1080), (3840, 2160)], "sizes {:?}", r.sizes_seen);
            check!(r.resizes == 3, "the decoder followed {} changes", r.resizes);
            check!(r.decode_errors == 0 && !r.software_fallback, "decode errors {}", r.decode_errors);
            check!(r.frames_lost == 0, "lost {}", r.frames_lost);
            // pictures kept coming at every size (counted once a second, so a loose bound)
            let shown: Vec<u64> = r.sizes_seen.iter().map(|s| s.3).chain([r.frames_presented]).collect();
            check!(shown.windows(2).skip(1).all(|w| w[1] >= w[0] + 30), "pictures per size {:?} / {}", r.sizes_seen, r.frames_presented);
            check!(r.max_gap_ms < 400.0, "the picture held at most {:.0} ms", r.max_gap_ms);
            // one keyframe for the start and one per change (a lost one may be asked for again)
            check!(r.keyframes >= 4 && r.keyframes <= 6, "keyframes {}", r.keyframes);
            check!(r.fps_avg > 40.0, "fps {}", r.fps_avg);
            Ok(())
        });
    }

    // 4. "Keskin Yazı" (HEVC 4:4:4) where this PC can both encode and decode it
    let g = duo_media::gfx::Gfx::best().unwrap();
    let both = duo_media::caps::encoders(&g).iter().any(|c| c.codec == duo_core::proto::Codec::Hevc444)
        && duo_media::caps::decoders(Some(&g), false).iter().any(|c| c.codec == duo_core::proto::Codec::Hevc444);
    drop(g);
    if both {
        scenario("sharp", LoopbackConfig { seconds: 3.0, codec: duo_core::config::CodecPref::Sharp, ..Default::default() }, |r| {
            check!(r.sender_end == "stopped", "end {}", r.sender_end);
            check!(r.codec.contains("4:4:4"), "codec {}", r.codec);
            check!(r.fps_avg > 30.0, "fps {}", r.fps_avg);
            Ok(())
        });
    } else {
        eprintln!("[sharp] HEVC 4:4:4 not available on both sides here: skipped");
    }
}
