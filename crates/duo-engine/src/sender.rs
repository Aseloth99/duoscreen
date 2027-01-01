//! The sender's side of a session: connect, handshake, trust, capabilities, offer, probe, then three threads:
//!
//! - capture + encode ("Capture" MMCSS task): new desktop images (or the synthetic source) at most at the current
//!   frame rate, into the hardware encoder; the pointer goes separately (position over UDP, image over TCP);
//! - network send ("Games"): encoded frames -> packets + parity -> paced onto the wire;
//! - feedback: pings, NACKs (retransmissions), keyframe requests and the receiver's reports (rate control).
//!
//! The session thread watches them: a failed capture/encoder is restarted (at most 3 times in 30 s), a silent
//! peer ends the session (the app reconnects).
use duo_core::lang::t;
use duo_core::tf;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use base64::Engine as _;
use duo_core::config::{Role, Settings, MIN_MBPS};
use duo_core::link::{analyze_probe, initial_bitrate, ClockOffset, ProbeAnalysis, RttEstimator};
use duo_core::negotiate::{choose_codec_with, resolution_ladder, stream_size};
use duo_core::pacing::pace_rate_bps;
use duo_core::proto::{BYE_AGAIN, Codec, CodecSupport, CursorPos, CursorShape, Ctrl, Media, PeerCaps, RemoteStats, Report, StreamConfig, MAX_MEDIA_PACKET};
use duo_core::stages::Stages;
use duo_core::rate::{Decision, Feedback, RateConfig, RateController};
use duo_media::capture::{CaptureError, DupCapture, PointerPos, PointerShape};
use duo_media::clock::{now_us, PreciseSleeper};
use duo_media::encode::{EncodedFrame, EncoderConfig};
use duo_media::gfx::Gfx;
use duo_media::sched::{MmcssGuard, TimerResolution};
use duo_media::stages::EncodeStage;
use duo_media::synth::{arrow_pointer, pointer_at, SynthSource};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

use crate::channel::{handshake_initiator, handshake_link_initiator, send, Secured};
use crate::codelink::Link;
use crate::net::{self, LossModel};
use crate::session::{bye, bye_key, establish_trust, wait_for, Ctx, End};
use crate::status::{LinkSecond, Phase, Status};
use crate::transport::{MediaIo, Recv, Retransmitter, SendStats, VideoSender};

/// What to share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceSpec {
    /// "Yansıt": a monitor by id ("" = the primary one).
    Desktop { monitor: String },
    /// "Genişlet": the virtual display, put on the desktop for the session (`SenderOptions::extend`); the id is
    /// filled in once it is there. Never another monitor (whatever `captureMonitor` says).
    Extend { monitor: String },
    /// Generated text-and-lines picture (tests, the loopback check).
    Synthetic { width: u32, height: u32 },
}

#[derive(Clone)]
pub struct SenderOptions {
    pub settings: Settings,
    pub source: SourceSpec,
    /// Local address of the media socket.
    pub media_bind: SocketAddr,
    /// Test injection: loss on the feedback path (packets from the receiver).
    pub rx_loss: Option<LossModel>,
    pub encoders: Vec<CodecSupport>,
    /// Only the software encoder ("Yazılımla Kodla", or the graphics card's kept failing in this run): also on the
    /// card that holds the picture when it is not the one `encoders` was listed on.
    pub software_only: bool,
    pub gpu: String,
    /// HEVC 4:4:4 failed on this receiver earlier in this run: "Automatic" stays on H.264.
    pub avoid_auto_sharp: bool,
    /// Tests: the receiver's input is written down here instead of being played on this PC.
    pub input_log: Option<Arc<Mutex<Vec<duo_media::input::Out>>>>,
    /// Tests: a clipboard in memory instead of this PC's.
    pub clip_board: Option<duo_media::clipboard::SharedBoard>,
    /// The user here started this share and no offer has said so yet (see `StreamConfig::user_started`): the next
    /// offer takes it (and clears it). Stays false for a session that comes back by itself.
    pub user_started: Arc<AtomicBool>,
    /// Tests (the loopback check): 0 = the rate controller picks the stream's size; n = step n - 1 of the ladder.
    pub force_level: Option<Arc<AtomicU32>>,
    /// "Genişlet": puts the virtual display on the desktop before the capture opens (None: it must be on already).
    pub extend: Option<Arc<dyn ExtendSource>>,
    /// "Dosya Aktarımı": where the app's requests come from and received files go (None: no file transfer).
    pub files: Option<Arc<crate::files::FileHub>>,
    /// "Sesi Diğer Bilgisayarda Çal": where the sound comes from when the setting is on (None: this sender never sends
    /// sound, whatever the setting says).
    pub audio_in: Option<crate::audio::AudioIn>,
    /// The settings as they are now: the ones a running session takes over without starting again (bitrate, error
    /// correction, "Yüksek Öncelik", "Pilde Tasarruf"). None: `settings` for the whole session.
    pub live: Option<Arc<dyn Fn() -> Settings + Send + Sync>>,
    /// This session ends only to start again at once (a changed setting, here or on the receiver): set before the
    /// stop here, or by the session when the receiver says so. The receiver keeps its picture on the screen.
    pub coming_back: Arc<AtomicBool>,
}

/// Puts the virtual display on the desktop for a session, in the mode nearest to the receiver's screen.
pub trait ExtendSource: Send + Sync {
    /// Returns the virtual display's monitor id.
    fn prepare(&self, want: Option<duo_media::vdisplay::Mode>) -> Result<String, String>;
}

impl ExtendSource for crate::extend::Extend {
    fn prepare(&self, want: Option<duo_media::vdisplay::Mode>) -> Result<String, String> {
        crate::extend::Extend::prepare(self, want).map(|p| p.monitor)
    }
}

/// The monitor a desktop source means now.
fn pick<'a>(list: &'a [duo_media::monitors::MonitorInfo], spec: &SourceSpec) -> Option<&'a duo_media::monitors::MonitorInfo> {
    match spec {
        SourceSpec::Desktop { monitor } => duo_media::monitors::pick_mirror(list, monitor),
        SourceSpec::Extend { monitor } => duo_media::monitors::pick_extend(list, monitor),
        SourceSpec::Synthetic { .. } => None,
    }
}

pub enum Source {
    /// A monitor, with its id: opened again, it is this one, never another that happens to be there meanwhile.
    Dup(DupCapture, String),
    Synth(SynthSource),
}

impl Source {
    pub fn size(&self) -> (u32, u32) {
        match self {
            Source::Dup(cap, _) => (cap.width, cap.height),
            Source::Synth(s) => (s.w, s.h),
        }
    }

    fn tex(&self) -> ID3D11Texture2D {
        match self {
            Source::Dup(cap, _) => cap.tex.clone(),
            Source::Synth(s) => s.tex.clone(),
        }
    }
}

/// The shared monitor's name and whether it is the virtual display (for the UI: "extends" or "mirrors").
pub fn source_label(spec: &SourceSpec) -> (String, bool) {
    match spec {
        SourceSpec::Synthetic { .. } => ("synthetic".into(), true),
        _ => {
            let list = duo_media::monitors::list_monitors();
            pick(&list, spec).map(|m| (m.name.clone(), m.virtual_display)).unwrap_or_default()
        }
    }
}

/// Why the picture is held back: "local" (this PC on its battery), "remote" (the receiver), "" (it is not).
pub fn power_saving(local: bool, remote: bool) -> &'static str {
    match (local, remote) {
        (true, _) => "local",
        (false, true) => "remote",
        _ => "",
    }
}

/// The receiver answers several times a second; quiet for this long, what it held down is let go.
pub const INPUT_QUIET_US: u64 = 700_000;

/// How long the first keyframe of a capture waits for the first real image of the screen (normally it is there at
/// once; see the capture loop).
const FIRST_IMAGE_WAIT_US: u64 = 500_000;

/// A place on the desktop in one number (it may be left of or above the primary monitor: negative).
fn pack_place((x, y): (i32, i32)) -> u64 {
    ((x as u32 as u64) << 32) | y as u32 as u64
}

/// How often the shared monitor's place is looked at.
const PLACE_EVERY_US: u64 = 100_000;

/// Where the receiver's mouse may act when the user allows control: the shared monitor (desktop pixels). A
/// synthetic picture (tests) only with an input log, so a test never moves this PC's mouse.
fn input_rect(opt: &SenderOptions, spec: &SourceSpec, size: (u32, u32)) -> Option<duo_media::input::Rect> {
    if !opt.settings.allow_input {
        return None;
    }
    match spec {
        SourceSpec::Desktop { .. } | SourceSpec::Extend { .. } if opt.input_log.is_none() => {
            let list = duo_media::monitors::list_monitors();
            pick(&list, spec).map(|m| (m.x, m.y, m.width, m.height))
        }
        _ if opt.input_log.is_some() => Some((0, 0, size.0, size.1)),
        _ => None,
    }
}

