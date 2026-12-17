//! The tray icon. A single click opens the window; a right click opens the menu: (when an update is on offer, first and
//! with its own separator, like PulseTray's) "Güncelle · vX", then Göster/Gizle, the role's main action (sender:
//! start/stop sharing; receiver: open the picture again), Tema, and Çıkış. Labels follow the language setting
//! ("auto" = the Windows display language).
//!
//! The menu is a small web view window of its own (`traymenu`, `src/routes/menu/+page.svelte`): Windows' own menu can
//! not follow the app's theme and look, so it is drawn like the window itself, like PulseTray's. The window is created
//! hidden at start-up and kept: a right click only places and shows it. While it is hidden its WebView2 is marked
//! invisible (`set_webview_visible`, the 1.1.2 lesson: a hidden page that keeps drawing burns a core), and after a
//! minute hidden it is also asked to give its memory back; the pointer on the tray icon wakes it up again. If that
//! window could not be created, the native menu is used instead (same entries, same actions).
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use duo_core::config::ThemeMode;
use duo_core::tf;
use serde::Serialize;
use serde_json::Value;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewWindow, Wry};

use crate::{set_webview_visible, window_visible, AppState};

/// The menu window (tauri.conf.json).
pub const MENU_LABEL: &str = "traymenu";
/// The menu's state, whenever it changed (also while the menu is hidden, so its size is known before it is shown).
pub const MENU_STATE_EVENT: &str = "duo://menu-state";
/// The menu is being shown (payload: its state): the page starts fresh (theme list closed, nothing selected).
pub const MENU_SHOWN_EVENT: &str = "duo://menu-shown";
/// The global shortcut, shown next to what it does (DuoScreen holds it itself, see duo_media::hotkey).
pub const HOTKEY: &str = "Ctrl+Alt+D";
/// Menu window size before the page has measured its card (logical pixels, the shadow frame included).
const MENU_DEFAULT_W: u32 = 236;
const MENU_DEFAULT_H: u32 = 190;
/// Transparent frame around the card (room for its shadow), logical pixels. Same number as PAD in menu/+page.svelte.
pub const MENU_PAD: f64 = 12.0;
/// How far the card keeps away from the edge of the work area (logical pixels).
const MENU_GAP: f64 = 8.0;
/// Hidden this long, the menu's web view is asked to give its memory back (reopening it stays instant).
const TRIM_AFTER: Duration = Duration::from_secs(60);
/// The pointer on the tray icon keeps the menu's web view awake this long (a right click may follow).
const WARM_FOR: Duration = Duration::from_secs(20);

/// "Güncelle · v1.0.1" / "Update · v1.0.1".
pub fn update_label(version: &str) -> String {
    tf!("Güncelle · v{}", "Update · v{}", version)
}

// ------------------------------------------------------------------ what the menu shows

/// What the menu needs to know, built from the engine's state (the page draws it, `src/lib/traymenu.ts`; the native
/// fallback is built from it too). Sent as JSON (camelCase); api.ts `TrayMenuState` has the same fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuState {
    /// The window is open: the first entry hides it ("Gizle"), otherwise it shows it ("Göster").
    pub window_visible: bool,
    /// "sender", "receiver" or "none" (no role picked yet: no session entry).
    pub role: String,
    /// Sender: a session runs or is being set up (the window's big button follows the same rule).
    pub sharing: bool,
    /// Receiver: the full-screen picture was closed with Esc and can be opened again.
    pub stream_hidden: bool,
    /// Windows gave DuoScreen Ctrl+Alt+D: the session entry shows it.
    pub hotkey: bool,
    /// "Dosya Aktarımı" works in the running session: "Dosya Gönder…" is offered.
    pub files: bool,
    /// The version of the update on offer.
    pub offer: Option<String>,
    /// The settings the page dresses itself in: "system" / "dark" / "light", "neumorphic" / "glass", "auto" / "tr" / "en".
    pub theme: String,
    pub style: String,
    pub lang: String,
}

