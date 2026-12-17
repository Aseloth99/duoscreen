//! "Sesi Diğer Bilgisayarda Çal" end to end: a real sender and a real receiver in this process over 127.0.0.1 (ports
//! 39573-39575 and 39579, away from the 39500-39510 a running DuoScreen uses), with a synthetic picture and a sine as
//! the sound. The receiver keeps what it would play in memory: no test ever captures or plays a real sound.
//!
//! Timed like the other end-to-end tests: a scenario that fails runs once more and the second run decides.
use duo_engine::loopback::{run, LoopbackConfig, LoopbackResult, AUDIO_TONE_AMP, AUDIO_TONE_HZ};

fn show(name: &str, r: &LoopbackResult) {
    eprintln!(
        "[{name}] sound on {:?} | sent {} arrived {} played {} concealed {} recovered {} underruns {} | {:.1} / {:.1} Hz, rms {:.3} / {:.3}, heard {:.1} % | wire loss {:.2} % | end {} / {}",
        r.audio_on,
        r.audio_sent,
        r.audio_received,
        r.audio_played,
        r.audio_concealed,
        r.audio_recovered,
        r.audio_underruns,
        r.audio_freq_hz.0,
        r.audio_freq_hz.1,
        r.audio_rms.0,
        r.audio_rms.1,
        r.audio_coverage * 100.0,
        r.wire_loss_pct,
        r.sender_end,
        r.receiver_end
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

/// The tone that came out: its pitch and level are the sine's (Opus keeps both), on both channels.
fn tone_ok(r: &LoopbackResult) -> Result<(), String> {
    let want_rms = AUDIO_TONE_AMP as f64 / 2f64.sqrt();
    for (ch, (f, l)) in [(r.audio_freq_hz.0, r.audio_rms.0), (r.audio_freq_hz.1, r.audio_rms.1)].into_iter().enumerate() {
        check!((f - AUDIO_TONE_HZ).abs() < 3.0, "channel {ch}: {f:.1} Hz instead of {AUDIO_TONE_HZ}");
        check!((l - want_rms).abs() < 0.04, "channel {ch}: level {l:.3} instead of {want_rms:.3}");
    }
    Ok(())
}

#[test]
fn sound_goes_through_the_session_with_low_loss() {
    duo_media::crashlog::install(None);
    let has_encoder = duo_media::init().is_ok()
        && duo_media::gfx::Gfx::best().map(|g| !duo_media::caps::encoders(&g).is_empty()).unwrap_or(false);
    if !has_encoder {
        eprintln!("no hardware encoder on this PC: end-to-end test skipped");
        return;
    }
    let base = LoopbackConfig { seconds: 4.0, audio: true, base_port: 39573, sender_media_port: 39579, ..Default::default() };

    // 1. a clean link: every frame arrives and plays, the tone is the sine
    scenario("audio-clean", base.clone(), |r| {
        check!(r.sender_end == "stopped" && r.receiver_end == "stopped", "ends {} / {}", r.sender_end, r.receiver_end);
        check!(r.audio_on == (true, true), "both cards show the sound: {:?}", r.audio_on);
        check!(r.audio_sent >= 350, "about 100 frames a second: {}", r.audio_sent);
        check!(r.audio_received as f64 >= 0.995 * r.audio_sent as f64, "arrived {} of {}", r.audio_received, r.audio_sent);
        check!(r.audio_concealed <= 3, "made up {}", r.audio_concealed);
        check!(r.audio_coverage > 0.97, "heard {:.1} %", r.audio_coverage * 100.0);
        tone_ok(r)?;
        // the picture still runs as before
        check!(r.fps_avg > 40.0, "fps {}", r.fps_avg);
        Ok(())
    });

    // 2. 5 % random loss on the way: the copy in the next packet saves nearly every frame
    let lossy = LoopbackConfig { loss: 0.05, feedback_loss: 0.02, ..base.clone() };
    scenario("audio-lossy", lossy, |r| {
        check!(r.sender_end == "stopped", "end {}", r.sender_end);
        check!(r.wire_loss_pct > 3.0, "loss was injected: {}", r.wire_loss_pct);
        check!(r.audio_recovered > 0, "the copies saved frames");
        check!(r.audio_received as f64 >= 0.99 * r.audio_sent as f64, "arrived {} of {} (two copies of each)", r.audio_received, r.audio_sent);
        check!(r.audio_coverage > 0.95, "heard {:.1} %", r.audio_coverage * 100.0);
        tone_ok(r)?;
        Ok(())
    });

    // 3. without the setting nothing is sent and nothing plays (the receiver could, the sender does not want it)
    scenario("audio-off", LoopbackConfig { audio: false, seconds: 2.0, ..base }, |r| {
        check!(r.audio_on == (false, false), "{:?}", r.audio_on);
        check!(r.audio_sent == 0 && r.audio_played == 0, "{} / {}", r.audio_sent, r.audio_played);
        Ok(())
    });
}