/// Opens the source on the GPU that drives it (Desktop Duplication only works there).
pub fn open_source(spec: &SourceSpec) -> anyhow::Result<(Arc<Gfx>, Source)> {
    match spec {
        SourceSpec::Desktop { .. } | SourceSpec::Extend { .. } => {
            let list = duo_media::monitors::list_monitors();
            let m = pick(&list, spec).ok_or_else(|| {
                anyhow::anyhow!(if matches!(spec, SourceSpec::Extend { .. }) {
                    t("sanal ekran masaüstünde değil", "the virtual display is not on the desktop")
                } else {
                    t("paylaşılacak ekran bulunamadı", "no screen to share was found")
                })
            })?;
            let g = Arc::new(Gfx::new(m.adapter_index)?);
            g.raise_gpu_priority();
            let cap = DupCapture::open(&g, m.output_index as u32)?;
            Ok((g, Source::Dup(cap, m.id.clone())))
        }
        SourceSpec::Synthetic { width, height } => {
            let g = Arc::new(Gfx::best()?);
            let s = SynthSource::new(&g, *width, *height, true)?;
            Ok((g, Source::Synth(s)))
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ReportAcc {
    expected: u64,
    received: u64,
    bytes: u64,
    frames_done: u64,
    frames_lost: u64,
    jitter_us: u32,
    queue_us: u32,
    latency_us: u32,
    shown_fps: f64,
    recovered_total: u64,
}

/// State shared by the session's threads.
struct Shared {
    stop: AtomicBool,
    paused: AtomicBool,
    force_key: AtomicBool,
    skip_until_key: AtomicBool,
    decision: Mutex<Decision>,
    decision_ver: AtomicU64,
    hb_capture: AtomicU64,
    hb_send: AtomicU64,
    last_peer_us: AtomicU64,
    key_requests: AtomicU64,
    rtt: Mutex<RttEstimator>,
    clock: Mutex<ClockOffset>,
    reports: Mutex<ReportAcc>,
    /// Id of the last pointer image sent (cursor positions carry it).
    shape_id: AtomicU64,
    /// "Pilde Tasarruf": the frame-rate cap now (0 = none) and its bitrate cap (Mbit/s, 0 = scaled with the frame
    /// rate); the feedback thread hands them to the rate controller.
    power_cap: std::sync::atomic::AtomicU32,
    power_mbps: std::sync::atomic::AtomicU32,
    /// The capture was opened again (mode or layout change): "Diğer Bilgisayardan Kontrol" reads the shared
    /// monitor's place again.
    capture_reopened: AtomicBool,
    /// Where the shared monitor stood when the capture was (last) opened (x << 32 | y): the pointer counts from there.
    opened_at: AtomicU64,
    /// The monitor the capture shows (its id; "" = the tests' synthetic picture).
    open_id: Mutex<String>,
    /// It stands somewhere else now ("Ekranın Yeri", Windows' display settings): the capture opens again there.
    moved: AtomicBool,
    /// The size the encoder runs at now (width << 32 | height).
    stream_size: AtomicU64,
    /// The encoder could not open the size the rate controller asked for (it kept the one before).
    resize_failed: AtomicBool,
    /// The user changed the bitrate cap (bit/s) or the error correction while streaming: for the rate controller.
    limits: Mutex<(u32, Option<f32>)>,
    limits_changed: AtomicBool,
    /// "Yüksek Öncelik" now (the capture thread follows it).
    high: AtomicBool,
    /// New image -> encoded frame, summed over `enc_n` frames (taken once a second).
    enc_us: AtomicU64,
    enc_n: AtomicU64,
}

impl Shared {
    fn decision(&self) -> Decision {
        self.decision.lock().map(|d| *d).unwrap_or_else(|e| *e.into_inner())
    }

    fn set_decision(&self, d: Decision) {
        if let Ok(mut x) = self.decision.lock() {
            if *x != d {
                *x = d;
                self.decision_ver.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn srtt_us(&self) -> u64 {
        self.rtt.lock().map(|r| r.srtt(2_000)).unwrap_or(2_000)
    }

    fn size(&self) -> (u32, u32) {
        let v = self.stream_size.load(Ordering::Relaxed);
        ((v >> 32) as u32, v as u32)
    }

    fn set_size(&self, s: (u32, u32)) {
        self.stream_size.store(((s.0 as u64) << 32) | s.1 as u64, Ordering::Relaxed);
    }
}

/// Encoded frames of one encoder and the size they have.
type StageOut = (Receiver<EncodedFrame>, u32, u32);

/// An encoder for a new size being opened on its own thread.
type Opening = ((u32, u32), JoinHandle<anyhow::Result<EncodeStage>>);

type ThreadResult = Result<(), (&'static str, String)>;

/// Where a session goes: a receiver's control address on the network, or a path a "Kodla Bağlan" code found.
pub enum Target {
    Addr(SocketAddr),
    Link(Link),
}

impl From<SocketAddr> for Target {
    fn from(a: SocketAddr) -> Self {
        Target::Addr(a)
    }
}

impl From<Link> for Target {
    fn from(l: Link) -> Self {
        Target::Link(l)
    }
}

/// Connects to the receiver and runs the handshake (`role` is ours; link errors are worth a retry).
pub fn dial(ctx: &Ctx, target: Target, want_pair: bool, retry: bool) -> Result<Secured, End> {
    let st = &ctx.status;
    match target {
        Target::Addr(addr) => {
            st.update_session(|s| s.peer_addr = addr.ip().to_string());
            let stream = net::connect(addr, Duration::from_secs(3)).map_err(|e| End::err("errNetwork", format!("{e:#}"), retry))?;
            handshake_initiator(stream, &ctx.identity, Role::Sender.code(), &ctx.name, want_pair).map_err(|e| End::err("errHandshake", format!("{e:#}"), retry))
        }
        Target::Link(link) => {
            if let Ok(a) = link.stream.peer_addr() {
                st.update_session(|s| s.peer_addr = a.ip().to_string());
            }
            handshake_link_initiator(link, &ctx.identity, Role::Sender.code(), &ctx.name, want_pair).map_err(|e| End::err("errHandshake", format!("{e:#}"), retry))
        }
    }
}

/// Over the internet ("Kodla Bağlan" through the NATs) a session starts gently: at most this many bits per second
/// at first and 60 frames per second; the rate control climbs from there when the link has room.
pub const INTERNET_START_BPS: u32 = 15_000_000;
pub const INTERNET_MAX_FPS: u32 = 60;

/// Runs one session to the receiver at `target` (its control address, or a code's path) until it ends.
pub fn run(ctx: &Ctx, opt: &SenderOptions, target: impl Into<Target>, want_pair: bool) -> End {
    duo_media::com_init();
    match run_inner(ctx, opt, target.into(), want_pair) {
        Ok(e) | Err(e) => e,
    }
}

fn run_inner(ctx: &Ctx, opt: &SenderOptions, target: Target, want_pair: bool) -> Result<End, End> {
    let st = &ctx.status;
    st.update_session(|s| {
        s.phase = Phase::Connecting;
        s.error.clear();
        s.error_detail.clear();
        // this session's own: the fallback reads them when it ends, even if it ended before streaming
        s.first_frame_us = 0;
        s.encoder.clear();
        s.encoder_software = false;
    });
    let mut sec = dial(ctx, target, want_pair, true)?;
    let internet = sec.path == crate::codelink::PathKind::Direct.key();
    st.update_session(|s| {
        s.peer_id = sec.peer.id();
        s.peer_name = sec.peer.name.clone();
        s.path = sec.path.into();
    });
    if sec.peer.busy {
        return Err(End::err("errPeerBusy", t("alıcı başka bir bilgisayarın ekranını gösteriyor", "the receiver is showing another computer's screen"), true));
    }
    if Role::from_code(sec.peer.role) != Role::Receiver {
        bye(&sec, "rejected");
        crate::channel::close_gracefully(&mut sec);
        return Err(End::err("errUnknown", t("karşıdaki bilgisayar alıcı modunda değil", "the other computer is not set to be an extra display"), false));
    }
    establish_trust(ctx, &mut sec, want_pair, false)?;

    // capabilities and the stream's shape
    let (can_touch, can_pen) = duo_media::input::can_inject();
    let own_files = opt.settings.file_transfer && opt.files.is_some();
    let caps = PeerCaps {
        app_version: env!("CARGO_PKG_VERSION").into(),
        os: "Windows".into(),
        gpu: opt.gpu.clone(),
        codecs: opt.encoders.clone(),
        display: None,
        macs: vec![],
        clipboard: opt.settings.clipboard,
        link_test: false,
        link: String::new(),
        // a receiver's capability (the sender is the one that changes the size)
        stream_resize: false,
        // what this PC can play (the receiver says what its screen has)
        touch: can_touch,
        pen: can_pen,
        files: own_files,
        audio: opt.settings.audio_to_peer && opt.audio_in.is_some(),
        // over the internet a fast card here says nothing about the path
        cable_mbps: match sec.peer_addr.ip() {
            std::net::IpAddr::V4(ip) if !internet => net::cable_mbps_toward(ip),
            _ => 0,
        },
        // "Ekran Boyutu" is the receiver's to ask for
        want_width: 0,
        want_height: 0,
        comes_back: true,
    };
    send(&sec.writer, &Ctrl::Caps(caps.clone())).map_err(End::net)?;
    let peer_caps = wait_for(&mut sec, ctx, Duration::from_secs(10), |m| if let Ctrl::Caps(c) = m { Some(c.clone()) } else { None }, |_| {})
        .map_err(|e| heard(&sec, opt, e))?;
    sec.peer_comes_back = peer_caps.comes_back;
    if let Ok(mut t) = ctx.trust.lock() {
        let macs: Vec<String> = peer_caps.macs.iter().filter(|m| crate::wol::parse_mac(m).is_some()).cloned().collect();
        let _ = t.set_macs(&sec.peer.public, &macs);
    }
    let clip_on = crate::clipshare::active(opt.settings.clipboard, &peer_caps);
    let files_on = crate::files::active(own_files, &peer_caps);
    // "Sesi Diğer Bilgisayarda Çal": when this user wants it and the receiver can play it (older ones say no)
    let audio_on = duo_core::proto::audio_on(&caps, &peer_caps);
    // "Kablolu bağlantı": both sides wired at a gigabit or more
    let cable = duo_core::cable::session_cable(caps.cable_mbps, peer_caps.cable_mbps);
    let Some(choice) = choose_codec_with(opt.settings.codec, &opt.encoders, &peer_caps.codecs, opt.avoid_auto_sharp) else {
        bye(&sec, "rejected");
        crate::channel::close_gracefully(&mut sec);
        let why = if opt.encoders.is_empty() {
            t("bu bilgisayarda video kodlayıcı yok (ekran kartında da, Windows'ta da)", "this computer has no video encoder (neither on the graphics card nor in Windows)")
        } else {
            t("iki bilgisayarın ortak video biçimi yok", "the two computers have no video format in common")
        };
        return Err(End::err("errEncoder", why, false));
    };
    // "Genişlet": the virtual display on the desktop now, in the mode nearest to the receiver's screen
    // "Ekran Boyutu": the receiver may ask for a smaller extended screen than its monitor (everything looks larger)
    let screen = duo_core::negotiate::target_screen(
        peer_caps.display.as_ref().map(|d| (d.width, d.height, d.hz)),
        (peer_caps.want_width, peer_caps.want_height),
    );
    let spec = match &opt.source {
        SourceSpec::Extend { monitor } => {
            let want = screen.map(|(w, h, hz)| duo_media::vdisplay::Mode::new(w, h, hz));
            let id = match &opt.extend {
                Some(x) => x.prepare(want).map_err(|e| End::err("errExtend", e, true))?,
                None => monitor.clone(),
            };
            // it may take a moment to show up for the capture
            let t0 = now_us();
            while now_us() - t0 < 4_000_000 && !duo_media::monitors::list_monitors().iter().any(|m| m.virtual_display) {
                std::thread::sleep(Duration::from_millis(100));
            }
            SourceSpec::Extend { monitor: id }
        }
        s => s.clone(),
    };
    let (g, src) = open_source(&spec).map_err(|e| End::err(if matches!(spec, SourceSpec::Extend { .. }) { "errExtend" } else { "errCapture" }, format!("{e:#}"), true))?;
    let (sw, sh) = src.size();
    // the encoders were listed on the strongest graphics card; the picture may sit on another one (a laptop's built-in
    // GPU, a virtual display drawn by another card): the codec then comes from that card's own encoders (when none of
    // them suits the receiver the first choice stays, and the fallback after repeated failures still applies)
    let own: Vec<CodecSupport>;
    let (encoders, choice) = match duo_media::caps::encoders_on(&g) {
        Some(all) => {
            own = duo_media::caps::session_encoders(&all, opt.software_only);
            match choose_codec_with(opt.settings.codec, &own, &peer_caps.codecs, opt.avoid_auto_sharp) {
                Some(c) => (&own[..], c),
                None => (&opt.encoders[..], choice),
            }
        }
        None => (&opt.encoders[..], choice),
    };
    let dec = peer_caps.codecs.iter().filter(|c| c.codec == choice.codec).max_by_key(|c| c.hardware).cloned();
    let dec_max = dec.as_ref().map(|d| (d.max_width, d.max_height)).unwrap_or((0, 0));
    // no point in sending more pixels than the receiver's monitor shows
    // (the asked "Ekran Boyutu" sized the virtual display above; the stream is only capped by the real monitor, so a
    // virtual display the user left at another size, or a mirrored monitor, is not made blurrier for it)
    let disp = peer_caps.display.as_ref().map(|d| (d.width, d.height)).unwrap_or((0, 0));
    let min_nz = |a: u32, b: u32| if a == 0 { b } else if b == 0 { a } else { a.min(b) };
    // the encoder of the chosen codec (one per codec, see `duo_media::caps::session_encoders`); the software one
    // works up to 1080p (the GPU scales a larger picture down before it is read back)
    let enc = encoders.iter().find(|e| e.codec == choice.codec).cloned();
    let software = enc.as_ref().is_some_and(|e| !e.hardware);
    // (a long and a short side: a portrait screen gets 1080x1920, not 608x1080)
    let enc_max = enc.as_ref().filter(|e| !e.hardware).map(|e| if sh > sw { (e.max_height, e.max_width) } else { (e.max_width, e.max_height) }).unwrap_or((0, 0));
    let user_cap = (min_nz(min_nz(opt.settings.max_width, disp.0), enc_max.0), min_nz(min_nz(opt.settings.max_height, disp.1), enc_max.1));
    let (w, h) = stream_size((sw, sh), user_cap, dec_max);
    // on a cable the ceiling goes up with the picture's size (and a 60 fps stream to 120 on a fast screen)
    let disp_hz = peer_caps.display.as_ref().map(|d| d.hz).unwrap_or(60);
    let (cap_mbps, cap_fps) =
        duo_core::cable::session_limits(cable.is_some(), opt.settings.max_bitrate_mbps, opt.settings.max_fps, w as u64 * h as u64, disp_hz);
    let fps = cap_fps.clamp(15, if internet { INTERNET_MAX_FPS } else { 240 });
    let fps = if software { fps.min(duo_media::encode::SOFTWARE_MAX_FPS) } else { fps };
    let max_bps = cap_mbps.saturating_mul(1_000_000);
    let min_bps = (MIN_MBPS * 1_000_000).min(max_bps);
    let enc_name = enc.as_ref().map(|e| e.name.clone()).unwrap_or_default();
    let input_rect = input_rect(opt, &spec, (sw, sh));
    // touch and pen ride on control: only when it is allowed and both sides can
    let (touch_on, pen_on) = duo_core::proto::pointer_input(input_rect.is_some(), &caps, &peer_caps);
    let offer = StreamConfig {
        input: input_rect.is_some(),
        codec: choice.codec,
        width: w,
        height: h,
        fps,
        bitrate: max_bps / 4,
        codec_note: choice.note.into(),
        encoder: enc_name.clone(),
        source_width: sw,
        source_height: sh,
        user_started: opt.user_started.swap(false, Ordering::Relaxed),
        audio: audio_on,
    };
    // known before the receiver answers: a refusal of its decoder ("decoder") is then known to be about this codec
    st.update_session(|s| s.codec = choice.codec.label().into());
    send(&sec.writer, &Ctrl::StreamOffer(offer)).map_err(End::net)?;
    let accepted = wait_for(
        &mut sec,
        ctx,
        Duration::from_secs(15),
        |m| match m {
            Ctrl::StreamAccept { media_port } => Some(Ok(*media_port)),
            Ctrl::StreamReject { reason } => Some(Err(reason.clone())),
            _ => None,
        },
        |_| {},
    )
    .map_err(|e| heard(&sec, opt, e))?;
    let media_port = match accepted {
        Ok(p) => p,
        Err(reason) => {
            let (key, retry) = bye_key(&reason);
            return Err(End::err(if key.is_empty() { "errUnknown" } else { key }, reason, retry));
        }
    };

    // media path (a code session's punched socket, or a new one toward the port the receiver named)
    let (sock, peer_media) = sec.media_socket(opt.media_bind, media_port).map_err(|e| End::err("errPortInUse", format!("{e:#}"), false))?;
    let io = Arc::new(MediaIo::new(sock, sec.media_send.clone(), peer_media));
    io.set_rx_loss(opt.rx_loss.clone());
    io.set_read_timeout_ms(5);
    let _timer = TimerResolution::one_ms();
    for _ in 0..3 {
        let _ = io.send_media(&Media::Hello { session_id: sec.session_id });
    }
    let probe = run_probe(&io, &mut sec, ctx).map_err(|e| heard(&sec, opt, e))?;
    let mut start_bps = initial_bitrate(&probe, min_bps, max_bps);
    if internet {
        start_bps = start_bps.min(INTERNET_START_BPS).max(min_bps);
    }

    let min_fps = (fps / 2).clamp(15.min(fps), fps);
    // "Bağlantı kötüyse çözünürlüğü düşür": only to a receiver that follows a size change (older ones always get the
    // offered size), never below 1080p
    let ladder = if opt.settings.adaptive_resolution && peer_caps.stream_resize { resolution_ladder((w, h)) } else { vec![(w, h)] };
    let mut rc = RateController::new(
        RateConfig { min_bps, max_bps, max_fps: fps, min_fps, fec_fixed: opt.settings.fec.fixed_ratio(), pixels: w * h, ladder },
        start_bps,
    );
    // the sound's share of the link comes off the video's budget
    if audio_on {
        rc.set_reserved(duo_core::audio::reserved_bps());
    }
    let pace = duo_core::cable::pace_factor(cable.is_some());
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        paused: AtomicBool::new(false),
        force_key: AtomicBool::new(true),
        skip_until_key: AtomicBool::new(false),
        decision: Mutex::new(rc.decision(now_us())),
        decision_ver: AtomicU64::new(1),
        hb_capture: AtomicU64::new(now_us()),
        hb_send: AtomicU64::new(now_us()),
        last_peer_us: AtomicU64::new(now_us()),
        key_requests: AtomicU64::new(0),
        rtt: Mutex::new(RttEstimator::default()),
        clock: Mutex::new(ClockOffset::default()),
        reports: Mutex::new(ReportAcc::default()),
        shape_id: AtomicU64::new(0),
        power_cap: std::sync::atomic::AtomicU32::new(0),
        power_mbps: std::sync::atomic::AtomicU32::new(0),
        capture_reopened: AtomicBool::new(false),
        opened_at: AtomicU64::new(match &src {
            Source::Dup(cap, _) => pack_place(cap.at),
            Source::Synth(_) => 0,
        }),
        open_id: Mutex::new(match &src {
            Source::Dup(_, id) => id.clone(),
            Source::Synth(_) => String::new(),
        }),
        moved: AtomicBool::new(false),
        stream_size: AtomicU64::new(((w as u64) << 32) | h as u64),
        resize_failed: AtomicBool::new(false),
        limits: Mutex::new((max_bps, opt.settings.fec.fixed_ratio())),
        limits_changed: AtomicBool::new(false),
        high: AtomicBool::new(opt.settings.high_priority),
        enc_us: AtomicU64::new(0),
        enc_n: AtomicU64::new(0),
    });
    let enc_cfg = EncoderConfig { codec: choice.codec, width: w, height: h, fps, bitrate: start_bps, software };
    let (out_tx, out_rx) = mpsc::channel::<StageOut>();
    let (shape_tx, shape_rx) = mpsc::channel::<PointerShape>();

    let vs = VideoSender::new(io.clone(), pace_rate_bps(start_bps, fps, pace, 8_000_000, 2_000_000_000));
    let send_stats = vs.stats.clone();
    let rt = vs.retransmitter();
    let spawn_capture = |pre: Option<(Arc<Gfx>, Source)>| -> std::io::Result<JoinHandle<ThreadResult>> {
        let (sh2, spec, cfg, tx, stx, io2) = (shared.clone(), spec.clone(), enc_cfg, out_tx.clone(), shape_tx.clone(), io.clone());
        std::thread::Builder::new()
            .name("duo-capture".into())
            .spawn(move || catch(move || capture_thread(sh2, spec, pre, cfg, (sw, sh), tx, stx, io2)))
    };
    let mut capture = Some(spawn_capture(Some((g, src))).map_err(|e| End::err("errUnknown", e.to_string(), true))?);
    let sender = {
        let (sh2, st2) = (shared.clone(), ctx.status.clone());
        let codec = choice.codec;
        std::thread::Builder::new()
            .name("duo-send".into())
            .spawn(move || catch(move || send_thread(sh2, st2, vs, out_rx, codec, pace)))
            .map_err(|e| End::err("errUnknown", e.to_string(), true))?
    };
    let feedback = {
        let (sh2, io2, force) = (shared.clone(), io.clone(), opt.force_level.clone());
        let opener = std::mem::replace(&mut sec.media_recv, duo_core::crypto::MediaOpener::new(dummy_key(), 0));
        std::thread::Builder::new()
            .name("duo-feedback".into())
            .spawn(move || catch(move || feedback_thread(sh2, io2, opener, rt, rc, force)))
            .map_err(|e| End::err("errUnknown", e.to_string(), true))?
    };

    // the sound: captured, encoded and sent on its own thread (it never waits for the picture)
    let audio_ctl = Arc::new(crate::audio::AudioCtl::default());
    let audio = match (&opt.audio_in, audio_on) {
        (Some(input), true) => {
            let (c2, io2, input) = (audio_ctl.clone(), io.clone(), input.clone());
            std::thread::Builder::new().name("duo-audio-tx".into()).spawn(move || crate::audio::send_thread(c2, input, io2)).ok()
        }
        _ => None,
    };

    // pointer shapes go out from their own thread, at once: the session loop below waits up to 200 ms for control
    // messages, and a shape that waited for it (the I-beam over a text field) would show up that much late
    let shapes = {
        let (sh2, writer) = (shared.clone(), sec.writer.clone());
        std::thread::Builder::new()
            .name("duo-shapes".into())
            .spawn(move || shape_thread(sh2, writer, shape_rx))
            .map_err(|e| End::err("errUnknown", e.to_string(), true))?
    };

    st.update_session(|s| {
        s.phase = Phase::Streaming;
        s.codec = choice.codec.label().into();
        s.codec_note = choice.note.into();
        s.width = w;
        s.height = h;
        s.encoder = enc_name.clone();
        s.encoder_software = software;
        s.decoder = dec.as_ref().map(|d| d.name.clone()).unwrap_or_default();
        s.peer_addr = sec.peer_addr.ip().to_string();
        (s.source_name, s.source_virtual) = source_label(&spec);
        (s.source_width, s.source_height) = (sw, sh);
        s.remote_input = input_rect.is_some();
        s.clipboard = clip_on;
        s.touch = touch_on;
        s.pen = pen_on;
        s.files = files_on;
        s.audio = audio.is_some();
        s.cable_mbps = cable.unwrap_or(0);
    });
    // "Panoyu Paylaş": copied text both ways, when both computers share it
    let clip = if clip_on { crate::clipshare::ClipShare::start(opt.clip_board.clone(), sec.writer.clone()) } else { None };
    // "Dosya Aktarımı": files both ways over this connection, when both computers have it on
    let xfer = match (&opt.files, files_on) {
        (Some(hub), true) => {
            let w = sec.writer.clone();
            crate::files::FileXfer::start(hub.clone(), ctx.status.clone(), move |m| send(&w, m).is_ok())
        }
        _ => None,
    };
    // "Pilde Tasarruf": this PC's own battery (a laptop that shares), with its memory between the readings
    let mut battery = duo_core::power::BatteryPolicy::default();
    // "Diğer Bilgisayardan Kontrol": plays the receiver's mouse and keys; lets go of anything held when dropped
    let mut injector = input_rect.map(|r| duo_media::input::Injector::new(r, opt.input_log.clone()));
    let mut desktop = duo_media::input::virtual_desktop();
    // the monitor that is shown: its Windows name with its place as last seen (cheap to compare), and the place the
    // capture goes by. None: it is not there just now
    let name_and_place = || {
        let id = shared.open_id.lock().map(|i| i.clone()).unwrap_or_default();
        let list = duo_media::monitors::list_monitors();
        list.into_iter().find(|m| m.id == id).map(|m| (duo_media::monitors::place_of(&m.gdi_name), m))
    };
    // (the tests' synthetic picture stands nowhere)
    let follows = !matches!(spec, SourceSpec::Synthetic { .. });
    let mut place = if follows { name_and_place() } else { None };
    let mut last_place = now_us();
    // the place the capture was last told to go to (asked once: on a driver that only knows the old list it stays put)
    let mut asked_place = None;
    crate::session::remember(ctx, &sec);

    // ------------------------------------------------------------------ the session loop
    let mut restarts: VecDeque<u64> = VecDeque::new();
    let mut last_tick = now_us();
    let mut prev_bytes = io.sent_bytes.load(Ordering::Relaxed);
    let mut prev_send = SendStats::default();
    let mut remote = RemoteStats::default();
    let mut battery_saver = opt.settings.battery_saver;
    let mut limits = (max_bps, opt.settings.fec.fixed_ratio());
    let mut last_look = now_us();
    let end: End = loop {
        if ctx.stopping() {
            break End::Stopped;
        }
        // settings that need no new session: the picture goes on without a break
        if let Some(live) = opt.live.as_ref().filter(|_| now_us() - last_look >= 200_000) {
            last_look = now_us();
            let n = live();
            battery_saver = n.battery_saver;
            shared.high.store(n.high_priority, Ordering::Relaxed);
            let mbps = duo_core::cable::session_limits(cable.is_some(), n.max_bitrate_mbps, opt.settings.max_fps, w as u64 * h as u64, disp_hz).0;
            let new = (mbps.saturating_mul(1_000_000), n.fec.fixed_ratio());
            if new != limits {
                limits = new;
                if let Ok(mut l) = shared.limits.lock() {
                    *l = new;
                }
                shared.limits_changed.store(true, Ordering::Relaxed);
            }
        }
        match sec.reader.poll() {
            Ok(Some(Ctrl::Pause)) => {
                shared.paused.store(true, Ordering::Relaxed);
                audio_ctl.paused.store(true, Ordering::Relaxed);
                st.set_phase(Phase::Paused);
                // the picture is hidden: nothing the other side held down stays down here
                if let Some(i) = injector.as_mut() {
                    i.release_all();
                }
            }
            Ok(Some(Ctrl::Resume)) => {
                shared.paused.store(false, Ordering::Relaxed);
                audio_ctl.paused.store(false, Ordering::Relaxed);
                shared.force_key.store(true, Ordering::Relaxed);
                st.set_phase(Phase::Streaming);
            }
            Ok(Some(Ctrl::Stats(r))) => remote = r,
            Ok(Some(Ctrl::Input(ev))) => {
                // touch and pen only when this session agreed on them
                let agreed = match ev {
                    duo_core::proto::InputEvent::Touch { .. } => touch_on,
                    duo_core::proto::InputEvent::Pen { .. } => pen_on,
                    _ => true,
                };
                if let Some(i) = injector.as_mut().filter(|_| agreed) {
                    i.handle(&ev);
                }
            }
            Ok(Some(Ctrl::Clipboard { text })) => {
                if let Some(c) = &clip {
                    c.incoming(text);
                }
            }
            Ok(Some(m)) if m.is_file() => {
                if let Some(x) = &xfer {
                    x.incoming(m);
                }
            }
            Ok(Some(Ctrl::Bye { reason })) | Ok(Some(Ctrl::StreamStop { reason })) => {
                // a setting changed on the receiver: back at once
                opt.coming_back.store(reason == BYE_AGAIN, Ordering::Relaxed);
                let (key, retry) = bye_key(&reason);
                break if key.is_empty() { End::Stopped } else { End::err(key, reason, retry) };
            }
            Ok(Some(Ctrl::Ping { t })) => {
                let _ = send(&sec.writer, &Ctrl::Pong { t });
            }
            Ok(_) => {}
            Err(e) => break End::net(e),
        }
        // watchdog: capture/encoder
        if capture.as_ref().is_some_and(|c| c.is_finished()) {
            let r = capture.take().map(|c| c.join()).unwrap_or(Ok(Ok(())));
            let (key, detail) = match r {
                Ok(Ok(())) => ("errCapture", t("yakalama durdu", "capturing stopped").to_string()),
                Ok(Err((k, d))) => (k, d),
                Err(_) => ("errUnknown", t("yakalama iş parçacığı çöktü", "the capture thread crashed").to_string()),
            };
            if shared.stop.load(Ordering::Relaxed) {
                break End::Stopped;
            }
            let now = now_us();
            restarts.retain(|t| now - *t < 30_000_000);
            if restarts.len() >= 3 || SIZE_CHANGED.iter().any(|s| detail.contains(s)) {
                // a different size needs a new offer: end with retry, the app reconnects at once
                break End::err(key, detail, true);
            }
            restarts.push_back(now);
            shared.skip_until_key.store(true, Ordering::Relaxed);
            match spawn_capture(None) {
                Ok(h) => {
                    capture = Some(h);
                    shared.capture_reopened.store(true, Ordering::Relaxed);
                }
                Err(e) => break End::err("errUnknown", e.to_string(), true),
            }
        }
        if sender.is_finished() {
            break End::err("errNetwork", t("gönderim durdu", "sending stopped"), true);
        }
        if feedback.is_finished() {
            break End::err("errNetwork", t("geri bildirim durdu", "the feedback from the receiver stopped"), true);
        }
        let now = now_us();
        let paused = shared.paused.load(Ordering::Relaxed);
        if !paused && now.saturating_sub(shared.hb_capture.load(Ordering::Relaxed)) > 6_000_000 {
            // a driver call that never returns: the thread cannot be killed; end the session (it is detached)
            break End::err("errEncoder", t("kodlayıcı yanıt vermiyor", "the encoder does not respond"), true);
        }
        let quiet = now.saturating_sub(shared.last_peer_us.load(Ordering::Relaxed));
        // paused (the picture is closed over there): a longer Wi-Fi stall is waited out, see `PAUSED_QUIET_US`
        if quiet > crate::session::quiet_limit_us(paused) {
            let s = quiet / 1_000_000;
            break End::err("errTimeout", tf!("alıcıdan {s} saniyedir paket gelmiyor", "no packets from the receiver for {s} seconds"), true);
        }
        // the receiver went quiet (it answers several times a second): its held keys and buttons go up now, not
        // when the session finally ends
        if quiet > INPUT_QUIET_US {
            if let Some(i) = injector.as_mut().filter(|i| i.holding()) {
                i.release_all();
            }
        }
        // the shared monitor moved, or the desktop around it changed: the capture (the pointer's position) and control
        // (where a click lands) go by the new place at once
        if follows && now >= last_place + PLACE_EVERY_US {
            last_place = now;
            let d = duo_media::input::virtual_desktop();
            let same = place.as_ref().is_some_and(|(at, m)| duo_media::monitors::place_of(&m.gdi_name) == *at);
            if shared.capture_reopened.swap(false, Ordering::Relaxed) || d != desktop || !same {
                desktop = d;
                match name_and_place() {
                    Some(p) => {
                        let at = Some(pack_place((p.1.x, p.1.y)));
                        if at == Some(shared.opened_at.load(Ordering::Relaxed)) {
                            asked_place = None;
                        } else if at != asked_place {
                            asked_place = at;
                            shared.moved.store(true, Ordering::Relaxed);
                        }
                        // (with an input log, the tests', the whole picture is the area)
                        if let Some(i) = injector.as_mut().filter(|_| opt.input_log.is_none()) {
                            i.set_area((p.1.x, p.1.y, p.1.width, p.1.height));
                        }
                        place = Some(p);
                    }
                    // not there just now (the capture says so itself when it stays away): asked again in a second
                    None => {
                        place = None;
                        last_place = now + 9 * PLACE_EVERY_US;
                    }
                }
            }
        }
        if now - last_tick >= 1_000_000 {
            let dt = (now - last_tick) as f64 / 1e6;
            last_tick = now;
            let bytes = io.sent_bytes.load(Ordering::Relaxed);
            let ss = send_stats.lock().map(|s| *s).unwrap_or_default();
            let acc = shared
                .reports
                .lock()
                .map(|mut r| {
                    let keep = r.recovered_total;
                    std::mem::replace(&mut *r, ReportAcc { recovered_total: keep, ..Default::default() })
                })
                .unwrap_or_default();
            // "Pilde Tasarruf": this PC's battery low (or Windows' battery saver on), or the receiver's -> 30 frames per
            // second and a moderate bitrate
            let local = battery.update(battery_saver, duo_media::sched::power_reading());
            let remote_cap = duo_core::power::remote_cap(remote.save_power, remote.power_fps, remote.power_mbps, remote.power_reason);
            let cap = duo_core::power::combine(local, remote_cap);
            let saving = power_saving(cap.is_some_and(|c| c.1), cap.is_some_and(|c| !c.1));
            shared.power_mbps.store(cap.map_or(0, |c| c.0.mbps), Ordering::Relaxed);
            shared.power_cap.store(cap.map_or(0, |c| c.0.fps), Ordering::Relaxed);
            // the stream's size, when a bad link lowered it (the card says so)
            let now_size = shared.size();
            let reduced = if now_size != (w, h) { now_size } else { (0, 0) };
            st.update_session(|s| {
                s.power_saving = saving.into();
                s.power_fps = cap.map_or(0, |c| c.0.fps);
                s.power_reason = cap.map_or("", |c| c.0.reason.word()).into();
                (s.reduced_width, s.reduced_height) = reduced;
            });
            let d = shared.decision();
            // the receiver's average over the last second (the parts below add up to it); with a still picture the
            // reports' number, which is the last single picture's and jumps about
            let lat = if remote.latency_ms > 0.0 { remote.latency_ms as f64 } else { acc.latency_us as f64 / 1000.0 };
            // this side's half of the delay, for the receiver's card and overlay; its half came with its statistics
            let (en, eu) = (shared.enc_n.swap(0, Ordering::Relaxed), shared.enc_us.swap(0, Ordering::Relaxed));
            let encode_ms = if en > 0 { eu as f64 / en as f64 / 1000.0 } else { 0.0 };
            let _ = send(&sec.writer, &Ctrl::Stats(RemoteStats { encode_ms: encode_ms as f32, ..Default::default() }));
            let stages = Stages::new(encode_ms, remote.arrive_ms as f64, remote.unpack_ms as f64, remote.show_ms as f64);
            let late = std::mem::take(&mut remote.late) as u64;
            // files give way to the picture: the round trip and the video's loss steer their rate
            if let Some(x) = &xfer {
                let loss = if acc.expected > 0 { 100.0 * (1.0 - acc.received as f64 / acc.expected as f64).max(0.0) } else { 0.0 };
                x.link(!paused, shared.srtt_us(), loss);
            }
            st.push_second(
                now,
                &LinkSecond {
                    rtt_ms: shared.srtt_us() as f64 / 1000.0,
                    jitter_ms: acc.jitter_us as f64 / 1000.0,
                    loss_pct: if acc.expected > 0 { 100.0 * (1.0 - acc.received as f64 / acc.expected as f64).max(0.0) } else { 0.0 },
                    residual_loss_pct: if acc.frames_done + acc.frames_lost > 0 {
                        100.0 * acc.frames_lost as f64 / (acc.frames_done + acc.frames_lost) as f64
                    } else {
                        0.0
                    },
                    bitrate_mbps: (bytes - prev_bytes) as f64 * 8.0 / dt / 1e6,
                    target_mbps: d.bitrate as f64 / 1e6,
                    fps: if paused { 0.0 } else { (ss.frames - prev_send.frames) as f64 / dt },
                    target_fps: d.fps as f64,
                    latency_ms: lat,
                    fec_pct: d.fec_ratio as f64 * 100.0,
                    recovered: acc.recovered_total,
                    retransmits: ss.retransmits,
                    keyframes: ss.keyframes,
                    starved: d.starved,
                    stages,
                    late,
                },
            );
            prev_bytes = bytes;
            prev_send = ss;
        }
    };

    // ------------------------------------------------------------------ teardown
    // first: anything held from the other side goes up now (closing the channel and joining threads takes seconds)
    if let Some(mut i) = injector.take() {
        i.release_all();
    }
    shared.stop.store(true, Ordering::Relaxed);
    audio_ctl.stop.store(true, Ordering::Relaxed);
    st.finish_session("sender", end.key());
    drop(clip);
    // a transfer on its way ends with the session (the other side is told while the connection is still there)
    drop(xfer);
    match &end {
        End::Stopped if peer_caps.comes_back && opt.coming_back.load(Ordering::Relaxed) => bye(&sec, BYE_AGAIN),
        End::Stopped => bye(&sec, "stopped"),
        End::Error { key, .. } if *key == "errTimeout" => bye(&sec, "timeout"),
        _ => {}
    }
    crate::channel::close_gracefully(&mut sec);
    join_bounded(capture, 3_000);
    join_bounded(Some(sender), 2_000);
    join_bounded(Some(feedback), 2_000);
    join_bounded(Some(shapes), 1_000);
    join_bounded(audio, 1_000);
    Ok(end)
}

/// Sends each new pointer shape as soon as the capture thread finds it; the next position packet names it.
fn shape_thread(sh: Arc<Shared>, writer: crate::channel::SharedWriter, rx: mpsc::Receiver<PointerShape>) {
    let mut id = 0u32;
    while !sh.stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(s) => {
                id = id.wrapping_add(1).max(1);
                let _ = send(&writer, &Ctrl::CursorShape(shape_message(id, fit_pointer(s))));
                sh.shape_id.store(id as u64, Ordering::Relaxed);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// The largest pointer that is sent as is (256 × 256: the biggest Windows makes at its largest pointer size on
/// a 100 % screen). Bigger ones (high DPI × accessibility size) are halved until they fit: as base64 JSON a
/// 512 × 512 shape with an invert mask is ~1.7 MB, more than a control message may be, and the session would end
/// on it and on every reconnect.
pub(crate) const MAX_POINTER_PIXELS: u32 = 256 * 256;

/// Halves a pointer shape (nearest pixel, hot spot halved too) until it has at most `MAX_POINTER_PIXELS`.
pub(crate) fn fit_pointer(mut s: PointerShape) -> PointerShape {
    while s.width * s.height > MAX_POINTER_PIXELS && s.width > 1 && s.height > 1 {
        let (w, h) = (s.width as usize, s.height as usize);
        let (nw, nh) = (w / 2, h / 2);
        let mut bgra = vec![0u8; nw * nh * 4];
        let mut invert = if s.invert.is_empty() { vec![] } else { vec![0u8; nw * nh] };
        for y in 0..nh {
            for x in 0..nw {
                let (sx, sy) = (x * 2, y * 2);
                let (o, i) = ((y * nw + x) * 4, (sy * w + sx) * 4);
                bgra[o..o + 4].copy_from_slice(&s.bgra[i..i + 4]);
                if !invert.is_empty() {
                    invert[y * nw + x] = s.invert[sy * w + sx];
                }
            }
        }
        s = PointerShape { width: nw as u32, height: nh as u32, hot_x: s.hot_x / 2, hot_y: s.hot_y / 2, bgra, invert };
    }
    s
}

fn shape_message(id: u32, s: PointerShape) -> CursorShape {
    let b64 = base64::engine::general_purpose::STANDARD;
    CursorShape {
        id,
        width: s.width,
        height: s.height,
        hot_x: s.hot_x,
        hot_y: s.hot_y,
        bgra: b64.encode(&s.bgra),
        invert_mask: if s.invert.is_empty() { String::new() } else { b64.encode(&s.invert) },
    }
}

/// The detail that ends a session for a new offer (Turkish, English: the language may change meanwhile).
const SIZE_CHANGED: [&str; 2] = ["ekran boyutu değişti", "screen size changed"];

fn size_changed() -> &'static str {
    t(SIZE_CHANGED[0], SIZE_CHANGED[1])
}

/// A key nobody uses: stands in for a media opener that was handed to a thread.
pub(crate) fn dummy_key() -> ring::aead::LessSafeKey {
    ring::aead::LessSafeKey::new(ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, &[0u8; 32]).expect("32-byte key"))
}

/// Joins a thread if it ends within `ms`; otherwise leaves it detached (a stuck driver call must not hang the app).
pub(crate) fn join_bounded<T>(h: Option<JoinHandle<T>>, ms: u64) {
    let Some(h) = h else { return };
    let t_end = now_us() + ms * 1000;
    while !h.is_finished() && now_us() < t_end {
        std::thread::sleep(Duration::from_millis(5));
    }
    if h.is_finished() {
        let _ = h.join();
    }
}

/// Runs a thread body; a panic becomes an error instead of tearing the app down.
pub(crate) fn catch(f: impl FnOnce() -> ThreadResult) -> ThreadResult {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            let msg = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
            Err(("errUnknown", tf!("iç hata: {msg}", "internal error: {msg}")))
        }
    }
}

/// A back-to-back train of 64 full-size packets; the receiver measures how fast it drained.
/// The session ended while it was being set up: a setting changed on the receiver in that moment brings it back at once
/// too (`SenderOptions::coming_back`).
fn heard(sec: &Secured, opt: &SenderOptions, e: End) -> End {
    if sec.again {
        opt.coming_back.store(true, Ordering::Relaxed);
    }
    e
}

fn run_probe(io: &MediaIo, sec: &mut Secured, ctx: &Ctx) -> Result<ProbeAnalysis, End> {
    const COUNT: u16 = 64;
    for i in 0..COUNT {
        let m = Media::Probe { train: 1, idx: i, count: COUNT, t: now_us() };
        let _ = io.send(&m.encode(MAX_MEDIA_PACKET - duo_core::crypto::MEDIA_OVERHEAD));
    }
    let r = wait_for(sec, ctx, Duration::from_millis(1500), |m| if let Ctrl::ProbeResult(p) = m { Some(*p) } else { None }, |_| {});
    Ok(match r {
        Ok(p) => ProbeAnalysis { sent: p.sent, received: p.received, capacity_bps: p.capacity_bps, jitter_us: p.jitter_us },
        // no answer: start low and let the controller climb
        Err(End::Error { key: "errTimeout", .. }) => analyze_probe(COUNT as u32, &[]),
        Err(e) => return Err(e),
    })
}

/// Pointer position updates: sent at once on change, again 20 ms and 100 ms later (a lost packet must not leave the
/// pointer in the wrong place), and once a second anyway.
struct CursorTx {
    seq: u32,
    last: Option<PointerPos>,
    changed_at: u64,
    resends: u8,
    last_sent: u64,
    /// The shape id last sent with a position: a new shape is announced even when the pointer does not move.
    shape: u32,
}

impl CursorTx {
    fn update(&mut self, p: PointerPos, io: &MediaIo, shape_id: u32) {
        if self.last != Some(p) || self.shape != shape_id {
            self.last = Some(p);
            self.changed_at = now_us();
            self.resends = 0;
            self.send(io, shape_id);
        }
    }

    fn tick(&mut self, io: &MediaIo, shape_id: u32) {
        if shape_id != self.shape && self.last.is_some() {
            self.changed_at = now_us();
            self.resends = 0;
            self.send(io, shape_id);
            return;
        }
        let now = now_us();
        let since = now.saturating_sub(self.changed_at);
        let due = (self.resends == 0 && since >= 20_000) || (self.resends == 1 && since >= 100_000) || now.saturating_sub(self.last_sent) >= 1_000_000;
        if due && self.last.is_some() {
            self.resends = self.resends.saturating_add(1);
            self.send(io, shape_id);
        }
    }

    fn send(&mut self, io: &MediaIo, shape_id: u32) {
        let Some(p) = self.last else { return };
        self.seq = self.seq.wrapping_add(1);
        self.last_sent = now_us();
        self.shape = shape_id;
        let _ = io.send_media(&Media::Cursor(CursorPos { seq: self.seq, x: p.x, y: p.y, visible: p.visible, shape_id }));
    }
}

#[allow(clippy::too_many_arguments)]
fn capture_thread(
    sh: Arc<Shared>,
    spec: SourceSpec,
    pre: Option<(Arc<Gfx>, Source)>,
    cfg: EncoderConfig,
    expect: (u32, u32),
    out_tx: mpsc::Sender<StageOut>,
    shape_tx: mpsc::Sender<PointerShape>,
    io: Arc<MediaIo>,
) -> ThreadResult {
    duo_media::com_init();
    let mut high = sh.high.load(Ordering::Relaxed);
    let mut _mm = if high { MmcssGuard::join("Capture") } else { None };
    let (g, mut src) = match pre {
        Some(x) => x,
        None => open_source(&spec).map_err(|e| ("errCapture", format!("{e:#}")))?,
    };
    if src.size() != expect {
        return Err(("errCapture", format!("{}: {}x{}", size_changed(), src.size().0, src.size().1)));
    }
    if let Source::Dup(cap, id) = &src {
        sh.opened_at.store(pack_place(cap.at), Ordering::Relaxed);
        if let Ok(mut i) = sh.open_id.lock() {
            i.clone_from(id);
        }
    }
    // the size the rate controller wants now (a capture opened again keeps a lowered size)
    let d0 = sh.decision();
    let mut size = if d0.width > 0 && d0.height > 0 { (d0.width, d0.height) } else { (cfg.width, cfg.height) };
    let mut stage = open_stage(&g, expect, &cfg, size).map_err(|e| ("errEncoder", format!("{e:#}")))?;
    hand_over(&mut stage, size, &out_tx).map_err(|e| ("errEncoder", format!("{e:#}")))?;
    sh.set_size(size);
    // a new size opens on a thread of its own (an encoder takes ~0.2 s to open) while this one keeps encoding
    let mut want = size;
    let mut opening: Option<Opening> = None;
    // a size the GPU refused: no more tries (the rate controller is told and stops asking)
    let mut refused = false;
    sh.force_key.store(true, Ordering::Relaxed);
    let sleeper = PreciseSleeper::new();
    let mut cursor = CursorTx { seq: 0, last: None, changed_at: 0, resends: 2, last_sent: 0, shape: 0 };
    let mut synth_shape_sent = false;
    let mut cur_ver = u64::MAX;
    let mut interval = 1_000_000 / cfg.fps.max(1) as u64;
    // `next_due` advances by whole frame intervals, so the work between frames does not slow the rate down
    let (mut dirty, mut t_img, mut settle, mut next_due) = (true, now_us(), 0u32, now_us());
    // a new duplication holds an empty (black) picture until Windows hands over its first image: the first keyframe
    // waits for it, so the other side never opens on black (`FIRST_IMAGE_WAIT_US`: only while this PC's screen is
    // not drawn at all, e.g. turned off, does it go out without one)
    let mut t_open = now_us();
    while !sh.stop.load(Ordering::Relaxed) {
        sh.hb_capture.store(now_us(), Ordering::Relaxed);
        let h = sh.high.load(Ordering::Relaxed);
        if h != high {
            high = h;
            // (the old one goes first)
            _mm = None;
            if high {
                _mm = MmcssGuard::join("Capture");
            }
        }
        if sh.paused.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
            dirty = true;
            continue;
        }
        let v = sh.decision_ver.load(Ordering::Relaxed);
        if v != cur_ver {
            cur_ver = v;
            let d = sh.decision();
            if d.width > 0 && d.height > 0 {
                want = (d.width, d.height);
            }
            stage.enc.set_rate(d.bitrate, d.fps);
            interval = 1_000_000 / d.fps.max(1) as u64;
        }
        // a bad link lowered the size (or room brought it back): the new encoder takes over once it runs; until then
        // (and for good if the GPU refuses the size) the old one goes on, so the picture never stops for it
        if opening.as_ref().is_some_and(|o| o.1.is_finished()) {
            if let Some((at, h)) = opening.take() {
                match h.join() {
                    Ok(Ok(mut st)) if at == want => {
                        if hand_over(&mut st, at, &out_tx).is_ok() {
                            let old = std::mem::replace(&mut stage, st);
                            drop(old);
                            size = at;
                            sh.set_size(size);
                            sh.force_key.store(true, Ordering::Relaxed);
                            // the new encoder gets the rate now; the next frame goes out at once
                            cur_ver = u64::MAX;
                            dirty = true;
                        } else {
                            refused = true;
                        }
                    }
                    // meanwhile the controller changed its mind: opened again below for the size it wants now
                    Ok(Ok(_)) => {}
                    _ => refused = true,
                }
                if refused {
                    sh.resize_failed.store(true, Ordering::Relaxed);
                }
            }
            continue;
        }
        if want != size && opening.is_none() && !refused {
            let (g2, c) = (g.clone(), EncoderConfig { bitrate: sh.decision().bitrate, ..cfg });
            let spawned = std::thread::Builder::new().name("duo-encoder-open".into()).spawn(move || {
                duo_media::com_init();
                open_stage(&g2, expect, &c, want)
            });
            match spawned {
                Ok(h) => opening = Some((want, h)),
                Err(_) => {
                    refused = true;
                    sh.resize_failed.store(true, Ordering::Relaxed);
                }
            }
        }
        let now = now_us();
        let pending = dirty || settle > 0 || sh.force_key.load(Ordering::Relaxed);
        // waiting for the first image: Windows wakes the call as soon as it is there (no busy loop meanwhile)
        let first = matches!(&src, Source::Dup(cap, _) if cap.images == 0);
        let wait_ms = if pending && !first { (next_due.saturating_sub(now) / 1000).min(16) as u32 } else { 16 };
        match &mut src {
            Source::Dup(cap, id) => match if sh.moved.swap(false, Ordering::Relaxed) { Err(CaptureError::AccessLost) } else { cap.acquire(wait_ms) } {
                Ok(c) => {
                    if c.new_image {
                        dirty = true;
                        t_img = now_us();
                    }
                    if let Some(s) = c.shape {
                        let _ = shape_tx.send(s);
                    }
                    if let Some(p) = c.pointer {
                        cursor.update(p, &io, sh.shape_id.load(Ordering::Relaxed) as u32);
                    }
                }
                Err(CaptureError::AccessLost) => {
                    // mode change, full-screen app, desktop switch, the monitor moved: open the duplication again, on the
                    // monitor as it stands now
                    let mut tries = 0;
                    loop {
                        std::thread::sleep(Duration::from_millis(100));
                        sh.hb_capture.store(now_us(), Ordering::Relaxed);
                        if sh.stop.load(Ordering::Relaxed) {
                            return Ok(());
                        }
                        sh.moved.store(false, Ordering::Relaxed);
                        let list = duo_media::monitors::list_monitors();
                        // (this very monitor: while a mirrored one is away for a moment, the primary one is not shown
                        // instead; if it stays away, the watchdog decides anew what is shared)
                        let again = list
                            .iter()
                            .find(|m| m.id == *id)
                            .ok_or_else(|| anyhow::anyhow!(t("paylaşılacak ekran bulunamadı", "no screen to share was found")))
                            .and_then(|m| cap.reopen(&g, &m.gdi_name));
                        match again {
                            Ok(()) => {
                                if (cap.width, cap.height) != expect {
                                    return Err(("errCapture", format!("{}: {}x{}", size_changed(), cap.width, cap.height)));
                                }
                                sh.opened_at.store(pack_place(cap.at), Ordering::Relaxed);
                                sh.capture_reopened.store(true, Ordering::Relaxed);
                                dirty = true;
                                t_open = now_us();
                                break;
                            }
                            Err(e) => {
                                tries += 1;
                                if tries > 50 {
                                    return Err(("errCapture", format!("{e:#}")));
                                }
                            }
                        }
                    }
                }
                Err(CaptureError::Unavailable) => {
                    // secure desktop (UAC prompt, lock screen): keep the last picture and wait
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(CaptureError::Failed(e)) => return Err(("errCapture", format!("{e:#}"))),
            },
            Source::Synth(s) => {
                if now < next_due {
                    sleeper.sleep_until(next_due);
                }
                s.produce().map_err(|e| ("errCapture", format!("{e:#}")))?;
                dirty = true;
                t_img = now_us();
                if !synth_shape_sent {
                    let _ = shape_tx.send(arrow_pointer());
                    synth_shape_sent = true;
                }
                cursor.update(pointer_at(t_img, s.w, s.h), &io, sh.shape_id.load(Ordering::Relaxed) as u32);
            }
        }
        cursor.tick(&io, sh.shape_id.load(Ordering::Relaxed) as u32);
        if stage.enc.take_overflow() {
            // frames were dropped between the encoder and the network: the next ones would reference them
            sh.skip_until_key.store(true, Ordering::Relaxed);
            sh.force_key.store(true, Ordering::Relaxed);
        }
        let now = now_us();
        let want_key = sh.force_key.load(Ordering::Relaxed);
        let no_image_yet = matches!(&src, Source::Dup(cap, _) if cap.images == 0) && now.saturating_sub(t_open) < FIRST_IMAGE_WAIT_US;
        if (dirty || settle > 0 || want_key) && now >= next_due && !no_image_yet {
            let key = sh.force_key.swap(false, Ordering::Relaxed);
            let t_cap = if dirty { t_img } else { now };
            stage.submit(&src.tex(), t_cap, key).map_err(|e| ("errEncoder", format!("{e:#}")))?;
            // after the picture stops changing, a few more frames of the same image sharpen it
            settle = if dirty { 3 } else { settle.saturating_sub(1) };
            dirty = false;
            next_due += interval;
            if next_due + interval < now {
                // far behind (a stall): start counting from now instead of catching up with a burst
                next_due = now + interval;
            }
        } else if !(dirty || settle > 0 || want_key) && next_due < now {
            // idle: the next change may go out at once
            next_due = now;
        }
        if let Some(e) = stage.enc.error() {
            return Err(("errEncoder", e));
        }
    }
    Ok(())
}

/// Tests only: the next this many openings of a graphics card's encoder in a session fail, so the fallback to the
/// software encoder can be tested with the real service (the start-up probe is not affected).
#[doc(hidden)]
pub static TEST_FAIL_HARDWARE_OPENS: AtomicU32 = AtomicU32::new(0);

/// A new encoder for `size` (the captured picture is `src`).
fn open_stage(g: &Arc<Gfx>, src: (u32, u32), cfg: &EncoderConfig, size: (u32, u32)) -> anyhow::Result<EncodeStage> {
    if !cfg.software && TEST_FAIL_HARDWARE_OPENS.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).is_ok() {
        anyhow::bail!("test: the graphics card's encoder does not open");
    }
    EncodeStage::new(g.clone(), src.0, src.1, &EncoderConfig { width: size.0, height: size.1, ..*cfg })
}

/// The send thread takes the encoder's frames from now on (and sends them with their size).
fn hand_over(stage: &mut EncodeStage, size: (u32, u32), out_tx: &mpsc::Sender<StageOut>) -> anyhow::Result<()> {
    let rx = stage.enc.take_output().ok_or_else(|| anyhow::anyhow!(t("kodlayıcı çıkışı yok", "the encoder has no output")))?;
    let _ = out_tx.send((rx, size.0, size.1));
    Ok(())
}

fn send_thread(sh: Arc<Shared>, st: Arc<Status>, mut vs: VideoSender, rx_rx: Receiver<StageOut>, codec: Codec, pace: f32) -> ThreadResult {
    let _mm = MmcssGuard::join("Games");
    // the frames of the newest encoder, and their size (the shards carry it; the receiver follows a change)
    let mut cur: Option<Receiver<EncodedFrame>> = None;
    let (mut w, mut h) = (0u32, 0u32);
    let mut first_out = false;
    while !sh.stop.load(Ordering::Relaxed) {
        sh.hb_send.store(now_us(), Ordering::Relaxed);
        while let Ok((r, rw, rh)) = rx_rx.try_recv() {
            cur = Some(r);
            (w, h) = (rw, rh);
        }
        let Some(r) = &cur else {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        };
        match r.recv_timeout(Duration::from_millis(20)) {
            Ok(f) => {
                if sh.skip_until_key.load(Ordering::Relaxed) {
                    if !f.key {
                        continue;
                    }
                    sh.skip_until_key.store(false, Ordering::Relaxed);
                }
                let d = sh.decision();
                vs.set_rate(pace_rate_bps(d.bitrate, d.fps, pace, 8_000_000, 2_000_000_000));
                let t_cap = (f.sample_time / 10).max(0) as u64;
                sh.enc_us.fetch_add(now_us().saturating_sub(t_cap), Ordering::Relaxed);
                sh.enc_n.fetch_add(1, Ordering::Relaxed);
                // a keyframe is what everything after it needs (and what a lossy link asked for): more parity
                let fec = if f.key && d.fec_ratio > 0.0 { (d.fec_ratio * 1.5).clamp(0.25, 0.6) } else { d.fec_ratio };
                vs.send_frame(&f.data, f.key, t_cap, codec, w, h, fec).map_err(|e| ("errNetwork", format!("{e:#}")))?;
                if !first_out {
                    // the encoder works: the fallback to software counts this session only if it streamed long
                    first_out = true;
                    let at = now_us();
                    st.update_session(|s| s.first_frame_us = at);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => cur = None,
        }
    }
    Ok(())
}

fn feedback_thread(
    sh: Arc<Shared>,
    io: Arc<MediaIo>,
    opener: duo_core::crypto::MediaOpener,
    rt: Retransmitter,
    rc: RateController,
    force: Option<Arc<AtomicU32>>,
) -> ThreadResult {
    // retransmissions are paced (they wait their turn behind the frames): on a thread of their own, so pongs,
    // reports and key requests are never held up behind them (an RTT measured late would look like congestion)
    let (nack_tx, nack_rx) = std::sync::mpsc::channel::<duo_core::proto::Nack>();
    std::thread::scope(|scope| {
        let retx = std::thread::Builder::new().name("duo-retx".into()).spawn_scoped(scope, move || {
            let _mm = MmcssGuard::join("Games");
            while let Ok(n) = nack_rx.recv() {
                rt.on_nack(&n);
            }
        });
        let r = feedback_loop(&sh, &io, opener, &nack_tx, rc, force);
        drop(nack_tx);
        if let Ok(h) = retx {
            let _ = h.join();
        }
        r
    })
}

fn feedback_loop(
    sh: &Shared,
    io: &MediaIo,
    mut opener: duo_core::crypto::MediaOpener,
    nack_tx: &std::sync::mpsc::Sender<duo_core::proto::Nack>,
    mut rc: RateController,
    force: Option<Arc<AtomicU32>>,
) -> ThreadResult {
    let mut buf = vec![0u8; 2048];
    let (mut ping_seq, mut last_ping) = (0u32, 0u64);
    let mut applied_cap = (0u32, 0u32);
    let mut forced = 0u32;
    while !sh.stop.load(Ordering::Relaxed) {
        if sh.resize_failed.swap(false, Ordering::Relaxed) {
            rc.resize_failed(sh.size());
            sh.set_decision(rc.decision(now_us()));
        }
        if sh.limits_changed.swap(false, Ordering::Relaxed) {
            let (max_bps, fec) = sh.limits.lock().map(|l| *l).unwrap_or_else(|e| *e.into_inner());
            rc.set_user_limits(max_bps, fec);
            sh.set_decision(rc.decision(now_us()));
        }
        if let Some(f) = force.as_ref().map(|f| f.load(Ordering::Relaxed)).filter(|f| *f != forced) {
            forced = f;
            rc.force_level(f.checked_sub(1).map(|l| l as usize));
            sh.set_decision(rc.decision(now_us()));
        }
        if let Recv::Packet { media, .. } = io.recv(&mut buf, &mut opener) {
            let now = now_us();
            sh.last_peer_us.store(now, Ordering::Relaxed);
            match media {
                Media::Pong { t_echo, t_peer, .. } => {
                    if t_echo <= now {
                        if let Ok(mut r) = sh.rtt.lock() {
                            r.add(now, now - t_echo);
                        }
                        if let Ok(mut c) = sh.clock.lock() {
                            c.add(t_echo, t_peer, now);
                        }
                    }
                }
                Media::Ping { seq, t } => {
                    let _ = io.send_media(&Media::Pong { seq, t_echo: t, t_peer: now_us() });
                }
                Media::Nack(n) => {
                    let _ = nack_tx.send(n);
                }
                Media::KeyRequest { .. } => {
                    sh.force_key.store(true, Ordering::Relaxed);
                    sh.key_requests.fetch_add(1, Ordering::Relaxed);
                }
                Media::Report(r) => {
                    let cap = (sh.power_cap.load(Ordering::Relaxed), sh.power_mbps.load(Ordering::Relaxed));
                    if cap != applied_cap {
                        applied_cap = cap;
                        rc.set_power_cap((cap.0 > 0).then_some((cap.0, cap.1.saturating_mul(1_000_000))));
                    }
                    on_report(sh, &mut rc, &r, now)
                }
                _ => {}
            }
        }
        let now = now_us();
        if now - last_ping >= 50_000 {
            last_ping = now;
            ping_seq = ping_seq.wrapping_add(1);
            let _ = io.send_media(&Media::Ping { seq: ping_seq, t: now });
        }
    }
    Ok(())
}

fn on_report(sh: &Shared, rc: &mut RateController, r: &Report, now: u64) {
    let interval = r.interval_us.max(1);
    let fb = Feedback {
        interval_us: interval,
        loss_frac: if r.pkts_expected > 0 { (1.0 - r.pkts_received as f64 / r.pkts_expected as f64).clamp(0.0, 1.0) } else { 0.0 },
        frames_lost: r.frames_lost as u32,
        queue_us: r.queue_us,
        jitter_us: r.jitter_us,
        recv_bps: r.bytes_received as u64 * 8 * 1_000_000 / interval as u64,
        rtt_us: sh.srtt_us(),
    };
    // while paused there is no video: the controller must not read silence as a collapse
    if !sh.paused.load(Ordering::Relaxed) {
        let d = rc.on_feedback(&fb, now);
        sh.set_decision(d);
    }
    if let Ok(mut a) = sh.reports.lock() {
        a.expected += r.pkts_expected as u64;
        a.received += r.pkts_received as u64;
        a.bytes += r.bytes_received as u64;
        a.frames_done += r.frames_done as u64;
        a.frames_lost += r.frames_lost as u64;
        a.jitter_us = r.jitter_us;
        a.queue_us = r.queue_us;
        if r.latency_us > 0 {
            a.latency_us = r.latency_us;
        }
        a.shown_fps = r.shown_fps_x10 as f64 / 10.0;
        a.recovered_total += r.frames_fec as u64 + r.frames_retx as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use duo_core::proto::MAX_CTRL_FRAME;

    fn shape(w: u32, h: u32, invert: bool) -> PointerShape {
        let px = (w * h) as usize;
        PointerShape {
            width: w,
            height: h,
            hot_x: w / 4,
            hot_y: h / 3,
            bgra: (0..px * 4).map(|i| (i % 251) as u8).collect(),
            invert: if invert { vec![255; px] } else { vec![] },
        }
    }

    #[test]
    fn power_saving_reasons() {
        assert_eq!(power_saving(false, false), "");
        assert_eq!(power_saving(true, false), "local");
        assert_eq!(power_saving(false, true), "remote");
        assert_eq!(power_saving(true, true), "local", "this PC's own battery is named first");
    }

    #[test]
    fn every_pointer_fits_in_one_control_message() {
        // the largest DXGI hands out (512 × 512) with an invert mask: halved once, and the message fits
        let big = fit_pointer(shape(512, 512, true));
        assert_eq!((big.width, big.height, big.hot_x, big.hot_y), (256, 256, 64, 85));
        assert_eq!(big.bgra.len(), 256 * 256 * 4);
        assert_eq!(big.invert.len(), 256 * 256);
        let json = serde_json::to_vec(&Ctrl::CursorShape(shape_message(1, big))).unwrap();
        assert!(json.len() < MAX_CTRL_FRAME - 1024, "{} bytes", json.len());
        // the usual sizes stay as they are, pixel for pixel
        let s = shape(48, 48, false);
        let kept = fit_pointer(s.clone());
        assert_eq!((kept.width, kept.height, kept.hot_x, kept.hot_y), (48, 48, 12, 16));
        assert_eq!(kept.bgra, s.bgra);
        // odd and lopsided ones too
        let odd = fit_pointer(shape(511, 300, false));
        assert!(odd.width * odd.height <= MAX_POINTER_PIXELS);
        assert_eq!(odd.bgra.len(), (odd.width * odd.height * 4) as usize);
    }
}
