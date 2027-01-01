//! The receiver's side: a control listener (one session at a time; the same sender may replace its own stale
//! session), then per session: trust, capabilities, the offer, and three threads:
//!
//! - media ("Games" MMCSS): packets -> frames (FEC, NACKs, keyframe requests), pings/pongs, reports, the pointer;
//! - decode ("Playback"): frames -> decoder -> a free picture slot (falls back to the software decoder when the
//!   GPU decoder keeps failing);
//! - present: the full-screen window (or an offscreen target in tests), see `duo_media::present`.
use duo_core::lang::t;
use duo_core::tf;
use std::collections::VecDeque;
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Result;
use base64::Engine as _;
use duo_core::config::{Role, Settings};
use duo_core::crypto::{MediaOpener, PublicKey};
use duo_core::frame::{Assembler, AssemblerConfig, Event};
use duo_core::link::{analyze_probe, ClockOffset, JitterEstimator, LossCounter, QueueDelay, RttEstimator};
use duo_core::stages::Stages;
use duo_core::proto::{
    BYE_AGAIN,
    Codec, CodecSupport, Ctrl, DisplayInfo, InputEvent, Media, Nack, PeerCaps, ProbeResult, RemoteStats, Report, StreamConfig,
    F_PARITY, F_RETX, KEYREQ_DECODER,
};
use duo_media::capture::PointerShape;
use duo_media::clock::now_us;
use duo_media::gfx::Gfx;
use duo_media::present::{self, CursorState, PresentShared, SlotMeta, Target};
use duo_media::sched::{MmcssGuard, TimerResolution};
use duo_media::stages::DecodeStage;

use crate::channel::{handshake_link_responder, handshake_responder, send, Secured, SharedWriter};
use crate::codelink::Link;
use crate::net::{self, LossModel};
use crate::sender::{catch, join_bounded};
use crate::session::{bye, bye_key, establish_trust, wait_for, Ctx, End};
use crate::status::{LinkSecond, Phase};
use crate::transport::{MediaIo, Recv};

/// Where the picture goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresentSpec {
    /// Borderless full-screen window on this monitor ("" = the primary one).
    Window { monitor: String, allow_tearing: bool },
    /// Offscreen texture (tests, the loopback check: nothing is shown on the desktop).
    Offscreen { width: u32, height: u32 },
}

#[derive(Clone)]
pub struct ReceiverOptions {
    pub settings: Settings,
    pub present: PresentSpec,
    pub media_bind: SocketAddr,
    /// Test injection: loss on the video path.
    pub rx_loss: Option<LossModel>,
    /// Test injection: delay variation (0..this many µs, packets reorder) on the video path.
    pub rx_jitter_us: u64,
    /// Tests: mouse / key events sent two seconds into the session as if they came from the window (offscreen
    /// pictures have no window), when the sender allows control.
    pub input_script: Vec<InputEvent>,
    /// Tests: a clipboard in memory instead of this PC's.
    pub clip_board: Option<duo_media::clipboard::SharedBoard>,
    pub decoders: Vec<CodecSupport>,
    pub gpu: String,
    /// Offscreen only: save the last picture as PNG here at the end.
    pub snapshot: Option<String>,
    /// "Dosya Aktarımı": where the app's requests come from and received files go (None: no file transfer).
    pub files: Option<Arc<crate::files::FileHub>>,
    /// Tests: (touch, pen) this PC's screen is said to have (None: what Windows reports).
    pub digitizers: Option<(bool, bool)>,
    /// "Sesi Diğer Bilgisayarda Çal": where the sender's sound goes (tests: memory or nowhere, never the speakers).
    pub audio_out: crate::audio::AudioOut,
    /// The settings as they are now: the ones a running session takes over without starting again ("Pilde Tasarruf").
    /// None: `settings` for the whole session.
    pub live: Option<Arc<dyn Fn() -> Settings + Send + Sync>>,
}

/// How long the last picture of a session that starts again waits for the new one (the new session, once it is
/// there, has its own time limit).
const HOLD_US: u64 = 8_000_000;
/// ... and from the moment the new session has begun.
const HOLD_CONNECTING_US: u64 = 12_000_000;
/// ... and after an attempt that failed: the sender tries again after a second.
const HOLD_RETRY_US: u64 = 4_000_000;
/// The picture standing still this long gets a note saying why.
const HOLD_NOTE_US: u64 = 900_000;

/// The last picture of a session that starts again at once (a changed setting): its window stays open on its last
/// frame until the new session's window opens on its first one, so the screen never goes black in between.
pub(crate) struct HeldPicture {
    shared: Arc<PresentShared>,
    peer: String,
    since: u64,
    until: u64,
}

impl Drop for HeldPicture {
    fn drop(&mut self) {
        self.shared.request_stop();
    }
}

/// The user closed the picture (Esc, or the window's close): remembered across sessions with no time limit, so a
/// session that comes back by itself (a dropped connection, a settings change on either side, "Bağlantıyı Test Et",
/// the virtual display coming on) never opens it again. Only the user here brings it back ("Görüntüyü Yeniden Aç"
/// in the window or the tray, Ctrl+Alt+D), "Oturumu Bitir" or quitting the app forgets it, and so does a share the
/// other computer's user starts on purpose (`StreamConfig::user_started`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenByUser {
    /// The sender whose picture it was.
    pub peer: String,
}

/// Whether a new session with `peer` starts with the picture closed: it was closed for this sender, and the
/// sender's user did not start this share on purpose.
pub fn starts_hidden(memory: Option<&HiddenByUser>, peer: &str, user_started: bool) -> bool {
    !user_started && memory.is_some_and(|m| m.peer == peer)
}

/// Requests from the app to the running session.
#[derive(Default)]
pub struct ReceiverControl {
    /// "Show the picture again" after Esc.
    pub show: AtomicBool,
    /// Tests: close the picture as if Esc was pressed on it (an offscreen picture has no window to press it on).
    pub hide: AtomicBool,
    /// The user's Esc, kept across sessions (see [`HiddenByUser`]). Shared with the app so a role restart keeps it.
    pub hidden_by_user: Arc<Mutex<Option<HiddenByUser>>>,
    /// The user here ended the session: the sender is told so (it does not reconnect by itself).
    pub user_closed: AtomicBool,
    /// A setting changed here that needs a new session: this one ends, the sender comes back at once.
    pub coming_back: AtomicBool,
    pub(crate) held: Arc<Mutex<Option<HeldPicture>>>,
    /// The sender (its id) that is about to come back, until then (see [`ReceiverControl::expects`]).
    pub(crate) expected: Mutex<Option<(String, u64)>>,
    /// The user here ended the session; until then a session that only comes back (a changed setting: it may have been
    /// on its way already) is refused, one the other user starts on purpose is not.
    pub ended_until: AtomicU64,
    /// Present stats of the running session (once a second) or the last one (tests read them).
    pub last_present: Mutex<Option<present::PresentStats>>,
    pub last_counts: Mutex<RxCounts>,
}

impl ReceiverControl {
    /// Keeps the picture of a session that starts again at once on the screen (see [`HeldPicture`]).
    fn hold(&self, shared: Arc<PresentShared>, peer: &str) {
        // (with control from here on, keys go nowhere meanwhile, as they went to the other PC before: an Esc meant for it
        // must not close the picture now; Shift+Esc does, and a held one)
        let control = shared.input_on.load(Ordering::Relaxed);
        shared.set_input(None);
        shared.input_on.store(control, Ordering::Relaxed);
        shared.files_on.store(false, Ordering::Relaxed);
        let now = now_us();
        if let Ok(mut h) = self.held.lock() {
            *h = Some(HeldPicture { shared: shared.clone(), peer: peer.into(), since: now, until: now + HOLD_US });
        }
        let held = self.held.clone();
        let _ = std::thread::Builder::new().name("duo-hold".into()).spawn(move || {
            let mut noted = false;
            loop {
                std::thread::sleep(Duration::from_millis(50));
                let Ok(mut h) = held.lock() else { return };
                let Some(x) = h.as_ref().filter(|x| Arc::ptr_eq(&x.shared, &shared)) else { return };
                let now = now_us();
                if now >= x.until {
                    *h = None;
                    return;
                }
                if !noted && now - x.since >= HOLD_NOTE_US {
                    noted = true;
                    shared.show_hint(vec![t("Ayar uygulanıyor…", "Applying the change…").into()], 60_000);
                }
            }
        });
    }

    /// "Oturumu Bitir": also for the session that is on its way back.
    pub fn end_for_good(&self) {
        self.ended_until.store(now_us() + HOLD_US, Ordering::Relaxed);
        self.let_go();
    }

    /// Between two sessions of one (a changed setting): the sender comes back within seconds.
    pub fn expects(&self) -> bool {
        self.expected.lock().is_ok_and(|e| e.as_ref().is_some_and(|e| now_us() < e.1))
    }

    /// The held picture is let go: the new one is there, or none will come.
    pub fn let_go(&self) {
        if let Ok(mut h) = self.held.lock() {
            *h = None;
        }
    }

    /// A session with `peer` begins (or failed and will be tried again): the held picture waits `us` from now.
    /// False: none is held (another computer's, or none at all).
    fn keep_held(&self, peer: &str, us: u64) -> bool {
        let Ok(mut h) = self.held.lock() else { return false };
        if h.as_ref().is_some_and(|x| x.peer != peer) {
            *h = None;
        }
        match h.as_mut() {
            Some(x) => {
                x.until = now_us() + us;
                true
            }
            None => false,
        }
    }

    /// The user pressed Esc on the held picture.
    fn held_closed(&self) -> bool {
        self.held.lock().is_ok_and(|h| h.as_ref().is_some_and(|x| x.shared.hidden.load(Ordering::Relaxed)))
    }

    /// A picture is held: the next session is about to begin (an update waits for the end of it too).
    pub fn holds(&self) -> bool {
        self.held.lock().is_ok_and(|h| h.is_some())
    }
}

/// Counters of a receiver session (also used by the loopback check).
#[derive(Debug, Clone, Copy, Default)]
pub struct RxCounts {
    pub frames_done: u64,
    pub frames_fec: u64,
    pub frames_retx: u64,
    pub frames_lost: u64,
    pub frames_skipped: u64,
    pub key_requests: u64,
    pub decoded: u64,
    pub decode_errors: u64,
    pub software_fallback: bool,
    pub packets: u64,
    pub dropped_by_test: u64,
    pub retx_shards: u64,
    pub keyframes: u64,
    /// How often the stream changed size mid-session (a sender that lowers it for a bad link).
    pub resizes: u64,
}

