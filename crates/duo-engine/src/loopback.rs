//! The loopback check: a real sender session and a real receiver session in one process over 127.0.0.1 — the
//! same code as between two PCs (handshake, encryption, FEC, NACKs, pacing, rate control, hardware encoder and
//! decoder) with a synthetic picture instead of the desktop, an offscreen target instead of a window, and
//! injected packet loss. Used by the end-to-end test and by `duoscreen-cli loopback`.
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Result};
use duo_core::config::{CodecPref, FecPref, Role, Settings};
use duo_core::crypto::Identity;
use duo_core::trust::TrustStore;
use duo_media::clipboard::SharedBoard;
use duo_media::clock::now_us;
use duo_media::gfx::Gfx;
use serde::Serialize;

use crate::net::LossModel;
use crate::receiver::{Listener, PresentSpec, ReceiverControl, ReceiverOptions, RxCounts};
use crate::sender::{SenderOptions, SourceSpec};
use crate::session::{Ctx, End};
use crate::status::{LinkStats, Status};

#[derive(Debug, Clone)]
pub struct LoopbackConfig {
    pub seconds: f64,
    /// Random loss on the video path (0..1) and bursts: probability per packet and mean length.
    pub loss: f64,
    pub burst_prob: f64,
    pub burst_len: f64,
    /// Loss on the feedback path (NACKs, reports, pongs).
    pub feedback_loss: f64,
    /// Delay variation on the video path: each packet is held back 0..this many ms (Wi-Fi-like; packets reorder).
    pub jitter_ms: f64,
    /// Control from the receiver: these events go from the receiver two seconds in; the sender writes down what it
    /// would play (`LoopbackResult::input_played`), nothing reaches this PC's mouse or keyboard.
    pub input_script: Vec<duo_core::proto::InputEvent>,
    /// "Panoyu Paylaş" on both ends with clipboards in memory (this PC's clipboard is never touched): one second in,
    /// text is copied on the sender, two seconds in on the receiver (`LoopbackResult::clipboard_*`).
    pub clipboard: bool,
    pub fec: FecPref,
    pub codec: CodecPref,
    pub max_mbps: u32,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub software_decode: bool,
    /// "Yazılımla Kodla": the sender encodes on the CPU (Microsoft's H.264 encoder).
    pub software_encode: bool,
    /// Receiver ports: control = base+1, media = base+2. The sender's media socket uses `sender_media_port`.
    pub base_port: u16,
    pub sender_media_port: u16,
    pub snapshot: Option<String>,
    /// Esc on the receiver's picture this many seconds into the measurement, and "Görüntüyü Yeniden Aç" so many
    /// seconds later (start, length).
    pub pause: Option<(f64, f64)>,
    /// The link goes quiet both ways (not a single media packet) for a while: (start, length) in seconds into the
    /// measurement. Replaces `loss` / `feedback_loss`.
    pub stall: Option<(f64, f64)>,
    /// The stream's size forced mid-stream, as a bad link would lower it: (second into the measurement, step of the
    /// ladder; 0 = the full size). Empty = the rate controller decides (a clean link keeps the full size).
    pub size_steps: Vec<(f64, usize)>,
    /// "Dosya Aktarımı" over the session, with folders of its own (never Downloads): see [`LoopbackFiles`].
    pub files: Option<LoopbackFiles>,
    /// The receiver says its screen has touch and a pen (whatever this PC has), so `input_script` may carry them.
    pub touch_pen: bool,
    /// "Sesi Diğer Bilgisayarda Çal": the sender sends a sine (`AUDIO_TONE_HZ`, nothing is captured) and the receiver
    /// keeps what it would play in memory (nothing is played): `LoopbackResult::audio_*`.
    pub audio: bool,
}

/// The test tone of the loopback check and its level.
pub const AUDIO_TONE_HZ: f64 = 997.0;
pub const AUDIO_TONE_AMP: f32 = 0.4;

/// One second in, `to_receiver` goes from the sender to the receiver; when that ended, `to_sender` goes back. The run
/// lasts until both ended (at most two minutes past `seconds`).
#[derive(Debug, Clone)]
pub struct LoopbackFiles {
    pub to_receiver: Vec<std::path::PathBuf>,
    pub to_sender: Vec<std::path::PathBuf>,
    /// Where each side puts what it receives.
    pub sender_dir: std::path::PathBuf,
    pub receiver_dir: std::path::PathBuf,
}