/// The menu's state from the engine's JSON state. Anything unknown falls back to the default.
pub fn menu_state(state: &Value, window_visible: bool, offer: Option<String>) -> MenuState {
    let settings = &state["settings"];
    let pick = |v: &Value, allowed: &[&str], default: &str| -> String {
        v.as_str().filter(|s| allowed.contains(s)).unwrap_or(default).to_string()
    };
    let role = pick(&settings["role"], &["sender", "receiver"], "none");
    let sharing = role == "sender" && duo_engine::service::sharing_active_json(&state["session"]);
    let stream_hidden = role == "receiver" && state["session"]["streamHidden"].as_bool().unwrap_or(false);
    let files = role != "none"
        && state["session"]["files"].as_bool().unwrap_or(false)
        && matches!(state["session"]["phase"].as_str(), Some("streaming") | Some("paused"));
    MenuState {
        window_visible,
        sharing,
        stream_hidden,
        files,
        hotkey: state["hotkeyActive"].as_bool().unwrap_or(false),
        offer: offer.filter(|v| !v.is_empty()),
        theme: pick(&settings["theme"], &["system", "dark", "light"], "system"),
        style: pick(&settings["style"], &["glass"], "neumorphic"),
        lang: pick(&settings["lang"], &["tr", "en"], "auto"),
        role,
    }
}

/// One line of the menu. The page builds the same list (traymenu.ts, tested in tests/traymenu.test.mjs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Sep,
    /// `keys`: shows the shortcut next to the label.
    Item { id: &'static str, enabled: bool, keys: bool },
    /// "Tema" with its three choices (`THEMES`).
    Theme,
}

/// The theme choices, in the family's order (System, Dark, Light), with their entry ids.
pub const THEMES: [(&str, ThemeMode); 3] =
    [("theme:system", ThemeMode::System), ("theme:dark", ThemeMode::Dark), ("theme:light", ThemeMode::Light)];

/// The theme behind a "theme:<mode>" entry (anything else is not a theme choice).
pub fn theme_from_menu_id(id: &str) -> Option<ThemeMode> {
    THEMES.iter().find(|(i, _)| *i == id).map(|(_, m)| *m)
}

/// The entries, in order: [Güncelle · vX, --], Göster/Gizle, [Paylaşımı Başlat/Durdur | Görüntüyü Yeniden Aç],
/// [Dosya Gönder…], Tema, --, Çıkış.
pub fn rows(ms: &MenuState) -> Vec<Row> {
    let mut rows = Vec::new();
    if ms.offer.is_some() {
        rows.push(Row::Item { id: "update", enabled: true, keys: false });
        rows.push(Row::Sep);
    }
    rows.push(Row::Item { id: if ms.window_visible { "hide" } else { "show" }, enabled: true, keys: false });
    match ms.role.as_str() {
        "sender" => rows.push(Row::Item { id: "share", enabled: true, keys: ms.hotkey }),
        // shown on the receiver like the native menu always did, usable once the picture was closed with Esc
        "receiver" => rows.push(Row::Item { id: "stream", enabled: ms.stream_hidden, keys: ms.hotkey }),
        _ => {}
    }
    // a tray icon is no drop target: files to the other computer are chosen here (or dropped on the window)
    if ms.files {
        rows.push(Row::Item { id: "files", enabled: true, keys: false });
    }
    rows.push(Row::Theme);
    rows.push(Row::Sep);
    rows.push(Row::Item { id: "quit", enabled: true, keys: false });
    rows
}

/// The text of an entry (the native fallback; the page has the same texts in i18n.ts).
fn label(id: &str, ms: &MenuState) -> String {
    let t = duo_core::lang::t;
    match id {
        "update" => update_label(ms.offer.as_deref().unwrap_or("")),
        "show" => t("Göster", "Show").into(),
        "hide" => t("Gizle", "Hide").into(),
        "share" if ms.sharing => t("Paylaşımı Durdur", "Stop Sharing").into(),
        "share" => t("Paylaşımı Başlat", "Start Sharing").into(),
        "stream" => t("Görüntüyü Yeniden Aç", "Open the Picture Again").into(),
        "files" => t("Dosya Gönder…", "Send Files…").into(),
        "quit" => t("Çıkış", "Quit").into(),
        other => other.into(),
    }
}

// ------------------------------------------------------------------ the menu window's bookkeeping

