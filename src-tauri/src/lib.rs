//! DuoScreen's window and tray: the settings UI (Svelte, `src/`) talks to the engine through the commands below
//! (contract: `src/lib/api.ts`). The video never goes through the web view: the receiver shows it in its own
//! Direct3D window (duo-media's presenter).
//! What it shares with the other apps is in crates/app-kit, and what needs Tauri in crates/app-shell.
#[cfg(test)]
mod kit_tests;
mod shell;
mod toast;
mod tray;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use duo_core::config::{Role, Settings};
use duo_engine::service::{Service, ServiceOptions};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

use app_kit::{tektik, updater};
use app_shell::{start, update, window};

const IDENTIFIER: &str = "com.duoscreen.app";

app_kit::app! {
    name: "DuoScreen",
    version: env!("CARGO_PKG_VERSION"),
    identifier: IDENTIFIER,
    folder: IDENTIFIER,
    // (the app sets no id for itself, so its shortcuts carry none)
    shortcut_id: "",
    env: "DUOSCREEN",
    events: "duo",
    language: || app_kit::lang::setting_in(&duo_core::config::app_dir().join("settings.json"), &["lang"]),
    removed: shell::leave,
}

pub const STATE_EVENT: &str = "duo://state";
/// Everything about updates (`UpdateStatus`), whenever it changed.
pub const UPDATE_EVENT: &str = "duo://update";

pub struct AppState {
    pub svc: Service,
    /// Bumped by window shows, so the state goes out right away.
    pub kick: AtomicU64,
    pub quitting: AtomicBool,
    /// The update on offer and what is happening to it (app-kit's updatestate).
    pub update: update::Updates,
    /// The app folder (`%APPDATA%\DuoScreen`): the update check's time stamp and the log.
    dir: PathBuf,
    /// "Dosya Aktarımı": the last outcome a notice was decided for (toast.rs; u64::MAX = not looked yet).
    pub toast_seq: AtomicU64,
    /// "Sunum Modu": a notice that waits for the session's end (toast.rs).
    pub toast_gate: std::sync::Mutex<duo_engine::presentation::ToastGate>,
}

type S<'a> = State<'a, Arc<AppState>>;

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

/// "Varsayılanlara Sıfırla" (what stays: `Settings::reset`; paired computers are no settings).
#[tauri::command(async)]
fn reset_settings(app: S) -> Value {
    app.svc.save_settings(app.svc.settings().reset())
}

/// The app's own website in the browser, and no other address.
#[tauri::command(async)]
fn open_link(url: String) -> bool {
    updater::validate_url(&url) && spawn_quiet("explorer.exe", &[&url]).is_ok()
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
    if window.label() == app_shell::toast::TOAST_LABEL {
        app_shell::toast::hide(&app);
    }
}

/// The virtual display driver's official releases page.
pub const VDD_RELEASES: &str = "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases";

/// The Windows settings page for what DuoScreen cannot (and must not) change itself: the display setup (turning the
/// virtual screen on) and the network's Private/Public category. Only the pages below can be opened.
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

/// "Ekranın Yeri": left, right, above or below this computer's primary monitor.
#[tauri::command(async)]
fn set_extend_side(app: S, side: duo_media::vdisplay::Side) -> Result<Value, String> {
    app.svc.set_extend_side(side)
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

/// Sends the state to the UI whenever it changed, and once a second while the window is visible; the update status
/// whenever it changed (progress, phase, what an install waits for).
fn emitter(app: AppHandle, state: Arc<AppState>) {
    let mut last = (u64::MAX, u64::MAX);
    let mut last_emit = Instant::now();
    let mut last_update: Option<Value> = None;
    let mut last_offer: Option<String> = None;
    while !state.quitting.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
        app_kit::lang::set_turkish(duo_core::lang::turkish());
        app_shell::tray::tick(&app);
        let v = (state.svc.version(), state.kick.load(Ordering::Relaxed));
        let visible = window::visible(&app);
        let due = visible && last_emit.elapsed() >= Duration::from_secs(1);
        let offer = state.update.offer().map(|o| o.version);
        if v != last || due || offer != last_offer {
            let st = state.svc.state();
            if v != last || offer != last_offer {
                app_shell::tray::update(&app);
            }
            // "Dosya Aktarımı": a new outcome may get its notice
            toast::tick(&app, &state, &st, visible);
            let kicked = v.1 != last.1;
            last = v;
            last_offer = offer;
            last_emit = Instant::now();
            if visible {
                let _ = app.emit(STATE_EVENT, st);
            }
            if kicked {
                last_update = None; // a window show sends the update status again too
            }
        }
        let up = serde_json::to_value(update::status(&*state, visible)).ok();
        if up != last_update {
            if let Some(u) = &up {
                let _ = app.emit(UPDATE_EVENT, u);
            }
            last_update = up;
        }
    }
}