impl Default for LoopbackConfig {
    fn default() -> Self {
        LoopbackConfig {
            seconds: 5.0,
            loss: 0.0,
            burst_prob: 0.0,
            burst_len: 1.0,
            feedback_loss: 0.0,
            jitter_ms: 0.0,
            input_script: vec![],
            clipboard: false,
            fec: FecPref::Auto,
            codec: CodecPref::Auto,
            max_mbps: 40,
            fps: 60,
            width: 1920,
            height: 1080,
            software_decode: false,
            software_encode: false,
            base_port: 39643,
            sender_media_port: 39649,
            snapshot: None,
            pause: None,
            stall: None,
            size_steps: vec![],
            files: None,
            touch_pen: false,
            audio: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LoopbackResult {
    pub seconds: f64,
    pub codec: String,
    pub encoder: String,
    pub decoder: String,
    pub width: u32,
    pub height: u32,
    pub frames_presented: u64,
    pub fps_avg: f64,
    pub latency_avg_ms: f64,
    pub latency_p50_ms: f64,
    pub latency_p95_ms: f64,
    pub latency_p99_ms: f64,
    pub max_gap_ms: f64,
    pub freezes: u64,
    pub packets_dropped_by_test: u64,
    pub packets_received: u64,
    pub wire_loss_pct: f64,
    pub frames_done: u64,
    pub frames_repaired_fec: u64,
    pub frames_repaired_retx: u64,
    pub frames_lost: u64,
    pub frames_skipped: u64,
    pub key_requests: u64,
    pub keyframes: u64,
    pub decode_errors: u64,
    pub software_fallback: bool,
    pub bitrate_avg_mbps: f64,
    pub rtt_avg_ms: f64,
    pub fec_pct_avg: f64,
    pub sender_end: String,
    pub receiver_end: String,
    /// The sender's and receiver's link numbers, one per second.
    pub sender_seconds: Vec<LinkStats>,
    pub receiver_seconds: Vec<LinkStats>,
    /// Control from the receiver: what the sender would have played (in order, written as text).
    pub input_played: Vec<String>,
    /// Clipboard sharing: whether both sides showed it on, and the texts put on each side's clipboard by the other.
    pub clipboard_on: (bool, bool),
    pub clipboard_to_sender: Vec<String>,
    pub clipboard_to_receiver: Vec<String>,
    /// How the picture opened (at the start, after a pause): on a fresh frame, or without one after the wait.
    pub opened_on_frame: u64,
    pub opened_without_frame: u64,
    /// The receiver's picture was closed when the measurement ended.
    pub ended_hidden: bool,
    /// Each size the receiver's stream had, in order: (second into the measurement, width, height, pictures shown
    /// by then); the first one is the size at the start.
    pub sizes_seen: Vec<(f64, u32, u32, u64)>,
    /// Size changes the receiver's decoder followed.
    pub resizes: u64,
    /// Touch and pen: whether both status cards showed them on (sender, receiver).
    pub touch_pen_on: ((bool, bool), (bool, bool)),
    /// "Dosya Aktarımı": whether both status cards showed it on, and every transfer outcome as it came:
    /// ("sender" | "receiver", outcome).
    pub files_on: (bool, bool),
    pub file_outcomes: Vec<(String, crate::status::FileOutcome)>,
    /// The sound: whether both status cards showed it on, frames sent (as far as the receiver saw: the newest
    /// number + 1), frames that arrived (once each, from either copy), frames played from real data, frames the decoder
    /// made up, frames saved by the copy in the next packet, and what came out over the measured time (the first and
    /// the last half second left out): its frequency (Hz) and level (RMS, both channels).
    pub audio_on: (bool, bool),
    pub audio_sent: u64,
    pub audio_received: u64,
    pub audio_played: u64,
    pub audio_concealed: u64,
    pub audio_recovered: u64,
    pub audio_underruns: u64,
    pub audio_freq_hz: (f64, f64),
    pub audio_rms: (f64, f64),
    /// Sound that was heard (not silence) / the time measured (0..1).
    pub audio_coverage: f64,
}

/// What the loopback check copies on each side.
pub const CLIP_FROM_SENDER: &str = "Gönderici: merhaba\r\nikinci satır";
pub const CLIP_FROM_RECEIVER: &str = "Alıcı: dünya · ğüşıöç";

fn end_text(e: &Option<End>) -> String {
    match e {
        None => "?".into(),
        Some(End::Stopped) => "stopped".into(),
        Some(End::Error { key, detail, .. }) => format!("{key}: {detail}"),
    }
}

pub fn run(cfg: &LoopbackConfig) -> Result<LoopbackResult> {
    duo_media::init()?;
    let g = Gfx::best()?;
    let encoders = duo_media::caps::session_encoders(&duo_media::caps::encoders(&g), cfg.software_encode);
    if encoders.is_empty() {
        bail!("bu bilgisayarda video kodlayıcı yok (NVIDIA / AMD / Intel ya da Windows'un yazılım kodlayıcısı)");
    }
    let decoders = duo_media::caps::decoders(Some(&g), cfg.software_decode);
    let gpu = duo_media::caps::gpu_label(Some(&g));
    drop(g);

    let ids = (Arc::new(Identity::generate().map_err(|e| anyhow::anyhow!("{e}"))?), Arc::new(Identity::generate().map_err(|e| anyhow::anyhow!("{e}"))?));
    // already paired: no dialog in the check
    let mut ts = TrustStore::memory();
    ts.add(ids.1.public(), "Alıcı", "127.0.0.1", Role::Receiver, 0)?;
    let mut tr = TrustStore::memory();
    tr.add(ids.0.public(), "Gönderici", "127.0.0.1", Role::Sender, 0)?;
    let hubs = cfg.files.as_ref().map(|f| (crate::files::FileHub::new(f.sender_dir.clone()), crate::files::FileHub::new(f.receiver_dir.clone())));
    let settings = Settings {
        audio_to_peer: cfg.audio,
        file_transfer: cfg.files.is_some(),
        max_fps: cfg.fps,
        max_bitrate_mbps: cfg.max_mbps,
        fec: cfg.fec,
        codec: cfg.codec,
        software_decode: cfg.software_decode,
        software_encode: cfg.software_encode,
        base_port: cfg.base_port,
        high_priority: true,
        allow_input: !cfg.input_script.is_empty(),
        clipboard: cfg.clipboard,
        ..Settings::default()
    };
    let boards: (SharedBoard, SharedBoard) = Default::default();
    let tap = Arc::new(Mutex::new(crate::audio::AudioTap::default()));
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    // `stall`: switched on and off below; both sides drop every media packet while it is on
    let cut = Arc::new(AtomicBool::new(false));
    // `size_steps`: 0 = the rate controller decides, n = step n - 1 of the ladder
    let force = Arc::new(AtomicU32::new(0));
    let ctx_s = Ctx {
        identity: ids.0.clone(),
        name: "Gönderici".into(),
        trust: Arc::new(Mutex::new(ts)),
        status: Arc::new(Status::default()),
        stop: Arc::new(AtomicBool::new(false)),
    };
    let ctx_r = Ctx {
        identity: ids.1.clone(),
        name: "Alıcı".into(),
        trust: Arc::new(Mutex::new(tr)),
        status: Arc::new(Status::default()),
        stop: Arc::new(AtomicBool::new(false)),
    };
    let ropt = ReceiverOptions {
        settings: settings.clone(),
        present: PresentSpec::Offscreen { width: cfg.width, height: cfg.height },
        media_bind: SocketAddr::new(lo, cfg.base_port + 2),
        rx_loss: if cfg.stall.is_some() {
            Some(LossModel::stall(cut.clone()))
        } else {
            (cfg.loss > 0.0 || cfg.burst_prob > 0.0).then(|| LossModel::new(cfg.loss, cfg.burst_prob, cfg.burst_len, 0x1234_5678))
        },
        rx_jitter_us: (cfg.jitter_ms.max(0.0) * 1000.0) as u64,
        input_script: cfg.input_script.clone(),
        clip_board: cfg.clipboard.then(|| boards.1.clone()),
        decoders,
        gpu: gpu.clone(),
        snapshot: cfg.snapshot.clone(),
        files: hubs.as_ref().map(|h| h.1.clone()),
        digitizers: cfg.touch_pen.then_some((true, true)),
        audio_out: if cfg.audio { crate::audio::AudioOut::Memory(tap.clone()) } else { crate::audio::AudioOut::Off },
        live: None,
    };
    let rctrl = Arc::new(ReceiverControl::default());
    let r_end: Arc<Mutex<Option<End>>> = Arc::new(Mutex::new(None));
    let r_end2 = r_end.clone();
    let ropt2 = ropt.clone();
    let mut listener = Listener::start(
        SocketAddr::new(lo, cfg.base_port + 1),
        ctx_r.clone(),
        Arc::new(move || ropt2.clone()),
        rctrl.clone(),
        Arc::new(move |e| {
            if let Ok(mut x) = r_end2.lock() {
                *x = Some(e);
            }
        }),
    )?;
    let input_log = Arc::new(Mutex::new(vec![]));
    let sopt = SenderOptions {
        user_started: Arc::new(AtomicBool::new(true)),
        avoid_auto_sharp: false,
        input_log: Some(input_log.clone()),
        clip_board: cfg.clipboard.then(|| boards.0.clone()),
        settings,
        source: SourceSpec::Synthetic { width: cfg.width, height: cfg.height },
        media_bind: SocketAddr::new(lo, cfg.sender_media_port),
        rx_loss: if cfg.stall.is_some() {
            Some(LossModel::stall(cut.clone()))
        } else {
            (cfg.feedback_loss > 0.0).then(|| LossModel::new(cfg.feedback_loss, 0.0, 1.0, 0x8765_4321))
        },
        encoders,
        software_only: cfg.software_encode,
        gpu,
        force_level: (!cfg.size_steps.is_empty()).then(|| force.clone()),
        extend: None,
        files: hubs.as_ref().map(|h| h.0.clone()),
        audio_in: cfg.audio.then_some(crate::audio::AudioIn::Sine { freq: AUDIO_TONE_HZ, amp: AUDIO_TONE_AMP }),
        live: None,
        coming_back: Default::default(),
    };
    let target = SocketAddr::new(lo, cfg.base_port + 1);
    let (ctx_s2, sopt2) = (ctx_s.clone(), sopt.clone());
    let sender = std::thread::spawn(move || crate::sender::run(&ctx_s2, &sopt2, target, false));

    // wait for the stream, then measure for `seconds`
    let t0 = now_us();
    while ctx_r.status.session().phase != crate::status::Phase::Streaming && now_us() - t0 < 15_000_000 && !sender.is_finished() {
        std::thread::sleep(Duration::from_millis(20));
    }
    let t_start = now_us();
    let mut s_secs = vec![];
    let mut r_secs = vec![];
    let mut last_v = (0u64, 0u64);
    let mut clip_on = (false, false);
    let mut touch_pen_on = ((false, false), (false, false));
    let mut audio_on = (false, false);
    // the sound heard so far when the measurement starts (the first half second of it is left out below)
    let tap_start = tap.lock().map(|t| t.samples.len()).unwrap_or(0);
    let mut copies = if cfg.clipboard { vec![(2_000_000, &boards.1, CLIP_FROM_RECEIVER), (1_000_000, &boards.0, CLIP_FROM_SENDER)] } else { vec![] };
    // Esc and "show again" on the receiver, the link going quiet and coming back: (second, what), in time order
    let mut events: Vec<(f64, &str)> = vec![];
    if let Some((a, len)) = cfg.pause {
        events.extend([(a, "hide"), (a + len, "show")]);
    }
    if let Some((a, len)) = cfg.stall {
        events.extend([(a, "cut"), (a + len, "uncut")]);
    }
    const STEP: [&str; 4] = ["size0", "size1", "size2", "size3"];
    for (a, step) in &cfg.size_steps {
        events.push((*a, STEP[(*step).min(3)]));
    }
    let mut sizes_seen: Vec<(f64, u32, u32, u64)> = vec![];
    events.sort_by(|x, y| y.0.total_cmp(&x.0));
    // files: 0 = not sent yet, 1 = to the receiver on its way, 2 = the way back is next, 4 = back on its way, 3 = done
    let mut files_step = if cfg.files.is_some() { 0 } else { 3 };
    let mut files_on = (false, false);
    let mut file_outcomes: Vec<(String, crate::status::FileOutcome)> = vec![];
    let mut seen = (0u64, 0u64);
    let elapsed = || (now_us() - t_start) as f64 / 1e6;
    while (elapsed() < cfg.seconds || (files_step != 3 && elapsed() < cfg.seconds + 120.0)) && !sender.is_finished() {
        std::thread::sleep(Duration::from_millis(50));
        while events.last().is_some_and(|e| (now_us() - t_start) as f64 / 1e6 >= e.0) {
            match events.pop().map(|e| e.1) {
                Some("hide") => rctrl.hide.store(true, Ordering::Relaxed),
                Some("show") => rctrl.show.store(true, Ordering::Relaxed),
                Some("cut") => cut.store(true, Ordering::Relaxed),
                Some(s) if s.starts_with("size") => force.store(STEP.iter().position(|x| *x == s).unwrap_or(0) as u32 + 1, Ordering::Relaxed),
                _ => cut.store(false, Ordering::Relaxed),
            }
        }
        if copies.last().is_some_and(|c| now_us() - t_start >= c.0) {
            if let Some((_, b, text)) = copies.pop() {
                if let Ok(mut b) = b.lock() {
                    b.copy(text);
                }
            }
        }
        clip_on = (clip_on.0 || ctx_s.status.session().clipboard, clip_on.1 || ctx_r.status.session().clipboard);
        let (ss, rs) = (ctx_s.status.session(), ctx_r.status.session());
        touch_pen_on = ((touch_pen_on.0 .0 || ss.touch, touch_pen_on.0 .1 || ss.pen), (touch_pen_on.1 .0 || rs.touch, touch_pen_on.1 .1 || rs.pen));
        audio_on = (audio_on.0 || ss.audio, audio_on.1 || rs.audio);
        if let (Some(f), Some((hs, hr))) = (&cfg.files, &hubs) {
            files_on = (files_on.0 || ctx_s.status.session().files, files_on.1 || ctx_r.status.session().files);
            for (side, st, last) in [("sender", &ctx_s.status, &mut seen.0), ("receiver", &ctx_r.status, &mut seen.1)] {
                if let Some(o) = st.files().last.filter(|o| o.seq != *last) {
                    *last = o.seq;
                    file_outcomes.push((side.to_string(), o));
                }
            }
            let done = |side: &str| file_outcomes.iter().any(|(s, o)| s == side && !o.incoming);
            files_step = match files_step {
                0 if elapsed() >= 1.0 && hs.connected() && hr.connected() => {
                    if !f.to_receiver.is_empty() && hs.send(f.to_receiver.clone()).is_ok() {
                        1
                    } else {
                        2
                    }
                }
                1 if done("sender") => 2,
                2 => {
                    if !f.to_sender.is_empty() && hr.send(f.to_sender.clone()).is_ok() {
                        4
                    } else {
                        3
                    }
                }
                4 if done("receiver") => 3,
                n => n,
            };
        }
        let rs = ctx_r.status.session();
        let now_size = if rs.reduced_width > 0 { (rs.reduced_width, rs.reduced_height) } else { (rs.width, rs.height) };
        if now_size.0 > 0 && sizes_seen.last().is_none_or(|l| (l.1, l.2) != now_size) {
            let shown = rctrl.last_present.lock().ok().and_then(|p| *p).map(|p| p.presented).unwrap_or(0);
            sizes_seen.push(((now_us() - t_start) as f64 / 1e6, now_size.0, now_size.1, shown));
        }
        let v = (ctx_s.status.version.load(Ordering::Relaxed), ctx_r.status.version.load(Ordering::Relaxed));
        if v != last_v {
            last_v = v;
            let (ls, lr) = (ctx_s.status.link(), ctx_r.status.link());
            if s_secs.last() != Some(&ls) && ls.grade != Default::default() {
                s_secs.push(ls);
            }
            if r_secs.last() != Some(&lr) && lr.grade != Default::default() {
                r_secs.push(lr);
            }
        }
    }
    let measured = (now_us() - t_start) as f64 / 1e6;
    let session = ctx_r.status.session();
    let tap_end = tap.lock().map(|t| t.samples.len()).unwrap_or(0);
    cut.store(false, Ordering::Relaxed);
    ctx_s.stop.store(true, Ordering::Relaxed);
    let s_end = sender.join().ok();
    // the receiver ends on the sender's goodbye
    let t1 = now_us();
    while listener.has_session() && now_us() - t1 < 5_000_000 {
        std::thread::sleep(Duration::from_millis(20));
    }
    listener.stop();
    let ps = rctrl.last_present.lock().ok().and_then(|p| *p).unwrap_or_default();
    let c: RxCounts = rctrl.last_counts.lock().map(|c| *c).unwrap_or_default();
    // the first second (probe, keyframe, rate ramp) is left out of the averages
    let avg = |v: &[LinkStats], f: fn(&LinkStats) -> f64| -> f64 {
        let xs: Vec<f64> = v.iter().skip(1).map(f).collect();
        if xs.is_empty() {
            0.0
        } else {
            xs.iter().sum::<f64>() / xs.len() as f64
        }
    };
    let total_pkts = c.packets + c.dropped_by_test;
    // the sound over the measured time, without its first and last half second
    let (tone, audio_stats) = tap
        .lock()
        .map(|t| {
            let half = duo_core::audio::SAMPLE_RATE as usize; // half a second of stereo samples
            let (a, b) = (tap_start + half, tap_end.saturating_sub(half));
            (if b > a { t.samples[a..b].to_vec() } else { vec![] }, t.stats)
        })
        .unwrap_or_default();
    let heard = tone.chunks(duo_core::audio::FRAME_SAMPLES * 2).filter(|f| f.iter().any(|s| s.abs() > 0.01)).count();
    let frames_total = tone.len().div_ceil(duo_core::audio::FRAME_SAMPLES * 2);
    Ok(LoopbackResult {
        seconds: measured,
        codec: session.codec,
        encoder: session.encoder,
        decoder: session.decoder,
        width: session.width,
        height: session.height,
        frames_presented: ps.presented,
        fps_avg: avg(&r_secs, |l| l.fps),
        latency_avg_ms: if ps.latency_n > 0 { ps.latency_sum_us as f64 / ps.latency_n as f64 / 1000.0 } else { 0.0 },
        latency_p50_ms: ps.latency_quantile_ms(0.5),
        latency_p95_ms: ps.latency_quantile_ms(0.95),
        latency_p99_ms: ps.latency_quantile_ms(0.99),
        max_gap_ms: ps.max_gap_us as f64 / 1000.0,
        freezes: ps.freezes,
        packets_dropped_by_test: c.dropped_by_test,
        packets_received: c.packets,
        wire_loss_pct: if total_pkts > 0 { 100.0 * c.dropped_by_test as f64 / total_pkts as f64 } else { 0.0 },
        frames_done: c.frames_done,
        frames_repaired_fec: c.frames_fec,
        frames_repaired_retx: c.frames_retx,
        frames_lost: c.frames_lost,
        frames_skipped: c.frames_skipped,
        key_requests: c.key_requests,
        keyframes: c.keyframes,
        decode_errors: c.decode_errors,
        software_fallback: c.software_fallback,
        bitrate_avg_mbps: avg(&s_secs, |l| l.bitrate_mbps),
        rtt_avg_ms: avg(&s_secs, |l| l.rtt_ms),
        fec_pct_avg: avg(&s_secs, |l| l.fec_pct),
        sender_end: end_text(&s_end),
        receiver_end: end_text(&r_end.lock().ok().and_then(|e| e.clone())),
        sender_seconds: s_secs,
        receiver_seconds: r_secs,
        input_played: input_log.lock().map(|l| l.iter().map(|o| format!("{o:?}")).collect()).unwrap_or_default(),
        clipboard_on: clip_on,
        clipboard_to_sender: boards.0.lock().map(|b| b.writes.clone()).unwrap_or_default(),
        clipboard_to_receiver: boards.1.lock().map(|b| b.writes.clone()).unwrap_or_default(),
        opened_on_frame: ps.opened_on_frame,
        opened_without_frame: ps.opened_without_frame,
        ended_hidden: session.stream_hidden,
        sizes_seen,
        resizes: c.resizes,
        files_on,
        file_outcomes,
        touch_pen_on,
        audio_on,
        audio_sent: audio_stats.newest as u64,
        audio_received: audio_stats.received,
        audio_played: audio_stats.played,
        audio_concealed: audio_stats.concealed,
        audio_recovered: audio_stats.recovered,
        audio_underruns: audio_stats.underruns,
        audio_freq_hz: (duo_core::audio::frequency(&tone, 0), duo_core::audio::frequency(&tone, 1)),
        audio_rms: (duo_core::audio::rms(&tone, 0), duo_core::audio::rms(&tone, 1)),
        audio_coverage: if frames_total > 0 { heard as f64 / frames_total as f64 } else { 0.0 },
    })
}