struct Job {
    data: Vec<u8>,
    frame_id: u32,
    t_cap: u64,
    /// When its last packet arrived.
    t_arrived: u64,
    key: bool,
    /// The picture's size from the shards (a sender may lower it on a bad link, see `PeerCaps::stream_resize`).
    width: u32,
    height: u32,
}

struct RxShared {
    stop: AtomicBool,
    need_key: AtomicBool,
    last_peer_us: AtomicU64,
    hb_media: AtomicU64,
    clock: Mutex<ClockOffset>,
    rtt: Mutex<RttEstimator>,
    counts: Mutex<RxCounts>,
    /// For the once-a-second UI numbers (reset each time).
    second: Mutex<RxSecond>,
    decode_us: AtomicU64,
    decode_n: AtomicU64,
    hardware: AtomicBool,
    /// The size of the pictures in the stream now (width << 32 | height).
    pic_size: AtomicU64,
    /// Frames waiting for the decode thread.
    queued: std::sync::atomic::AtomicUsize,
}

#[derive(Debug, Clone, Copy, Default)]
struct RxSecond {
    expected: u64,
    received: u64,
    bytes: u64,
    data_shards: u64,
    parity_shards: u64,
    jitter_us: u64,
    frames_done: u64,
    frames_lost: u64,
}

impl RxShared {
    fn srtt(&self) -> u64 {
        self.rtt.lock().map(|r| r.srtt(2_000)).unwrap_or(2_000)
    }
}

type ThreadResult = Result<(), (&'static str, String)>;

/// The running session: who it is with and its stop flag.
/// What the statistics overlay shows (F2 in the full-screen window).
#[derive(Clone, Copy)]
struct OverlayNumbers<'a> {
    codec: &'a str,
    width: u32,
    height: u32,
    fps: f64,
    latency_ms: f64,
    mbps: f64,
    loss_pct: f64,
    rtt_ms: f64,
    stages: Stages,
    decoder: &'a str,
    /// Control from here is on (the keys to leave differ).
    control: bool,
}

/// The overlay's lines in the app's language (numbers rounded like the Link Quality card).
fn overlay_lines(n: &OverlayNumbers, tr: bool) -> Vec<String> {
    let t = |tr_text: &'static str, en_text: &'static str| if tr { tr_text } else { en_text };
    // decimals as the language writes them
    let num = |v: f64| if tr { format!("{v:.1}").replace('.', ",") } else { format!("{v:.1}") };
    let loss = if tr { format!("%{}", num(n.loss_pct)) } else { format!("{}%", num(n.loss_pct)) };
    let mut v = vec![
        format!("{} · {}×{}", n.codec, n.width, n.height),
        format!("{:.0} fps · {} {:.0} ms", n.fps, t("gecikme", "latency"), n.latency_ms),
        format!("{} Mbps · {} {loss} · RTT {} ms", num(n.mbps), t("kayıp", "loss"), num(n.rtt_ms)),
    ];
    // where that delay comes from (both sides measure it since 1.3)
    if n.stages.known {
        let s = n.stages;
        v.push(format!(
            "{} {:.0} + {} {:.0} + {} {:.0} + {} {:.0} ms",
            t("hazırlama", "preparing"),
            s.prepare_ms,
            t("ağ", "network"),
            s.network_ms,
            t("çözme", "decoding"),
            s.decode_ms,
            t("ekran", "screen"),
            s.show_ms
        ));
    }
    v.extend([
        n.decoder.to_string(),
        if n.control {
            t("F2: istatistikleri gizle · Shift+Esc: tam ekrandan çık", "F2: hide the statistics · Shift+Esc: leave full screen").to_string()
        } else {
            t("F2: istatistikleri gizle", "F2: hide the statistics").to_string()
        },
    ]);
    v
}

/// How long the opening note stays.
const HINT_MS: u64 = 6000;

/// The opening note in a session with touch / pen (`touch_pen`) and "Dosya Aktarımı" (`files`): a line for each.
fn opening_hint_with(control: bool, touch_pen: (bool, bool), files: bool, tr: bool) -> Vec<String> {
    let t = |tr_text: &'static str, en_text: &'static str| if tr { tr_text } else { en_text };
    let mut v = opening_hint(control, tr);
    match touch_pen {
        (true, true) => v.push(t("Dokunmatik ekranınız ve kaleminiz de diğer bilgisayarda çalışır", "Your touch screen and pen work on the other computer too").into()),
        (true, false) => v.push(t("Dokunmatik ekranınız da diğer bilgisayarda çalışır", "Your touch screen works on the other computer too").into()),
        (false, true) => v.push(t("Kaleminiz de diğer bilgisayarda çalışır", "Your pen works on the other computer too").into()),
        _ => {}
    }
    if files {
        v.push(t("Dosyaları bu resmin üzerine bırakın: diğer bilgisayara gider", "Drop files on this picture: they go to the other computer").into());
    }
    v
}

/// A size in MB / GB for the overlay ("12,3 MB").
fn size_text(b: u64, tr: bool) -> String {
    let (v, unit) = if b >= 1 << 30 { (b as f64 / (1u64 << 30) as f64, "GB") } else { (b as f64 / (1u64 << 20) as f64, "MB") };
    let s = format!("{v:.1} {unit}");
    if tr {
        s.replace('.', ",")
    } else {
        s
    }
}

/// What a failed transfer's key means, for the overlay (the window's texts are in src/lib/i18n.ts).
fn file_reason(key: &str, tr: bool) -> &'static str {
    let t = |tr_text: &'static str, en_text: &'static str| if tr { tr_text } else { en_text };
    match key {
        "fileErrCancelled" => t("iptal edildi", "cancelled"),
        "fileErrPeerCancelled" => t("diğer bilgisayarda iptal edildi", "cancelled on the other computer"),
        "fileErrIntegrity" => t("dosya bozuk geldi, silindi", "a file arrived damaged and was deleted"),
        "fileErrDisk" => t("diskte yer yok", "not enough disk space"),
        "fileErrTooBig" => t("20 GB'tan büyük", "larger than 20 GB"),
        "fileErrBusy" => t("başka bir aktarım sürüyor", "another transfer is running"),
        "fileErrEnded" => t("oturum bitti", "the session ended"),
        "fileErrRead" => t("dosya okunamadı", "a file could not be read"),
        "fileErrWrite" => t("dosya yazılamadı", "a file could not be written"),
        "fileErrChanged" => t("dosya gönderilirken değişti", "a file changed while it was being sent"),
        "fileErrTooMany" => t("10.000'den fazla dosya", "more than 10,000 files"),
        "fileErrTooDeep" => t("klasörler çok iç içe", "the folders are nested too deeply"),
        "fileErrTimeout" => t("diğer bilgisayar yanıt vermedi", "the other computer stopped answering"),
        "fileErrRejected" | "fileErrPeerOff" => t("diğer bilgisayar dosya almıyor", "the other computer does not take files"),
        "fileErrOff" => t("Dosya Aktarımı kapalı", "File Transfer is off"),
        "fileErrBadName" => t("dosya adı kullanılamadı", "a file name could not be used"),
        _ => t("yapılamadı", "it did not work"),
    }
}

/// The overlay's lines for a transfer on its way.
fn file_progress_lines(p: &crate::status::FileProgress, tr: bool) -> Vec<String> {
    let t = |tr_text: &'static str, en_text: &'static str| if tr { tr_text } else { en_text };
    let more = if p.items > 1 { format!(" (+{})", p.items - 1) } else { String::new() };
    if p.preparing {
        return vec![format!("{} {}{more}", t("Dosyalar hazırlanıyor:", "Preparing files:"), p.name)];
    }
    let pct = if p.total > 0 { (p.bytes as f64 * 100.0 / p.total as f64).floor() as u64 } else { 100 };
    let head = if p.incoming { t("Dosya alınıyor:", "Receiving files:") } else { t("Dosya gönderiliyor:", "Sending files:") };
    let pct = if tr { format!("%{pct}") } else { format!("{pct}%") };
    vec![
        format!("{head} {}{more} · {pct}", p.name),
        format!("{} / {} · {}/{}", size_text(p.bytes, tr), size_text(p.total, tr), size_text(p.rate as u64, tr), t("sn", "s")),
    ]
}

/// The overlay's line when a transfer ended.
fn file_outcome_lines(o: &crate::status::FileOutcome, folder: &str, tr: bool) -> Vec<String> {
    let t = |tr_text: &'static str, en_text: &'static str| if tr { tr_text } else { en_text };
    if o.ok && o.incoming {
        vec![format!("{} {} {}", o.files, t("dosya geldi:", if o.files == 1 { "file arrived:" } else { "files arrived:" }), folder)]
    } else if o.ok {
        vec![format!("{} {}", o.files, t("dosya diğer bilgisayara gitti", if o.files == 1 { "file went to the other computer" } else { "files went to the other computer" }))]
    } else {
        vec![format!("{} {}", t("Dosya aktarımı:", "File transfer:"), file_reason(&o.reason, tr))]
    }
}

/// The note over the picture when it opens: how to leave full screen, F2, and with control which keys go where.
fn opening_hint(control: bool, tr: bool) -> Vec<String> {
    let t = |tr_text: &'static str, en_text: &'static str| if tr { tr_text } else { en_text };
    if control {
        vec![
            t("Fareniz ve klavyeniz diğer bilgisayarda çalışır", "Your mouse and keyboard work on the other computer").to_string(),
            t("Tam ekrandan çıkmak için Esc'yi basılı tutun · F2: istatistikler", "Hold Esc to leave full screen · F2: statistics").to_string(),
        ]
    } else {
        vec![t("Esc: tam ekrandan çık · F2: istatistikler", "Esc: leave full screen · F2: statistics").to_string()]
    }
}

/// What Esc says on the picture while it goes to the other computer: pressed, and held for a second.
fn esc_notes() -> (String, String) {
    (
        t("Tam ekrandan çıkmak için Esc'yi basılı tutun", "Hold Esc to leave full screen").into(),
        t("Esc'yi bırakınca tam ekrandan çıkılacak", "Let go of Esc to leave full screen").into(),
    )
}