/// The app's identifier (single instance, WebView data). A copy with a folder of its own (`DUOSCREEN_HOME`: a trial) is
/// another app: the single instance must not hand it to the one that is running.
fn identifier() -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    match std::env::var_os("DUOSCREEN_HOME").filter(|h| !h.is_empty()) {
        Some(home) => {
            let mut h = DefaultHasher::new();
            home.to_string_lossy().to_lowercase().hash(&mut h);
            format!("{IDENTIFIER}.duoscreen-test-{:08x}", h.finish() as u32)
        }
        None => IDENTIFIER.into(),
    }
}

pub fn run() {
    // Unattended install: an exe named "...Katılımsız..." installs itself for this user and starts the installed copy;
    // `--kaldir` removes the installed copy (app-kit's tektik). Before everything else: the update probation and the single
    // instance must not count or catch these short-lived processes.
    if let Some(code) = tektik::handle() {
        std::process::exit(code);
    }
    start::begin();
    start::wait_for_previous_instance();
    // The first starts after an update are on probation: a new version that keeps dying is rolled back. (Not for a
    // development build: it shares the folder the released app keeps its previous version in.)
    let mut context = tauri::generate_context!();
    if !cfg!(debug_assertions) && updater::startup_guard(&context.config().identifier) {
        return;
    }
    context.config_mut().identifier = identifier();
    let dir = duo_core::config::app_dir();
    let _ = std::fs::create_dir_all(&dir);
    app_kit::log::panics_go_to(&dir);
    duo_media::crashlog::install(Some(dir.join("crash.log")));
    // Media Foundation for the whole process; COM itself is set up per worker thread (the UI thread stays STA)
    let _ = std::thread::spawn(duo_media::init).join();

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| window::show(app)))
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
            reset_settings,
            open_link,
            send_files,
            pick_files,
            cancel_transfer,
            open_received_folder,
            toast_hide,
            window::window_minimize,
            window::window_toggle_maximize,
            window::window_hide,
            window::window_start_drag,
            window::quit_app,
            open_windows_settings,
            export_diagnostics,
            session_history,
            clear_session_history,
            wake_device,
            add_virtual_mode,
            set_extend_side,
            test_link,
            code_new,
            code_join,
            code_cancel,
            update::get_update,
            update::check_update_now,
            update::start_update,
            update::install_update_now,
            update::cancel_update,
            update::decline_update,
            app_shell::tray::tray_menu_state,
            app_shell::tray::tray_menu_action,
            app_shell::tray::tray_menu_size,
            app_shell::tray::tray_menu_hide,
        ])
        .setup(move |app| {
            let svc = Service::start(ServiceOptions::app(dir.clone()), Box::new(shell::RunValue))
                .map_err(|e| -> Box<dyn std::error::Error> { e.to_string().into() })?;
            app_kit::lang::set_turkish(duo_core::lang::turkish());
            let update = update::Updates::restore(&dir, &dir);
            if !update.updated_from.is_empty() {
                // restarted by the update, not by the user: a full-screen picture closed with Esc stays closed
                svc.keep_closed_picture_after_update();
            }
            let state = Arc::new(AppState {
                svc: svc.clone(),
                kick: AtomicU64::new(0),
                quitting: AtomicBool::new(false),
                update,
                dir: dir.clone(),
                toast_seq: AtomicU64::new(u64::MAX),
                toast_gate: Default::default(),
            });
            app_shell::manage(app.handle(), &state);
            // the windows are created only now (`"create": false`): their first commands find the state managed
            for cfg in app.config().app.windows.clone() {
                if cfg.label == app_shell::tray::MENU_LABEL {
                    // The tray's menu (hidden until a right click). Without it the tray falls back to the native menu.
                    app_shell::tray::make_menu_from(app.handle(), &cfg);
                    continue;
                }
                // the file notice is made only when there is something to say (toast.rs)
                if cfg.label == app_shell::toast::TOAST_LABEL {
                    continue;
                }
                window::make(app.handle(), &cfg)?;
            }
            if let Some(w) = app.get_webview_window("main") {
                window::stays_in_tray(&w);
                let w2 = w.clone();
                w.on_window_event(move |e| {
                    // "Dosya Aktarımı": files and folders dropped on the window go to the other computer
                    let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = e else { return };
                    if !paths.is_empty() {
                        if let Some(s) = w2.app_handle().try_state::<Arc<AppState>>() {
                            let (svc, paths) = (s.svc.clone(), paths.clone());
                            std::thread::spawn(move || {
                                svc.send_files(paths);
                            });
                        }
                    }
                });
            }
            app_shell::tray::create(app.handle())?;
            let first_run = svc.settings().role == Role::None;
            if first_run || !std::env::args().any(|a| a == "--minimized") {
                window::show(app.handle());
            } else if let Some(w) = app.get_webview_window("main") {
                window::set_webview_visible(&w, false); // starts in the tray: nothing to draw until it is opened
            }
            let (h, st) = (app.handle().clone(), state.clone());
            std::thread::Builder::new().name("duo-emitter".into()).spawn(move || emitter(h, st))?;

            // A download an earlier run left in %TEMP% (quit while it waited or came in) goes now.
            std::thread::spawn(updater::remove_stale_download);
            start::confirm_after_a_minute();
            update::spawn_loop(app.handle());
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
            start::confirm_on_exit();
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
}