/// Kept in `AppState`.
pub struct MenuShared {
    /// The web view menu exists (false: the native menu is attached to the icon instead).
    custom: AtomicBool,
    /// Shown now (set by `show_menu` / `hide_menu`: no window query needed in the 100 ms loop).
    shown: AtomicBool,
    /// The card's size as the page measured it (logical px, the shadow frame included).
    width: AtomicU32,
    height: AtomicU32,
    /// Where the right click was (physical px): a size change while open places the menu again.
    cursor: Mutex<Option<(f64, f64)>>,
    /// The state the page has: a change goes out at once (see `update`).
    pushed: Mutex<Option<MenuState>>,
    hidden_since: Mutex<Option<Instant>>,
    warm_until: Mutex<Option<Instant>>,
    /// The web view gave its memory back (see `menu_tick`).
    trimmed: AtomicBool,
}

impl MenuShared {
    pub fn new() -> Self {
        Self {
            custom: AtomicBool::new(false),
            shown: AtomicBool::new(false),
            width: AtomicU32::new(MENU_DEFAULT_W),
            height: AtomicU32::new(MENU_DEFAULT_H),
            cursor: Mutex::new(None),
            pushed: Mutex::new(None),
            hidden_since: Mutex::new(None),
            warm_until: Mutex::new(None),
            trimmed: AtomicBool::new(false),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The menu's state now.
fn current(app: &AppHandle, state: &AppState) -> MenuState {
    menu_state(&state.svc.state(), window_visible(app), state.update.offer().map(|o| o.version))
}

/// Called once, right after the menu window was built (hidden): it closes when it loses the focus, like any menu, and
/// draws nothing until it is shown.
pub fn setup_menu_window(window: &WebviewWindow) {
    set_webview_visible(window, false);
    let app = window.app_handle().clone();
    window.on_window_event(move |e| match e {
        tauri::WindowEvent::Focused(false) => hide_menu(&app),
        tauri::WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            hide_menu(&app);
        }
        _ => {}
    });
}

/// Top-left corner (physical px) of the menu window so that the card opens next to the pointer like a native tray
/// menu: above the pointer when it is in the lower half of the work area, below it otherwise, and always inside the
/// work area (the monitor minus the taskbar). The window has a transparent frame of `pad` around the card; the card
/// keeps `gap` from the edge, so up to `pad - gap` of the frame may overhang. A card larger than the work area sticks
/// to its top-left corner.
pub fn menu_origin(
    (cx, cy): (f64, f64),
    (w, h): (f64, f64),
    pad: f64,
    gap: f64,
    (left, top, right, bottom): (f64, f64, f64, f64),
) -> (f64, f64) {
    let slack = (pad - gap).max(0.0);
    let x = (cx - pad).clamp(left - slack, (right - w + slack).max(left - slack));
    let y = if cy > (top + bottom) / 2.0 { cy - h + pad } else { cy - pad };
    (x, y.clamp(top - slack, (bottom - h + slack).max(top - slack)))
}

/// The size the page reports, kept sane (logical px).
pub fn clamp_menu_size(width: u32, height: u32) -> (u32, u32) {
    (width.clamp(120, 600), height.clamp(60, 700))
}

fn place_menu(window: &WebviewWindow, menu: &MenuShared, (cx, cy): (f64, f64)) {
    let app = window.app_handle();
    let Some(mon) = app.monitor_from_point(cx, cy).ok().flatten().or_else(|| app.primary_monitor().ok().flatten()) else {
        return;
    };
    // the monitor under the pointer decides the scale: the menu is as big as on any other window of that screen
    let scale = mon.scale_factor();
    let w = (menu.width.load(Ordering::Relaxed) as f64 * scale).round().max(1.0);
    let h = (menu.height.load(Ordering::Relaxed) as f64 * scale).round().max(1.0);
    let wa = mon.work_area();
    let (left, top) = (wa.position.x as f64, wa.position.y as f64);
    let work = (left, top, left + wa.size.width as f64, top + wa.size.height as f64);
    let (x, y) = menu_origin((cx, cy), (w, h), MENU_PAD * scale, MENU_GAP * scale, work);
    let pos = PhysicalPosition::new(x.round() as i32, y.round() as i32);
    // Move first (so the window is on the target monitor and takes its DPI), size it in physical pixels, then settle
    // the position again (a DPI change on the way may have moved it), like PulseTray's.
    let _ = window.set_position(pos);
    let _ = window.set_size(PhysicalSize::new(w as u32, h as u32));
    let _ = window.set_position(pos);
}

/// The web view's memory: low while it stays hidden, normal before it is used. A runtime too old for the setting
/// ignores it. (Drawing is switched by `set_webview_visible`, separately: never on while the window is hidden.)
fn set_memory_low(window: &WebviewWindow, low: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    };
    use windows::core::Interface;
    let _ = window.with_webview(move |wv| unsafe {
        if let Ok(core) = wv.controller().CoreWebView2() {
            if let Ok(core19) = core.cast::<ICoreWebView2_19>() {
                let level = if low { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL };
                let _ = core19.SetMemoryUsageTargetLevel(level);
            }
        }
    });
}

fn untrim(window: &WebviewWindow, menu: &MenuShared) {
    if menu.trimmed.swap(false, Ordering::SeqCst) {
        set_memory_low(window, false);
    }
}

/// Right click on the tray icon: the menu opens at the pointer, with the state of this moment.
pub fn show_menu(app: &AppHandle, cursor: (f64, f64)) {
    let (Some(w), Some(state)) = (app.get_webview_window(MENU_LABEL), app.try_state::<Arc<AppState>>()) else { return };
    let menu = &state.menu;
    let ms = current(app, &state);
    untrim(&w, menu);
    *lock(&menu.cursor) = Some(cursor);
    *lock(&menu.hidden_since) = None;
    menu.shown.store(true, Ordering::SeqCst);
    // the page gets the state first (it re-reads language, theme and entries), then the window is placed and shown
    *lock(&menu.pushed) = Some(ms.clone());
    let _ = app.emit_to(MENU_LABEL, MENU_SHOWN_EVENT, &ms);
    set_webview_visible(&w, true);
    place_menu(&w, menu, cursor);
    let _ = w.show();
    let _ = w.set_focus();
}

/// Closes the menu (an entry was chosen, Esc, a click outside, the focus went elsewhere). Hidden, it draws nothing.
pub fn hide_menu(app: &AppHandle) {
    let Some(w) = app.get_webview_window(MENU_LABEL) else { return };
    let _ = w.hide();
    set_webview_visible(&w, false);
    if let Some(state) = app.try_state::<Arc<AppState>>() {
        state.menu.shown.store(false, Ordering::SeqCst);
        *lock(&state.menu.hidden_since) = Some(Instant::now());
    }
}

/// The page measured its card (logical px, shadow frame included). Open, the menu is placed again for the new size.
pub fn set_menu_size(app: &AppHandle, width: u32, height: u32) {
    let Some(state) = app.try_state::<Arc<AppState>>() else { return };
    let menu = &state.menu;
    let (w, h) = clamp_menu_size(width, height);
    let old = (menu.width.swap(w, Ordering::Relaxed), menu.height.swap(h, Ordering::Relaxed));
    if old == (w, h) || !menu.shown.load(Ordering::SeqCst) {
        return;
    }
    let cursor = *lock(&menu.cursor);
    if let (Some(cursor), Some(win)) = (cursor, app.get_webview_window(MENU_LABEL)) {
        place_menu(&win, menu, cursor);
    }
}

/// What the page asks for when it loads.
pub fn menu_state_now(app: &AppHandle) -> Option<MenuState> {
    let state = app.try_state::<Arc<AppState>>()?;
    Some(current(app, &state))
}

/// The pointer is on the tray icon: a click may follow, so the menu's web view gets its memory back now.
fn warm_up(app: &AppHandle) {
    let (Some(w), Some(state)) = (app.get_webview_window(MENU_LABEL), app.try_state::<Arc<AppState>>()) else { return };
    *lock(&state.menu.warm_until) = Some(Instant::now() + WARM_FOR);
    untrim(&w, &state.menu);
}

/// Every 100 ms from the emitter: a menu hidden for `TRIM_AFTER` (and not just woken by the pointer) gives its memory back.
pub fn menu_tick(app: &AppHandle, state: &AppState) {
    let menu = &state.menu;
    if !menu.custom.load(Ordering::Relaxed) || menu.shown.load(Ordering::SeqCst) || menu.trimmed.load(Ordering::SeqCst) {
        return;
    }
    let now = Instant::now();
    if lock(&menu.warm_until).is_some_and(|t| now < t) {
        *lock(&menu.hidden_since) = Some(now);
        return;
    }
    let since = *lock(&menu.hidden_since).get_or_insert(now);
    if now.duration_since(since) >= TRIM_AFTER {
        if let Some(w) = app.get_webview_window(MENU_LABEL) {
            menu.trimmed.store(true, Ordering::SeqCst);
            set_memory_low(&w, true);
        }
    }
}

// ------------------------------------------------------------------ the tray icon

/// The native menu (only when the web view menu could not be created): the same entries as the page's.
fn build(app: &AppHandle, ms: &MenuState) -> tauri::Result<Menu<Wry>> {
    let t = duo_core::lang::t;
    let menu = Menu::new(app)?;
    for row in rows(ms) {
        match row {
            Row::Sep => menu.append(&PredefinedMenuItem::separator(app)?)?,
            Row::Item { id, enabled, keys } => {
                menu.append(&MenuItem::with_id(app, id, label(id, ms), enabled, keys.then_some(HOTKEY))?)?
            }
            Row::Theme => {
                let sub = Submenu::with_id(app, "theme", t("Tema", "Theme"), true)?;
                for (id, mode) in THEMES {
                    let text = match mode {
                        ThemeMode::System => t("Sistem", "System"),
                        ThemeMode::Dark => t("Koyu", "Dark"),
                        ThemeMode::Light => t("Açık", "Light"),
                    };
                    let checked = theme_from_menu_id(&format!("theme:{}", ms.theme)) == Some(mode);
                    sub.append(&CheckMenuItem::with_id(app, id, text, true, checked, None::<&str>)?)?;
                }
                menu.append(&sub)?;
            }
        }
    }
    Ok(menu)
}

fn custom(app: &AppHandle) -> bool {
    app.try_state::<Arc<AppState>>().is_some_and(|s| s.menu.custom.load(Ordering::Relaxed))
}

pub fn create(app: &AppHandle, state: &Value) -> tauri::Result<()> {
    let custom_menu = app.get_webview_window(MENU_LABEL).is_some();
    if let Some(s) = app.try_state::<Arc<AppState>>() {
        s.menu.custom.store(custom_menu, Ordering::Relaxed);
    }
    let mut b = TrayIconBuilder::with_id("main")
        .tooltip("DuoScreen")
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, e| match e {
            TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } => {
                crate::show_window(tray.app_handle());
            }
            // (with the native menu attached Windows opens that one by itself)
            TrayIconEvent::Click { button: MouseButton::Right, button_state: MouseButtonState::Up, position, .. }
                if custom(tray.app_handle()) =>
            {
                show_menu(tray.app_handle(), (position.x, position.y));
            }
            TrayIconEvent::Enter { .. } | TrayIconEvent::Move { .. } if custom(tray.app_handle()) => warm_up(tray.app_handle()),
            _ => {}
        })
        .on_menu_event(|app, e| run_action(app, e.id().as_ref(), true));
    if !custom_menu {
        let offer = app.try_state::<Arc<AppState>>().and_then(|s| s.update.offer()).map(|o| o.version);
        b = b.menu(&build(app, &menu_state(state, window_visible(app), offer))?);
    }
    if let Some(icon) = app.default_window_icon() {
        b = b.icon(icon.clone());
    }
    b.build(app)?;
    Ok(())
}

