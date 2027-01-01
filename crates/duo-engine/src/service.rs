//! The app's engine room: settings, identity, paired devices, the role's machinery (discovery + sessions with
//! automatic reconnection) and the `AppState` the UI shows. The Tauri commands are thin wrappers around this.
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Result;
use duo_core::config::{DisplayMode, LangPref, LoadNote, Role, Settings};
use duo_core::crypto::Identity;
use duo_core::proto::{Codec, CodecSupport};
use duo_core::trust::TrustStore;
use duo_media::clock::now_us;
use duo_media::monitors::{MonitorInfo, VirtualDisplay, VirtualState};
use serde_json::{json, Value};

use crate::codelink::{CodeEnv, Stage};
use crate::discovery::{DiscoveryService, SelfInfo};
use crate::rendezvous::Rendezvous;
use crate::net::{local_addrs, parse_addr, resolve_addr, NetworkInfo};
use crate::receiver::{HiddenByUser, Listener, PresentSpec, ReceiverControl, ReceiverOptions};
use crate::sender::{SenderOptions, SourceSpec};
use crate::session::{Ctx, End};
use crate::status::{unix_ms, Phase, SessionStatus, Status};
use duo_core::rdv::{RdvKeys, CODE_TTL_MS};

/// "Açılışta Başlat": the app gives the real one (the HKCU Run value); tests give a fake.
pub trait Autostart: Send + Sync {
    fn is_enabled(&self) -> bool;
    /// Returns the state afterwards.
    fn set_enabled(&self, on: bool) -> Result<bool, String>;
}

/// What the UI asked the sender to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Request {
    Pair { addr: SocketAddr },
    Connect { id: String },
}

/// "Bağlantıyı Test Et" with a paired receiver, in its own slot: what clears or replaces `request` (Durdur, a
/// connection, the automatic codec fallback) cannot drop it. A running session ends first and comes back afterwards:
/// `resume` is the receiver it was with, asked for again even with automatic connection off.
struct TestRequest {
    id: String,
    resume: Option<String>,
}

/// "Kodla Bağlan": the code in use on this PC.
struct CodeRt {
    keys: Arc<RdvKeys>,
    /// Made here (shown with its countdown) or typed here.
    mine: bool,
    cancel: Arc<AtomicBool>,
    /// Unix ms until which attempts go on. A code shown here: 10 minutes from its making; after a session found by
    /// the code ended: 10 minutes from then (both sides apply the same rule, so they come back to each other).
    until_ms: AtomicU64,
    /// A session ran on this code (a typed code whose first attempt failed is not tried again by itself).
    connected_once: AtomicBool,
}

impl CodeRt {
    fn live(&self) -> bool {
        !self.cancel.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
struct Caps {
    gpu: String,
    encoders: Option<Vec<CodecSupport>>,
    decoders: Option<Vec<CodecSupport>>,
    decoders_sw: Option<Vec<CodecSupport>>,
}

struct SenderRt {
    discovery: Option<DiscoveryService>,
    worker: Option<JoinHandle<()>>,
}

struct ReceiverRt {
    discovery: Option<DiscoveryService>,
    listener: Option<Listener>,
    control: Arc<ReceiverControl>,
}

enum RoleRt {
    None,
    Sender(SenderRt),
    Receiver(ReceiverRt),
}

/// Options for tests and the command line: where things bind.
#[derive(Debug, Clone)]
pub struct ServiceOptions {
    pub dir: PathBuf,
    /// 0.0.0.0 normally; 127.0.0.1 in tests.
    pub bind_ip: IpAddr,
    /// Broadcast discovery queries on the LAN (off in tests).
    pub broadcast: bool,
    /// Probe the codecs (off in tests that have no GPU work to do).
    pub probe_caps: bool,
    /// Receiver: show the picture offscreen instead of a window (tests).
    pub offscreen: bool,
    /// Local port of the sender's discovery socket (0 = any).
    pub query_port: u16,
    /// Tests: share a synthetic picture instead of a monitor.
    pub source_override: Option<SourceSpec>,
    /// Tests: the sender's media port (default: the settings' media port).
    pub sender_media_port: Option<u16>,
    /// Tests: discovery queries also go here (broadcast is off on 127.0.0.1).
    pub extra_targets: Vec<SocketAddr>,
    /// Hold the global shortcut (Ctrl+Alt+D) while the setting is on (off in tests).
    pub global_hotkey: bool,
    /// "Genişlet" changes the display setup through this: the real one in the app, a read-only one in tests (it can
    /// look, every change fails), so a test never touches this PC's monitors.
    pub display: Arc<dyn duo_media::vdisplay::DisplayApi>,
    pub driver_modes: Arc<dyn duo_media::vdisplay::DriverModes>,
    /// "Dosya Aktarımı": where files from the other computer go (Downloads\DuoScreen; a temp folder in tests).
    pub files_dir: PathBuf,
}

impl ServiceOptions {
    pub fn app(dir: PathBuf) -> ServiceOptions {
        ServiceOptions {
            dir,
            bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            broadcast: true,
            probe_caps: true,
            offscreen: false,
            query_port: 0,
            source_override: None,
            sender_media_port: None,
            extra_targets: vec![],
            global_hotkey: true,
            display: Arc::new(duo_media::vdisplay::Win32Display),
            driver_modes: Arc::new(duo_media::vdisplay::VddDriver),
            files_dir: duo_media::shellfiles::received_dir(),
        }
    }
}

struct Inner {
    opts: ServiceOptions,
    settings: Mutex<Settings>,
    settings_note: LoadNote,
    identity: Arc<Identity>,
    trust: Arc<Mutex<TrustStore>>,
    status: Arc<Status>,
    autostart: Box<dyn Autostart>,
    caps: Mutex<Caps>,
    monitors: Mutex<Vec<MonitorInfo>>,
    /// The virtual display's state (read only; refreshed every 2 s).
    virtual_display: Mutex<VirtualDisplay>,
    /// The networks this PC is on, with Windows' category (a "Public" one blocks the other computer).
    networks: Mutex<Vec<NetworkInfo>>,
    /// "Genişlet": the virtual display on the desktop for sessions, off afterwards.
    extend: Arc<crate::extend::Extend>,
    role: Mutex<RoleRt>,
    /// Sender: what the user asked for; the worker takes it.
    request: Mutex<Option<Request>>,
    test_request: Mutex<Option<TestRequest>>,
    /// Sender: stops the running session (disconnect, settings change); the worker clears it.
    session_stop: Arc<AtomicBool>,
    /// Sender: no automatic connection until the user asks again.
    hold: AtomicBool,
    /// Stops the role's threads (role change, quit).
    role_stop: Arc<AtomicBool>,
    version: AtomicU64,
    pairing_shown_at: AtomicU64,
    quit: AtomicBool,
    /// One settings change at a time: the UI saves while the user types, and two saves that both restart the role
    /// would interleave (one resets the stop flags while the other waits for the old sender loop, which then never
    /// stops) and leave two sender loops, or a receiver with no listener.
    saving: Mutex<()>,
    /// Role stop/start never overlap (settings, quit).
    role_change: Mutex<()>,
    /// Sender loops running (tests: exactly one per sender role).
    sender_loops: AtomicUsize,
    /// Receivers on which HEVC 4:4:4 chosen by "Automatic" failed to decode in this run: H.264 for them from now on.
    sharp_failed: Mutex<std::collections::HashSet<String>>,
    /// Sessions in a row that ended because the graphics card's encoder failed (reset by one that streamed).
    encoder_failures: std::sync::atomic::AtomicU32,
    /// The graphics card's encoder failed [`ENCODER_FAILURES_TO_FALL_BACK`] times in a row in this run: the software
    /// encoder from now on (until the app starts again).
    hw_encoder_failed: AtomicBool,
    /// "Son Oturumlar" (sessions.json).
    history: Mutex<crate::history::History>,
    /// Windows gave us the global shortcut (another program may hold it).
    /// duo_media::hotkey::OFF / HELD / TAKEN
    hotkey_state: AtomicU8,
    /// Receiver: the user closed the picture (Esc); kept across sessions and role restarts (a new name or port in
    /// Settings) so a session that comes back by itself does not open it again.
    hidden_by_user: Arc<Mutex<Option<HiddenByUser>>>,
    /// Sender: the user asked for this share (Paylaşımı Başlat, tray, Ctrl+Alt+D, pairing) and no offer has told the
    /// receiver yet; the next offer takes it (`StreamConfig::user_started`). Automatic restarts never set it.
    user_start: Arc<AtomicBool>,
    /// Sender: the running session ends only to start again at once with other settings (the receiver keeps its
    /// picture on the screen until then).
    coming_back: Arc<AtomicBool>,
    /// Sender: the id of the receiver it was last told to connect to. While a session is being set up the status does not
    /// know whom it is with yet; a second changed setting in that moment starts the same one again.
    going_to: Mutex<String>,
    /// Receiver: the picture the user had closed in the run before this one (`CLOSED_FILE`), until the app says
    /// whether this start is an update's restart (`keep_closed_picture_after_update`).
    closed_before: Mutex<Option<String>>,
    /// "Dosya Aktarımı": the running session's file transfer, for the window, the tray and the picture.
    files: Arc<crate::files::FileHub>,
    /// "Sunum Modu": whether DuoScreen's notices wait now and what the card says about Windows' (every 500 ms).
    presentation: Mutex<crate::presentation::PresentationStatus>,
    /// "Kodla Bağlan": the code in use (None = off).
    code: Mutex<Option<Arc<CodeRt>>>,
    /// Tests: an in-process relay and STUN servers instead of ntfy.sh and the public STUN servers.
    code_env_override: Mutex<Option<CodeEnvOverride>>,
}

/// Tests: the relay and the STUN servers "Kodla Bağlan" uses instead of the real ones.
type CodeEnvOverride = (Arc<dyn Rendezvous>, Vec<String>);

/// Receiver: the sender whose picture the user closed (Esc), written while it is closed. An update restarts the app
/// by itself, and the picture must not open because of that; a start by the user (or after a reboot) forgets it.
pub const CLOSED_FILE: &str = "picture_closed.txt";

/// The running app. Cheap to clone (an `Arc`).
#[derive(Clone)]
pub struct Service(Arc<Inner>);

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "DuoScreen".into())
}

/// Whether the UI is in Turkish: "tr" / "en" as chosen, "auto" = the Windows display language (the UI's own "auto"
/// reads the same language through the web view). The engine's own texts and the tray menu follow it.
pub fn ui_turkish(pref: LangPref) -> bool {
    match pref {
        LangPref::Tr => true,
        LangPref::En => false,
        LangPref::Auto => {
            // primary language of the Windows display language: 0x1F = Turkish
            let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
            id & 0x3FF == 0x1F
        }
    }
}

