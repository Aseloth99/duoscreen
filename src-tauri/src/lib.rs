//! DuoScreen's window and tray: the settings UI (Svelte, `src/`) talks to the engine through the commands below
//! (contract: `src/lib/api.ts`). The video never goes through the web view: the receiver shows it in its own
//! Direct3D window (duo-media's presenter).
mod autostart;
mod tektik;
mod toast;
mod tray;
mod updater;
mod updatestate;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use duo_core::config::{Role, Settings};
use duo_engine::service::{Service, ServiceOptions};
use duo_engine::status::Phase;
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};
use updatestate::{Moment, UpdateState, UpdateStatus};

pub const STATE_EVENT: &str = "duo://state";
/// Everything about updates (`UpdateStatus`), whenever it changed.
pub const UPDATE_EVENT: &str = "duo://update";
/// The tray's "Güncelle · vX": the window opens on Settings > Updates.
pub const OPEN_UPDATE_EVENT: &str = "duo://open-update";

pub struct AppState {
    pub svc: Service,
    /// Bumped by window shows, so the state goes out right away.
    pub kick: AtomicU64,
    pub quitting: AtomicBool,
    /// The update on offer and what is happening to it (updatestate.rs).
    pub update: UpdateState,
    /// Where the version the user said "Later" to is remembered.
    declined_file: PathBuf,
    /// Started by an update (`--updated <old version>`): the version it came from, "" otherwise.
    updated_from: String,
    /// The app folder (`%APPDATA%\DuoScreen`): the update check's time stamp and the log.
    dir: PathBuf,
    /// The tray's right-click menu window (tray.rs).
    pub menu: tray::MenuShared,
    /// "Dosya Aktarımı": the last outcome a notice was decided for (toast.rs; u64::MAX = not looked yet).
    pub toast_seq: AtomicU64,
    /// "Sunum Modu": a notice that waits for the session's end (toast.rs).
    pub toast_gate: std::sync::Mutex<duo_engine::presentation::ToastGate>,
}

type S<'a> = State<'a, Arc<AppState>>;

/// When this process started (a clean exit after a while proves an updated version works).
static STARTED: OnceLock<Instant> = OnceLock::new();
/// The app is exiting to install an update: the exe on disk is already the NEW one, so this exit must not "confirm" it.
static EXITING_FOR_UPDATE: AtomicBool = AtomicBool::new(false);

// Commands that may wait on the engine (a role restart joins threads) run off the main thread (`async`).

#[tauri::command(async)]
fn get_state(app: S) -> Value {
    app.svc.state()
}

/// Field by field over the current settings (`Settings::merged`): a value this version does not know keeps the
/// current one instead of failing the whole save.
#[tauri::command(async)]
fn save_settings(app: S, settings: Value) -> Value {
    match Settings::merged(&app.svc.settings(), &settings) {
        Some(s) => app.svc.save_settings(s),
        None => app.svc.state(),
    }
}

#[tauri::command(async)]
fn set_role(app: S, role: Role) -> Value {
    app.svc.set_role(role)
}

#[tauri::command(async)]
fn pair_device(app: S, id: String) -> Value {
    app.svc.pair_device(&id)
}

#[tauri::command(async)]
fn pair_address(app: S, addr: String) -> Value {
    app.svc.pair_address(&addr)
}

#[tauri::command(async)]
fn confirm_pairing(app: S, accept: bool) -> Value {
    app.svc.confirm_pairing(accept)
}

#[tauri::command(async)]
fn forget_device(app: S, id: String) -> Value {
    app.svc.forget_device(&id)
}

#[tauri::command(async)]
fn connect_device(app: S, id: String) -> Value {
    app.svc.connect_device(&id)
}

/// "Bağlantıyı Test Et" with a paired receiver; the outcome arrives in the state's `linkTest`.
#[tauri::command(async)]
fn test_link(app: S, id: String) -> Value {
    app.svc.test_link(&id)
}

#[tauri::command(async)]
fn disconnect(app: S) -> Value {
    app.svc.disconnect()
}

/// "Kodla Bağlan": this PC shows a new code ("Yeni Kod").
#[tauri::command(async)]
fn code_new(app: S) -> Value {
    app.svc.code_new()
}

/// "Kodla Bağlan": the code the other computer shows.
#[tauri::command(async)]
fn code_join(app: S, code: String) -> Value {
    app.svc.code_join(&code)
}

/// "Kodla Bağlan": stop trying with the code ("Vazgeç").
#[tauri::command(async)]
fn code_cancel(app: S) -> Value {
    app.svc.code_cancel()
}

#[tauri::command(async)]
fn show_stream(app: S) -> Value {
    app.svc.show_stream()
}