/// The state changed: the tooltip follows it, and so does the menu (the page hears about it even while hidden, so its
/// size is right before it is shown; the native menu is rebuilt, cheap and only on changes).
pub fn update(app: &AppHandle, state: &Value) {
    let Some(tray) = app.tray_by_id("main") else { return };
    let shared = app.try_state::<Arc<AppState>>();
    let ms = menu_state(state, window_visible(app), shared.as_ref().and_then(|s| s.update.offer()).map(|o| o.version));
    match shared.as_ref().filter(|s| s.menu.custom.load(Ordering::Relaxed)) {
        Some(s) => {
            let mut pushed = lock(&s.menu.pushed);
            if pushed.as_ref() != Some(&ms) {
                let _ = app.emit_to(MENU_LABEL, MENU_STATE_EVENT, &ms);
                *pushed = Some(ms);
            }
        }
        None => {
            if let Ok(menu) = build(app, &ms) {
                let _ = tray.set_menu(Some(menu));
            }
        }
    }
    let phase = state["session"]["phase"].as_str().unwrap_or("idle");
    let peer = state["session"]["peerName"].as_str().unwrap_or("");
    let tip = match phase {
        "streaming" if !peer.is_empty() => format!("DuoScreen — {peer}"),
        _ => "DuoScreen".to_string(),
    };
    let _ = tray.set_tooltip(Some(tip));
}