impl Service {
    pub fn start(opts: ServiceOptions, autostart: Box<dyn Autostart>) -> Result<Service> {
        std::fs::create_dir_all(&opts.dir)?;
        let (settings, note) = Settings::load(&opts.dir.join("settings.json"), &computer_name());
        duo_core::lang::set_turkish(ui_turkish(settings.lang));
        let (identity, _) = crate::keystore::load_or_create(&opts.dir)?;
        let trust = TrustStore::load(&opts.dir.join("trusted.json"));
        let history = crate::history::History::load(&opts.dir);
        // read now, before the housekeeping thread writes the file again (see `CLOSED_FILE`)
        let closed_before = std::fs::read_to_string(opts.dir.join(CLOSED_FILE)).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let extend = Arc::new(crate::extend::Extend::new(opts.display.clone(), opts.driver_modes.clone(), &opts.dir));
        // a virtual display a crashed run left on goes off (no session runs yet)
        extend.recover();
        let files = crate::files::FileHub::new(opts.files_dir.clone());
        let inner = Inner {
            code: Mutex::new(None),
            code_env_override: Mutex::new(None),
            presentation: Mutex::new(Default::default()),
            files,
            extend,
            history: Mutex::new(history),
            hotkey_state: AtomicU8::new(duo_media::hotkey::OFF),
            opts,
            settings: Mutex::new(settings),
            settings_note: note,
            identity: Arc::new(identity),
            trust: Arc::new(Mutex::new(trust)),
            status: Arc::new(Status::default()),
            autostart,
            caps: Mutex::new(Caps::default()),
            monitors: Mutex::new(duo_media::monitors::list_monitors()),
            virtual_display: Mutex::new(VirtualDisplay::default()),
            networks: Mutex::new(vec![]),
            role: Mutex::new(RoleRt::None),
            request: Mutex::new(None),
            test_request: Mutex::new(None),
            session_stop: Arc::new(AtomicBool::new(false)),
            hold: AtomicBool::new(false),
            role_stop: Arc::new(AtomicBool::new(false)),
            version: AtomicU64::new(1),
            pairing_shown_at: AtomicU64::new(0),
            quit: AtomicBool::new(false),
            saving: Mutex::new(()),
            role_change: Mutex::new(()),
            sender_loops: AtomicUsize::new(0),
            sharp_failed: Mutex::new(Default::default()),
            encoder_failures: std::sync::atomic::AtomicU32::new(0),
            hw_encoder_failed: AtomicBool::new(false),
            hidden_by_user: Arc::new(Mutex::new(None)),
            user_start: Arc::new(AtomicBool::new(false)),
            coming_back: Arc::new(AtomicBool::new(false)),
            going_to: Mutex::new(String::new()),
            closed_before: Mutex::new(closed_before),
        };
        let s = Service(Arc::new(inner));
        let folder = s.0.files.dir().display().to_string();
        s.0.status.update_files(|f| f.folder = folder);
        if let (Ok(m), Ok(mut v)) = (s.0.monitors.lock(), s.0.virtual_display.lock()) {
            *v = duo_media::monitors::virtual_display(&m);
        }
        if s.0.opts.probe_caps {
            let s2 = s.clone();
            std::thread::Builder::new().name("duo-caps".into()).spawn(move || s2.probe_caps())?;
        }
        s.apply_priority();
        s.start_role();
        let s2 = s.clone();
        std::thread::Builder::new().name("duo-housekeeping".into()).spawn(move || s2.housekeeping())?;
        if s.0.opts.global_hotkey {
            let s3 = s.clone();
            std::thread::Builder::new().name("duo-hotkey".into()).spawn(move || {
                let inner = s3.0.clone();
                duo_media::hotkey::run(
                    duo_media::hotkey::DEFAULT,
                    || s3.settings().hotkey,
                    || {
                        s3.hotkey_pressed();
                    },
                    &inner.quit,
                    &inner.hotkey_state,
                )
            })?;
        }
        Ok(s)
    }