#[tauri::command(async)]
fn set_autostart(app: S, enabled: bool) -> Value {
    app.svc.set_autostart(enabled)
}

// ------------------------------------------------------------------ "Dosya Aktarımı"

/// Files and folders to the other computer (the window's drop zone gets them from Rust, see `run`; this is for paths
/// the page has).
#[tauri::command(async)]
fn send_files(app: S, paths: Vec<String>) -> Value {
    app.svc.send_files(paths.into_iter().map(PathBuf::from).collect())
}

/// "Dosya Seç…" / "Klasör Seç…" in the window, "Dosya Gönder…" in the tray: Windows' open dialog, then the chosen
/// files go. Nothing chosen: nothing happens.
#[tauri::command(async)]
fn pick_files(app: S, window: WebviewWindow, folders: bool) -> Value {
    let owner = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
    pick_and_send(&app.svc, folders, owner)
}

pub(crate) fn pick_and_send(svc: &duo_engine::service::Service, folders: bool, owner: isize) -> Value {
    let t = duo_core::lang::t;
    let title = if folders {
        t("Diğer Bilgisayara Gidecek Klasörleri Seçin", "Choose Folders to Send to the Other Computer")
    } else {
        t("Diğer Bilgisayara Gidecek Dosyaları Seçin", "Choose Files to Send to the Other Computer")
    };
    let paths = duo_media::shellfiles::pick(folders, title, owner);
    if paths.is_empty() {
        return svc.state();
    }
    svc.send_files(paths)
}

/// "İptal": the transfer on its way stops (either direction).
#[tauri::command(async)]
fn cancel_transfer(app: S) -> Value {
    app.svc.cancel_transfer()
}

/// "Klasörü Aç": Downloads\DuoScreen in Explorer (made if no file came yet). Nothing in it is opened.
#[tauri::command(async)]
fn open_received_folder(app: S) -> Result<(), String> {
    let dir = app.svc.files_dir();
    let _ = std::fs::create_dir_all(&dir);
    spawn_quiet("explorer.exe", &[&dir.display().to_string()])
}

/// The notice window closes itself (its timer, its X, or after "Klasörü Aç"). Only that window may ask.
#[tauri::command]
fn toast_hide(app: AppHandle, window: WebviewWindow) {
    if window.label() == toast::TOAST_LABEL {
        toast::hide(&app);
    }
}

#[tauri::command]
fn window_minimize(window: WebviewWindow) {
    let _ = window.minimize();
    set_webview_visible(&window, false);
}

#[tauri::command]
fn window_hide(window: WebviewWindow) {
    hide_window(&window);
}

/// Tells the window's WebView2 whether anyone can see it. Marked invisible, Chromium stops drawing the page: CSS
/// animations and requestAnimationFrame pause and the WebView2 GPU process idles; events and timers still run, so the
/// page is up to date when it comes back. Without this a window that started hidden (`--minimized`, at sign-in) kept
/// the "searching" dot pulsing off screen and one CPU core stayed busy in the GPU process (Dec 16 2026). PulseTray
/// does the same for its hidden popup.
pub(crate) fn set_webview_visible(window: &WebviewWindow, visible: bool) {
    let _ = window.with_webview(move |wv| unsafe {
        let _ = wv.controller().SetIsVisible(visible);
    });
}

pub(crate) fn hide_window(window: &WebviewWindow) {
    let _ = window.hide();
    set_webview_visible(window, false);
}

// ------------------------------------------------------------------ the tray's menu window (tray.rs)

/// What the menu page shows (it asks when it loads; afterwards the state comes with its events).
#[tauri::command(async)]
fn tray_menu_state(app: AppHandle) -> Option<tray::MenuState> {
    tray::menu_state_now(&app)
}

/// A menu entry was chosen: the menu closes, then it is done. Only the menu window may ask for this.
#[tauri::command]
fn tray_menu_action(app: AppHandle, window: WebviewWindow, id: String) {
    if window.label() == tray::MENU_LABEL {
        tray::menu_action(&app, &id);
    }
}

/// The menu page measured its card (logical px, the shadow frame included).
#[tauri::command]
fn tray_menu_size(app: AppHandle, window: WebviewWindow, width: u32, height: u32) {
    if window.label() == tray::MENU_LABEL {
        tray::set_menu_size(&app, width, height);
    }
}

/// Esc or a click beside the card: the menu closes.
#[tauri::command]
fn tray_menu_hide(app: AppHandle, window: WebviewWindow) {
    if window.label() == tray::MENU_LABEL {
        tray::hide_menu(&app);
    }
}

#[tauri::command]
fn window_start_drag(window: WebviewWindow) {
    let _ = window.start_dragging();
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    quit(&app);
}