/// Sends the window's mouse and keys to the sender; a run of pointer moves waiting together goes as the last one.
fn input_thread(writer: crate::channel::SharedWriter, rx: std::sync::mpsc::Receiver<InputEvent>, ps: Arc<PresentShared>) {
    use std::sync::mpsc::RecvTimeoutError;
    loop {
        let first = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(e) => e,
            Err(RecvTimeoutError::Timeout) if ps.stop.load(Ordering::Relaxed) => return,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let mut batch = vec![first];
        while batch.len() < 512 {
            match rx.try_recv() {
                Ok(e) => batch.push(e),
                Err(_) => break,
            }
        }
        for ev in coalesce_moves(batch) {
            if send(&writer, &Ctrl::Input(ev)).is_err() {
                return;
            }
        }
    }
}

/// Pointer moves right before another move are dropped (only where the pointer ends up matters); clicks, keys and
/// the wheel keep their order.
fn coalesce_moves(batch: Vec<InputEvent>) -> Vec<InputEvent> {
    let mut out: Vec<InputEvent> = Vec::with_capacity(batch.len());
    for ev in batch {
        if let (InputEvent::Move { .. }, Some(InputEvent::Move { .. })) = (ev, out.last()) {
            out.pop();
        }
        out.push(ev);
    }
    out
}

/// Frames that may wait for the decoder before it counts as behind (and frames are dropped until a keyframe) ...
const DECODE_QUEUE: usize = 4;
/// ... and right after a keyframe: the frames paced out behind a big keyframe arrive in a burst while it decodes
/// (more so when the stream just changed size and the decoder opens again); dropping them would only ask for
/// another big keyframe.
const DECODE_QUEUE_AFTER_KEY: usize = 8;
const AFTER_KEY_US: u64 = 300_000;

/// Whether a frame may still go into the decode queue that holds `queued` frames.
fn decode_queue_has_room(queued: usize, since_key_us: u64) -> bool {
    queued < if since_key_us < AFTER_KEY_US { DECODE_QUEUE_AFTER_KEY } else { DECODE_QUEUE }
}

/// Asks the present thread to close its window when dropped (any way out of the session).
struct StopPresent(Option<Arc<PresentShared>>);

impl Drop for StopPresent {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            p.request_stop();
        }
    }
}

/// Frames are dropped until a keyframe (the decoder fell behind or was made anew). The request travels over UDP like
/// everything else and may be lost, as may the keyframe: it is repeated every `max(2 × RTT, 100 ms)` until a
/// keyframe arrives.
#[derive(Debug, Default)]
struct KeyWait {
    waiting: bool,
    last_ask_us: u64,
}

impl KeyWait {
    /// A request was just sent.
    fn start(&mut self, now: u64) {
        self.waiting = true;
        self.last_ask_us = now;
    }

    fn got_key(&mut self) {
        self.waiting = false;
    }

    /// True = send the request again now.
    fn tick(&mut self, now: u64, srtt_us: u64) -> bool {
        if self.waiting && now.saturating_sub(self.last_ask_us) >= (2 * srtt_us).max(100_000) {
            self.last_ask_us = now;
            return true;
        }
        false
    }
}

/// The running session: the sender's key, its stop flag, and whether that sender was already paired when it came.
type Active = Arc<Mutex<Option<(PublicKey, Arc<AtomicBool>, bool)>>>;

/// Who may take (or take over) the receiver's single session slot. A stranger that does not even ask to pair never
/// gets it: holding the slot through the trust step would let any computer on the network keep the receiver "busy"
/// for its paired sender (connect, stay silent, reconnect). A paired sender may push aside a session that has not
/// proven itself yet (a stranger's pairing request still waiting) and, as before, its own stale session.
#[derive(Debug, PartialEq, Eq)]
enum Slot {
    Take,
    Replace,
    Busy,
    NotPaired,
}

fn slot_for(holder: Option<(&PublicKey, bool)>, peer: &PublicKey, peer_trusted: bool, wants_pair: bool) -> Slot {
    if !peer_trusted && !wants_pair {
        return Slot::NotPaired;
    }
    match holder {
        None => Slot::Take,
        Some((key, _)) if key == peer => Slot::Replace,
        Some((_, false)) if peer_trusted => Slot::Replace,
        Some(_) => Slot::Busy,
    }
}

/// The control listener: runs sessions one after another in its own thread.
pub struct Listener {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    active: Active,
    shared: Arc<ListenShared>,
    pub local: SocketAddr,
}

/// What every session of a listener needs (TCP connections and "Kodla Bağlan" links alike).
struct ListenShared {
    ctx: Ctx,
    opts: Arc<dyn Fn() -> ReceiverOptions + Send + Sync>,
    ctrl: Arc<ReceiverControl>,
    on_end: Arc<dyn Fn(End) + Send + Sync>,
    active: Active,
    stop: Arc<AtomicBool>,
}