/// An entry of the menu window was chosen: close the menu, then do it.
pub fn menu_action(app: &AppHandle, id: &str) {
    hide_menu(app);
    run_action(app, id, false);
}

/// What an entry does. `native`: from the native menu, whose Göster/Gizle label may be older than the window's state
/// (it is built ahead), so there it toggles; the web view menu is built at the moment it opens.
fn run_action(app: &AppHandle, id: &str, native: bool) {
    let Some(state) = app.try_state::<Arc<AppState>>() else { return };
    let svc = state.svc.clone();
    match id {
        "show" | "hide" if native => crate::toggle_window(app),
        "show" => crate::show_window(app),
        "hide" => {
            if let Some(w) = app.get_webview_window("main") {
                crate::hide_window(&w);
            }
        }
        "update" => crate::open_update(app),
        "quit" => crate::quit(app),
        "share" => {
            std::thread::spawn(move || {
                svc.toggle_sharing();
            });
        }
        "stream" => {
            svc.show_stream();
        }
        "files" => {
            std::thread::spawn(move || {
                crate::pick_and_send(&svc, false, 0);
            });
        }
        other => {
            let Some(theme) = theme_from_menu_id(other) else { return };
            std::thread::spawn(move || {
                let mut s = svc.settings();
                s.theme = theme;
                svc.save_settings(s);
            });
        }
    }
    // the Göster/Gizle label follows the window right away
    let st = state.svc.state();
    update(app, &st);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // The language flag is never flipped here (tests run in parallel): either text is fine, the shape is not.
    #[test]
    fn the_update_row_names_the_version() {
        let l = update_label("1.0.1");
        assert!(l == "Güncelle · v1.0.1" || l == "Update · v1.0.1", "{l}");
    }

    fn engine(role: &str, phase: &str, extra: Value) -> Value {
        let mut st = json!({
            "settings": { "role": role, "theme": "dark", "style": "glass", "lang": "tr" },
            "session": { "phase": phase, "peerId": "", "error": "", "streamHidden": false },
            "hotkeyActive": true,
        });
        if let (Some(dst), Some(src)) = (st.as_object_mut(), extra.as_object()) {
            for (k, v) in src {
                if k == "session" {
                    for (sk, sv) in v.as_object().unwrap() {
                        dst["session"][sk] = sv.clone();
                    }
                } else {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }
        st
    }

    fn ids(ms: &MenuState) -> Vec<String> {
        rows(ms)
            .into_iter()
            .map(|r| match r {
                Row::Sep => "--".to_string(),
                Row::Theme => "theme".to_string(),
                Row::Item { id, enabled, keys } => format!("{id}{}{}", if enabled { "" } else { "(off)" }, if keys { "+keys" } else { "" }),
            })
            .collect()
    }

    #[test]
    fn the_state_reads_role_session_shortcut_and_look() {
        let ms = menu_state(&engine("sender", "streaming", json!({})), true, None);
        assert_eq!(
            ms,
            MenuState {
                window_visible: true,
                role: "sender".into(),
                sharing: true,
                stream_hidden: false,
                hotkey: true,
                files: false,
                offer: None,
                theme: "dark".into(),
                style: "glass".into(),
                lang: "tr".into(),
            }
        );
        let idle = menu_state(&engine("sender", "idle", json!({})), false, Some("1.2.0".into()));
        assert!(!idle.sharing && !idle.window_visible);
        assert_eq!(idle.offer.as_deref(), Some("1.2.0"));
        // searching for the paired receiver counts as sharing (the big button says "Stop" then too)
        assert!(menu_state(&engine("sender", "searching", json!({})), true, None).sharing);
    }

    #[test]
    fn the_state_only_says_what_applies_to_the_role() {
        let hidden = json!({ "session": { "streamHidden": true } });
        let rx = menu_state(&engine("receiver", "paused", hidden.clone()), true, None);
        assert!(rx.stream_hidden && !rx.sharing, "a receiver never shares");
        let tx = menu_state(&engine("sender", "idle", hidden), true, None);
        assert!(!tx.stream_hidden, "a sender has no picture to open again");
    }

    #[test]
    fn unknown_values_fall_back_to_the_defaults() {
        let st = json!({ "settings": { "role": "boss", "theme": "pink", "style": "paper", "lang": "de" } });
        let ms = menu_state(&st, false, Some(String::new()));
        assert_eq!((ms.role.as_str(), ms.theme.as_str(), ms.style.as_str(), ms.lang.as_str()), ("none", "system", "neumorphic", "auto"));
        assert!(!ms.hotkey && !ms.sharing && !ms.stream_hidden);
        assert_eq!(ms.offer, None, "an empty version is no offer");
        let empty = menu_state(&json!({}), false, None);
        assert_eq!(empty.role, "none");
    }

    #[test]
    fn the_entries_follow_role_window_and_offer() {
        let sender = menu_state(&engine("sender", "idle", json!({})), true, None);
        assert_eq!(ids(&sender), ["hide", "share+keys", "theme", "--", "quit"]);
        let hidden_window = MenuState { window_visible: false, ..sender.clone() };
        assert_eq!(ids(&hidden_window)[0], "show");
        let offered = MenuState { offer: Some("1.2.0".into()), ..sender.clone() };
        assert_eq!(ids(&offered), ["update", "--", "hide", "share+keys", "theme", "--", "quit"]);
        let no_key = MenuState { hotkey: false, ..sender };
        assert_eq!(ids(&no_key)[1], "share", "no shortcut hint while Windows has not given it");
    }

    #[test]
    fn send_files_is_offered_while_a_session_moves_files() {
        let on = json!({ "session": { "files": true } });
        let tx = menu_state(&engine("sender", "streaming", on.clone()), true, None);
        assert!(tx.files);
        assert_eq!(ids(&tx), ["hide", "share+keys", "files", "theme", "--", "quit"]);
        let rx = menu_state(&engine("receiver", "paused", on.clone()), true, None);
        assert_eq!(ids(&rx), ["hide", "stream(off)+keys", "files", "theme", "--", "quit"], "also with the picture closed");
        // no session, or the other computer does not take files: not offered
        assert!(!menu_state(&engine("sender", "searching", on), true, None).files);
        assert!(!menu_state(&engine("sender", "streaming", json!({})), true, None).files);
        assert!(label("files", &tx).ends_with('…'));
    }

    #[test]
    fn the_receiver_entry_is_there_but_only_usable_after_esc() {
        let showing = menu_state(&engine("receiver", "streaming", json!({})), false, None);
        assert_eq!(ids(&showing), ["show", "stream(off)+keys", "theme", "--", "quit"]);
        let hidden = menu_state(&engine("receiver", "paused", json!({ "session": { "streamHidden": true } })), false, None);
        assert_eq!(ids(&hidden)[1], "stream+keys");
    }

    #[test]
    fn no_role_yet_means_no_session_entry() {
        let first = menu_state(&engine("none", "idle", json!({})), true, None);
        assert_eq!(ids(&first), ["hide", "theme", "--", "quit"]);
    }

    #[test]
    fn only_the_three_themes_are_menu_choices() {
        assert_eq!(theme_from_menu_id("theme:system"), Some(ThemeMode::System));
        assert_eq!(theme_from_menu_id("theme:dark"), Some(ThemeMode::Dark));
        assert_eq!(theme_from_menu_id("theme:light"), Some(ThemeMode::Light));
        for bad in ["theme", "theme:", "theme:pink", "theme_dark", "dark", ""] {
            assert_eq!(theme_from_menu_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_page_reports_its_size_within_sane_bounds() {
        assert_eq!(clamp_menu_size(220, 180), (220, 180));
        assert_eq!(clamp_menu_size(0, 0), (120, 60));
        assert_eq!(clamp_menu_size(99_999, 99_999), (600, 700));
    }

    // ---- placement (physical px; 1080p with a 40 px taskbar at the bottom)
    const WORK: (f64, f64, f64, f64) = (0.0, 0.0, 1920.0, 1040.0);
    const CARD: (f64, f64) = (236.0, 190.0);

    #[test]
    fn the_menu_opens_above_the_pointer_when_the_taskbar_is_at_the_bottom() {
        let (x, y) = menu_origin((800.0, 1060.0), CARD, 12.0, 8.0, WORK);
        assert_eq!(x, 788.0, "the card's left edge at the pointer");
        assert_eq!(y, 1040.0 - 190.0 + 4.0, "card bottom = work-area bottom - gap");
    }

    #[test]
    fn the_menu_stays_on_screen_near_the_right_edge() {
        let (x, _) = menu_origin((1915.0, 1060.0), CARD, 12.0, 8.0, WORK);
        assert_eq!(x, 1920.0 - 236.0 + 4.0, "card right edge = screen edge - gap");
    }

    #[test]
    fn the_menu_opens_below_the_pointer_when_the_taskbar_is_at_the_top() {
        let work = (0.0, 40.0, 1920.0, 1080.0);
        let (_, y) = menu_origin((1000.0, 20.0), CARD, 12.0, 8.0, work);
        assert_eq!(y, 40.0 - 4.0, "card top = work-area top + gap");
    }

    #[test]
    fn the_menu_keeps_off_a_taskbar_on_the_left_or_right() {
        // taskbar on the left (work area starts at x = 62): the pointer is on the taskbar
        let (x, _) = menu_origin((30.0, 500.0), CARD, 12.0, 8.0, (62.0, 0.0, 1920.0, 1080.0));
        assert_eq!(x, 62.0 - 4.0);
        // taskbar on the right
        let (x, _) = menu_origin((1890.0, 500.0), CARD, 12.0, 8.0, (0.0, 0.0, 1858.0, 1080.0));
        assert_eq!(x, 1858.0 - 236.0 + 4.0);
    }

    #[test]
    fn the_menu_follows_the_pointer_when_there_is_room() {
        let (x, y) = menu_origin((600.0, 300.0), CARD, 12.0, 8.0, WORK);
        assert_eq!((x, y), (588.0, 288.0), "the card's top-left corner is at the pointer");
    }

    #[test]
    fn the_menu_stays_on_a_monitor_left_of_or_above_the_primary_one() {
        // a second monitor to the left (negative x), its taskbar at the bottom
        let left = (-1920.0, 0.0, 0.0, 1040.0);
        let (x, y) = menu_origin((-10.0, 1060.0), CARD, 12.0, 8.0, left);
        assert_eq!(x, -236.0 + 4.0, "never spills over onto the primary monitor");
        assert_eq!(y, 1040.0 - 190.0 + 4.0);
        // a monitor above the primary one
        let above = (0.0, -1440.0, 2560.0, -40.0);
        let (_, y) = menu_origin((1200.0, -20.0), CARD, 12.0, 8.0, above);
        assert_eq!(y, -40.0 - 190.0 + 4.0);
    }

    #[test]
    fn the_menu_scales_with_the_monitor_dpi() {
        // 150 %: the card and its frame are 1.5x, the work area of a 4K screen with a 72 px taskbar
        let (card, pad, gap) = ((236.0 * 1.5, 190.0 * 1.5), 12.0 * 1.5, 8.0 * 1.5);
        let work = (0.0, 0.0, 3840.0, 2088.0);
        let (x, y) = menu_origin((3830.0, 2120.0), card, pad, gap, work);
        assert_eq!(x, 3840.0 - card.0 + (pad - gap));
        assert_eq!(y, 2088.0 - card.1 + (pad - gap));
        assert!(x + card.0 - (pad - gap) <= 3840.0 && y + card.1 - (pad - gap) <= 2088.0, "the card is inside");
    }

    #[test]
    fn a_menu_larger_than_the_work_area_does_not_panic() {
        let (x, y) = menu_origin((10.0, 10.0), (4000.0, 3000.0), 12.0, 8.0, WORK);
        assert_eq!((x, y), (-4.0, -4.0));
    }
}