/// The Windows settings page for what DuoScreen cannot (and must not) change itself: the display setup (turning the
/// virtual screen on) and the network's Private/Public category. Only these two pages can be opened.
pub const VDD_RELEASES: &str = "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases";

pub fn settings_uri(page: &str) -> Option<&'static str> {
    match page {
        "display" => Some("ms-settings:display"),
        "network" => Some("ms-settings:network-status"),
        // "Sunum Modu": Windows' own page for Focus Assist / "Rahatsız Etme" (the user turns it on there)
        "quiet" => Some("ms-settings:quiethours"),
        // "Sürücüyü Kur": the virtual display driver's official releases page (the user downloads and installs it)
        "vdd" => Some(VDD_RELEASES),
        _ => None,
    }
}

#[tauri::command(async)]
fn open_windows_settings(page: String) -> Result<(), String> {
    let uri = settings_uri(&page).ok_or_else(|| format!("unknown page: {page}"))?;
    spawn_quiet("explorer.exe", &[uri])
}

/// "Tanı Dosyası Oluştur": the zip goes to Downloads and is shown selected in Explorer.
#[tauri::command(async)]
fn export_diagnostics(app: S) -> Result<String, String> {
    let path = app.svc.export_diagnostics().map_err(|e| format!("{e:#}"))?;
    let _ = spawn_quiet("explorer.exe", &[&format!("/select,{}", path.display())]);
    Ok(path.display().to_string())
}

/// "Çözünürlüğü Ekle": the virtual display driver is told to offer the receiver's screen size (one UAC prompt).
#[tauri::command(async)]
fn add_virtual_mode(app: S) -> Result<Value, String> {
    app.svc.add_virtual_mode()
}

/// "Uyandır": Wake-on-LAN for a paired receiver that sleeps (local network broadcast). Returns the packets sent.
#[tauri::command(async)]
fn wake_device(app: S, id: String) -> Result<usize, String> {
    app.svc.wake_device(&id).map_err(|e| format!("{e:#}"))
}

/// "Son Oturumlar", newest first.
#[tauri::command]
fn session_history(app: S) -> Vec<duo_engine::history::SessionRecord> {
    app.svc.session_history()
}

#[tauri::command]
fn clear_session_history(app: S) -> Vec<duo_engine::history::SessionRecord> {
    app.svc.clear_session_history()
}

fn spawn_quiet(exe: &str, args: &[&str]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(exe).args(args).creation_flags(CREATE_NO_WINDOW).spawn().map(|_| ()).map_err(|e| e.to_string())
}

pub fn window_visible(app: &AppHandle) -> bool {
    app.get_webview_window("main").map(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false)).unwrap_or(false)
}

pub fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        set_webview_visible(&w, true);
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
    if let Some(s) = app.try_state::<Arc<AppState>>() {
        s.kick.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn toggle_window(app: &AppHandle) {
    match app.get_webview_window("main") {
        Some(w) if w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false) => {
            hide_window(&w);
        }
        _ => show_window(app),
    }
}

/// The tray's "Güncelle · vX": the window, on Settings > Updates (version, notes, the Update button). Nothing is
/// installed by the click itself.
pub fn open_update(app: &AppHandle) {
    show_window(app);
    let _ = app.emit(OPEN_UPDATE_EVENT, ());
}

pub fn quit(app: &AppHandle) {
    if let Some(s) = app.try_state::<Arc<AppState>>() {
        if s.quitting.swap(true, Ordering::Relaxed) {
            return;
        }
        // tidy shutdown off the main thread (sessions say goodbye, threads end), then exit
        let (svc, h) = (s.svc.clone(), app.clone());
        std::thread::spawn(move || {
            svc.shutdown();
            h.exit(0);
        });
    } else {
        app.exit(0);
    }
}

/// Writes panics to `duoscreen.log` in the app folder (the default hook still prints them).
fn install_panic_log(dir: std::path::PathBuf) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        let line = format!("panic in {thread}: {info}\n");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("duoscreen.log")) {
            let _ = f.write_all(line.as_bytes());
        }
        default(info);
    }));
}

/// One line in `duoscreen.log` (update failures and installs: rare, so the file stays small).
fn log_line(dir: &Path, text: &str) {
    log_tagged(dir, "updater", text);
}

fn log_tagged(dir: &Path, tag: &str, text: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("duoscreen.log")) {
        let _ = writeln!(f, "{} [{tag}] {text}", updater::now_secs());
    }
}