/// One session after its handshake: takes the single slot (or says why not), runs, frees the slot.
fn serve(sh: &ListenShared, mut sec: Secured) {
    let ctx = &sh.ctx;
    // one session at a time (see `slot_for`)
    let my_stop = Arc::new(AtomicBool::new(false));
    let trusted = ctx.trust.lock().map(|t| t.is_trusted(&sec.peer.public)).unwrap_or(false);
    {
        let prev = sh.active.lock().ok().and_then(|a| a.clone());
        match slot_for(prev.as_ref().map(|p| (&p.0, p.2)), &sec.peer.public, trusted, sec.peer.want_pair) {
            Slot::NotPaired => {
                bye(&sec, "notPaired");
                if prev.is_none() {
                    ctx.status.set_error("errNotPaired", &sec.peer.name);
                }
                // a plain close could reset the connection before the sender reads why (it then
                // shows a network error and keeps retrying)
                crate::channel::close_gracefully(&mut sec);
                return;
            }
            Slot::Busy => {
                bye(&sec, "busy");
                crate::channel::close_gracefully(&mut sec);
                return;
            }
            Slot::Take | Slot::Replace => {}
        }
        if let Some((_, old_stop, _)) = prev {
            old_stop.store(true, Ordering::Relaxed);
            let t0 = now_us();
            while sh.active.lock().map(|a| a.is_some()).unwrap_or(false) && now_us() - t0 < 4_000_000 {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if let Ok(mut a) = sh.active.lock() {
            if a.is_some() {
                drop(a);
                bye(&sec, "busy");
                crate::channel::close_gracefully(&mut sec);
                return;
            }
            *a = Some((sec.peer.public, my_stop.clone(), trusted));
        }
    }
    // the session stops on the app's stop, the listener's stop or a replacement
    let watch_stop = Arc::new(AtomicBool::new(false));
    let joint = Arc::new(AtomicBool::new(false));
    let (j2, a_stop, l_stop, m_stop, w2) = (joint.clone(), ctx.stop.clone(), sh.stop.clone(), my_stop, watch_stop.clone());
    let watcher = std::thread::spawn(move || {
        while !w2.load(Ordering::Relaxed) {
            if a_stop.load(Ordering::Relaxed) || l_stop.load(Ordering::Relaxed) || m_stop.load(Ordering::Relaxed) {
                j2.store(true, Ordering::Relaxed);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    let sctx = Ctx { stop: joint, ..ctx.clone() };
    let end = run(&sctx, &(sh.opts)(), sec, &sh.ctrl);
    watch_stop.store(true, Ordering::Relaxed);
    let _ = watcher.join();
    if let Ok(mut a) = sh.active.lock() {
        *a = None;
    }
    (sh.on_end)(end);
}

impl Listener {
    /// `opts` is read at each new session (settings may change in between); `on_end` gets each session's end.
    pub fn start(
        bind: SocketAddr,
        ctx: Ctx,
        opts: Arc<dyn Fn() -> ReceiverOptions + Send + Sync>,
        ctrl: Arc<ReceiverControl>,
        on_end: Arc<dyn Fn(End) + Send + Sync>,
    ) -> Result<Listener> {
        let l = TcpListener::bind(bind).map_err(|e| anyhow::anyhow!(tf!("denetim portu {bind} açılamadı: {e}", "could not open the control port {bind}: {e}")))?;
        l.set_nonblocking(true)?;
        let local = l.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let active: Active = Arc::new(Mutex::new(None));
        let shared = Arc::new(ListenShared { ctx, opts, ctrl, on_end, active: active.clone(), stop: stop.clone() });
        let sh = shared.clone();
        let thread = std::thread::Builder::new().name("duo-listen".into()).spawn(move || {
            while !sh.stop.load(Ordering::Relaxed) && !sh.ctx.stopping() {
                let (s, _) = match l.accept() {
                    Ok(x) => x,
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                };
                let _ = s.set_nonblocking(false);
                net::tune_tcp(&s);
                let sh2 = sh.clone();
                let _ = std::thread::Builder::new().name("duo-rx-session".into()).spawn(move || {
                    let ctx = &sh2.ctx;
                    let sec = match handshake_responder(s, &ctx.identity, Role::Receiver.code(), &ctx.name, false) {
                        Ok(x) => x,
                        Err(_) => return, // port scan, old version, wrong key: nothing to show
                    };
                    serve(&sh2, sec);
                });
            }
        })?;
        Ok(Listener { stop, thread: Some(thread), active, shared, local })
    }

    /// "Kodla Bağlan" sessions go through this listener's slot too (see [`LinkServer`]).
    pub fn link_server(&self) -> LinkServer {
        LinkServer(self.shared.clone())
    }

    pub fn has_session(&self) -> bool {
        self.active.lock().map(|a| a.is_some()).unwrap_or(false)
    }

    /// Ends the running session (if any); the listener keeps listening.
    pub fn end_session(&self) {
        if let Ok(a) = self.active.lock() {
            if let Some((_, s, _)) = a.as_ref() {
                s.store(true, Ordering::Relaxed);
            }
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.end_session();
        // no session will come for a picture still held
        self.shared.ctrl.let_go();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // wait (bounded) for the session thread to tidy up
        let t0 = now_us();
        while self.has_session() && now_us() - t0 < 5_000_000 {
            std::thread::sleep(Duration::from_millis(20));
        }
        // (it may have begun to hold its picture only now)
        self.shared.ctrl.let_go();
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Runs "Kodla Bağlan" sessions of a listener, from another thread than the one that owns it.
#[derive(Clone)]
pub struct LinkServer(Arc<ListenShared>);

impl LinkServer {
    /// A session over the path a code found, exactly like one that came in on the network (the same single slot,
    /// trust check and pairing). Runs on the caller's thread until the session ends; Err when the handshake failed.
    pub fn serve_link(&self, link: Link) -> Result<(), String> {
        let ctx = &self.0.ctx;
        if self.0.stop.load(Ordering::Relaxed) {
            return Err("stopped".into());
        }
        let sec = handshake_link_responder(link, &ctx.identity, Role::Receiver.code(), &ctx.name, false).map_err(|e| format!("{e:#}"))?;
        serve(&self.0, sec);
        Ok(())
    }
}

/// The monitor the picture goes to: rectangle and description.
fn present_monitor(spec: &PresentSpec) -> (Option<duo_media::monitors::MonitorInfo>, DisplayInfo) {
    match spec {
        PresentSpec::Window { monitor, .. } => {
            let list = duo_media::monitors::list_monitors();
            match duo_media::monitors::pick_present(&list, monitor) {
                Some(m) => {
                    let d = DisplayInfo { id: m.id.clone(), name: m.name.clone(), width: m.width, height: m.height, hz: m.hz, primary: m.primary };
                    (Some(m.clone()), d)
                }
                None => (None, DisplayInfo { id: String::new(), name: String::new(), width: 1920, height: 1080, hz: 60, primary: true }),
            }
        }
        PresentSpec::Offscreen { width, height } => {
            (None, DisplayInfo { id: "offscreen".into(), name: "offscreen".into(), width: *width, height: *height, hz: 60, primary: false })
        }
    }
}

/// One session after the handshake.
pub fn run(ctx: &Ctx, opt: &ReceiverOptions, mut sec: Secured, ctrl: &ReceiverControl) -> End {
    duo_media::com_init();
    let st = ctx.status.clone();
    let peer = sec.peer.id();
    // a press of "End Session" from before this session is not about this one (but see `ended_until`)
    ctrl.user_closed.store(false, Ordering::Relaxed);
    if let Ok(mut e) = ctrl.expected.lock() {
        *e = None;
    }
    ctrl.coming_back.store(false, Ordering::Relaxed);
    ctrl.keep_held(&peer, HOLD_CONNECTING_US);
    let mut again = false;
    let end = match run_inner(ctx, opt, &mut sec, ctrl, &mut again) {
        Ok(e) => e,
        Err(e) => {
            // ended while it was being set up, with no goodbye yet: the sender must know whether to come back
            if matches!(e, End::Stopped) {
                let closed = ctrl.user_closed.swap(false, Ordering::Relaxed);
                let mine = !closed && sec.peer_comes_back && ctrl.coming_back.swap(false, Ordering::Relaxed);
                again = !closed && (mine || sec.again);
                bye(&sec, if closed { "closedByPeer" } else if mine { BYE_AGAIN } else { "stopped" });
                crate::channel::close_gracefully(&mut sec);
            }
            e
        }
    };
    if again && matches!(end, End::Stopped) {
        if let Ok(mut x) = ctrl.expected.lock() {
            *x = Some((peer.clone(), now_us() + HOLD_US));
        }
    }
    // a picture held from the session before: a new attempt is still to come, or nothing any more
    match &end {
        End::Stopped if again => {
            ctrl.keep_held(&peer, HOLD_US);
        }
        End::Error { retry: true, .. } => {
            ctrl.keep_held(&peer, HOLD_RETRY_US);
        }
        _ => ctrl.let_go(),
    }
    match &end {
        End::Stopped => st.reset(Phase::Idle),
        End::Error { key, detail, .. } => {
            st.reset(Phase::Error);
            st.set_error(key, detail);
        }
    }
    end
}

/// `again` is set when the session ended only to start again at once with other settings.
fn run_inner(ctx: &Ctx, opt: &ReceiverOptions, sec: &mut Secured, ctrl: &ReceiverControl, again: &mut bool) -> Result<End, End> {
    let st = &ctx.status;
    st.update_session(|s| {
        s.phase = Phase::Connecting;
        s.peer_id = sec.peer.id();
        s.peer_name = sec.peer.name.clone();
        s.peer_addr = sec.peer_addr.ip().to_string();
        s.path = sec.path.into();
    });
    let internet = sec.path == crate::codelink::PathKind::Direct.key();
    if Role::from_code(sec.peer.role) != Role::Sender {
        bye(sec, "rejected");
        crate::channel::close_gracefully(sec);
        return Err(End::err("errUnknown", t("karşıdaki bilgisayar paylaşım modunda değil", "the other computer is not set to share its screen"), false));
    }
    let want_pair = sec.peer.want_pair;
    establish_trust(ctx, sec, want_pair, true)?;
    st.set_phase(Phase::Connecting);
    let (mon, display) = present_monitor(&opt.present);
    // what this PC's screen has (the sender says what it can play)
    let (has_touch, has_pen) = opt.digitizers.unwrap_or_else(duo_media::input::digitizers);
    let own_files = opt.settings.file_transfer && opt.files.is_some();
    // "Ekran Boyutu": a smaller extended screen than this monitor, same shape (0 x 0 = its own size)
    let want = duo_core::negotiate::sized_screen((display.width, display.height), opt.settings.screen_size).unwrap_or((0, 0));
    let caps = PeerCaps {
        app_version: env!("CARGO_PKG_VERSION").into(),
        os: "Windows".into(),
        gpu: opt.gpu.clone(),
        codecs: opt.decoders.clone(),
        display: Some(display),
        // for "Uyandır" on the sender: only paired senders get here (establish_trust above)
        macs: crate::net::local_macs(match sec.stream.local_addr().map(|a| a.ip()) {
            Ok(std::net::IpAddr::V4(ip)) => Some(ip),
            _ => None,
        }),
        clipboard: opt.settings.clipboard,
        link_test: true,
        link: match sec.stream.local_addr().map(|a| a.ip()) {
            Ok(std::net::IpAddr::V4(ip)) if !ip.is_loopback() => crate::net::link_kind(ip),
            _ => String::new(),
        },
        // the decode thread follows a smaller stream and scales it back up to the offered size
        stream_resize: true,
        touch: has_touch,
        pen: has_pen,
        files: own_files,
        audio: opt.audio_out.can_play(),
        cable_mbps: match sec.peer_addr.ip() {
            std::net::IpAddr::V4(ip) if !internet => crate::net::cable_mbps_toward(ip),
            _ => 0,
        },
        want_width: want.0,
        want_height: want.1,
        comes_back: true,
    };
    send(&sec.writer, &Ctrl::Caps(caps.clone())).map_err(End::net)?;
    let mut pending_shapes: Vec<duo_core::proto::CursorShape> = vec![];
    let sender_caps = wait_for(sec, ctx, Duration::from_secs(10), |m| if let Ctrl::Caps(c) = m { Some(c.clone()) } else { None }, |_| {})?;
    sec.peer_comes_back = sender_caps.comes_back;
    let clip_on = crate::clipshare::active(opt.settings.clipboard, &sender_caps);
    let files_on = crate::files::active(own_files, &sender_caps);
    // "Kablolu bağlantı": both sides wired at a gigabit or more: shorter waits for lost shards and the sound
    let cable = duo_core::cable::session_cable(caps.cable_mbps, sender_caps.cable_mbps);
    enum Next {
        Offer(StreamConfig),
        Test(u32),
    }
    let next = wait_for(
        sec,
        ctx,
        Duration::from_secs(20),
        |m| match m {
            Ctrl::StreamOffer(o) => Some(Next::Offer(o.clone())),
            Ctrl::LinkTest { seconds } => Some(Next::Test(*seconds)),
            _ => None,
        },
        |m| {
            if let Ctrl::CursorShape(s) = m {
                pending_shapes.push(s);
            }
        },
    )?;
    let offer = match next {
        Next::Offer(o) => o,
        // "Bağlantıyı Test Et" from the sharing computer: no picture, only the measurements
        Next::Test(seconds) => {
            // its outcome (or failure) is in the link test state; the main card goes back to waiting
            let _ = crate::linktest::respond(ctx, sec, seconds, opt.media_bind, opt.rx_loss.clone(), opt.rx_jitter_us);
            crate::channel::close_gracefully(sec);
            return Ok(End::Stopped);
        }
    };

    // the user here ended this session a moment ago, and it only comes back for a changed setting
    if sec.peer_comes_back && !offer.user_started && now_us() < ctrl.ended_until.load(Ordering::Relaxed) {
        ctrl.user_closed.store(true, Ordering::Relaxed);
        return Err(End::Stopped);
    }

    // decoder, picture slots, presentation
    let g = match &mon {
        Some(m) => Gfx::new(m.adapter_index).or_else(|_| Gfx::best()),
        None => Gfx::best(),
    };
    let g = match g {
        Ok(g) => Arc::new(g),
        Err(e) => {
            let _ = send(&sec.writer, &Ctrl::StreamReject { reason: "decoder".into() });
            return Err(End::err("errDecoder", format!("{e:#}"), false));
        }
    };
    let force_sw = opt.settings.software_decode;
    let stage = DecodeStage::new(g.clone(), offer.codec, offer.width, offer.height, offer.fps, force_sw)
        .or_else(|_| DecodeStage::new(g.clone(), offer.codec, offer.width, offer.height, offer.fps, true));
    let stage = match stage {
        Ok(s) => s,
        Err(e) => {
            let _ = send(&sec.writer, &Ctrl::StreamReject { reason: "decoder".into() });
            return Err(End::err("errDecoder", format!("{e:#}"), false));
        }
    };
    let decoder_name = stage.dec.name.clone();
    let pshared = PresentShared::new().map_err(|e| End::err("errDecoder", format!("{e:#}"), false))?;
    pshared.set_slots(stage.slots.clone());
    if let Ok(mut s) = pshared.source_size.lock() {
        *s = (offer.source_width, offer.source_height);
    }
    if let Ok(mut s) = pshared.snapshot.lock() {
        *s = opt.snapshot.clone();
    }
    for s in pending_shapes.drain(..) {
        add_shape(&pshared, &s);
    }
    // the user closed the picture in a session before this one, which came back by itself (a settings change, the
    // connection test, a Wi-Fi drop): it stays closed until the user opens it (the window is made hidden)
    let peer_id = sec.peer.id();
    let start_hidden = {
        let mut m = ctrl.hidden_by_user.lock().unwrap_or_else(|e| e.into_inner());
        // ... also when the user closed the picture that was held for this one
        if ctrl.held_closed() {
            *m = Some(HiddenByUser { peer: peer_id.clone() });
        }
        let keep = starts_hidden(m.as_ref(), &peer_id, offer.user_started);
        if !keep {
            // another sender, or the other user started sharing on purpose: the picture shows
            *m = None;
        }
        keep
    };
    if start_hidden {
        pshared.hidden.store(true, Ordering::Relaxed);
    }
    // touch and pen ride on control (an older sender: touches stay mouse clicks); files dropped on the picture
    let (touch_on, pen_on) = duo_core::proto::pointer_input(offer.input, &sender_caps, &caps);
    pshared.touch_on.store(touch_on, Ordering::Relaxed);
    pshared.pen_on.store(pen_on, Ordering::Relaxed);
    pshared.files_on.store(files_on, Ordering::Relaxed);
    let target = match (&opt.present, &mon) {
        (PresentSpec::Window { allow_tearing, .. }, Some(m)) => {
            Target::Window { x: m.x, y: m.y, width: m.width, height: m.height, allow_tearing: *allow_tearing, title: "DuoScreen".into() }
        }
        (PresentSpec::Window { allow_tearing, .. }, None) => {
            Target::Window { x: 0, y: 0, width: 1920, height: 1080, allow_tearing: *allow_tearing, title: "DuoScreen".into() }
        }
        (PresentSpec::Offscreen { width, height }, _) => Target::Offscreen { width: *width, height: *height },
    };
    let presenter = present::spawn(g.clone(), target.clone(), pshared.clone()).map_err(|e| End::err("errDecoder", format!("{e:#}"), false))?;
    // an early error below (media port, the connection) must not leave the full-screen window behind
    let mut close_window = StopPresent(Some(pshared.clone()));
    // the picture of the session before this one (the same session with other settings) is still on the screen
    let mut holding = ctrl.holds();

    // media socket (a code session's punched one: its packets go to the punched address from the start)
    let (sock, media_peer) = sec.media_socket(opt.media_bind, 0).map_err(|e| End::err("errPortInUse", format!("{e:#}"), false))?;
    let media_port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
    let io = Arc::new(MediaIo::new(sock, sec.media_send.clone(), media_peer));
    io.set_rx_loss(opt.rx_loss.clone());
    io.set_rx_jitter(opt.rx_jitter_us, 0x0dd_ba11);
    io.set_read_timeout_ms(2);
    send(&sec.writer, &Ctrl::StreamAccept { media_port }).map_err(End::net)?;

    let rs = Arc::new(RxShared {
        stop: AtomicBool::new(false),
        need_key: AtomicBool::new(false),
        last_peer_us: AtomicU64::new(now_us()),
        hb_media: AtomicU64::new(now_us()),
        clock: Mutex::new(ClockOffset::default()),
        rtt: Mutex::new(RttEstimator::default()),
        counts: Mutex::new(RxCounts::default()),
        second: Mutex::new(RxSecond::default()),
        decode_us: AtomicU64::new(0),
        decode_n: AtomicU64::new(0),
        hardware: AtomicBool::new(stage.dec.hardware),
        pic_size: AtomicU64::new(((offer.width as u64) << 32) | offer.height as u64),
        queued: std::sync::atomic::AtomicUsize::new(0),
    });
    let (dec_tx, dec_rx) = mpsc::sync_channel::<Job>(DECODE_QUEUE_AFTER_KEY);
    let opener = std::mem::replace(&mut sec.media_recv, MediaOpener::new(crate::sender::dummy_key(), 0));
    // "Sesi Diğer Bilgisayarda Çal": the sender said it sends its sound, and this PC can play it
    let audio_ctl = Arc::new(crate::audio::AudioCtl::default());
    audio_ctl.cable.store(cable.is_some(), Ordering::Relaxed);
    let (audio_tx, audio) = if offer.audio && caps.audio {
        let (tx, rx) = mpsc::sync_channel::<crate::audio::AudioPacket>(64);
        let (c2, out) = (audio_ctl.clone(), opt.audio_out.clone());
        let h = std::thread::Builder::new().name("duo-audio-rx".into()).spawn(move || crate::audio::play_thread(c2, out, rx)).ok();
        (h.as_ref().map(|_| tx), h)
    } else {
        (None, None)
    };
    let asm_cfg = duo_core::cable::assembler_config(cable.is_some());
    let media = {
        let (rs2, io2, w2, p2) = (rs.clone(), io.clone(), sec.writer.clone(), pshared.clone());
        std::thread::Builder::new()
            .name("duo-rx-media".into())
            .spawn(move || catch(move || media_thread(rs2, io2, opener, w2, dec_tx, p2, audio_tx, asm_cfg)))
            .map_err(|e| End::err("errUnknown", e.to_string(), true))?
    };
    let decoder = {
        let (rs2, p2, g2, o2) = (rs.clone(), pshared.clone(), g.clone(), offer.clone());
        std::thread::Builder::new()
            .name("duo-decode".into())
            .spawn(move || catch(move || decode_thread(rs2, stage, dec_rx, p2, g2, o2, force_sw)))
            .map_err(|e| End::err("errUnknown", e.to_string(), true))?
    };
    // the numbers of the session before are not this one's
    if let Ok(mut p) = ctrl.last_present.lock() {
        *p = None;
    }
    // the receiver's screen must not go to sleep while it shows the picture
    duo_media::sched::keep_awake(true);
    st.update_session(|s| {
        s.phase = Phase::Streaming;
        s.codec = offer.codec.label().into();
        s.codec_note = offer.codec_note.clone();
        s.width = offer.width;
        s.height = offer.height;
        s.encoder = offer.encoder.clone();
        s.decoder = decoder_name.clone();
        s.stream_hidden = start_hidden;
        s.remote_input = offer.input;
        s.clipboard = clip_on;
        s.touch = touch_on;
        s.pen = pen_on;
        s.files = files_on;
        s.audio = audio.is_some();
        s.cable_mbps = cable.unwrap_or(0);
    });
    // "Pilde Tasarruf": this PC's battery, with its memory between the readings
    let mut battery = duo_core::power::BatteryPolicy::default();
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
    let folder = opt.files.as_ref().map(|h| h.dir().display().to_string()).unwrap_or_default();
    // the overlay shows each outcome once (the one from before this session is not news)
    let mut files_seen = st.files().last.map(|l| l.seq).unwrap_or(0);
    let hint = |tr| opening_hint_with(offer.input, (touch_on, pen_on), files_on, tr);
    // "Diğer Bilgisayardan Kontrol": the window's mouse and keys go to the sender through their own thread (the
    // window must never wait for the network)
    let input = if offer.input {
        let (tx, rx) = std::sync::mpsc::channel();
        pshared.set_input(Some(tx));
        let notes = esc_notes();
        pshared.set_esc_notes(notes.0, notes.1);
        let (writer, ps) = (sec.writer.clone(), pshared.clone());
        std::thread::Builder::new().name("duo-input".into()).spawn(move || input_thread(writer, rx, ps)).ok()
    } else {
        None
    };
    let mut script_after = 2;
    // on a real window: which keys do what, for a few seconds when the picture opens (and again after Esc)
    let window = matches!(opt.present, PresentSpec::Window { .. });
    if window && !start_hidden && !holding {
        pshared.show_hint(hint(duo_core::lang::turkish()), HINT_MS);
    }

    // ------------------------------------------------------------------ the session loop
    let mut presenter = Some(presenter);
    let mut present_restarts = 0;
    let mut hidden = false;
    let mut last_tick = now_us();
    let mut prev_present = present::PresentStats::default();
    // the sender's half of the delay (0 until it says so; versions before 1.3 never do)
    let mut sender_encode_ms = 0.0f64;
    let mut battery_saver = opt.settings.battery_saver;
    let end: End = loop {
        if ctx.stopping() {
            break End::Stopped;
        }
        match sec.reader.poll() {
            Ok(Some(Ctrl::CursorShape(s))) => add_shape(&pshared, &s),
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
                *again = reason == BYE_AGAIN;
                let (key, retry) = bye_key(&reason);
                break if key.is_empty() { End::Stopped } else { End::err(key, reason, retry) };
            }
            Ok(Some(Ctrl::Ping { t })) => {
                let _ = send(&sec.writer, &Ctrl::Pong { t });
            }
            Ok(Some(Ctrl::Stats(r))) => sender_encode_ms = r.encode_ms as f64,
            Ok(_) => {}
            Err(e) => break End::net(e),
        }
        // files dropped on the picture go to the other computer
        for paths in pshared.take_dropped() {
            if let Some(x) = &xfer {
                x.send(paths);
                if window {
                    pshared.show_hint(vec![duo_core::lang::t("Dosyalar hazırlanıyor…", "Preparing the files…").to_string()], 1500);
                }
            }
        }
        // Esc on the picture / "show again" from the app
        if ctrl.show.swap(false, Ordering::Relaxed) {
            pshared.show();
            if window {
                pshared.show_hint(hint(duo_core::lang::turkish()), HINT_MS);
            }
        }
        if ctrl.hide.swap(false, Ordering::Relaxed) {
            pshared.hide();
        }
        if holding {
            if ctrl.held_closed() {
                // Esc on the old picture while this one was on its way: closed is closed
                pshared.hide();
            }
            // this session's picture is there (or is not wanted): the old one goes from behind it
            if ctrl.held_closed() || pshared.hidden.load(Ordering::Relaxed) || pshared.stats.lock().is_ok_and(|s| s.presented > 0) {
                ctrl.let_go();
                holding = false;
            }
        }
        // the sender pauses while the picture is closed (no capture, no encoding, no video on the network)
        let h = pshared.hidden.load(Ordering::Relaxed);
        if h != hidden {
            hidden = h;
            let _ = send(&sec.writer, if h { &Ctrl::Pause } else { &Ctrl::Resume });
            st.update_session(|s| s.stream_hidden = h);
            if let Ok(mut m) = ctrl.hidden_by_user.lock() {
                *m = h.then(|| HiddenByUser { peer: peer_id.clone() });
            }
        }
        // watchdog
        if presenter.as_ref().is_some_and(|p| p.is_finished()) {
            let _ = presenter.take().map(|p| p.join());
            let err = pshared.error.lock().ok().and_then(|mut e| e.take()).unwrap_or_else(|| t("görüntü durdu", "the picture stopped").into());
            present_restarts += 1;
            if present_restarts > 2 {
                break End::err("errDecoder", err, true);
            }
            match present::spawn(g.clone(), target.clone(), pshared.clone()) {
                Ok(p) => presenter = Some(p),
                Err(e) => break End::err("errDecoder", format!("{e:#}"), true),
            }
        }
        if decoder.is_finished() {
            break End::err("errDecoder", t("çözücü durdu", "the decoder stopped"), true);
        }
        if media.is_finished() {
            break End::err("errNetwork", t("alım durdu", "receiving stopped"), true);
        }
        let now = now_us();
        // the sender pings 20 times a second also while paused; a closed picture waits out a longer Wi-Fi stall (a
        // roam, a scan) instead of ending the session and coming back as a new one
        let quiet = now.saturating_sub(rs.last_peer_us.load(Ordering::Relaxed));
        if quiet > crate::session::quiet_limit_us(hidden) {
            let s = quiet / 1_000_000;
            break End::err("errTimeout", tf!("göndericiden {s} saniyedir paket gelmiyor", "no packets from the sender for {s} seconds"), true);
        }
        if now - last_tick >= 1_000_000 {
            let dt = (now - last_tick) as f64 / 1e6;
            last_tick = now;
            if offer.input && !opt.input_script.is_empty() {
                script_after -= 1;
                if script_after == 0 {
                    for ev in &opt.input_script {
                        pshared.send_input(*ev);
                    }
                }
            }
            let ps = pshared.stats.lock().map(|s| *s).unwrap_or_default();
            if let Ok(mut p) = ctrl.last_present.lock() {
                *p = Some(ps);
            }
            let sec1 = rs.second.lock().map(|mut s| std::mem::take(&mut *s)).unwrap_or_default();
            let c = rs.counts.lock().map(|c| *c).unwrap_or_default();
            let lat_n = ps.latency_n - prev_present.latency_n;
            let latency_ms = if lat_n > 0 { (ps.latency_sum_us - prev_present.latency_sum_us) as f64 / lat_n as f64 / 1000.0 } else { 0.0 };
            let shown_fps = (ps.presented - prev_present.presented) as f64 / dt;
            // the delay's parts on this side; the sender's half (encoding) comes in its statistics
            let sn = ps.stage_n - prev_present.stage_n;
            let part = |now: u64, was: u64| if sn > 0 { (now - was) as f64 / sn as f64 / 1000.0 } else { 0.0 };
            let (arrive_ms, unpack_ms, show_ms) = (
                part(ps.arrive_sum_us, prev_present.arrive_sum_us),
                part(ps.decode_sum_us, prev_present.decode_sum_us),
                part(ps.show_sum_us, prev_present.show_sum_us),
            );
            let stages = Stages::new(sender_encode_ms, arrive_ms, unpack_ms, show_ms);
            let late = ps.late - prev_present.late;
            let dn = rs.decode_n.swap(0, Ordering::Relaxed);
            let du = rs.decode_us.swap(0, Ordering::Relaxed);
            st.push_second(
                now,
                &LinkSecond {
                    rtt_ms: rs.srtt() as f64 / 1000.0,
                    jitter_ms: sec1.jitter_us as f64 / 1000.0,
                    loss_pct: if sec1.expected > 0 { 100.0 * (1.0 - sec1.received as f64 / sec1.expected as f64).max(0.0) } else { 0.0 },
                    residual_loss_pct: if sec1.frames_done + sec1.frames_lost > 0 {
                        100.0 * sec1.frames_lost as f64 / (sec1.frames_done + sec1.frames_lost) as f64
                    } else {
                        0.0
                    },
                    bitrate_mbps: sec1.bytes as f64 * 8.0 / dt / 1e6,
                    target_mbps: 0.0,
                    fps: if hidden { 0.0 } else { shown_fps },
                    target_fps: offer.fps as f64,
                    latency_ms,
                    fec_pct: if sec1.data_shards > 0 { 100.0 * sec1.parity_shards as f64 / sec1.data_shards as f64 } else { 0.0 },
                    recovered: c.frames_fec + c.frames_retx,
                    retransmits: c.retx_shards,
                    keyframes: c.keyframes,
                    starved: false,
                    stages,
                    late,
                },
            );
            let loss_pct = if sec1.expected > 0 { 100.0 * (1.0 - sec1.received as f64 / sec1.expected as f64).max(0.0) } else { 0.0 };
            // the sender lowered the stream's size for a bad link: the card and the overlay say the size now
            let pic = rs.pic_size.load(Ordering::Relaxed);
            let pic = ((pic >> 32) as u32, pic as u32);
            let reduced = if pic != (offer.width, offer.height) { pic } else { (0, 0) };
            pshared.set_overlay_lines(overlay_lines(&OverlayNumbers {
                codec: offer.codec.label(),
                width: pic.0,
                height: pic.1,
                fps: shown_fps,
                latency_ms,
                mbps: sec1.bytes as f64 * 8.0 / dt / 1e6,
                loss_pct,
                rtt_ms: rs.srtt() as f64 / 1000.0,
                stages,
                decoder: &decoder_name,
                control: offer.input,
            }, duo_core::lang::turkish()));
            // files give way to the picture: the round trip and the video's loss steer their rate
            if let Some(x) = &xfer {
                x.link(!hidden, rs.srtt(), loss_pct);
            }
            // a transfer on its way and how it ended, over the picture
            if window && xfer.is_some() {
                let ft = st.files();
                let tr = duo_core::lang::turkish();
                if let Some(a) = &ft.active {
                    pshared.show_hint(file_progress_lines(a, tr), 1600);
                } else if let Some(o) = ft.last.as_ref().filter(|o| o.seq != files_seen) {
                    files_seen = o.seq;
                    pshared.show_hint(file_outcome_lines(o, &folder, tr), 6000);
                }
            }
            // the sound's buffer follows the picture's delay and the network's jitter
            if latency_ms > 0.0 {
                audio_ctl.video_latency_us.store((latency_ms * 1000.0) as u64, Ordering::Relaxed);
            }
            audio_ctl.jitter_us.store(sec1.jitter_us, Ordering::Relaxed);
            // "Pilde Tasarruf": a low battery (or Windows' battery saver) asks the sender for 30 fps and a moderate
            // bitrate; plugged in (or the battery back above 40 %) for the full picture again
            if let Some(live) = &opt.live {
                battery_saver = live().battery_saver;
            }
            let cap = battery.update(battery_saver, duo_media::sched::power_reading());
            let save_power = cap.is_some();
            st.update_session(|s| {
                s.power_saving = if save_power { "local".into() } else { String::new() };
                s.power_fps = cap.map_or(0, |c| c.fps);
                s.power_reason = cap.map_or("", |c| c.reason.word()).into();
                (s.reduced_width, s.reduced_height) = reduced;
            });
            let stats = RemoteStats {
                save_power,
                power_fps: cap.map_or(0, |c| c.fps),
                power_mbps: cap.map_or(0, |c| c.mbps),
                power_reason: cap.map_or(0, |c| c.reason.code()),
                decoded_fps: (dn as f64 / dt) as f32,
                shown_fps: shown_fps as f32,
                decode_ms: if dn > 0 { (du as f64 / dn as f64 / 1000.0) as f32 } else { 0.0 },
                latency_ms: latency_ms as f32,
                arrive_ms: arrive_ms as f32,
                unpack_ms: unpack_ms as f32,
                show_ms: show_ms as f32,
                late: late as u32,
                encode_ms: 0.0,
                hardware_decode: rs.hardware.load(Ordering::Relaxed),
            };
            let _ = send(&sec.writer, &Ctrl::Stats(stats));
            prev_present = ps;
        }
    };

    // ------------------------------------------------------------------ teardown
    rs.stop.store(true, Ordering::Relaxed);
    audio_ctl.stop.store(true, Ordering::Relaxed);
    st.finish_session("receiver", end.key());
    drop(clip);
    // a transfer on its way ends with the session (the other side is told while the connection is still there)
    drop(xfer);
    // (the keys go nowhere from here on, but they are still not this window's own: see `hold`)
    let control = pshared.input_on.load(Ordering::Relaxed);
    pshared.set_input(None);
    pshared.input_on.store(control, Ordering::Relaxed);
    join_bounded(input, 1_000);
    // a changed setting, here or there: the same session starts again at once, and the picture stays until then
    let mine = matches!(end, End::Stopped) && sender_caps.comes_back && !ctrl.user_closed.load(Ordering::Relaxed) && ctrl.coming_back.swap(false, Ordering::Relaxed);
    *again = (*again || mine) && !ctrl.user_closed.load(Ordering::Relaxed);
    let keep = *again
        && presenter.as_ref().is_some_and(|p| !p.is_finished())
        && !pshared.hidden.load(Ordering::Relaxed)
        && pshared.stats.lock().is_ok_and(|s| s.presented > 0);
    if keep {
        ctrl.hold(pshared.clone(), &peer_id);
        close_window.0 = None;
        // its thread ends by itself when the picture is let go
        presenter = None;
    } else {
        pshared.request_stop();
    }
    // a closed picture stays closed for the sessions that come back by themselves; "Oturumu Bitir" here forgets it
    // (the sender then waits for its user, and that is a new start)
    if ctrl.user_closed.load(Ordering::Relaxed) {
        if let Ok(mut m) = ctrl.hidden_by_user.lock() {
            *m = None;
        }
    }
    match &end {
        End::Stopped if ctrl.user_closed.swap(false, Ordering::Relaxed) => bye(sec, "closedByPeer"),
        End::Stopped => bye(sec, if mine { BYE_AGAIN } else { "stopped" }),
        End::Error { key: "errDecoder", .. } => bye(sec, "decoder"),
        // said, so the sender's "Son Oturumlar" shows why (a closed connection alone reads as a network error)
        End::Error { key: "errTimeout", .. } => bye(sec, "timeout"),
        _ => {}
    }
    duo_media::sched::keep_awake(false);
    crate::channel::close_gracefully(sec);
    join_bounded(Some(media), 2_000);
    join_bounded(audio, 1_000);
    join_bounded(Some(decoder), 3_000);
    join_bounded(presenter, 3_000);
    if let Ok(mut p) = ctrl.last_present.lock() {
        *p = pshared.stats.lock().ok().map(|s| *s);
    }
    if let Ok(mut c) = ctrl.last_counts.lock() {
        let mut x = rs.counts.lock().map(|c| *c).unwrap_or_default();
        x.dropped_by_test = io.rx_loss_dropped();
        *c = x;
    }
    Ok(end)
}

fn add_shape(p: &PresentShared, s: &duo_core::proto::CursorShape) {
    let b64 = base64::engine::general_purpose::STANDARD;
    let Ok(bgra) = b64.decode(&s.bgra) else { return };
    let invert = if s.invert_mask.is_empty() { vec![] } else { b64.decode(&s.invert_mask).unwrap_or_default() };
    if s.width == 0 || s.height == 0 || s.width > 512 || s.height > 512 || bgra.len() != (s.width * s.height * 4) as usize {
        return;
    }
    p.add_shape(s.id, PointerShape { width: s.width, height: s.height, hot_x: s.hot_x, hot_y: s.hot_y, bgra, invert });
}

fn media_thread(
    rs: Arc<RxShared>,
    io: Arc<MediaIo>,
    mut opener: MediaOpener,
    writer: SharedWriter,
    dec_tx: SyncSender<Job>,
    present: Arc<PresentShared>,
    audio_tx: Option<SyncSender<crate::audio::AudioPacket>>,
    asm_cfg: AssemblerConfig,
) -> ThreadResult {
    let _mm = MmcssGuard::join("Games");
    let _timer = TimerResolution::one_ms();
    let mut buf = vec![0u8; 2048];
    let mut asm = Assembler::new(asm_cfg);
    let mut loss = LossCounter::default();
    let mut jitter = JitterEstimator::default();
    let mut queue = QueueDelay::default();
    let (mut ping_seq, mut last_ping, mut last_report, mut report_seq) = (0u32, 0u64, now_us(), 0u32);
    let mut prev_asm = asm.stats;
    let mut interval_bytes = 0u64;
    let mut key_wait = KeyWait::default();
    let mut last_key_us = 0u64;
    let mut cursor_seq: Option<u32> = None;
    let mut probe: Vec<(u16, u64, usize)> = vec![];
    let (mut probe_count, mut probe_t0, mut probe_done) = (0u32, 0u64, false);
    let mut last_present = present.stats.lock().map(|s| *s).unwrap_or_default();
    while !rs.stop.load(Ordering::Relaxed) {
        let mut events = vec![];
        if let Recv::Packet { from, counter, media, len } = io.recv(&mut buf, &mut opener) {
            let now = now_us();
            if io.peer() != Some(from) {
                io.set_peer(from);
            }
            rs.last_peer_us.store(now, Ordering::Relaxed);
            loss.add(counter);
            interval_bytes += len as u64;
            if let Ok(mut s) = rs.second.lock() {
                s.bytes += len as u64;
            }
            match media {
                Media::Shard(h, p) => {
                    if let Ok(mut s) = rs.second.lock() {
                        if h.flags & F_PARITY != 0 {
                            s.parity_shards += 1;
                        } else if h.flags & F_RETX == 0 {
                            s.data_shards += 1;
                        }
                    }
                    if h.flags & F_RETX != 0 {
                        if let Ok(mut c) = rs.counts.lock() {
                            c.retx_shards += 1;
                        }
                    }
                    events.extend(asm.on_shard(&h, p, now));
                }
                Media::Cursor(c) => {
                    // newer positions only (UDP may reorder)
                    if cursor_seq.is_none_or(|s| c.seq.wrapping_sub(s) < u32::MAX / 2 && c.seq != s) {
                        cursor_seq = Some(c.seq);
                        present.set_cursor(CursorState { x: c.x, y: c.y, visible: c.visible, shape_id: c.shape_id });
                    }
                }
                Media::Ping { seq, t } => {
                    jitter.add(t, now);
                    queue.add(now, t, now);
                    let _ = io.send_media(&Media::Pong { seq, t_echo: t, t_peer: now_us() });
                }
                Media::Pong { t_echo, t_peer, .. } => {
                    if t_echo <= now {
                        if let Ok(mut r) = rs.rtt.lock() {
                            r.add(now, now - t_echo);
                        }
                        if let Ok(mut c) = rs.clock.lock() {
                            c.add(t_echo, t_peer, now);
                        }
                    }
                }
                Media::Probe { idx, count, .. } => {
                    if probe.is_empty() {
                        probe_t0 = now;
                    }
                    probe_count = count as u32;
                    probe.push((idx, now, len));
                }
                Media::Audio { seq, frame, prev, .. } => {
                    // to the player (never waits: a full queue means the player is stuck, and the frame is late anyway)
                    if let Some(tx) = &audio_tx {
                        let _ = tx.try_send(crate::audio::AudioPacket { seq, frame: frame.to_vec(), prev: prev.to_vec() });
                    }
                }
                _ => {}
            }
        }
        let now = now_us();
        events.extend(asm.poll(now, rs.srtt()));
        for e in events {
            match e {
                Event::Frame(f) => {
                    if f.key {
                        last_key_us = now;
                        key_wait.got_key();
                        if let Ok(mut c) = rs.counts.lock() {
                            c.keyframes += 1;
                        }
                    } else if key_wait.waiting {
                        continue;
                    }
                    let (key, width, height) = (f.key, f.width as u32, f.height as u32);
                    let job = Job { data: f.data, frame_id: f.frame_id, t_cap: f.t_cap, t_arrived: now, key, width, height };
                    // counted before it goes in (the decode thread counts it out as it takes it)
                    let sent = if decode_queue_has_room(rs.queued.load(Ordering::Relaxed), now.saturating_sub(last_key_us)) {
                        rs.queued.fetch_add(1, Ordering::Relaxed);
                        let r = dec_tx.try_send(job);
                        if r.is_err() {
                            rs.queued.fetch_sub(1, Ordering::Relaxed);
                        }
                        r
                    } else {
                        Err(TrySendError::Full(job))
                    };
                    match sent {
                        Ok(()) => {}
                        Err(TrySendError::Full(_)) => {
                            // the decoder is behind: drop until the next keyframe instead of building a queue
                            key_wait.waiting = true;
                            rs.need_key.store(true, Ordering::Relaxed);
                        }
                        Err(TrySendError::Disconnected(_)) => return Ok(()),
                    }
                }
                Event::Nack(items) => {
                    let _ = io.send_media(&Media::Nack(Nack { items }));
                }
                Event::KeyRequest { frame_id, reason } => {
                    let _ = io.send_media(&Media::KeyRequest { frame_id, reason });
                }
                Event::Lost(_) => {}
            }
        }
        if rs.need_key.swap(false, Ordering::Relaxed) {
            key_wait.start(now);
            let _ = io.send_media(&Media::KeyRequest { frame_id: asm.next_frame().unwrap_or(0), reason: KEYREQ_DECODER });
        } else if key_wait.tick(now, rs.srtt()) {
            // the request (UDP) or the keyframe got lost: ask again instead of waiting for the 2-minute safety keyframe
            let _ = io.send_media(&Media::KeyRequest { frame_id: asm.next_frame().unwrap_or(0), reason: KEYREQ_DECODER });
        }
        if !probe_done && !probe.is_empty() && (probe.len() as u32 >= probe_count || now - probe_t0 > 300_000) {
            probe_done = true;
            let a = analyze_probe(probe_count, &probe);
            let _ = send(&writer, &Ctrl::ProbeResult(ProbeResult { sent: a.sent, received: a.received, capacity_bps: a.capacity_bps, jitter_us: a.jitter_us }));
        }
        if now - last_ping >= 200_000 {
            last_ping = now;
            ping_seq = ping_seq.wrapping_add(1);
            let _ = io.send_media(&Media::Ping { seq: ping_seq, t: now });
        }
        if now - last_report >= 250_000 && io.peer().is_some() {
            let interval = now - last_report;
            last_report = now;
            report_seq = report_seq.wrapping_add(1);
            let (e, r) = loss.take_interval();
            let a = asm.stats;
            let ps = present.stats.lock().map(|s| *s).unwrap_or_default();
            let ln = ps.latency_n - last_present.latency_n;
            let latency = (ps.latency_sum_us - last_present.latency_sum_us).checked_div(ln).unwrap_or(0);
            let shown = ps.presented - last_present.presented;
            last_present = ps;
            let dn = rs.decode_n.load(Ordering::Relaxed).max(1);
            let rep = Report {
                seq: report_seq,
                interval_us: interval as u32,
                pkts_expected: e as u32,
                pkts_received: r as u32,
                bytes_received: interval_bytes.min(u32::MAX as u64) as u32,
                frames_done: (a.frames_done - prev_asm.frames_done) as u16,
                frames_fec: (a.frames_fec - prev_asm.frames_fec) as u16,
                frames_retx: (a.frames_retx - prev_asm.frames_retx) as u16,
                frames_lost: (a.frames_lost - prev_asm.frames_lost) as u16,
                jitter_us: jitter.jitter_us() as u32,
                queue_us: queue.queue_us() as u32,
                latency_us: latency as u32,
                decode_us: (rs.decode_us.load(Ordering::Relaxed) / dn) as u32,
                shown_fps_x10: (shown as f64 * 10.0 * 1e6 / interval as f64) as u16,
            };
            let _ = io.send_media(&Media::Report(rep));
            if let Ok(mut s) = rs.second.lock() {
                s.expected += e;
                s.received += r;
                s.jitter_us = jitter.jitter_us();
                s.frames_done += a.frames_done - prev_asm.frames_done;
                s.frames_lost += a.frames_lost - prev_asm.frames_lost;
            }
            if let Ok(mut c) = rs.counts.lock() {
                c.frames_done = a.frames_done;
                c.frames_fec = a.frames_fec;
                c.frames_retx = a.frames_retx;
                c.frames_lost = a.frames_lost;
                c.frames_skipped = a.frames_skipped;
                c.key_requests = a.key_requests;
                c.packets = io.recv_pkts.load(Ordering::Relaxed);
            }
            prev_asm = a;
            interval_bytes = 0;
        }
        rs.hb_media.store(now, Ordering::Relaxed);
    }
    Ok(())
}

/// A stream size the receiver follows: even, at least 64 x 64, and no bigger than the offer (the slots' size). Anything
/// else in a shard is ignored (the frame is decoded as before and fails there, like any broken frame).
fn acceptable_size(s: (u32, u32), offered: (u32, u32)) -> bool {
    s.0 >= 64 && s.1 >= 64 && s.0.is_multiple_of(2) && s.1.is_multiple_of(2) && s.0 <= offered.0 && s.1 <= offered.1
}

fn decode_thread(
    rs: Arc<RxShared>,
    mut stage: DecodeStage,
    rx: Receiver<Job>,
    present: Arc<PresentShared>,
    g: Arc<Gfx>,
    offer: StreamConfig,
    force_sw: bool,
) -> ThreadResult {
    duo_media::com_init();
    let _mm = MmcssGuard::join("Playback");
    let mut fails: VecDeque<u64> = VecDeque::new();
    // when the last frames arrived, by their sample time (a decoder may hand out a picture one call later)
    let mut arrived: VecDeque<(i64, u64)> = VecDeque::new();
    let codec: Codec = offer.codec;
    while !rs.stop.load(Ordering::Relaxed) {
        let job = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(j) => {
                rs.queued.fetch_sub(1, Ordering::Relaxed);
                j
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // a new size (the sender lowered it for a bad link, or raised it again): a decoder for it, from its keyframe
        // on; the slots stay at the offered size, so the screen keeps the last picture meanwhile (no black)
        let size = (job.width, job.height);
        if size != (stage.pic_w, stage.pic_h) && acceptable_size(size, (offer.width, offer.height)) {
            if !job.key {
                // its keyframe got lost: the frames after it cannot be decoded
                rs.need_key.store(true, Ordering::Relaxed);
                continue;
            }
            if let Err(e) = stage.set_picture(size.0, size.1, force_sw) {
                // the GPU decoder would not open at that size: the software one (always there)
                if let Ok(mut c) = rs.counts.lock() {
                    c.decode_errors += 1;
                    c.software_fallback |= !force_sw;
                }
                stage.set_picture(size.0, size.1, true).map_err(|e2| ("errDecoder", format!("{e:#}; {e2:#}")))?;
            }
            rs.hardware.store(stage.dec.hardware, Ordering::Relaxed);
            rs.pic_size.store(((size.0 as u64) << 32) | size.1 as u64, Ordering::Relaxed);
            if let Ok(mut c) = rs.counts.lock() {
                c.resizes += 1;
            }
        }
        let t0 = now_us();
        let offset = rs.clock.lock().ok().and_then(|c| c.offset());
        let fid = job.frame_id;
        arrived.push_back(((job.t_cap * 10) as i64, job.t_arrived));
        if arrived.len() > 16 {
            arrived.pop_front();
        }
        let meta = |st: i64| {
            let t_cap = (st / 10).max(0) as u64;
            let t_arrived = arrived.iter().rev().find(|a| a.0 == st).map_or(0, |a| a.1);
            SlotMeta { frame_id: fid, t_cap_local: offset.map(|o| (t_cap as i64 - o).max(0) as u64).unwrap_or(0), t_arrived, t_decoded: 0 }
        };
        match stage.decode(&job.data, (job.t_cap * 10) as i64, meta) {
            Ok(n) => {
                rs.decode_us.fetch_add(now_us() - t0, Ordering::Relaxed);
                rs.decode_n.fetch_add(1, Ordering::Relaxed);
                if n > 0 {
                    present.wake();
                    if let Ok(mut c) = rs.counts.lock() {
                        c.decoded += n as u64;
                    }
                }
            }
            Err(e) => {
                let now = now_us();
                fails.retain(|t| now - *t < 10_000_000);
                fails.push_back(now);
                if let Ok(mut c) = rs.counts.lock() {
                    c.decode_errors += 1;
                }
                if fails.len() > 8 {
                    return Err(("errDecoder", format!("{e:#}")));
                }
                // a fresh decoder; the GPU one failing again and again -> the software one
                let software = force_sw || !stage.dec.hardware || fails.len() >= 3;
                // at the stream's size now (a lowered stream stays lowered)
                match DecodeStage::with_picture(g.clone(), codec, (stage.pic_w, stage.pic_h), (offer.width, offer.height), offer.fps, software) {
                    Ok(s) => {
                        present.set_slots(s.slots.clone());
                        rs.hardware.store(s.dec.hardware, Ordering::Relaxed);
                        if software && !force_sw {
                            if let Ok(mut c) = rs.counts.lock() {
                                c.software_fallback = true;
                            }
                        }
                        stage = s;
                    }
                    Err(e2) => return Err(("errDecoder", format!("{e2:#}"))),
                }
                rs.need_key.store(true, Ordering::Relaxed);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_overlay_says_the_numbers_in_both_languages() {
        let n = OverlayNumbers {
            codec: "HEVC 4:4:4",
            width: 1920,
            height: 1080,
            fps: 59.8,
            latency_ms: 14.2,
            mbps: 18.64,
            loss_pct: 0.12,
            rtt_ms: 2.43,
            stages: Stages::default(),
            decoder: "Microsoft HEVC (D3D11)",
            control: false,
        };
        // both sides measured: a line says where the delay comes from; an older sender: no such line
        let full = OverlayNumbers { stages: Stages::new(5.6, 7.9, 3.2, 4.4), ..n };
        assert_eq!(overlay_lines(&full, true)[3], "hazırlama 6 + ağ 2 + çözme 3 + ekran 4 ms");
        assert_eq!(overlay_lines(&full, false)[3], "preparing 6 + network 2 + decoding 3 + screen 4 ms");
        assert_eq!(overlay_lines(&full, true).len(), overlay_lines(&n, true).len() + 1);
        let tr = overlay_lines(&n, true);
        let en = overlay_lines(&n, false);
        assert_eq!(tr[0], "HEVC 4:4:4 · 1920×1080");
        assert_eq!(tr[1], "60 fps · gecikme 14 ms");
        assert_eq!(tr[2], "18,6 Mbps · kayıp %0,1 · RTT 2,4 ms");
        assert_eq!(en[2], "18.6 Mbps · loss 0.1% · RTT 2.4 ms");
        assert_eq!(en.last().unwrap(), "F2: hide the statistics");
        assert_eq!(tr.len(), en.len());
        let ctl = overlay_lines(&OverlayNumbers { control: true, ..n }, true);
        assert!(ctl.last().unwrap().contains("Shift+Esc"), "{ctl:?}");
    }

    #[test]
    fn the_burst_behind_a_keyframe_is_not_taken_for_a_slow_decoder() {
        assert!(decode_queue_has_room(3, 5_000_000));
        assert!(!decode_queue_has_room(4, 5_000_000), "behind: drop until a keyframe, as before");
        assert!(decode_queue_has_room(7, 50_000), "the frames paced out behind a keyframe");
        assert!(!decode_queue_has_room(8, 50_000));
        assert!(!decode_queue_has_room(4, AFTER_KEY_US));
    }

    #[test]
    fn only_a_sensible_stream_size_is_followed() {
        let offer = (3840, 2160);
        assert!(acceptable_size((2560, 1440), offer));
        assert!(acceptable_size((1920, 1080), offer));
        assert!(acceptable_size(offer, offer));
        assert!(!acceptable_size((4096, 2160), offer), "bigger than the slots");
        assert!(!acceptable_size((0, 0), offer));
        assert!(!acceptable_size((1921, 1080), offer), "odd");
        assert!(!acceptable_size((32, 32), offer));
    }

    #[test]
    fn the_opening_note_names_the_right_keys() {
        assert_eq!(opening_hint(false, true), ["Esc: tam ekrandan çık · F2: istatistikler"]);
        assert_eq!(opening_hint(false, false), ["Esc: leave full screen · F2: statistics"]);
        let c = opening_hint(true, false);
        assert_eq!(c.len(), 2);
        assert!(c[1].starts_with("Hold Esc"), "with control a plain Esc goes to the other computer");
    }

    #[test]
    fn pointer_moves_waiting_together_go_as_one() {
        let m = |x| InputEvent::Move { x, y: 0 };
        let click = InputEvent::Button { b: 0, down: true, x: 3, y: 0 };
        let key = InputEvent::Key { scan: 0x1E, ext: false, down: true };
        assert_eq!(coalesce_moves(vec![m(1), m(2), m(3)]), [m(3)]);
        assert_eq!(coalesce_moves(vec![m(1), m(2), click, m(4), key, m(5), m(6)]), [m(2), click, m(4), key, m(6)]);
        assert_eq!(coalesce_moves(vec![]), []);
    }

    #[test]
    fn a_lost_keyframe_request_is_sent_again_until_a_keyframe_comes() {
        let mut k = KeyWait::default();
        assert!(!k.tick(5_000_000, 2_000), "nothing to wait for");
        k.start(1_000_000);
        assert!(!k.tick(1_050_000, 2_000), "too soon");
        assert!(k.tick(1_100_000, 2_000), "after 100 ms (short RTT)");
        assert!(!k.tick(1_150_000, 2_000));
        assert!(k.tick(1_200_000, 2_000));
        // a long round trip spaces the requests out
        assert!(!k.tick(1_300_000, 80_000));
        assert!(k.tick(1_360_000, 80_000));
        k.got_key();
        assert!(!k.tick(9_000_000, 2_000), "the keyframe came");
    }

    #[test]
    fn a_closed_picture_stays_closed_for_every_session_that_comes_back_by_itself() {
        let closed = HiddenByUser { peer: "kasa".into() };
        // a settings change, the connection test, a Wi-Fi drop, hours later: no timer, still closed
        assert!(starts_hidden(Some(&closed), "kasa", false));
        // the other computer's user started sharing on purpose (an older sender never says so: stays closed)
        assert!(!starts_hidden(Some(&closed), "kasa", true));
        // another sender, or nothing closed
        assert!(!starts_hidden(Some(&closed), "salon", false));
        assert!(!starts_hidden(None, "kasa", false));
        // no time limit of any kind is left in the rule
        let src = include_str!("receiver.rs");
        assert!(!src.contains(&["KEEP_", "HIDDEN_US"].concat()) && !src.contains(&["ended", "_us"].concat()));
    }

    #[test]
    fn strangers_never_hold_the_slot_and_a_paired_sender_gets_through() {
        let (a, b, c) = ([1u8; 32], [2u8; 32], [3u8; 32]);
        // a computer that is not paired and does not ask to pair: refused before it can hold anything
        assert_eq!(slot_for(None, &c, false, false), Slot::NotPaired);
        assert_eq!(slot_for(Some((&a, true)), &c, false, false), Slot::NotPaired);
        // a free slot: a paired sender, or a pairing request
        assert_eq!(slot_for(None, &a, true, false), Slot::Take);
        assert_eq!(slot_for(None, &c, false, true), Slot::Take);
        // the same sender replaces its own stale session
        assert_eq!(slot_for(Some((&a, true)), &a, true, false), Slot::Replace);
        // a paired sender pushes aside a stranger's pending pairing request ...
        assert_eq!(slot_for(Some((&c, false)), &a, true, false), Slot::Replace);
        // ... but not another paired sender's session, and a stranger never pushes anyone aside
        assert_eq!(slot_for(Some((&b, true)), &a, true, false), Slot::Busy);
        assert_eq!(slot_for(Some((&a, true)), &c, false, true), Slot::Busy);
        assert_eq!(slot_for(Some((&b, false)), &c, false, true), Slot::Busy);
    }
}