    pub fn settings(&self) -> Settings {
        self.0.settings.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn status(&self) -> Arc<Status> {
        self.0.status.clone()
    }

    pub fn settings_note(&self) -> LoadNote {
        self.0.settings_note.clone()
    }

    /// Changes whenever anything the UI shows changed.
    pub fn version(&self) -> u64 {
        let d = match self.0.role.lock().as_deref() {
            Ok(RoleRt::Sender(r)) => r.discovery.as_ref().map(|d| d.version.load(Ordering::Relaxed)).unwrap_or(0),
            _ => 0,
        };
        self.0.version.load(Ordering::Relaxed).wrapping_add(self.0.status.version.load(Ordering::Relaxed)).wrapping_add(d << 20)
    }

    fn bump(&self) {
        self.0.version.fetch_add(1, Ordering::Relaxed);
    }

    fn save(&self, s: &Settings) {
        let _ = s.save(&self.0.opts.dir.join("settings.json"));
    }

    // ------------------------------------------------------------------ commands

    /// Validated and clamped; restarts what the change needs.
    pub fn save_settings(&self, new: Settings) -> Value {
        let _one_at_a_time = self.0.saving.lock();
        let new = new.sanitized(&computer_name());
        let old = self.settings();
        if new == old {
            return self.state();
        }
        if let Ok(mut s) = self.0.settings.lock() {
            *s = new.clone();
        }
        self.save(&new);
        if new.lang != old.lang {
            duo_core::lang::set_turkish(ui_turkish(new.lang));
        }
        self.bump();
        if new.autostart != old.autostart {
            let _ = self.0.autostart.set_enabled(new.autostart);
        }
        if new.high_priority != old.high_priority {
            self.apply_priority();
        }
        if new.role != old.role || new.base_port != old.base_port || new.device_name != old.device_name {
            self.restart_role();
        } else {
            let sender_change = sender_change(&old, &new);
            let receiver_change = receiver_change(&old, &new);
            match new.role {
                // the stream starts again with the new values; the picture stays on the other screen meanwhile
                Role::Sender if sender_change => self.restart_session(),
                Role::Receiver if receiver_change => {
                    if let Ok(RoleRt::Receiver(r)) = self.0.role.lock().as_deref() {
                        if let Some(l) = r.listener.as_ref().filter(|l| l.has_session()) {
                            r.control.coming_back.store(true, Ordering::Relaxed);
                            l.end_session();
                        }
                    }
                }
                _ => {}
            }
        }
        self.state()
    }

    pub fn set_role(&self, role: Role) -> Value {
        let mut s = self.settings();
        if s.role == role {
            return self.state();
        }
        let first = s.role == Role::None;
        s.role = role;
        if first && role != Role::None {
            // "Açılışta Başlat" is on by default once a role is picked
            s.autostart = true;
            let _ = self.0.autostart.set_enabled(true);
        }
        self.save_settings(s)
    }

    pub fn set_autostart(&self, on: bool) -> Value {
        let r = self.0.autostart.set_enabled(on);
        let mut s = self.settings();
        s.autostart = on;
        if let Ok(mut x) = self.0.settings.lock() {
            *x = s.clone();
        }
        self.save(&s);
        if r.is_err() {
            // the UI sees settings.autostart != autostartActive and says "could not be saved"
        }
        self.bump();
        self.state()
    }

    pub fn pair_device(&self, id: &str) -> Value {
        let addr = self.found_addr(id);
        if let Some(addr) = addr {
            self.0.user_start.store(true, Ordering::Relaxed);
            self.request(Request::Pair { addr });
        }
        self.state()
    }

    /// An address or a computer name ("SALON-LAPTOP", "salon-laptop.local:39501"; looked up on the network).
    pub fn pair_address(&self, text: &str) -> Value {
        let port = self.settings().control_port();
        match resolve_addr(text, port) {
            Some(addr) => {
                self.0.user_start.store(true, Ordering::Relaxed);
                self.request(Request::Pair { addr })
            }
            None => self.0.status.set_error("errAddress", text.trim()),
        }
        self.state()
    }

    /// "Paylaşımı Başlat" (the window, the tray, Ctrl+Alt+D): the user's own start, so the receiver opens a picture
    /// it had closed with Esc (an automatic restart uses `request` directly and does not).
    pub fn connect_device(&self, id: &str) -> Value {
        self.0.user_start.store(true, Ordering::Relaxed);
        self.request(Request::Connect { id: id.to_string() });
        self.state()
    }

    /// "Bağlantıyı Test Et" (sender): about ten seconds with the paired receiver `id`; the outcome appears in the
    /// state's `linkTest`. Leaves "sharing on / off" as it was: a running session pauses for the test and returns.
    pub fn test_link(&self, id: &str) -> Value {
        if self.settings().role != Role::Sender || self.0.status.link_test().running {
            return self.state();
        }
        let name = self.0.trust.lock().ok().and_then(|t| t.find_id(id).map(|p| p.name.clone())).unwrap_or_default();
        self.0.status.begin_link_test(&name);
        // a session that is on (shown, hidden with Esc, or on its way) comes back after the test
        let ses = self.0.status.session();
        let resume = matches!(ses.phase, Phase::Streaming | Phase::Paused | Phase::Connecting).then_some(ses.peer_id).filter(|p| !p.is_empty());
        if let Ok(mut x) = self.0.test_request.lock() {
            *x = Some(TestRequest { id: id.to_string(), resume });
        }
        self.0.session_stop.store(true, Ordering::Relaxed);
        self.bump();
        self.state()
    }

    // ------------------------------------------------------------------ "Kodla Bağlan"

    /// Tests: "Kodla Bağlan" uses this relay and these STUN servers (nothing leaves the PC).
    pub fn set_code_env(&self, relay: Arc<dyn Rendezvous>, stun: Vec<String>) {
        if let Ok(mut o) = self.0.code_env_override.lock() {
            *o = Some((relay, stun));
        }
    }

    fn code_env(&self, s: &Settings) -> CodeEnv {
        let o = self.0.code_env_override.lock().ok().and_then(|o| o.clone());
        let (rdv, stun) = match o {
            Some((r, st)) => (r, st),
            None => (Arc::new(crate::rendezvous::Ntfy::new(&s.rendezvous_url)) as Arc<dyn Rendezvous>, CodeEnv::default_stun()),
        };
        CodeEnv { rdv, stun, bind_ip: self.0.opts.bind_ip, name: s.device_name.clone(), role: s.role }
    }

    /// "Yeni Kod": this PC shows a new code (10 minutes) and waits for the other computer to type it.
    pub fn code_new(&self) -> Value {
        match duo_core::rdv::new_code() {
            Ok(digits) => self.start_code(&digits, true),
            Err(e) => self.0.status.update_code(|c| {
                *c = crate::status::CodeLink { stage: "failed".into(), hint: "codeHintUdp".into(), detail: e.to_string(), ..Default::default() };
            }),
        }
        self.state()
    }

    /// "Bağlan" with the code the other computer shows.
    pub fn code_join(&self, text: &str) -> Value {
        match duo_core::rdv::parse_code(text) {
            Some(digits) => self.start_code(&digits, false),
            None => self.0.status.update_code(|c| {
                *c = crate::status::CodeLink { stage: "failed".into(), hint: "codeHintFormat".into(), ..Default::default() };
            }),
        }
        self.state()
    }

    /// "Vazgeç": no more attempts with the code (a session it found goes on).
    pub fn code_cancel(&self) -> Value {
        self.stop_code();
        self.0.status.update_code(|c| *c = Default::default());
        self.bump();
        self.state()
    }

    fn stop_code(&self) {
        if let Some(c) = self.0.code.lock().ok().and_then(|mut c| c.take()) {
            c.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn start_code(&self, digits: &str, mine: bool) {
        let s = self.settings();
        if s.role == Role::None {
            return;
        }
        self.stop_code();
        let until = unix_ms() + if mine { CODE_TTL_MS } else { crate::codelink::JOIN_WAIT_MS };
        let rt = Arc::new(CodeRt {
            keys: Arc::new(RdvKeys::derive(digits)),
            mine,
            cancel: Arc::new(AtomicBool::new(false)),
            until_ms: AtomicU64::new(until),
            connected_once: AtomicBool::new(false),
        });
        let shown = if mine { duo_core::rdv::format_code(digits) } else { String::new() };
        self.0.status.update_code(|c| {
            *c = crate::status::CodeLink { active: true, mine, code: shown, expires_at: if mine { until } else { 0 }, stage: "starting".into(), ..Default::default() };
        });
        if let Ok(mut c) = self.0.code.lock() {
            *c = Some(rt.clone());
        }
        match s.role {
            // the sender loop takes it (a running session to another receiver goes on until it ends)
            Role::Sender => {
                self.0.hold.store(false, Ordering::Relaxed);
                self.0.user_start.store(true, Ordering::Relaxed);
                // the user asked for this computer: a session with another one ends first
                self.0.session_stop.store(true, Ordering::Relaxed);
            }
            Role::Receiver => {
                let s2 = self.clone();
                let _ = std::thread::Builder::new().name("duo-code-rx".into()).spawn(move || s2.receiver_code_loop(rt));
            }
            Role::None => {}
        }
        self.bump();
    }

    /// The code in use, if attempts go on with it now.
    fn live_code(&self) -> Option<Arc<CodeRt>> {
        self.0.code.lock().ok().and_then(|c| c.clone()).filter(|c| c.live())
    }

    fn code_stage(&self, stage: Stage, peer: &str) {
        self.0.status.update_code(|c| {
            c.stage = stage.key().into();
            if !peer.is_empty() {
                c.peer_name = peer.to_string();
            }
            if stage == Stage::Starting {
                c.hint.clear();
                c.detail.clear();
            }
        });
    }

    /// One attempt with the code; `Some(link)` when the other computer was reached. A failure is shown with its
    /// hint; a typed code that never worked, or a code whose time is up, ends there.
    fn code_attempt(&self, code: &Arc<CodeRt>, s: &Settings, stop: &dyn Fn() -> bool) -> Option<crate::codelink::Link> {
        let env = self.code_env(s);
        let wait = code.until_ms.load(Ordering::Relaxed);
        match crate::codelink::find(&env, &code.keys, wait, stop, &|st, name| self.code_stage(st, name)) {
            Ok(link) => {
                code.connected_once.store(true, Ordering::Relaxed);
                self.0.status.update_code(|c| {
                    c.stage = "connected".into();
                    c.expires_at = 0;
                    c.peer_name = link.peer_name.clone();
                    c.hint.clear();
                    c.detail.clear();
                });
                Some(link)
            }
            Err(f) if f.stopped => None,
            Err(f) => {
                let expired = unix_ms() >= code.until_ms.load(Ordering::Relaxed);
                let give_up = expired || !(code.mine || code.connected_once.load(Ordering::Relaxed));
                self.0.status.update_code(|c| {
                    c.stage = if expired && code.mine && f.hint == "codeHintNotFound" { "expired".into() } else { "failed".into() };
                    c.hint = f.hint.into();
                    c.detail = f.detail.clone();
                    if give_up {
                        c.active = false;
                        c.code.clear();
                    }
                });
                if give_up {
                    code.cancel.store(true, Ordering::Relaxed);
                } else {
                    // a moment before the next attempt (the other side tries again too)
                    let t0 = now_us();
                    while now_us() - t0 < 2_000_000 && !stop() {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                self.bump();
                None
            }
        }
    }

    /// After a session found by the code: attempts go on for 10 more minutes (the other side does the same).
    fn code_session_ended(&self, code: &Arc<CodeRt>, end: &End) {
        let user_end = matches!(end, End::Error { key: "peerClosed", .. }) || !matches!(end, End::Stopped | End::Error { retry: true, .. });
        if user_end || !code.live() {
            code.cancel.store(true, Ordering::Relaxed);
            self.0.status.update_code(|c| {
                c.active = false;
                c.stage.clear();
                c.code.clear();
            });
        } else {
            let until = unix_ms() + CODE_TTL_MS;
            code.until_ms.store(until, Ordering::Relaxed);
            self.0.status.update_code(|c| {
                c.stage = "published".into();
                c.expires_at = if code.mine { until } else { 0 };
            });
        }
        self.bump();
    }

    /// Receiver: attempts with the code, one after another; each path found runs as a session of the listener.
    fn receiver_code_loop(&self, code: Arc<CodeRt>) {
        while code.live() && !self.0.role_stop.load(Ordering::Relaxed) {
            let s = self.settings();
            let server = match self.0.role.lock().as_deref() {
                Ok(RoleRt::Receiver(r)) => r.listener.as_ref().map(|l| l.link_server()),
                _ => None,
            };
            let Some(server) = server else {
                // no listener (its port was taken): nothing could take a session; the card says so
                code.cancel.store(true, Ordering::Relaxed);
                self.0.status.update_code(|c| {
                    *c = crate::status::CodeLink { stage: "failed".into(), hint: "codeHintBlocked".into(), detail: "no listener".into(), ..Default::default() };
                });
                self.bump();
                break;
            };
            let (cancel, rs) = (code.cancel.clone(), self.0.role_stop.clone());
            let stop = move || cancel.load(Ordering::Relaxed) || rs.load(Ordering::Relaxed);
            let Some(link) = self.code_attempt(&code, &s, &stop) else { continue };
            let end = match server.serve_link(link) {
                Ok(()) => {
                    // the listener's session put its end in the status: a refused pairing or a computer that is not
                    // paired ends the code; a dropped connection does not
                    let st = self.0.status.session();
                    if st.phase == Phase::Error && !st.error.is_empty() {
                        let retry = matches!(st.error.as_str(), "errNetwork" | "errTimeout" | "errHandshake" | "errPeerBusy" | "errUnknown");
                        End::err("errNetwork", st.error_detail, retry)
                    } else {
                        End::Stopped
                    }
                }
                Err(detail) => {
                    self.0.status.update_code(|c| {
                        c.stage = "failed".into();
                        c.hint = "codeHintBlocked".into();
                        c.detail = detail.clone();
                    });
                    End::err("errHandshake", detail, true)
                }
            };
            self.code_session_ended(&code, &end);
        }
    }

    /// Sender: one turn of the loop with the code: find the receiver, run the session, decide what comes next.
    fn sender_code_turn(&self, code: &Arc<CodeRt>, s: &Settings) {
        let (cancel, ss, rs) = (code.cancel.clone(), self.0.session_stop.clone(), self.0.role_stop.clone());
        let stop = move || cancel.load(Ordering::Relaxed) || ss.load(Ordering::Relaxed) || rs.load(Ordering::Relaxed);
        let Some(link) = self.code_attempt(code, s, &stop) else { return };
        let opt = self.sender_options(s, false);
        let ctx = self.ctx(self.0.session_stop.clone());
        let watch = self.watch_role_stop();
        duo_media::sched::keep_awake(true);
        self.0.coming_back.store(false, Ordering::Relaxed);
        let end = crate::sender::run(&ctx, &opt, link, true);
        duo_media::sched::keep_awake(false);
        watch.store(true, Ordering::Relaxed);
        let real_end = self.0.hold.load(Ordering::Relaxed) || self.0.role_stop.load(Ordering::Relaxed) || matches!(&end, End::Error { key: "peerClosed", .. });
        self.0.extend.session_ended(now_us(), real_end);
        match &end {
            End::Stopped => self.0.status.reset(Phase::Idle),
            End::Error { key: "peerClosed", .. } => {
                self.0.hold.store(true, Ordering::Relaxed);
                self.0.extend.session_ended(now_us(), true);
                self.0.status.reset(Phase::Idle);
            }
            End::Error { key, detail, .. } => self.0.status.set_error(key, detail),
        }
        self.code_session_ended(code, &end);
        if matches!(end, End::Error { retry: true, .. }) {
            let t0 = now_us();
            while now_us() - t0 < 1_000_000 && !self.0.session_stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    /// The sender loop runs the requested link test (no session is running then).
    fn run_link_test(&self, id: &str, s: &Settings) {
        let st = self.0.status.clone();
        let target: Option<crate::sender::Target> = match self.found_addr(id).or_else(|| self.last_addr(id, s.control_port())) {
            Some(a) => Some(a.into()),
            // "Kodla Bağlan": the receiver is not on this network, the code finds it
            None => self.live_code().and_then(|c| {
                let rs = self.0.role_stop.clone();
                let stop = move || rs.load(Ordering::Relaxed);
                self.code_attempt(&c, s, &stop).map(Into::into)
            }),
        };
        let r = match target {
            Some(t) => {
                let opt = crate::linktest::TestOptions { seconds: 0, bind_ip: Some(self.0.opts.bind_ip), rx_loss: None };
                let progress = |p: f64| st.update_link_test(|l| l.progress = p);
                // only a role change or quitting ends a test: the "stop the session" flag the request itself raised
                // may land after the loop cleared it, and would end the test before it began
                crate::linktest::run(&self.ctx(self.0.role_stop.clone()), t, &opt, &progress)
            }
            None => Err(End::err("errNetwork", duo_core::lang::t("bilgisayarın adresi bilinmiyor", "the computer's address is not known"), false)),
        };
        st.update_link_test(|l| {
            l.running = false;
            match r {
                Ok(res) => {
                    l.result = Some(res);
                    l.progress = 1.0;
                }
                Err(End::Error { key, detail, .. }) => {
                    l.error = key.to_string();
                    l.error_detail = detail;
                }
                Err(End::Stopped) => {}
            }
        });
        self.bump();
    }

    pub fn confirm_pairing(&self, accept: bool) -> Value {
        self.0.status.answer_pairing(accept);
        self.state()
    }

    pub fn forget_device(&self, id: &str) -> Value {
        if let Ok(mut t) = self.0.trust.lock() {
            let _ = t.remove(id);
        }
        if self.0.status.session().peer_id == id {
            self.disconnect();
        }
        self.bump();
        self.state()
    }

    /// Sender: stop sharing (no automatic reconnection until "connect"). Receiver: end the session (the sender
    /// is told the user closed it, so it does not come back by itself). An error shown while no session runs
    /// (the sender between retries, the receiver after the sender went away) is cleared: the button must do
    /// something visible, and the sender's loop never leaves an error by itself.
    pub fn disconnect(&self) -> Value {
        let in_error = self.0.status.session().phase == Phase::Error;
        // "Kodla Bağlan": the user ended it; the code does not bring the session back
        if self.live_code().is_some_and(|c| c.connected_once.load(Ordering::Relaxed)) {
            self.stop_code();
            self.0.status.update_code(|c| *c = Default::default());
        }
        match self.settings().role {
            Role::Sender => {
                self.0.hold.store(true, Ordering::Relaxed);
                self.0.user_start.store(false, Ordering::Relaxed);
                self.0.coming_back.store(false, Ordering::Relaxed);
                if let Ok(mut g) = self.0.going_to.lock() {
                    g.clear();
                }
                if let Ok(mut r) = self.0.request.lock() {
                    *r = None;
                }
                self.0.session_stop.store(true, Ordering::Relaxed);
                // "Durdur": the virtual display goes as soon as the session has ended
                self.0.extend.session_ended(now_us(), true);
                if in_error {
                    self.0.status.reset(Phase::Idle);
                }
            }
            Role::Receiver => {
                // the user ended it here: the next session (a new start by the other user) shows the picture
                if let Ok(mut m) = self.0.hidden_by_user.lock() {
                    *m = None;
                }
                if let Ok(RoleRt::Receiver(r)) = self.0.role.lock().as_deref() {
                    match &r.listener {
                        // only a running session is "closed by the user" (a flag left set would end the next
                        // session as if the user had closed it, and the sender would stop coming back)
                        Some(l) if l.has_session() => {
                            r.control.user_closed.store(true, Ordering::Relaxed);
                            l.end_session();
                            r.control.end_for_good();
                        }
                        // between two sessions of one (a changed setting): the picture still on the screen goes, and
                        // the sender is told when it comes back
                        _ if r.control.expects() => r.control.end_for_good(),
                        _ if in_error => self.0.status.reset(Phase::Idle),
                        _ => {}
                    }
                }
            }
            Role::None => {}
        }
        self.bump();
        self.state()
    }

    /// The global shortcut (Ctrl+Alt+D): the sender starts or stops sharing, the receiver opens the picture again
    /// after Esc.
    pub fn hotkey_pressed(&self) -> Value {
        match self.settings().role {
            Role::Sender => self.toggle_sharing(),
            Role::Receiver => {
                let s = self.0.status.session();
                // also between two sessions (the connection coming back by itself): the next one opens the picture
                let kept = self.0.hidden_by_user.lock().map(|m| m.is_some()).unwrap_or(false);
                if (s.phase == Phase::Streaming && s.stream_hidden) || kept {
                    self.show_stream()
                } else {
                    self.state()
                }
            }
            Role::None => self.state(),
        }
    }

    /// "Uyandır": Wake-on-LAN magic packets for a paired receiver, as broadcasts on the local network.
    pub fn wake_device(&self, id: &str) -> Result<usize> {
        let (macs, last) = {
            let t = self.0.trust.lock().map_err(|_| anyhow::anyhow!("trust"))?;
            let p = t.find_id(id).ok_or_else(|| anyhow::anyhow!(duo_core::lang::t("bu bilgisayar eşleştirilmemiş", "this computer is not paired")))?;
            (p.macs.clone(), p.last_addr.clone())
        };
        if macs.is_empty() {
            anyhow::bail!(duo_core::lang::t(
                "bu bilgisayarın ağ kartı adresi henüz bilinmiyor: bir kez bağlanınca öğrenilir",
                "this computer's network card address is not known yet: it is learnt in a session"
            ));
        }
        let bc: Vec<Ipv4Addr> = local_addrs().iter().map(|a| a.broadcast).collect();
        crate::wol::send(&macs, &crate::wol::targets(&bc, crate::wol::last_ip(&last), crate::wol::PORT))
    }

    /// Receiver: the full-screen picture again after Esc (the window's button, the tray, Ctrl+Alt+D). Also between
    /// sessions: the next one opens it.
    pub fn show_stream(&self) -> Value {
        if let Ok(mut m) = self.0.hidden_by_user.lock() {
            *m = None;
        }
        if let Ok(RoleRt::Receiver(r)) = self.0.role.lock().as_deref() {
            r.control.show.store(true, Ordering::Relaxed);
        }
        self.state()
    }

    /// "Dosya Aktarımı": sends files and folders to the other computer through the running session (the window's
    /// drop and buttons, the tray's "Dosya Gönder…"). When it cannot go (no session, the setting is off, the other
    /// computer does not take files) the reason is the last outcome, so the window and the toast say why.
    pub fn send_files(&self, paths: Vec<PathBuf>) -> Value {
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| !p.as_os_str().is_empty()).collect();
        let refused = if !self.settings().file_transfer {
            Some("fileErrOff")
        } else if !self.0.files.connected() {
            let s = self.0.status.session();
            let session = matches!(s.phase, Phase::Streaming | Phase::Paused);
            Some(if session && !s.files { "fileErrPeerOff" } else { "fileErrNoSession" })
        } else {
            self.0.files.send(paths.clone()).err()
        };
        if let Some(key) = refused {
            let name = paths.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let o = crate::status::FileOutcome { incoming: false, ok: false, name, items: paths.len() as u32, reason: key.into(), ..Default::default() };
            self.0.status.file_outcome(o, false);
        }
        self.state()
    }

    /// "İptal": stops the transfer on its way (either direction; the other computer is told).
    pub fn cancel_transfer(&self) -> Value {
        self.0.files.cancel();
        self.state()
    }

    /// Where files from the other computer go (Downloads\DuoScreen).
    pub fn files_dir(&self) -> PathBuf {
        self.0.files.dir().to_path_buf()
    }

    /// Receiver: closes the full-screen picture as if Esc was pressed on it (tests: an offscreen picture has no
    /// window to press Esc on).
    pub fn hide_stream(&self) -> Value {
        if let Ok(RoleRt::Receiver(r)) = self.0.role.lock().as_deref() {
            r.control.hide.store(true, Ordering::Relaxed);
        }
        self.state()
    }

    /// The app was restarted by an update (not by the user): a picture the user had closed before stays closed.
    pub fn keep_closed_picture_after_update(&self) {
        let peer = self.0.closed_before.lock().ok().and_then(|mut c| c.take());
        if let (Some(peer), Ok(mut m)) = (peer, self.0.hidden_by_user.lock()) {
            if m.is_none() {
                *m = Some(HiddenByUser { peer });
            }
        }
    }

    /// Receiver (tests): the picture's numbers in the running session (a second old at most), or the last one.
    pub fn present_stats(&self) -> Option<duo_media::present::PresentStats> {
        match self.0.role.lock().as_deref() {
            Ok(RoleRt::Receiver(r)) => r.control.last_present.lock().ok().and_then(|p| *p),
            _ => None,
        }
    }

    /// Sender (tray): sharing on/off.
    pub fn toggle_sharing(&self) -> Value {
        let ses = self.0.status.session();
        if sharing_active(&ses) {
            self.disconnect()
        } else if ses.phase == Phase::Pairing {
            // the window's button is disabled while the codes are compared: the pairing dialog decides
            self.state()
        } else {
            // what the window's "Paylaşımı Başlat" connects to: a paired receiver that is online and not busy
            match self.start_target() {
                Some(id) => self.connect_device(&id),
                None => {
                    // the user's own start, also when it waits for the receiver to come online
                    self.0.user_start.store(true, Ordering::Relaxed);
                    self.0.hold.store(false, Ordering::Relaxed);
                    self.bump();
                    self.state()
                }
            }
        }
    }

    /// The receiver "Paylaşımı Başlat" connects to (`startTarget` in src/lib/options.ts): the first paired
    /// receiver by name that is on the network now and not busy.
    fn start_target(&self) -> Option<String> {
        let peers = match self.0.role.lock().as_deref() {
            Ok(RoleRt::Sender(r)) => r.discovery.as_ref().map(|d| d.peers()).unwrap_or_default(),
            _ => vec![],
        };
        let trust = self.0.trust.lock().ok()?;
        let mut ready: Vec<_> = peers.iter().filter(|p| p.role != Role::Sender && !p.busy && trust.find_id(&p.id).is_some()).collect();
        ready.sort_by_key(|p| p.name.to_lowercase());
        ready.first().map(|p| p.id.clone())
    }

    pub fn shutdown(&self) {
        self.0.quit.store(true, Ordering::Relaxed);
        let _g = self.0.role_change.lock();
        self.stop_role();
        duo_media::sched::set_process_priority(false);
    }

    /// Sender: the running session ends and the same receiver is connected again at once (new settings, the virtual
    /// display came on). With no session there is nothing to restart.
    fn restart_session(&self) {
        let s = self.0.status.session();
        let id = match s.phase {
            Phase::Connecting if s.peer_id.is_empty() => self.0.going_to.lock().map(|g| g.clone()).unwrap_or_default(),
            Phase::Streaming | Phase::Paused | Phase::Connecting => s.peer_id,
            _ => String::new(),
        };
        if !id.is_empty() {
            self.0.coming_back.store(true, Ordering::Relaxed);
            self.request(Request::Connect { id });
        } else {
            self.0.session_stop.store(true, Ordering::Relaxed);
        }
    }

    fn request(&self, r: Request) {
        self.0.hold.store(false, Ordering::Relaxed);
        if let Ok(mut x) = self.0.request.lock() {
            *x = Some(r);
        }
        // a running session to another receiver ends first
        self.0.session_stop.store(true, Ordering::Relaxed);
        self.bump();
    }

    fn found_addr(&self, id: &str) -> Option<SocketAddr> {
        let found = match self.0.role.lock().as_deref() {
            Ok(RoleRt::Sender(r)) => r.discovery.as_ref().and_then(|d| d.find(id)),
            _ => None,
        };
        found.and_then(|p| p.addr.parse().ok())
    }

    /// "Yüksek Öncelik" holds now: the process stands above the ordinary ones.
    pub fn stands_ahead(&self) -> bool {
        let s = self.settings();
        s.role == Role::Sender && s.high_priority
    }

    fn apply_priority(&self) {
        duo_media::sched::set_process_priority(self.stands_ahead());
    }

    // ------------------------------------------------------------------ roles

    fn restart_role(&self) {
        let _g = self.0.role_change.lock();
        self.stop_role();
        self.apply_priority();
        self.start_role();
    }

    /// Sender loops running now (one while the role is "sender", none otherwise).
    pub fn sender_loops(&self) -> usize {
        self.0.sender_loops.load(Ordering::Relaxed)
    }

    fn stop_role(&self) {
        // a code belongs to the role it was made for
        self.stop_code();
        self.0.status.update_code(|c| *c = Default::default());
        self.0.role_stop.store(true, Ordering::Relaxed);
        self.0.session_stop.store(true, Ordering::Relaxed);
        let old = self.0.role.lock().map(|mut r| std::mem::replace(&mut *r, RoleRt::None)).unwrap_or(RoleRt::None);
        match old {
            RoleRt::Sender(mut s) => {
                if let Some(w) = s.worker.take() {
                    let _ = w.join();
                }
                drop(s.discovery.take());
            }
            RoleRt::Receiver(mut r) => {
                if let Some(mut l) = r.listener.take() {
                    l.stop();
                }
                drop(r.discovery.take());
            }
            RoleRt::None => {}
        }
        // no sender any more (role change, quit): the virtual display DuoScreen put on goes off
        self.0.extend.release_now();
        // the sender loop has ended: a test it had not started yet (or was running) is over
        if let Ok(mut t) = self.0.test_request.lock() {
            *t = None;
        }
        self.0.status.end_link_test();
        self.0.status.reset(Phase::Idle);
    }

    fn start_role(&self) {
        if self.0.quit.load(Ordering::Relaxed) {
            return;
        }
        let s = self.settings();
        self.0.role_stop.store(false, Ordering::Relaxed);
        self.0.session_stop.store(false, Ordering::Relaxed);
        let ip = self.0.opts.bind_ip;
        let me = |port: u16| SelfInfo { id: self.0.identity.device_id(), name: s.device_name.clone(), control_port: port, busy: false };
        let rt = match s.role {
            Role::None => RoleRt::None,
            Role::Sender => {
                let disc = DiscoveryService::browser(SocketAddr::new(ip, self.0.opts.query_port), s.discovery_port(), me(0), self.0.opts.broadcast);
                if let Err(e) = &disc {
                    self.0.status.set_error("errPortInUse", &format!("{e:#}"));
                }
                let s2 = self.clone();
                let worker = std::thread::Builder::new().name("duo-sender-loop".into()).spawn(move || s2.sender_loop()).ok();
                RoleRt::Sender(SenderRt { discovery: disc.ok(), worker })
            }
            Role::Receiver => {
                let mut error = None;
                let disc = DiscoveryService::responder(SocketAddr::new(ip, s.discovery_port()), me(s.control_port()));
                if let Err(e) = &disc {
                    error = Some(format!("{e:#}"));
                }
                let control = Arc::new(ReceiverControl { hidden_by_user: self.0.hidden_by_user.clone(), ..Default::default() });
                let s2 = self.clone();
                let s3 = self.clone();
                let ctx = self.ctx(self.0.role_stop.clone());
                let listener = Listener::start(
                    SocketAddr::new(ip, s.control_port()),
                    ctx,
                    Arc::new(move || s2.receiver_options()),
                    control.clone(),
                    Arc::new(move |e| s3.receiver_ended(e)),
                );
                if let Err(e) = &listener {
                    error = Some(format!("{e:#}"));
                }
                if let Some(e) = &error {
                    self.0.status.set_error("errPortInUse", e);
                } else {
                    self.0.status.set_phase(Phase::Idle);
                }
                RoleRt::Receiver(ReceiverRt { discovery: disc.ok(), listener: listener.ok(), control })
            }
        };
        if let Ok(mut r) = self.0.role.lock() {
            *r = rt;
        }
        self.bump();
    }

    fn ctx(&self, stop: Arc<AtomicBool>) -> Ctx {
        Ctx {
            identity: self.0.identity.clone(),
            name: self.settings().device_name,
            trust: self.0.trust.clone(),
            status: self.0.status.clone(),
            stop,
        }
    }

    fn receiver_options(&self) -> ReceiverOptions {
        let s = self.settings();
        let decoders = self.wait_decoders(s.software_decode);
        let ip = self.0.opts.bind_ip;
        ReceiverOptions {
            present: if self.0.opts.offscreen {
                PresentSpec::Offscreen { width: 1920, height: 1080 }
            } else {
                PresentSpec::Window { monitor: s.present_monitor.clone(), allow_tearing: s.allow_tearing }
            },
            media_bind: SocketAddr::new(ip, s.media_port()),
            rx_loss: None,
            rx_jitter_us: 0,
            input_script: vec![],
            clip_board: None,
            decoders,
            gpu: self.0.caps.lock().map(|c| c.gpu.clone()).unwrap_or_default(),
            snapshot: None,
            files: Some(self.0.files.clone()),
            digitizers: None,
            // an offscreen service (tests) never plays a sound
            audio_out: if self.0.opts.offscreen { crate::audio::AudioOut::Off } else { crate::audio::AudioOut::Device },
            live: Some(self.live_settings()),
            settings: s,
        }
    }

    fn receiver_ended(&self, e: End) {
        if let End::Error { .. } = e {
            // the listener's session already put the error into the status; nothing else to do
        }
        self.bump();
    }

    /// The sender's loop: take a request or find the paired receiver, run a session, reconnect after a drop.
    fn sender_loop(&self) {
        struct Count<'a>(&'a AtomicUsize);
        impl Drop for Count<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
        self.0.sender_loops.fetch_add(1, Ordering::Relaxed);
        let _count = Count(&self.0.sender_loops);
        let mut backoff_s = 1u64;
        let mut next_try = 0u64;
        let mut blocked: Option<String> = None; // a receiver that refused: not again until the user asks
        while !self.0.role_stop.load(Ordering::Relaxed) {
            self.0.session_stop.store(false, Ordering::Relaxed);
            let s = self.settings();
            if let Some(TestRequest { id, resume }) = self.0.test_request.lock().ok().and_then(|mut r| r.take()) {
                self.0.status.reset(Phase::Idle);
                self.run_link_test(&id, &s);
                next_try = 0;
                // the session that ran before comes back (unless something else was asked for meanwhile)
                if let (Some(r), Ok(mut x)) = (resume, self.0.request.lock()) {
                    if x.is_none() && !self.0.hold.load(Ordering::Relaxed) {
                        *x = Some(Request::Connect { id: r });
                    }
                }
                continue;
            }
            let req = self.0.request.lock().ok().and_then(|mut r| r.take());
            if let Ok(mut g) = self.0.going_to.lock() {
                match &req {
                    Some(Request::Connect { id }) => g.clone_from(id),
                    _ => g.clear(),
                }
            }
            // "Kodla Bağlan": the code goes first unless the user asked for a computer on the network (a request
            // whose computer is not found there falls back to the code too)
            let code = self.live_code();
            if let Some(c) = &code {
                let reachable = match &req {
                    Some(Request::Pair { .. }) => true,
                    Some(Request::Connect { id }) => self.found_addr(id).or_else(|| self.last_addr(id, s.control_port())).is_some(),
                    None => false,
                };
                if !reachable && !self.0.hold.load(Ordering::Relaxed) {
                    self.sender_code_turn(c, &s);
                    next_try = 0;
                    self.bump();
                    continue;
                }
            }
            let (target, want_pair) = match req {
                Some(Request::Pair { addr }) => (Some(addr), true),
                Some(Request::Connect { id }) => {
                    blocked = None;
                    (self.found_addr(&id).or_else(|| self.last_addr(&id, s.control_port())), false)
                }
                None => {
                    if self.0.hold.load(Ordering::Relaxed) || !s.auto_connect || now_us() < next_try {
                        (None, false)
                    } else {
                        (self.auto_target(&s, blocked.as_deref()), false)
                    }
                }
            };
            let Some(target) = target else {
                let ph = self.0.status.session().phase;
                let has_trusted = self.0.trust.lock().map(|t| !t.list().is_empty()).unwrap_or(false);
                let want = if !self.0.hold.load(Ordering::Relaxed) && s.auto_connect && has_trusted { Phase::Searching } else { Phase::Idle };
                if ph != want && ph != Phase::Error {
                    self.0.status.reset(want);
                }
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            let avoid_auto_sharp = self.0.sharp_failed.lock().map(|f| f.contains(&target.ip().to_string())).unwrap_or(false);
            let opt = self.sender_options(&s, avoid_auto_sharp);
            let ctx = self.ctx(self.0.session_stop.clone());
            let watch = self.watch_role_stop();
            duo_media::sched::keep_awake(true);
            self.0.coming_back.store(false, Ordering::Relaxed);
            let end = crate::sender::run(&ctx, &opt, target, want_pair);
            duo_media::sched::keep_awake(false);
            watch.store(true, Ordering::Relaxed);
            // "Genişlet": the virtual display stays for a reconnection, goes at once at a real end (see below too)
            let real_end = self.0.hold.load(Ordering::Relaxed) || self.0.role_stop.load(Ordering::Relaxed) || matches!(&end, End::Error { key: "peerClosed", .. });
            self.0.extend.session_ended(now_us(), real_end);
            let last = self.0.status.session();
            let user_stop = self.0.session_stop.load(Ordering::Relaxed) || self.0.role_stop.load(Ordering::Relaxed);
            if !user_stop && auto_sharp_fell_over(&end, opt.settings.codec, &last) {
                // "Automatic" picked Keskin Yazı and the other computer could not decode it after all: the same
                // receiver again at once, on H.264, instead of an error and no more automatic connections
                if let Ok(mut f) = self.0.sharp_failed.lock() {
                    f.insert(target.ip().to_string());
                }
                self.0.status.reset(Phase::Connecting);
                next_try = 0;
                if let Ok(mut r) = self.0.request.lock() {
                    *r = Some(Request::Connect { id: last.peer_id.clone() });
                }
                self.bump();
                continue;
            }
            // the graphics card's encoder failing again and again (a driver reset, a session limit): software from now on
            // (only when this session used a graphics card's encoder, and there is a software one to fall back to:
            // without it, e.g. an N edition, "no encoder" for good would be worse than retrying)
            let hw = fallback_possible(&last.encoder, last.encoder_software, opt.software_only, &self.wait_encoders());
            // a session whose encoder streamed for a while resets the count (the phase says Streaming before the
            // encoder has even opened, so it is no evidence; frames that went out for 10 s are)
            let streamed = encoder_streamed(last.first_frame_us, now_us());
            let failures = if streamed { 0 } else { self.0.encoder_failures.load(Ordering::Relaxed) };
            let (failures, fall_back) = encoder_fallback(failures, &end, hw, user_stop);
            self.0.encoder_failures.store(failures, Ordering::Relaxed);
            if fall_back && !self.0.hw_encoder_failed.swap(true, Ordering::Relaxed) {
                next_try = 0;
                backoff_s = 1;
                self.0.status.reset(Phase::Connecting);
                if let Ok(mut r) = self.0.request.lock() {
                    if r.is_none() {
                        *r = Some(Request::Connect { id: last.peer_id.clone() });
                    }
                }
                self.bump();
                continue;
            }
            match end {
                // a setting changed on the receiver: the same session again at once (also without "Otomatik Bağlan")
                End::Stopped if !user_stop && self.0.coming_back.load(Ordering::Relaxed) && !self.0.hold.load(Ordering::Relaxed) => {
                    self.0.status.reset(Phase::Connecting);
                    backoff_s = 1;
                    next_try = 0;
                    if let Ok(mut r) = self.0.request.lock() {
                        if r.is_none() {
                            *r = Some(Request::Connect { id: last.peer_id.clone() });
                        }
                    }
                }
                End::Stopped => {
                    let again = user_stop && self.0.coming_back.load(Ordering::Relaxed);
                    self.0.status.reset(if again { Phase::Connecting } else { Phase::Idle });
                    backoff_s = 1;
                    next_try = if user_stop { 0 } else { now_us() + 1_000_000 };
                }
                End::Error { key: "peerClosed", .. } => {
                    // the receiver's user ended it: wait for this user
                    self.0.hold.store(true, Ordering::Relaxed);
                    self.0.extend.session_ended(now_us(), true);
                    self.0.status.reset(Phase::Idle);
                }
                End::Error { key, detail, retry } => {
                    self.0.status.set_error(key, &detail);
                    if retry {
                        next_try = now_us() + backoff_s * 1_000_000;
                        backoff_s = (backoff_s * 2).min(8);
                    } else {
                        blocked = Some(target.ip().to_string());
                        backoff_s = 1;
                    }
                }
            }
            self.bump();
        }
    }

    /// What a sender session needs (the settings of now; `avoid_auto_sharp`: see `SenderOptions`).
    fn sender_options(&self, s: &Settings, avoid_auto_sharp: bool) -> SenderOptions {
        // "Yazılımla Kodla", or the graphics card's encoder kept failing: the software one
        let software_only = s.software_encode || self.0.hw_encoder_failed.load(Ordering::Relaxed);
        let encoders = duo_media::caps::session_encoders(&self.wait_encoders(), software_only);
        SenderOptions {
            software_only,
            files: Some(self.0.files.clone()),
            avoid_auto_sharp,
            input_log: None,
            clip_board: None,
            source: self.0.opts.source_override.clone().unwrap_or_else(|| match self.effective_mode(s) {
                DisplayMode::Extend => SourceSpec::Extend { monitor: String::new() },
                _ => SourceSpec::Desktop { monitor: s.capture_monitor.clone() },
            }),
            extend: Some(self.0.extend.clone() as Arc<dyn crate::sender::ExtendSource>),
            media_bind: SocketAddr::new(self.0.opts.bind_ip, self.0.opts.sender_media_port.unwrap_or(s.media_port())),
            rx_loss: None,
            encoders,
            gpu: self.0.caps.lock().map(|c| c.gpu.clone()).unwrap_or_default(),
            settings: s.clone(),
            user_started: self.0.user_start.clone(),
            live: Some(self.live_settings()),
            coming_back: self.0.coming_back.clone(),
            force_level: None,
            // a synthetic picture (tests) comes with a synthetic sound: this PC's sound is never captured then
            audio_in: Some(if self.0.opts.source_override.is_some() {
                crate::audio::AudioIn::Sine { freq: 440.0, amp: 0.25 }
            } else {
                crate::audio::AudioIn::Loopback
            }),
        }
    }

    /// The settings of now, for a running session (see `SenderOptions::live`).
    fn live_settings(&self) -> Arc<dyn Fn() -> Settings + Send + Sync> {
        let s = self.clone();
        Arc::new(move || s.settings())
    }

    /// Receiver: between two sessions of one (a changed setting), with the picture still on the screen: not a moment
    /// to install an update in.
    pub fn holds_picture(&self) -> bool {
        matches!(self.0.role.lock().as_deref(), Ok(RoleRt::Receiver(r)) if r.control.holds() || r.control.expects())
    }

    /// Ends the running session when the role stops (the session's own flag is `session_stop`).
    fn watch_role_stop(&self) -> Arc<AtomicBool> {
        let done = Arc::new(AtomicBool::new(false));
        let (d2, rs, ss) = (done.clone(), self.0.role_stop.clone(), self.0.session_stop.clone());
        std::thread::spawn(move || {
            while !d2.load(Ordering::Relaxed) {
                if rs.load(Ordering::Relaxed) {
                    ss.store(true, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        done
    }

    fn last_addr(&self, id: &str, port: u16) -> Option<SocketAddr> {
        let a = self.0.trust.lock().ok().and_then(|t| t.find_id(id).map(|p| p.last_addr.clone()))?;
        parse_addr(&a, port)
    }

    /// The paired receiver to connect to by itself: one that is on the network now, not busy, not refused.
    fn auto_target(&self, s: &Settings, blocked: Option<&str>) -> Option<SocketAddr> {
        let peers = match self.0.role.lock().as_deref() {
            Ok(RoleRt::Sender(r)) => r.discovery.as_ref().map(|d| d.peers()).unwrap_or_default(),
            _ => vec![],
        };
        let trust = self.0.trust.lock().ok()?;
        let mut best: Option<(u64, SocketAddr)> = None;
        for p in peers.iter().filter(|p| p.role == Role::Receiver && !p.busy) {
            let Some(t) = trust.find_id(&p.id) else { continue };
            let Ok(addr) = p.addr.parse::<SocketAddr>() else { continue };
            if blocked == Some(addr.ip().to_string().as_str()) {
                continue;
            }
            if best.is_none_or(|b| t.paired_at > b.0) {
                best = Some((t.paired_at, addr));
            }
        }
        let _ = s;
        best.map(|b| b.1)
    }

    // ------------------------------------------------------------------ background

    fn probe_caps(&self) {
        let _ = duo_media::init();
        let g = duo_media::gfx::Gfx::best().ok();
        let gpu = duo_media::caps::gpu_label(g.as_ref());
        if let Ok(mut c) = self.0.caps.lock() {
            c.gpu = gpu;
        }
        // the role's own list first (it is waited for), then the other one for the Settings page
        let role = self.settings().role;
        let mut order = vec![0u8, 1u8];
        if role == Role::Receiver {
            order.reverse();
        }
        for which in order {
            if which == 0 {
                let e = g.as_ref().map(duo_media::caps::encoders).unwrap_or_default();
                if let Ok(mut c) = self.0.caps.lock() {
                    c.encoders = Some(e);
                }
            } else {
                let d = duo_media::caps::decoders(g.as_ref(), false);
                if let Ok(mut c) = self.0.caps.lock() {
                    c.decoders = Some(d);
                }
            }
            self.bump();
        }
    }

    fn wait_encoders(&self) -> Vec<CodecSupport> {
        let t0 = now_us();
        loop {
            if let Some(e) = self.0.caps.lock().ok().and_then(|c| c.encoders.clone()) {
                return e;
            }
            if !self.0.opts.probe_caps || now_us() - t0 > 15_000_000 {
                return vec![];
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_decoders(&self, software: bool) -> Vec<CodecSupport> {
        if software {
            if let Some(d) = self.0.caps.lock().ok().and_then(|c| c.decoders_sw.clone()) {
                return d;
            }
            let d = duo_media::caps::decoders(None, true);
            if let Ok(mut c) = self.0.caps.lock() {
                c.decoders_sw = Some(d.clone());
            }
            return d;
        }
        let t0 = now_us();
        loop {
            if let Some(d) = self.0.caps.lock().ok().and_then(|c| c.decoders.clone()) {
                return d;
            }
            if !self.0.opts.probe_caps || now_us() - t0 > 15_000_000 {
                return vec![];
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn housekeeping(&self) {
        let mut last_monitors = now_us();
        let mut last_virtual = 0u64;
        let mut last_networks = 0u64;
        let mut last_targets = 0u64;
        let mut last_result = String::new();
        let mut last_hotkey = duo_media::hotkey::OFF;
        // what `CLOSED_FILE` says (written at the first look: a start that is not an update's forgets the old one)
        let mut last_closed: Option<Option<String>> = None;
        while !self.0.quit.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(500));
            let now = now_us();
            self.save_finished_sessions();
            let closed = self.0.hidden_by_user.lock().ok().and_then(|m| m.as_ref().map(|h| h.peer.clone()));
            if last_closed.as_ref() != Some(&closed) {
                let f = self.0.opts.dir.join(CLOSED_FILE);
                let _ = match &closed {
                    Some(peer) => std::fs::write(&f, peer),
                    None => std::fs::remove_file(&f).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }),
                };
                last_closed = Some(closed);
            }
            // the shortcut was taken or let go (the settings page and the tray menu show it)
            let hk = self.0.hotkey_state.load(Ordering::Relaxed);
            if hk != last_hotkey {
                last_hotkey = hk;
                self.bump();
            }
            // the pairing dialog's result stays visible for 3 s
            let p = self.0.status.pairing();
            if !p.result.is_empty() && p.result != last_result {
                self.0.pairing_shown_at.store(now, Ordering::Relaxed);
            }
            if !p.result.is_empty() && now - self.0.pairing_shown_at.load(Ordering::Relaxed) > 3_000_000 {
                self.0.status.clear_pairing_result();
            }
            last_result = p.result;
            let s = self.settings();
            // "Genişlet": off after the session's real end (a live or paused extending session keeps it)
            let ph = self.0.status.session().phase;
            // "Sunum Modu": DuoScreen's notices wait while a session runs; Windows' own are only asked about
            let mirror = s.role == Role::Sender && self.effective_mode(&s) == DisplayMode::Mirror;
            let pres = crate::presentation::status(s.presentation_mode, s.role, ph, mirror, &crate::presentation::WindowsNotifications);
            let changed = self.0.presentation.lock().map(|mut p| std::mem::replace(&mut *p, pres.clone()) != pres).unwrap_or(false);
            if changed {
                self.bump();
            }
            let live = s.role == Role::Sender
                && self.effective_mode(&s) == DisplayMode::Extend
                && matches!(ph, Phase::Streaming | Phase::Paused | Phase::Connecting);
            if s.role == Role::Sender && self.effective_mode(&s) != DisplayMode::Extend {
                // switched to "Yansıt": a virtual display DuoScreen put on is not needed any more
                self.0.extend.session_ended(now, true);
            }
            let before = self.0.extend.status();
            self.0.extend.tick(now, live);
            if self.0.extend.status() != before {
                self.bump();
            }
            // the virtual display (sender and first run): turned on in Windows -> noticed within 2 s and shared
            let watch_virtual = s.role != Role::Receiver;
            if (watch_virtual && now - last_virtual > 2_000_000) || now - last_monitors > 10_000_000 {
                last_virtual = now;
                last_monitors = now;
                let m = duo_media::monitors::list_monitors();
                let v = duo_media::monitors::virtual_display(&m);
                if let Ok(mut x) = self.0.monitors.lock() {
                    // moved only ("Ekranın Yeri", also in Windows' own settings): the sides may have changed
                    let moved = x.iter().map(|a| (a.x, a.y)).ne(m.iter().map(|a| (a.x, a.y)));
                    if x.iter().map(|a| (&a.id, a.width, a.height, a.hz, a.virtual_display)).ne(m.iter().map(|a| (&a.id, a.width, a.height, a.hz, a.virtual_display))) {
                        *x = m;
                        self.bump();
                    } else if moved {
                        *x = m;
                    }
                    if moved {
                        let side = self.0.extend.status().side;
                        self.0.extend.look_again();
                        if self.0.extend.status().side != side {
                            self.bump();
                        }
                    }
                }
                let prev = self.0.virtual_display.lock().map(|mut x| std::mem::replace(&mut *x, v.clone())).unwrap_or_default();
                if prev != v {
                    self.bump();
                    if s.role == Role::Sender && switch_to_virtual(prev.state, v.state, s.display_mode, &self.0.status.session()) {
                        // never chosen ("auto") and a driver just came: extending from now on, the mirror gives way
                        self.restart_session();
                    }
                }
            }
            if now - last_networks > 10_000_000 {
                last_networks = now;
                let ses = self.0.status.session();
                let session_ip = ses.peer_addr.parse::<Ipv4Addr>().ok().and_then(crate::net::local_ip_toward);
                let n = crate::net::lan_networks(session_ip);
                if let Ok(mut x) = self.0.networks.lock() {
                    if *x != n {
                        *x = n;
                        self.bump();
                    }
                }
            }
            if let Ok(r) = self.0.role.lock().as_deref() {
                match r {
                    RoleRt::Receiver(rr) => {
                        if let (Some(d), Some(l)) = (&rr.discovery, &rr.listener) {
                            d.set_busy(l.has_session());
                        }
                    }
                    RoleRt::Sender(sr) => {
                        // paired receivers' last addresses are asked directly too (filtered broadcasts, other subnets)
                        if now - last_targets > 5_000_000 {
                            last_targets = now;
                            if let Some(d) = &sr.discovery {
                                let t: Vec<SocketAddr> = self
                                    .0
                                    .trust
                                    .lock()
                                    .map(|t| t.list().iter().filter_map(|p| parse_addr(&p.last_addr, s.discovery_port())).collect())
                                    .unwrap_or_default();
                                // the discovery port, not the control port: the query goes to the responder
                                let mut t: Vec<SocketAddr> = t.into_iter().map(|a| SocketAddr::new(a.ip(), s.discovery_port())).collect();
                                t.extend(self.0.opts.extra_targets.iter().copied());
                                d.set_targets(t);
                            }
                        }
                    }
                    RoleRt::None => {}
                }
            }
        }
    }

    // ------------------------------------------------------------------ the UI's state

    pub fn state(&self) -> Value {
        let s = self.settings();
        let session = self.0.status.session();
        let trust = self.0.trust.lock().map(|t| t.list().to_vec()).unwrap_or_default();
        let peers = match self.0.role.lock().as_deref() {
            Ok(RoleRt::Sender(r)) => r.discovery.as_ref().map(|d| d.peers()).unwrap_or_default(),
            _ => vec![],
        };
        let now = now_us();
        let peers: Vec<Value> = peers
            .iter()
            .map(|p| {
                let ip = p.addr.rsplit_once(':').map(|x| x.0).unwrap_or(&p.addr).to_string();
                json!({
                    "id": p.id, "name": p.name, "addr": ip, "role": p.role,
                    "paired": trust.iter().any(|t| t.id == p.id), "busy": p.busy,
                    "lastSeenMs": now.saturating_sub(p.last_seen_us) / 1000,
                })
            })
            .collect();
        let trusted: Vec<Value> =
            trust.iter().map(|t| json!({"id": t.id, "name": t.name, "lastAddr": t.last_addr, "pairedAt": t.paired_at, "canWake": !t.macs.is_empty()})).collect();
        let monitors: Vec<Value> = self
            .0
            .monitors
            .lock()
            .map(|m| {
                m.iter()
                    .map(|m| json!({"id": m.id, "name": m.name, "width": m.width, "height": m.height, "hz": m.hz, "virtual": m.virtual_display, "primary": m.primary}))
                    .collect()
            })
            .unwrap_or_default();
        let caps = self.0.caps.lock();
        let (gpu, enc, dec) = match &caps {
            Ok(c) => (c.gpu.clone(), c.encoders.clone().unwrap_or_default(), c.decoders.clone().unwrap_or_default()),
            Err(_) => (String::new(), vec![], vec![]),
        };
        drop(caps);
        let label = |c: &CodecSupport| format!("{} — {}", c.codec.label(), c.name);
        let sharp = match s.role {
            Role::Receiver => dec.iter().any(|d| d.codec == Codec::Hevc444 && d.hardware),
            _ => enc.iter().any(|e| e.codec == Codec::Hevc444),
        };
        let addrs: Vec<String> = local_addrs().iter().map(|a| a.ip.to_string()).collect();
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "settings": s,
            "identity": {
                "id": self.0.identity.device_id(),
                "name": s.device_name,
                "fingerprint": self.0.identity.fingerprint(),
                "addrs": addrs,
            },
            "session": session,
            "link": self.0.status.link(),
            "peers": peers,
            "trusted": trusted,
            "pairing": self.0.status.pairing(),
            "monitors": monitors,
            "caps": {
                "gpu": gpu, "encoders": enc.iter().map(label).collect::<Vec<_>>(), "decoders": dec.iter().map(label).collect::<Vec<_>>(), "sharpText": sharp,
                // the graphics card's encoder kept failing in this run: Settings says the software one is in use
                "encoderFallback": self.0.hw_encoder_failed.load(Ordering::Relaxed),
                "softwareEncoder": enc.iter().any(|e| !e.hardware),
            },
            "firstRun": s.role == Role::None,
            "autostartActive": self.0.autostart.is_enabled(),
            "virtualDisplay": self.0.virtual_display.lock().map(|v| v.clone()).unwrap_or_default(),
            "displayMode": self.effective_mode(&s),
            "extend": self.0.extend.status(),
            "networks": self.0.networks.lock().map(|n| n.clone()).unwrap_or_default(),
            "hotkeyActive": self.0.hotkey_state.load(Ordering::Relaxed) == duo_media::hotkey::HELD,
            "hotkeyTaken": self.0.hotkey_state.load(Ordering::Relaxed) == duo_media::hotkey::TAKEN,
            "linkTest": self.0.status.link_test(),
            "files": self.0.status.files(),
            "presentation": self.0.presentation.lock().map(|p| p.clone()).unwrap_or_default(),
            "code": self.0.status.code(),
        })
    }

    /// "Çözünürlüğü Ekle": the virtual display driver offers the receiver's screen size from now on (one UAC prompt,
    /// the driver's device restarts). A session extending now starts again to use it.
    pub fn add_virtual_mode(&self) -> Result<Value, String> {
        let done = self.0.extend.add_mode()?;
        if done {
            self.restart_session();
        }
        self.bump();
        Ok(self.state())
    }

    /// "Ekranın Yeri": the extended screen goes to that side of the primary monitor, now and every time it comes on.
    pub fn set_extend_side(&self, side: duo_media::vdisplay::Side) -> Result<Value, String> {
        self.0.extend.move_to(side)?;
        self.bump();
        Ok(self.state())
    }

    /// The tray's "Ana Ekranı Yansıt" / "Ekranı Genişlet": the other one of what is shared now, kept as the choice (a
    /// running session starts again with it; mirroring takes the monitor chosen in Settings, else the primary one).
    /// Without a virtual display driver there is nothing to switch to.
    pub fn toggle_display_mode(&self) -> Value {
        let s = self.settings();
        let driver = self.0.virtual_display.lock().map(|v| v.state != VirtualState::None).unwrap_or(false);
        if s.role != Role::Sender || !driver {
            return self.state();
        }
        let next = match self.effective_mode(&s) {
            DisplayMode::Extend => DisplayMode::Mirror,
            _ => DisplayMode::Extend,
        };
        self.save_settings(Settings { display_mode: next, ..s })
    }

    /// "Genişlet" or "Yansıt" now ("auto" decided by whether a virtual display driver is installed).
    pub fn effective_mode(&self, s: &Settings) -> DisplayMode {
        let driver = self.0.virtual_display.lock().map(|v| v.state != VirtualState::None).unwrap_or(false);
        s.display_mode.effective(driver)
    }

    pub fn dir(&self) -> &Path {
        &self.0.opts.dir
    }

    /// Writes the sessions that ended to "Son Oturumlar".
    fn save_finished_sessions(&self) {
        let done = self.0.status.take_finished();
        if done.is_empty() {
            return;
        }
        if let Ok(mut h) = self.0.history.lock() {
            // a history that cannot be written (full disk) only loses these lines
            let _ = h.add(done);
        }
    }

    /// "Son Oturumlar", newest first.
    pub fn session_history(&self) -> Vec<crate::history::SessionRecord> {
        self.save_finished_sessions();
        self.0.history.lock().map(|h| h.records.clone()).unwrap_or_default()
    }

    pub fn clear_session_history(&self) -> Vec<crate::history::SessionRecord> {
        if let Ok(mut h) = self.0.history.lock() {
            let _ = h.clear();
            return h.records.clone();
        }
        vec![]
    }

    /// "Tanı Dosyası Oluştur": a zip of the logs, settings and the state into Downloads (see `diagnostics`).
    pub fn export_diagnostics(&self) -> Result<PathBuf> {
        let dir = &self.0.opts.dir;
        crate::diagnostics::export(dir, &crate::diagnostics::downloads_dir(dir), &crate::diagnostics::without_secrets(self.state()), &crate::diagnostics::stamp_now())
    }
}

/// Sharing: the changes that need a new session (the other side's part of it, or the capture, is made anew). The
/// others, e.g. the bitrate, error correction, "Yüksek Öncelik" and "Pilde Tasarruf", the running session takes over
/// by itself (`SenderOptions::live`).
pub fn sender_change(old: &Settings, new: &Settings) -> bool {
    new.capture_monitor != old.capture_monitor
        || new.display_mode != old.display_mode
        || new.max_width != old.max_width
        || new.max_height != old.max_height
        || new.max_fps != old.max_fps
        || new.codec != old.codec
        || new.allow_input != old.allow_input
        || new.adaptive_resolution != old.adaptive_resolution
        || new.clipboard != old.clipboard
        || new.file_transfer != old.file_transfer
        || new.audio_to_peer != old.audio_to_peer
        || new.software_encode != old.software_encode
}

/// The receiver's settings a running session must start again for (the sender learns them in a new session).
pub fn receiver_change(old: &Settings, new: &Settings) -> bool {
    new.present_monitor != old.present_monitor
        || new.allow_tearing != old.allow_tearing
        || new.software_decode != old.software_decode
        || new.clipboard != old.clipboard
        || new.file_transfer != old.file_transfer
        || new.screen_size != old.screen_size
}

/// Sessions in a row that must end with the graphics card's encoder failing before the software one takes over.
pub const ENCODER_FAILURES_TO_FALL_BACK: u32 = 2;

/// After a session: the count of the graphics card's encoder failing in a row, and whether to go over to the software
/// encoder now. Only a retried "errEncoder" of a hardware encoder counts (not "no common codec", not a stop by the
/// user); any other end clears the count.
/// How long a session's encoder must have streamed for its end to reset the fallback count.
pub const ENCODER_STREAMED_US: u64 = 10_000_000;

/// The session's first frame went out at `first_frame_us` (0 = never) and at least [`ENCODER_STREAMED_US`] ago.
pub fn encoder_streamed(first_frame_us: u64, now: u64) -> bool {
    first_frame_us != 0 && now.saturating_sub(first_frame_us) >= ENCODER_STREAMED_US
}

/// Whether a failing session may count towards the fallback to the software encoder: it used a graphics card's encoder
/// (`encoder` / `software` are this session's own: the sender clears them when it starts and sets them before the
/// encoder opens, so an encoder that fails to open counts), it was not software-only already, and this PC has the
/// software encoder (`all`: every encoder found at start-up, before a session's own pick drops the software H.264
/// next to a hardware one).
pub fn fallback_possible(encoder: &str, software: bool, software_only: bool, all: &[CodecSupport]) -> bool {
    !encoder.is_empty() && !software && !software_only && all.iter().any(|e| !e.hardware)
}

pub fn encoder_fallback(failures: u32, end: &End, hardware: bool, user_stop: bool) -> (u32, bool) {
    match end {
        End::Error { key: "errEncoder", retry: true, .. } if hardware && !user_stop => {
            let n = failures + 1;
            (n, n >= ENCODER_FAILURES_TO_FALL_BACK)
        }
        _ => (0, false),
    }
}

/// Errors the sender keeps retrying by itself: the session still counts as "on" (`RETRYING_ERRORS` in
/// src/lib/options.ts; a test keeps the two lists the same).
pub const RETRYING_ERRORS: [&str; 7] = ["errCapture", "errExtend", "errEncoder", "errDecoder", "errNetwork", "errTimeout", "errUnknown"];

/// Sharing is on or on its way: the window's big button says "Paylaşımı Durdur" (`sessionActive` in
/// src/lib/options.ts). The tray's toggle and Ctrl+Alt+D use the same rule, so all three agree.
pub fn sharing_active(s: &SessionStatus) -> bool {
    match s.phase {
        Phase::Error => !s.peer_id.is_empty() && RETRYING_ERRORS.contains(&if s.error.is_empty() { "errUnknown" } else { s.error.as_str() }),
        Phase::Streaming | Phase::Connecting | Phase::Paused | Phase::Searching => true,
        Phase::Idle | Phase::Pairing => false,
    }
}

/// [`sharing_active`] for the state's "session" as the UI gets it (the tray menu is built from that).
pub fn sharing_active_json(session: &Value) -> bool {
    let phase = match session["phase"].as_str().unwrap_or("") {
        "searching" => Phase::Searching,
        "connecting" => Phase::Connecting,
        "pairing" => Phase::Pairing,
        "streaming" => Phase::Streaming,
        "paused" => Phase::Paused,
        "error" => Phase::Error,
        _ => Phase::Idle,
    };
    let text = |k: &str| session[k].as_str().unwrap_or("").to_string();
    sharing_active(&SessionStatus { phase, peer_id: text("peerId"), error: text("error"), ..Default::default() })
}

/// The session used HEVC 4:4:4 because "Automatic" chose it, and the receiver's decoder gave up on it.
pub fn auto_sharp_fell_over(end: &End, pref: duo_core::config::CodecPref, session: &SessionStatus) -> bool {
    matches!(end, End::Error { key: "errDecoder", .. }) && pref == duo_core::config::CodecPref::Auto && session.codec == Codec::Hevc444.label()
}

/// Whether a running session should move to the virtual display: only when the mode was never chosen ("auto": a
/// driver that just got installed makes it "Genişlet"; an explicit "Yansıt" stays), only while sharing, and only
/// when what is shared now is not a virtual display already.
pub fn switch_to_virtual(prev: VirtualState, now: VirtualState, mode: DisplayMode, session: &SessionStatus) -> bool {
    now != VirtualState::None
        && prev == VirtualState::None
        && mode == DisplayMode::Auto
        && matches!(session.phase, Phase::Streaming | Phase::Paused)
        && !session.source_virtual
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Remembers what would have gone into the registry.
    struct FakeAutostart(Mutex<bool>, Mutex<u32>);

    impl Autostart for FakeAutostart {
        fn is_enabled(&self) -> bool {
            *self.0.lock().unwrap()
        }
        fn set_enabled(&self, on: bool) -> Result<bool, String> {
            *self.0.lock().unwrap() = on;
            *self.1.lock().unwrap() += 1;
            Ok(on)
        }
    }

    fn opts(dir: &Path) -> ServiceOptions {
        ServiceOptions {
            dir: dir.to_path_buf(),
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            broadcast: false,
            probe_caps: false,
            offscreen: true,
            query_port: 39647,
            source_override: None,
            sender_media_port: None,
            extra_targets: vec![],
            global_hotkey: false,
            display: Arc::new(duo_media::vdisplay::ReadOnlyDisplay),
            driver_modes: Arc::new(duo_media::vdisplay::OfferedModesOnly),
            files_dir: dir.join("received"),
        }
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("duoscreen-svc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// The fallback is possible on a PC whose graphics card does H.264 (the start-up list keeps the software H.264
    /// next to it, though a session's own pick drops it): this was the case it never fired for.
    #[test]
    fn a_failing_graphics_card_encoder_can_fall_back_when_this_pc_has_the_software_one() {
        let enc = |hardware: bool, name: &str| CodecSupport { codec: Codec::H264, hardware, max_width: 4096, max_height: 4096, name: name.into() };
        let nvidia_and_sw = vec![enc(true, "NVIDIA H.264 Encoder MFT"), enc(false, "Microsoft H.264")];
        assert!(fallback_possible("NVIDIA H.264 Encoder MFT", false, false, &nvidia_and_sw));
        // the picture on another card (a laptop's iGPU) whose own encoder failed: the same
        assert!(fallback_possible("Intel Quick Sync H.264 Encoder MFT", false, false, &[enc(false, "Microsoft H.264")]));
        // the software encoder failing, a software-only session, no software encoder (N edition), no encoder yet
        assert!(!fallback_possible("Microsoft H.264", true, false, &nvidia_and_sw));
        assert!(!fallback_possible("NVIDIA H.264 Encoder MFT", false, true, &nvidia_and_sw));
        assert!(!fallback_possible("NVIDIA H.264 Encoder MFT", false, false, &[enc(true, "NVIDIA H.264 Encoder MFT")]));
        assert!(!fallback_possible("", false, false, &nvidia_and_sw));
        // what a session is offered: the hardware H.264 only (the software one would be dropped here)
        assert!(duo_media::caps::session_encoders(&nvidia_and_sw, false).iter().all(|e| e.hardware));
    }

    #[test]
    fn the_graphics_cards_encoder_failing_twice_in_a_row_brings_the_software_one() {
        let fail = End::err("errEncoder", "the encoder does not respond", true);
        // one failure is not enough (a driver hiccup), the second in a row is
        assert_eq!(encoder_fallback(0, &fail, true, false), (1, false));
        assert_eq!(encoder_fallback(1, &fail, true, false), (2, true));
        // the software encoder failing never counts (there is nothing to fall back to)
        assert_eq!(encoder_fallback(1, &fail, false, false), (0, false));
        // the user stopping it, a refused codec ("no common format": no retry), a network error: the count goes
        assert_eq!(encoder_fallback(1, &fail, true, true), (0, false));
        assert_eq!(encoder_fallback(1, &End::err("errEncoder", "no common format", false), true, false), (0, false));
        assert_eq!(encoder_fallback(1, &End::err("errNetwork", "x", true), true, false), (0, false));
        assert_eq!(encoder_fallback(1, &End::Stopped, true, false), (0, false));
        assert_eq!(ENCODER_FAILURES_TO_FALL_BACK, 2);
        // a session counts as streamed (the count starts over) only when its first frame went out 10 s before the
        // end: the phase is Streaming before the encoder even opens, and an encoder that dies after a moment again
        // and again is no working one
        assert!(!encoder_streamed(0, 60_000_000), "no frame at all");
        assert!(!encoder_streamed(5_000_000, 9_000_000), "4 s");
        assert!(encoder_streamed(5_000_000, 5_000_000 + ENCODER_STREAMED_US));
        assert!(!encoder_streamed(9_000_000, 5_000_000), "a clock that went back is no evidence");
    }
    #[test]
    fn first_run_role_pick_autostart_and_settings_roundtrip() {
        let _ports = crate::port_lock();
        let dir = temp("a");
        let svc = Service::start(opts(&dir), Box::new(FakeAutostart(Mutex::new(false), Mutex::new(0)))).unwrap();
        let st = svc.state();
        assert_eq!(st["firstRun"], true);
        assert_eq!(st["session"]["phase"], "idle");
        assert_eq!(st["identity"]["fingerprint"].as_str().unwrap().split(' ').count(), 5);
        for k in ["version", "settings", "identity", "session", "link", "peers", "trusted", "pairing", "monitors", "caps", "firstRun", "autostartActive"] {
            assert!(st.get(k).is_some(), "{k}");
        }
        // the field names of `Settings` in src/lib/api.ts
        let mut keys: Vec<&str> = st["settings"].as_object().unwrap().keys().map(|k| k.as_str()).collect();
        keys.sort();
        let mut want = vec![
            "role", "deviceName", "lang", "theme", "style", "accent", "autostart", "autoConnect", "displayMode", "captureMonitor", "presentMonitor",
            "maxWidth", "maxHeight", "maxFps", "maxBitrateMbps", "codec", "fec", "basePort", "highPriority", "allowTearing",
            "softwareDecode", "allowInput", "batterySaver", "adaptiveResolution", "hotkey", "clipboard", "fileTransfer", "autoCheckUpdates",
            "autoInstallUpdates", "hiddenNetworkWarnings", "audioToPeer", "presentationMode", "rendezvousUrl", "screenSize",
            "softwareEncode",
        ];
        want.sort();
        assert_eq!(keys, want);
        // "Dosya Aktarımı": where received files go is known from the start (never Downloads in a test)
        assert!(st["files"]["folder"].as_str().unwrap().ends_with("received"), "{}", st["files"]);
        assert!(st["files"]["active"].is_null() && st["files"]["last"].is_null());
        // with no session, a send is refused and the window says why
        let st = svc.send_files(vec![PathBuf::from("C:\\yok.txt")]);
        assert_eq!(st["files"]["last"]["reason"], "fileErrNoSession");
        assert_eq!(st["files"]["last"]["seq"], 1);
        for k in ["grade", "warning", "rttMs", "jitterMs", "lossPct", "residualLossPct", "bitrateMbps", "targetMbps", "fps", "targetFps", "latencyMs", "fecPct", "recovered", "retransmits", "keyframes", "history"] {
            assert!(st["link"].get(k).is_some(), "link.{k}");
        }
        for k in ["gpu", "encoders", "decoders", "sharpText"] {
            assert!(st["caps"].get(k).is_some(), "caps.{k}");
        }
        assert!(st["identity"]["addrs"].is_array());
        // picking a role switches "Açılışta Başlat" on (in the fake, never the registry)
        let mut s = svc.settings();
        s.base_port = 39646;
        svc.save_settings(s);
        let st = svc.set_role(Role::Sender);
        assert_eq!(st["firstRun"], false);
        assert_eq!(st["settings"]["role"], "sender");
        assert_eq!(st["autostartActive"], true);
        let st = svc.set_autostart(false);
        assert_eq!(st["settings"]["autostart"], false);
        assert_eq!(st["autostartActive"], false);
        // clamped on the way in
        let mut s = svc.settings();
        s.max_bitrate_mbps = 9999;
        s.max_fps = 7;
        let st = svc.save_settings(s);
        assert_eq!(st["settings"]["maxBitrateMbps"], 150);
        assert_ne!(st["settings"]["maxFps"], 7);
        let id = st["identity"]["id"].clone();
        svc.shutdown();
        drop(svc);
        // a restart keeps the identity and the settings
        let svc = Service::start(opts(&dir), Box::new(FakeAutostart(Mutex::new(false), Mutex::new(0)))).unwrap();
        let st = svc.state();
        assert_eq!(st["identity"]["id"], id);
        assert_eq!(st["settings"]["role"], "sender");
        assert_eq!(st["settings"]["maxBitrateMbps"], 150);
        svc.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_style_is_saved_and_changes_nothing_else() {
        let _ports = crate::port_lock();
        let dir = temp("style");
        let svc = Service::start(opts(&dir), Box::new(FakeAutostart(Mutex::new(false), Mutex::new(0)))).unwrap();
        assert_eq!(svc.state()["settings"]["style"], "neumorphic", "the default look");
        let before = svc.0.version.load(Ordering::Relaxed);
        let mut s = svc.settings();
        s.style = duo_core::config::StyleMode::Glass;
        let st = svc.save_settings(s);
        assert_eq!(st["settings"]["style"], "glass");
        assert!(svc.0.version.load(Ordering::Relaxed) > before, "the UI hears about it");
        assert_eq!(st["settings"]["role"], "none", "no role was started by a look change");
        svc.shutdown();
        drop(svc);
        let svc = Service::start(opts(&dir), Box::new(FakeAutostart(Mutex::new(false), Mutex::new(0)))).unwrap();
        assert_eq!(svc.state()["settings"]["style"], "glass", "kept across a restart");
        svc.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A picture closed with Esc stays closed when an update restarts the app; a start by the user forgets it.
    /// Nothing is started (no role), so no port is opened.
    #[test]
    fn a_closed_picture_survives_an_update_restart_only() {
        let dir = temp("closed");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(CLOSED_FILE);
        let wait_for = |what: &str, f: &dyn Fn() -> bool| {
            let t0 = now_us();
            while !f() {
                assert!(now_us() - t0 < 5_000_000, "timed out: {what}");
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let closed = |svc: &Service| svc.0.hidden_by_user.lock().unwrap().as_ref().map(|h| h.peer.clone());
        // restarted by an update: closed again for the same sender, and written again
        std::fs::write(&file, "kasa\r\n").unwrap();
        let svc = Service::start(opts(&dir), Box::new(FakeAutostart(Mutex::new(false), Mutex::new(0)))).unwrap();
        svc.keep_closed_picture_after_update();
        assert_eq!(closed(&svc).as_deref(), Some("kasa"));
        std::thread::sleep(Duration::from_millis(1200));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "kasa");
        // "Görüntüyü Yeniden Aç": forgotten, the file goes too
        svc.show_stream();
        wait_for("the file goes", &|| !file.exists());
        // closed again: written
        *svc.0.hidden_by_user.lock().unwrap() = Some(HiddenByUser { peer: "kasa".into() });
        wait_for("the file comes back", &|| file.exists());
        svc.shutdown();
        drop(svc);
        // started by the user (no update): the old one is forgotten
        let svc = Service::start(opts(&dir), Box::new(FakeAutostart(Mutex::new(false), Mutex::new(0)))).unwrap();
        assert_eq!(closed(&svc), None);
        wait_for("the stale file goes", &|| !file.exists());
        svc.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tray_and_the_shortcut_use_the_windows_rule() {
        let st = |phase: Phase, peer: &str, error: &str| SessionStatus { phase, peer_id: peer.into(), error: error.into(), ..Default::default() };
        // the same table as sessionActive in src/lib/options.ts (tests/link-options.test.mjs)
        assert!(sharing_active(&st(Phase::Streaming, "x", "")));
        assert!(sharing_active(&st(Phase::Searching, "", "")), "waiting for the paired PC is on");
        assert!(sharing_active(&st(Phase::Paused, "x", "")) && sharing_active(&st(Phase::Connecting, "x", "")));
        assert!(!sharing_active(&st(Phase::Idle, "", "")));
        assert!(!sharing_active(&st(Phase::Pairing, "x", "")));
        assert!(sharing_active(&st(Phase::Error, "x", "errNetwork")), "retrying by itself");
        assert!(!sharing_active(&st(Phase::Error, "x", "errPeerRejected")));
        assert!(!sharing_active(&st(Phase::Error, "", "errNetwork")));
        for s in [st(Phase::Streaming, "x", ""), st(Phase::Error, "x", "errTimeout"), st(Phase::Pairing, "x", ""), st(Phase::Idle, "", "")] {
            assert_eq!(sharing_active_json(&serde_json::to_value(&s).unwrap()), sharing_active(&s), "{s:?}");
        }
        // the receiver's battery saver starts its session again (the sender learns it in the next one)
        let a = Settings::default();
        assert!(!receiver_change(&a, &Settings { battery_saver: !a.battery_saver, ..a.clone() }), "taken over while running");
        assert!(!receiver_change(&a, &Settings { max_fps: 120, ..a.clone() }), "a sender setting");
        assert!(sender_change(&a, &Settings { max_fps: 120, ..a.clone() }));
        for live in [
            Settings { max_bitrate_mbps: 17, ..a.clone() },
            Settings { fec: duo_core::config::FecPref::High, ..a.clone() },
            Settings { high_priority: !a.high_priority, ..a.clone() },
            Settings { battery_saver: !a.battery_saver, ..a.clone() },
        ] {
            assert!(live != a && !sender_change(&a, &live), "the running session takes it over: {live:?}");
        }
    }

    #[test]
    fn a_link_test_is_never_left_running() {
        let _ports = crate::port_lock();
        let dir = temp("lt");
        let svc = Service::start(opts(&dir), Box::new(FakeAutostart(Mutex::new(false), Mutex::new(0)))).unwrap();
        let mut s = svc.settings();
        s.base_port = 39646;
        svc.save_settings(s);
        svc.set_role(Role::Sender);
        let wait_done = |what: &str| {
            let t0 = std::time::Instant::now();
            while svc.state()["linkTest"]["running"] == true {
                assert!(t0.elapsed() < Duration::from_secs(10), "{what}: the test stayed running");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        // a computer whose address is not known: ends with an error, not running
        // (on a busy PC it can be over before the answer is written)
        let first = svc.test_link("unknown")["linkTest"].clone();
        assert!(first["running"] == true || first["error"] == "errNetwork", "{first}");
        // "Durdur" and a connection request right after it do not drop the test (it has a slot of its own)
        svc.disconnect();
        svc.connect_device("other");
        wait_done("after Durdur");
        assert_eq!(svc.state()["linkTest"]["error"], "errNetwork");
        // the role changes before the loop takes the test: it is over, the button works again
        svc.test_link("unknown");
        svc.set_role(Role::Receiver);
        wait_done("after the role change");
        assert_eq!(svc.test_link("unknown")["linkTest"]["running"], false, "only the sharing computer starts a test");
        svc.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn end_and_stop_buttons_clear_an_error_with_no_session() {
        let _ports = crate::port_lock();
        let dir = temp("err");
        let svc = Service::start(opts(&dir), Box::new(FakeAutostart(Mutex::new(false), Mutex::new(0)))).unwrap();
        let mut s = svc.settings();
        s.base_port = 39646;
        svc.save_settings(s);
        // the receiver after the sender went away: "End Session" goes back to waiting
        svc.set_role(Role::Receiver);
        svc.status().set_error("errTimeout", "x");
        assert_eq!(svc.state()["session"]["phase"], "error");
        let st = svc.disconnect();
        assert_eq!(st["session"]["phase"], "idle");
        assert_eq!(st["session"]["error"], "");
        if let Ok(RoleRt::Receiver(r)) = svc.0.role.lock().as_deref() {
            assert!(!r.control.user_closed.load(Ordering::Relaxed), "no session was closed by the user");
        } else {
            panic!("receiver role expected");
        }
        // the sender between two retries: "Stop Sharing" stops and the error goes
        svc.set_role(Role::Sender);
        svc.status().set_error("errNetwork", "x");
        let st = svc.disconnect();
        assert_eq!(st["session"]["phase"], "idle");
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(svc.state()["session"]["phase"], "idle", "the sender's loop leaves it idle (held)");
        // an address that is no address and no name: its own message, not "the connection dropped"
        let st = svc.pair_address("not an address");
        assert_eq!(st["session"]["error"], "errAddress");
        svc.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The UI saves while the user types (the name, the port): saves that each restart the role come in at the same
    /// time. Afterwards exactly one sender loop runs, every save returned, and the last name won.
    #[test]
    fn a_failed_automatic_sharp_text_falls_back_to_h264() {
        use duo_core::config::CodecPref;
        let sharp = SessionStatus { phase: Phase::Streaming, codec: Codec::Hevc444.label().into(), peer_id: "b7e1".into(), ..Default::default() };
        let decoder = End::err("errDecoder", "decoder", false);
        assert!(auto_sharp_fell_over(&decoder, CodecPref::Auto, &sharp));
        assert!(!auto_sharp_fell_over(&decoder, CodecPref::Sharp, &sharp), "chosen by the user: the error is shown");
        assert!(!auto_sharp_fell_over(&decoder, CodecPref::Auto, &SessionStatus { codec: Codec::H264.label().into(), ..sharp.clone() }));
        assert!(!auto_sharp_fell_over(&End::net("x"), CodecPref::Auto, &sharp));
    }

    #[test]
    fn the_virtual_display_takes_over_only_in_automatic_mode_while_mirroring() {
        use DisplayMode::Auto;
        let mirroring = SessionStatus { phase: Phase::Streaming, source_name: "MAG274UPF".into(), source_virtual: false, ..Default::default() };
        // a driver came (its monitor on or off: "Genişlet" turns it on itself)
        assert!(switch_to_virtual(VirtualState::None, VirtualState::Off, Auto, &mirroring));
        assert!(switch_to_virtual(VirtualState::None, VirtualState::On, Auto, &SessionStatus { phase: Phase::Paused, ..mirroring.clone() }));
        // "Yansıt" chosen: stays; a monitor turned on with the driver there already: nothing new
        assert!(!switch_to_virtual(VirtualState::None, VirtualState::On, DisplayMode::Mirror, &mirroring));
        assert!(!switch_to_virtual(VirtualState::Off, VirtualState::On, Auto, &mirroring));
        // already on the virtual display, no session, or the driver gone
        assert!(!switch_to_virtual(VirtualState::None, VirtualState::On, Auto, &SessionStatus { source_virtual: true, ..mirroring.clone() }));
        assert!(!switch_to_virtual(VirtualState::None, VirtualState::On, Auto, &SessionStatus { phase: Phase::Idle, ..mirroring.clone() }));
        assert!(!switch_to_virtual(VirtualState::On, VirtualState::None, Auto, &mirroring));
    }

    #[test]
    fn saves_at_the_same_time_leave_one_sender_loop() {
        let _ports = crate::port_lock();
        let dir = temp("race");
        let svc = Service::start(opts(&dir), Box::new(FakeAutostart(Mutex::new(false), Mutex::new(0)))).unwrap();
        // a failed assert must not leave the role's sockets bound for the next test
        struct Down(Service);
        impl Drop for Down {
            fn drop(&mut self) {
                self.0.shutdown();
            }
        }
        let _down = Down(svc.clone());
        let mut s = svc.settings();
        s.base_port = 39646;
        svc.save_settings(s);
        svc.set_role(Role::Sender);
        let loops_after = |ms: u64| {
            // the loop thread starts a moment after the role
            let t0 = std::time::Instant::now();
            while svc.sender_loops() != 1 && t0.elapsed() < Duration::from_millis(ms) {
                std::thread::sleep(Duration::from_millis(10));
            }
            svc.sender_loops()
        };
        assert_eq!(loops_after(2_000), 1);
        let t0 = std::time::Instant::now();
        let threads: Vec<_> = (0..6)
            .map(|i| {
                let svc = svc.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(i * 7));
                    let mut s = svc.settings();
                    s.device_name = format!("Kasa {i}");
                    svc.save_settings(s);
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(t0.elapsed() < Duration::from_secs(20), "no save hung");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(loops_after(2_000), 1, "one sender loop, not one per save");
        assert!(svc.settings().device_name.starts_with("Kasa "));
        svc.set_role(Role::Receiver);
        let ok = svc.sender_loops() == 0 && svc.state()["session"]["phase"] == "idle";
        svc.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok, "no sender loop left and the receiver listens (its ports were free)");
    }
}