/// Sends the state to the UI whenever it changed, and once a second while the window is visible; the update status
/// whenever it changed (progress, phase, what an install waits for).
fn emitter(app: AppHandle, state: Arc<AppState>) {
    let mut last = (u64::MAX, u64::MAX);
    let mut last_emit = std::time::Instant::now();
    let mut last_update: Option<Value> = None;
    let mut last_offer: Option<String> = None;
    while !state.quitting.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
        tray::menu_tick(&app, &state);
        let v = (state.svc.version(), state.kick.load(Ordering::Relaxed));
        let visible = window_visible(&app);
        let due = visible && last_emit.elapsed() >= Duration::from_secs(1);
        let offer = state.update.offer().map(|o| o.version);
        if v != last || due || offer != last_offer {
            let st = state.svc.state();
            if v != last || offer != last_offer {
                tray::update(&app, &st);
            }
            // "Dosya Aktarımı": a new outcome may get its notice
            toast::tick(&app, &state, &st, visible);
            let kicked = v.1 != last.1;
            last = v;
            last_offer = offer;
            last_emit = std::time::Instant::now();
            if visible {
                let _ = app.emit(STATE_EVENT, st);
            }
            if kicked {
                last_update = None; // a window show sends the update status again too
            }
        }
        let up = serde_json::to_value(update_status(&state, visible)).ok();
        if up != last_update {
            if let Some(u) = &up {
                let _ = app.emit(UPDATE_EVENT, u);
            }
            last_update = up;
        }
    }
}

// ------------------------------------------------------------------ self-update
//
// Like PulseTray (updater.rs, updatestate.rs): the periodic check only OFFERS an update (the indicator in the title bar,
// the tray entry, Settings > Updates); the download starts when the user presses "Update" or, with "Install Updates
// Automatically" on, by itself in the background; the install replaces the exe and restarts the app with the same
// arguments. DuoScreen's own rule: never while a session runs (see `session_busy`).

/// A session is running: sharing, showing the other PC's screen, connecting or pairing. An install would end it.
fn session_busy(phase: Phase, pairing_open: bool) -> bool {
    matches!(phase, Phase::Streaming | Phase::Paused | Phase::Connecting | Phase::Pairing) || pairing_open
}

fn moment(state: &AppState, window: bool) -> Moment {
    let st = state.svc.status();
    Moment { session: session_busy(st.session().phase, st.pairing().active), window }
}

fn update_status(state: &AppState, window: bool) -> UpdateStatus {
    state.update.status(moment(state, window), env!("CARGO_PKG_VERSION"), &state.updated_from, cfg!(debug_assertions))
}

/// Does an offer download and install by itself? Only with both "Check for Updates Automatically" and "Install
/// Updates Automatically" on, or when the server calls the update mandatory. Never without a checksum to verify
/// against, and not the version the user said "Later" to (unless it is mandatory). The install itself still waits for
/// the end of a session and for the window to be hidden.
fn automatic_install(auto_check: bool, auto_install: bool, mandatory: bool, has_checksum: bool, declined: bool) -> bool {
    ((auto_check && auto_install && !declined) || mandatory) && has_checksum
}

/// The first automatic check after start-up (the network may still be coming up at login).
const UPDATE_FIRST_CHECK: Duration = Duration::from_secs(45);
/// How often the background check asks the server.
const UPDATE_CHECK_EVERY: u64 = 4 * 3600;
/// After a check that failed, the next try comes this much later (not at once, not a whole period later).
const UPDATE_CHECK_RETRY: u64 = 3600;

/// The periodic background check: due when "Check for Updates Automatically" is on and `UPDATE_CHECK_EVERY` has passed
/// since the last one.
fn periodic_check_due(auto_check: bool, last: u64, now: u64) -> bool {
    auto_check && now.saturating_sub(last) >= UPDATE_CHECK_EVERY
}

/// What goes into the stamp file after a check: "now" for one that worked, and for a failed one a time that makes the
/// next check due `UPDATE_CHECK_RETRY` from now.
fn check_stamp(ok: bool, now: u64) -> u64 {
    if ok {
        now
    } else {
        now.saturating_sub(UPDATE_CHECK_EVERY - UPDATE_CHECK_RETRY)
    }
}

/// The server's answer becomes the offer everybody sees. With the automatic mode on (or a mandatory update) and a
/// checksum to verify against, the download starts at once in the background. Returns the offered version.
fn apply_offer(app: &AppHandle, state: &AppState, offer: Option<updater::Offer>) -> Option<String> {
    let version = offer.as_ref().map(|o| o.version.clone());
    let s = state.svc.settings();
    // A development build never replaces itself.
    let automatic = !cfg!(debug_assertions)
        && offer.as_ref().is_some_and(|o| {
            automatic_install(
                s.auto_check_updates,
                s.auto_install_updates,
                o.mandatory,
                o.sha256.is_some(),
                state.update.is_declined(&o.version, o.mandatory),
            )
        });
    state.update.set_offer(offer);
    if automatic && state.update.start(false) == updatestate::Start::Spawn {
        spawn_update_job(app.clone());
    }
    version
}

