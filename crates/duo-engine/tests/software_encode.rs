//! "Yazılımla Kodla" end to end: a real sender encoding on the CPU (Microsoft's H.264 encoder that comes with
//! Windows) and a real receiver in this process over 127.0.0.1 (ports 39663-39665 and 39669, away from the
//! 39500-39510 a running DuoScreen uses), with a synthetic picture.
//!
//! Timed like the other end-to-end tests: a scenario that fails runs once more and the second run decides.
use duo_engine::loopback::{run, LoopbackConfig, LoopbackResult};

fn show(name: &str, r: &LoopbackResult) {
    eprintln!(
        "[{name}] {} {}x{} via {} | {:.1} fps | latency avg {:.1} ms p95 <= {:.0} ms | lost {} | {:.1} Mbps | end {} / {}",
        r.codec, r.width, r.height, r.encoder, r.fps_avg, r.latency_avg_ms, r.latency_p95_ms, r.frames_lost, r.bitrate_avg_mbps, r.sender_end, r.receiver_end
    );
}

macro_rules! check {
    ($cond:expr, $($msg:tt)+) => {
        let ok: bool = $cond;
        if !ok {
            return Err(format!($($msg)+));
        }
    };
}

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
fn the_cpu_encoder_streams_and_a_large_screen_is_scaled_to_1080p() {
    duo_media::crashlog::install(None);
    let has_sw = duo_media::init().is_ok()
        && duo_media::gfx::Gfx::best().map(|g| duo_media::caps::encoders(&g).iter().any(|e| !e.hardware)).unwrap_or(false);
    if !has_sw {
        eprintln!("no software H.264 encoder (a Windows N edition without the Media Feature Pack?): skipped");
        return;
    }
    let base = LoopbackConfig { seconds: 4.0, software_encode: true, base_port: 39663, sender_media_port: 39669, ..Default::default() };

    // 1. 1080p: the picture flows, nothing is lost, the session says which encoder
    scenario("sw-1080p", base.clone(), |r| {
        check!(r.sender_end == "stopped" && r.receiver_end == "stopped", "ends {} / {}", r.sender_end, r.receiver_end);
        check!(r.encoder.contains("Microsoft"), "encoder {}", r.encoder);
        check!(r.codec.starts_with("H.264"), "codec {}", r.codec);
        check!((r.width, r.height) == (1920, 1080), "size {}x{}", r.width, r.height);
        check!(r.fps_avg > 30.0, "fps {:.1}", r.fps_avg);
        check!(r.frames_lost == 0, "lost {}", r.frames_lost);
        check!(r.latency_avg_ms < 60.0, "latency {:.1} ms", r.latency_avg_ms);
        Ok(())
    });

    // 2. a 4K screen: the GPU scales it to the software encoder's 1080p before the read-back
    scenario("sw-4k-source", LoopbackConfig { width: 3840, height: 2160, ..base }, |r| {
        check!(r.sender_end == "stopped", "end {}", r.sender_end);
        check!((r.width, r.height) == (1920, 1080), "the stream must be scaled to 1080p: {}x{}", r.width, r.height);
        check!(r.fps_avg > 20.0, "fps {:.1}", r.fps_avg);
        Ok(())
    });
}