/// One check at a time: a manual check during the periodic one would otherwise ask twice at once.
static UPDATE_CHECK: Mutex<()> = Mutex::new(());

/// Asks the server (nothing is downloaded by this). Returns the offered version, None = up to date.
fn run_update_check(app: &AppHandle) -> Result<Option<String>, String> {
    let _one_at_a_time = UPDATE_CHECK.lock().unwrap_or_else(|e| e.into_inner());
    let state = app.state::<Arc<AppState>>().inner().clone();
    let offer = updater::check(env!("CARGO_PKG_VERSION"))?;
    Ok(apply_offer(app, &state, offer))
}

/// The download of the offer (the part that needs the network and the disk).
fn fetch_update(state: &AppState, offer: &updater::Offer) -> Result<updater::Downloaded, updater::UpdErr> {
    // Better to learn that the folder can't take the new exe before anything is downloaded.
    if let Ok(exe) = std::env::current_exe() {
        updater::check_writable(&exe)?;
    }
    let cancel = state.update.cancel_flag();
    let mut throttle = updater::Throttle::new(Duration::from_millis(200));
    updater::download(offer, &cancel, |done, total| {
        // ~5 reports a second; the last one (100 %) always goes out.
        if (total > 0 && done >= total) || throttle.due(Instant::now()) {
            state.update.set_progress(done, total);
        }
    })
}

fn spawn_update_job(app: AppHandle) {
    let _ = std::thread::Builder::new().name("duo-update-job".into()).spawn(move || run_update_job(&app));
}

/// The worker behind "Update" and the automatic mode: download if there is no file for the offered version yet,
/// then install at the right moment (never during a session unless the user said "Install Now"). Only one runs at a
/// time (`UpdateState::start` decides when to spawn it); the state machine says what to do next.
fn run_update_job(app: &AppHandle) {
    use updatestate::{Outcome, Step};
    let state = app.state::<Arc<AppState>>().inner().clone();
    loop {
        if state.quitting.load(Ordering::Relaxed) {
            return;
        }
        match state.update.next_step(moment(&state, window_visible(app))) {
            Step::Stop => {
                state.update.end_job();
                return;
            }
            Step::Wait => std::thread::sleep(Duration::from_millis(300)),
            Step::Download => {
                let Some(offer) = state.update.begin_download() else { continue };
                let result = fetch_update(&state, &offer);
                if let Err(e) = &result {
                    if *e != updater::UpdErr::Cancelled {
                        log_line(&state.dir, &format!("download of {} failed: {e}", offer.version));
                    }
                }
                if matches!(state.update.finish_download(result), Outcome::Cancelled | Outcome::Failed) {
                    return;
                }
            }
            Step::Install => {
                let Some(pkg) = state.update.begin_install() else { continue };
                match install_and_exit(app, &state, &pkg) {
                    Ok(()) => return, // the app is exiting; never start a second install
                    Err(e) => {
                        log_line(&state.dir, &format!("install of {} failed: {e}", pkg.version));
                        // The old version keeps running; Settings > Updates shows the error and "Try Again".
                        state.update.install_failed(e.ui());
                        return;
                    }
                }
            }
        }
    }
}

fn install_and_exit(app: &AppHandle, state: &AppState, pkg: &updater::Downloaded) -> Result<(), updater::UpdErr> {
    log_line(&state.dir, &format!("installing {} over {}", pkg.version, env!("CARGO_PKG_VERSION")));
    // Once the exe is replaced, this exit must not count as proof that the NEW version is healthy.
    EXITING_FOR_UPDATE.store(true, Ordering::SeqCst);
    // A hidden window comes back hidden (`--minimized`), an open one open.
    if let Err(e) = updater::install_and_relaunch(pkg, env!("CARGO_PKG_VERSION"), !window_visible(app)) {
        EXITING_FOR_UPDATE.store(false, Ordering::SeqCst);
        return Err(e);
    }
    // The tidy way out (a session that "Install Now" interrupted says goodbye to the other PC).
    quit(app);
    Ok(())
}

/// Everything about updates, for Settings > Updates and the title-bar indicator.
#[tauri::command]
fn get_update(app: AppHandle, state: S) -> UpdateStatus {
    update_status(&state, window_visible(&app))
}

/// "Güncellemeleri Denetle". Returns "up_to_date", "offer:<version>" or "dev" (a development build never updates).
#[tauri::command(async)]
fn check_update_now(app: AppHandle) -> Result<String, String> {
    if cfg!(debug_assertions) {
        return Ok("dev".into());
    }
    Ok(match run_update_check(&app)? {
        Some(v) => format!("offer:{v}"),
        None => "up_to_date".into(),
    })
}

/// "Güncelle": download (or join the download that is already running), then install and restart, as soon as no
/// session runs. Progress and results come with the update status.
#[tauri::command]
fn start_update(app: AppHandle, state: S) -> Result<(), String> {
    match state.update.start(true) {
        updatestate::Start::NoOffer => return Err("no_offer".into()),
        updatestate::Start::Spawn => spawn_update_job(app.clone()),
        // (`Declined` only answers the automatic mode; the button never gets it.)
        updatestate::Start::Joined | updatestate::Start::Installing | updatestate::Start::Declined => {}
    }
    // The button takes an earlier "Later" back.
    updater::write_declined(&state.declined_file, None);
    Ok(())
}

/// "Şimdi Kur" while a session holds the downloaded update back: install anyway (the session ends).
#[tauri::command]
fn install_update_now(state: S) -> bool {
    let forced = state.update.force_install();
    if forced {
        updater::write_declined(&state.declined_file, None);
    }
    forced
}

/// "İptal" during the download.
#[tauri::command]
fn cancel_update(state: S) -> bool {
    state.update.cancel()
}

/// "Daha Sonra": the offered version is remembered (also across restarts) and is not installed by itself any more;
/// a newer version is handled as usual again, and "Güncelle" keeps working.
#[tauri::command]
fn decline_update(state: S) -> bool {
    let declined = state.update.decline();
    if let Some(version) = &declined {
        updater::write_declined(&state.declined_file, Some(version));
    }
    declined.is_some()
}

/// Every four hours (`UPDATE_CHECK_EVERY`; looked at hourly, so a PC that was asleep catches up) and once shortly after
/// start-up, silently, unless "Check for Updates Automatically" is off. This only asks: what happens to an offer is
/// up to the automatic mode (the setting) or the user.
fn spawn_update_loop(app: AppHandle, state: Arc<AppState>) {
    if cfg!(debug_assertions) {
        return;
    }
    let stamp = state.dir.join("update_check.txt");
    let _ = std::thread::Builder::new().name("duo-update-check".into()).spawn(move || {
        std::thread::sleep(UPDATE_FIRST_CHECK);
        let mut first = true;
        while !state.quitting.load(Ordering::Relaxed) {
            let last = std::fs::read_to_string(&stamp).ok().and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(0);
            let now = updater::now_secs();
            let auto = state.svc.settings().auto_check_updates;
            if (first && auto) || periodic_check_due(auto, last, now) {
                // Success records "now"; a failure retries in about an hour instead of hammering the server.
                let record = match run_update_check(&app) {
                    Ok(_) => check_stamp(true, now),
                    Err(e) => {
                        log_line(&state.dir, &format!("check failed: {e}"));
                        check_stamp(false, now)
                    }
                };
                let _ = std::fs::write(&stamp, record.to_string());
            }
            first = false;
            std::thread::sleep(Duration::from_secs(3600));
        }
    });
}

/// After an update the new exe is started with `--wait-pid <old pid>`: let the old process finish exiting first,
/// otherwise the single-instance guard would send our launch to it and quit.
fn wait_for_previous_instance() {
    let args: Vec<String> = std::env::args().collect();
    let Some(pid) = updater::arg_value(&args, "--wait-pid").and_then(|p| p.parse::<u32>().ok()) else {
        return;
    };
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
        // If the process is already gone, OpenProcess fails and there is nothing to wait for.
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, 15_000);
            let _ = CloseHandle(h);
        }
    }
    #[cfg(not(windows))]
    let _ = pid;
}

pub fn run() {
    // Unattended install: an exe named "...Katılımsız..." installs itself for this user and starts the installed copy;
    // `--kaldir` removes the installed copy (tektik.rs). Before everything else: the update probation and the single
    // instance must not count or catch these short-lived processes.
    if let Some(code) = tektik::handle() {
        std::process::exit(code);
    }
    STARTED.get_or_init(Instant::now);
    wait_for_previous_instance();
    // The first starts after an update are on probation: a new version that keeps dying is rolled back. (Not for a
    // development build: it shares the folder the released app keeps its previous version in.)
    if !cfg!(debug_assertions) && updater::startup_guard() {
        return;
    }
    let context = tauri::generate_context!();
    let identifier = context.config().identifier.clone();
    let dir = duo_core::config::app_dir();
    let _ = std::fs::create_dir_all(&dir);
    install_panic_log(dir.clone());
    duo_media::crashlog::install(Some(dir.join("crash.log")));
    // Media Foundation for the whole process; COM itself is set up per worker thread (the UI thread stays STA)
    let _ = std::thread::spawn(duo_media::init).join();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_window(app)))
        .invoke_handler(tauri::generate_handler![
            get_state,
            save_settings,
            set_role,
            pair_device,
            pair_address,
            confirm_pairing,
            forget_device,
            connect_device,
            disconnect,
            show_stream,
            set_autostart,
            send_files,
            pick_files,
            cancel_transfer,
            open_received_folder,
            toast_hide,
            window_minimize,
            window_hide,
            window_start_drag,
            quit_app,
            open_windows_settings,
            export_diagnostics,
            session_history,
            clear_session_history,
            wake_device,
            add_virtual_mode,
            test_link,
            code_new,
            code_join,
            code_cancel,
            get_update,
            check_update_now,
            start_update,
            install_update_now,
            cancel_update,
            decline_update,
            tray_menu_state,
            tray_menu_action,
            tray_menu_size,
            tray_menu_hide
        ])
        .setup(move |app| {
            let svc = Service::start(
                ServiceOptions::app(dir.clone()),
                Box::new(autostart::RegistryAutostart { identifier: identifier.clone() }),
            )
            .map_err(|e| -> Box<dyn std::error::Error> { e.to_string().into() })?;
            let declined_file = dir.join(updater::DECLINED_FILE);
            let update = UpdateState::new();
            // A version the user said "Later" to in an earlier run is still not installed by itself.
            update.set_declined(updater::read_declined(&declined_file, env!("CARGO_PKG_VERSION")));
            let updated_from = updater::updated_from(&std::env::args().collect::<Vec<_>>())
                .filter(|v| v != env!("CARGO_PKG_VERSION"))
                .unwrap_or_default();
            if !updated_from.is_empty() {
                log_line(&dir, &format!("updated from {updated_from} to {}", env!("CARGO_PKG_VERSION")));
                // restarted by the update, not by the user: a full-screen picture closed with Esc stays closed
                svc.keep_closed_picture_after_update();
            }
            let state = Arc::new(AppState {
                svc: svc.clone(),
                kick: AtomicU64::new(0),
                quitting: AtomicBool::new(false),
                update,
                declined_file,
                updated_from,
                dir: dir.clone(),
                menu: tray::MenuShared::new(),
                toast_seq: AtomicU64::new(u64::MAX),
                toast_gate: Default::default(),
            });
            app.manage(state.clone());
            // the windows are created only now (`"create": false`): their first commands find the state managed
            for cfg in app.config().app.windows.clone() {
                if cfg.label == tray::MENU_LABEL {
                    // The tray's menu (hidden until a right click). Without it the tray falls back to the native menu.
                    match tauri::WebviewWindowBuilder::from_config(app.handle(), &cfg).and_then(|b| b.build()) {
                        Ok(w) => tray::setup_menu_window(&w),
                        Err(e) => log_tagged(&dir, "tray", &format!("menu window failed, using the native menu: {e}")),
                    }
                    continue;
                }
                // the file notice is made only when there is something to say (toast.rs)
                if cfg.label == toast::TOAST_LABEL {
                    continue;
                }
                tauri::WebviewWindowBuilder::from_config(app.handle(), &cfg)?.build()?;
            }
            if let Some(w) = app.get_webview_window("main") {
                // the X hides to the tray; "Çıkış" ends the app
                let w2 = w.clone();
                w.on_window_event(move |e| match e {
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        hide_window(&w2);
                    }
                    // minimized from the taskbar or with Win+D, and restored: the page draws only while it can be seen
                    tauri::WindowEvent::Resized(_) => {
                        set_webview_visible(&w2, w2.is_visible().unwrap_or(false) && !w2.is_minimized().unwrap_or(false));
                    }
                    // "Dosya Aktarımı": files and folders dropped on the window go to the other computer
                    tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) if !paths.is_empty() => {
                        if let Some(s) = w2.app_handle().try_state::<Arc<AppState>>() {
                            let (svc, paths) = (s.svc.clone(), paths.clone());
                            std::thread::spawn(move || {
                                svc.send_files(paths);
                            });
                        }
                    }
                    _ => {}
                });
            }
            tray::create(app.handle(), &svc.state())?;
            let first_run = svc.settings().role == Role::None;
            if first_run || !std::env::args().any(|a| a == "--minimized") {
                show_window(app.handle());
            } else if let Some(w) = app.get_webview_window("main") {
                set_webview_visible(&w, false); // starts in the tray: nothing to draw until it is opened
            }
            let (h, st) = (app.handle().clone(), state.clone());
            std::thread::Builder::new().name("duo-emitter".into()).spawn(move || emitter(h, st))?;

            // A download an earlier run left in %TEMP% (quit while it waited or came in) goes now.
            std::thread::spawn(updater::remove_stale_download);
            if !cfg!(debug_assertions) {
                // What the last update left behind (the previous version, in %LOCALAPPDATA%\com.duoscreen.app\update)
                // is kept until this one has run for a minute; a file something still holds then (an antivirus
                // scanning it) is tried again for half an hour.
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(60));
                    for _ in 0..30 {
                        if updater::confirm_healthy() {
                            break;
                        }
                        std::thread::sleep(Duration::from_secs(60));
                    }
                });
            }
            spawn_update_loop(app.handle().clone(), state);
            Ok(())
        })
        .build(context)
        .expect("DuoScreen could not start");
    app.run(|h, e| match e {
        tauri::RunEvent::ExitRequested { api, code, .. } => {
            // closing the last window must not end the app (it lives in the tray); `exit(0)` from quit() does
            if code.is_none() {
                api.prevent_exit();
            } else if let Some(s) = h.try_state::<Arc<AppState>>() {
                s.quitting.store(true, Ordering::Relaxed);
            }
        }
        tauri::RunEvent::Exit => {
            // A clean exit after a while proves this version works: what the last update left behind can go. (Not
            // the exit that installs the next update: by then the exe on disk is already the new one.)
            let up = STARTED.get().map(|t| t.elapsed()).unwrap_or_default();
            if !cfg!(debug_assertions) && updater::healthy_on_exit(up, EXITING_FOR_UPDATE.load(Ordering::SeqCst)) {
                updater::confirm_healthy();
            }
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_two_settings_pages_open() {
        assert_eq!(settings_uri("display"), Some("ms-settings:display"));
        assert_eq!(settings_uri("network"), Some("ms-settings:network-status"));
        assert_eq!(settings_uri("quiet"), Some("ms-settings:quiethours"));
        assert_eq!(settings_uri("vdd"), Some(VDD_RELEASES));
        for bad in ["", "ms-settings:display", r"C:\Windows\System32\cmd.exe", "https://example.com", "Display"] {
            assert_eq!(settings_uri(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_session_holds_an_install_back_from_connecting_to_the_end() {
        for busy in [Phase::Streaming, Phase::Paused, Phase::Connecting, Phase::Pairing] {
            assert!(session_busy(busy, false), "{busy:?}");
        }
        for free in [Phase::Idle, Phase::Searching, Phase::Error] {
            assert!(!session_busy(free, false), "{free:?}: no session");
        }
        assert!(session_busy(Phase::Idle, true), "the pairing dialog is open");
    }

    #[test]
    fn the_periodic_check_follows_the_automatic_check_setting() {
        const EVERY: u64 = 4 * 3600;
        assert_eq!(UPDATE_CHECK_EVERY, EVERY, "every four hours, like PulseTray");
        assert_eq!(UPDATE_FIRST_CHECK, Duration::from_secs(45), "shortly after start-up");
        assert!(periodic_check_due(true, 0, 5 * EVERY), "never checked: due");
        assert!(periodic_check_due(true, 1000, 1000 + EVERY));
        assert!(!periodic_check_due(true, 1000, 1000 + EVERY - 1), "not yet");
        assert!(!periodic_check_due(true, 5000, 1000), "a clock set back never makes it due");
        assert!(!periodic_check_due(false, 0, 5 * EVERY), "switched off: never");
    }

    #[test]
    fn a_failed_check_is_tried_again_in_an_hour_not_at_once() {
        let now = 1_796_000_000;
        assert_eq!(check_stamp(true, now), now);
        let failed = check_stamp(false, now);
        assert!(!periodic_check_due(true, failed, now + 3599));
        assert!(periodic_check_due(true, failed, now + 3600), "an hour later");
        assert_eq!(check_stamp(false, 10), 0, "a clock near zero does not underflow");
    }

    #[test]
    fn the_automatic_install_needs_both_switches_and_a_checksum() {
        // (auto_check, auto_install, mandatory, has_checksum, declined)
        assert!(automatic_install(true, true, false, true, false), "both switches on");
        assert!(!automatic_install(true, false, false, true, false), "install switch off: only offered");
        assert!(!automatic_install(false, true, false, true, false), "check switch off: the install waits for it");
        assert!(!automatic_install(true, true, false, false, false), "no checksum: only offered");
        assert!(!automatic_install(true, true, false, true, true), "Later holds this version back");
        assert!(automatic_install(false, false, true, true, true), "a mandatory update goes on its own");
        assert!(!automatic_install(false, false, true, false, false), "mandatory but unverifiable: still only offered");
    }

    #[test]
    fn the_automatic_switches_are_on_by_default() {
        let s = Settings::default();
        assert!(s.auto_check_updates && s.auto_install_updates);
    }
}
