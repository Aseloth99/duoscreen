//! The tray icon. A single click opens the window; a right click opens the menu: a small web view window of our own
//! (`traymenu`, src/routes/menu/+page.svelte), since Windows' menu cannot follow the app's look. Should that window
//! fail, the icon gets a native menu with the same entries. Which entries there are, what they do, the icon and its
//! tooltip come from the app (`Shell::look`, `Shell::act`).
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use app_kit::lang::t;
use app_kit::tf;
use serde_json::Value;
use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::utils::config::WindowConfig;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Runtime, WebviewWindow};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};

use crate::taskbar::{self, Mouse};
use crate::window::set_webview_visible;
use crate::{Shell, quick, shell};

/// The menu window (tauri.conf.json). It hears `menu-state` whenever the state changed (also while the menu is hidden,
/// so its size is known before it is shown) and `menu-shown` when it opens: the page starts fresh then (theme list
/// closed, nothing selected).
pub const MENU_LABEL: &str = "traymenu";
/// Menu window size before the page has measured its card (logical pixels, the shadow frame included).
pub const MENU_DEFAULT_W: u32 = 252;
pub const MENU_DEFAULT_H: u32 = 300;
/// Transparent frame around the card (room for its shadow), logical pixels. Same number as PAD in menu/+page.svelte.
const MENU_PAD: f64 = 12.0;
/// How far the card keeps away from the edge of the work area (logical pixels).
const MENU_GAP: f64 = 8.0;
/// Hidden this long, the menu's web view is asked to give its memory back (reopening it stays instant).
const TRIM_AFTER: Duration = Duration::from_secs(60);
/// The pointer on the tray icon keeps the menu's web view awake this long (a right click may follow).
const WARM_FOR: Duration = Duration::from_secs(20);
/// A window that needed longer than this writes into the log what it waited for.
const LATE: Duration = Duration::from_millis(700);

/// The icon, one picture (PNG) per Windows small-icon size (100 %-300 % scaling), the smallest first. Windows gets the
/// size it draws, so it never shrinks a big image into a blur.
pub type Icons = [(i32, &'static [u8])];

/// The icon and its menu as they should be now.
#[derive(Default)]
pub struct Look {
    /// What the page draws the menu from (camelCase; api.ts `TrayMenuState`).
    pub state: Value,
    /// The same menu for the native fallback.
    pub rows: Vec<Row>,
    /// "system", "dark", "light"
    pub theme: String,
    pub tooltip: String,
    pub icons: &'static Icons,
}

/// One line of the menu. The page builds the same list (traymenu.ts, tested in tests/traymenu.test.mjs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Sep,
    /// `keys`: the shortcut shown next to it ("" = none); not `enabled`: there, but gray.
    Item { id: &'static str, label: String, keys: String, enabled: bool },
    /// "Tema" with its three choices (`THEMES`).
    Theme,
}

impl Row {
    pub fn item(id: &'static str, label: impl Into<String>) -> Row {
        Row::Item { id, label: label.into(), keys: String::new(), enabled: true }
    }

    pub fn with_keys(id: &'static str, label: impl Into<String>, keys: &str) -> Row {
        Row::Item { id, label: label.into(), keys: keys.into(), enabled: true }
    }

    pub fn usable(mut self, yes: bool) -> Row {
        if let Row::Item { enabled, .. } = &mut self {
            *enabled = yes;
        }
        self
    }

    pub fn settings() -> Row {
        Row::item("settings", t("Ayarlar", "Settings"))
    }

    pub fn quit() -> Row {
        Row::item("quit", t("Çıkış", "Exit"))
    }

    pub fn id(&self) -> &'static str {
        match self {
            Row::Sep => "--",
            Row::Item { id, .. } => id,
            Row::Theme => "theme",
        }
    }
}

/// The menu's top: "Güncelle · vX" with its own separator when an update is on offer, then Göster/Gizle.
pub fn first_rows(offer: Option<&str>, window_visible: bool) -> Vec<Row> {
    let mut rows = Vec::new();
    if let Some(v) = offer {
        rows.push(Row::item("update", tf!("Güncelle · v{}", "Update · v{}", v)));
        rows.push(Row::Sep);
    }
    rows.push(if window_visible { Row::item("hide", t("Gizle", "Hide")) } else { Row::item("show", t("Göster", "Show")) });
    rows
}

/// The theme choices, in the family's order (System, Dark, Light), with their entry ids.
const THEMES: [(&str, &str); 3] = [("theme:system", "system"), ("theme:dark", "dark"), ("theme:light", "light")];

/// The theme behind a "theme:<mode>" entry (anything else is not a theme choice).
pub fn theme_from_menu_id(id: &str) -> Option<&'static str> {
    THEMES.iter().find(|(i, _)| *i == id).map(|(_, m)| *m)
}

// ------------------------------------------------------------------ the menu window

/// The bookkeeping (a process has one tray icon).
struct MenuWindow {
    /// The web view menu exists, or can (false: the native menu is attached to the icon instead).
    custom: AtomicBool,
    /// It is being made, or there.
    made: AtomicBool,
    /// The page has its size: it can be shown.
    ready: AtomicBool,
    /// Shown now (set by `show_menu` / `hide_menu`: no window query needed in the 100 ms loop).
    shown: AtomicBool,
    /// The card's size as the page measured it (logical px, the shadow frame included).
    width: AtomicU32,
    height: AtomicU32,
    /// Where the right click was (physical px): a size change while open places the menu again.
    cursor: Mutex<Option<(f64, f64)>>,
    /// The state the page has: a change goes out at once (see `update`).
    pushed: Mutex<Option<Value>>,
    hidden_since: Mutex<Option<Instant>>,
    warm_until: Mutex<Option<Instant>>,
    /// The web view gave its memory back (see `tick`).
    trimmed: AtomicBool,
    /// What the tooltip says now, and which icons are shown.
    tooltip: Mutex<String>,
    icons: AtomicUsize,
}

static MENU: MenuWindow = MenuWindow {
    custom: AtomicBool::new(true),
    made: AtomicBool::new(false),
    ready: AtomicBool::new(false),
    shown: AtomicBool::new(false),
    width: AtomicU32::new(MENU_DEFAULT_W),
    height: AtomicU32::new(MENU_DEFAULT_H),
    cursor: Mutex::new(None),
    pushed: Mutex::new(None),
    hidden_since: Mutex::new(None),
    warm_until: Mutex::new(None),
    trimmed: AtomicBool::new(false),
    tooltip: Mutex::new(String::new()),
    icons: AtomicUsize::new(0),
};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn current<R: Runtime>(app: &AppHandle<R>, s: &dyn Shell<R>) -> Look {
    s.look(s.window_visible(app))
}

/// At the start: makes the menu's window from tauri.conf.json, hidden. Without it the icon falls back to the native menu.
pub fn make_menu_from<R: Runtime>(app: &AppHandle<R>, cfg: &WindowConfig) {
    MENU.made.store(true, Ordering::SeqCst);
    settle(app, crate::window::make(app, cfg));
}

fn settle<R: Runtime>(app: &AppHandle<R>, made: tauri::Result<WebviewWindow<R>>) {
    match made {
        Ok(w) => setup_menu_window(&w),
        Err(e) => {
            if let Some(s) = shell(app) {
                app_kit::log::tagged(s.dir(), "tray", &format!("menu window failed, using the native menu: {e}"));
            }
            MENU.custom.store(false, Ordering::SeqCst);
            taskbar::leave_right_clicks();
            *lock(&MENU.pushed) = None;
            update(app);
        }
    }
}

/// Makes the menu's window if it was left until now. Never inside an event (Windows would not go on until the web view
/// is there, and that needs the very same thread): over another thread and back.
fn make_menu<R: Runtime>(app: &AppHandle<R>) {
    if MENU.made.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        let h = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Some(made) = shell(&h).and_then(|s| s.make_menu(&h)) {
                if let Ok(w) = &made {
                    crate::clear::keep_window(w);
                    taskbar::no_button(w);
                }
                settle(&h, made);
            }
        });
    });
}

/// It closes when it loses the focus, like any menu, and draws nothing until it is shown.
fn setup_menu_window<R: Runtime>(window: &WebviewWindow<R>) {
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

fn place_menu<R: Runtime>(window: &WebviewWindow<R>, (cx, cy): (f64, f64)) {
    let app = window.app_handle();
    let Some(mon) = app.monitor_from_point(cx, cy).ok().flatten().or_else(|| app.primary_monitor().ok().flatten()) else {
        return;
    };
    // the monitor under the pointer decides the scale: the menu is as big as on any other window of that screen
    let scale = mon.scale_factor();
    let w = (MENU.width.load(Ordering::Relaxed) as f64 * scale).round().max(1.0);
    let h = (MENU.height.load(Ordering::Relaxed) as f64 * scale).round().max(1.0);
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
fn set_memory_low<R: Runtime>(window: &WebviewWindow<R>, low: bool) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
    };
    use windows::core::Interface;
    let _ = window.with_webview(move |wv| unsafe {
        if let Ok(core) = wv.controller().CoreWebView2()
            && let Ok(core19) = core.cast::<ICoreWebView2_19>() {
                let level = if low { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL };
                let _ = core19.SetMemoryUsageTargetLevel(level);
            }
    });
}

fn untrim<R: Runtime>(window: &WebviewWindow<R>) {
    if MENU.trimmed.swap(false, Ordering::SeqCst) {
        set_memory_low(window, false);
    }
}

/// Right click on the tray icon: the menu opens at the pointer, with the state of this moment.
fn show_menu<R: Runtime>(app: &AppHandle<R>, cursor: (f64, f64)) {
    let Some(s) = shell(app) else { return };
    let Some(w) = app.get_webview_window(MENU_LABEL).filter(|_| MENU.ready.load(Ordering::SeqCst)) else {
        // it opens as soon as the page knows its size
        *lock(&MENU.cursor) = Some(cursor);
        MENU.shown.store(true, Ordering::SeqCst);
        make_menu(app);
        return;
    };
    let state = current(app, &*s).state;
    untrim(&w);
    *lock(&MENU.cursor) = Some(cursor);
    *lock(&MENU.hidden_since) = None;
    MENU.shown.store(true, Ordering::SeqCst);
    // the page gets the state first (it re-reads language, theme and entries), then the window is placed and shown
    let _ = app.emit_to(MENU_LABEL, &app_kit::app().event("menu-shown"), &state);
    *lock(&MENU.pushed) = Some(state);
    set_webview_visible(&w, true);
    place_menu(&w, cursor);
    let _ = w.show();
    let _ = w.set_focus();
    // the emitter may have taken its snapshot just before this one and push it after: a tick later it compares
    // again with the state of now (a window closed with X or minimised does not bump the state's version)
    s.kick();
}

/// Closes the menu (an entry was chosen, Esc, a click outside, the focus went elsewhere). Hidden, it draws nothing.
fn hide_menu<R: Runtime>(app: &AppHandle<R>) {
    MENU.shown.store(false, Ordering::SeqCst);
    let Some(w) = app.get_webview_window(MENU_LABEL) else { return };
    let _ = w.hide();
    set_webview_visible(&w, false);
    *lock(&MENU.hidden_since) = Some(Instant::now());
}

/// The page measured its card (logical px, shadow frame included). Open, the menu is placed again for the new size.
fn set_menu_size<R: Runtime>(app: &AppHandle<R>, width: u32, height: u32) {
    let (w, h) = clamp_menu_size(width, height);
    let old = (MENU.width.swap(w, Ordering::Relaxed), MENU.height.swap(h, Ordering::Relaxed));
    let cursor = *lock(&MENU.cursor);
    if !MENU.ready.swap(true, Ordering::SeqCst) {
        // somebody clicked before it was there
        if let Some(c) = cursor.filter(|_| MENU.shown.load(Ordering::SeqCst)) {
            show_menu(app, c);
        }
        return;
    }
    if old == (w, h) || !MENU.shown.load(Ordering::SeqCst) {
        return;
    }
    if let (Some(cursor), Some(win)) = (cursor, app.get_webview_window(MENU_LABEL)) {
        place_menu(&win, cursor);
    }
}

/// The pointer is on the tray icon: a click may follow, so the menu's web view is made, or gets its memory back, now.
fn warm_up<R: Runtime>(app: &AppHandle<R>) {
    make_menu(app);
    let Some(w) = app.get_webview_window(MENU_LABEL) else { return };
    *lock(&MENU.warm_until) = Some(Instant::now() + WARM_FOR);
    untrim(&w);
}

/// Every 100 ms from the app's emitter: a menu hidden for `TRIM_AFTER` (and not just woken by the pointer) gives its
/// memory back.
pub fn tick<R: Runtime>(app: &AppHandle<R>) {
    if !MENU.ready.load(Ordering::Relaxed) || MENU.shown.load(Ordering::SeqCst) || MENU.trimmed.load(Ordering::SeqCst) {
        return;
    }
    let now = Instant::now();
    if lock(&MENU.warm_until).is_some_and(|t| now < t) {
        *lock(&MENU.hidden_since) = Some(now);
        return;
    }
    let since = *lock(&MENU.hidden_since).get_or_insert(now);
    if now.duration_since(since) >= TRIM_AFTER
        && let Some(w) = app.get_webview_window(MENU_LABEL)
    {
        MENU.trimmed.store(true, Ordering::SeqCst);
        set_memory_low(&w, true);
    }
}

// ------------------------------------------------------------------ what the menu's page asks for

#[tauri::command(async)]
pub fn tray_menu_state<R: Runtime>(app: AppHandle<R>) -> Option<Value> {
    shell(&app).map(|s| current(&app, &*s).state)
}

/// An entry was chosen: close the menu, then do it.
#[tauri::command]
pub fn tray_menu_action<R: Runtime>(app: AppHandle<R>, window: WebviewWindow<R>, id: String) {
    if window.label() == MENU_LABEL {
        hide_menu(&app);
        act(&app, &id, false);
    }
}

#[tauri::command]
pub fn tray_menu_size<R: Runtime>(app: AppHandle<R>, window: WebviewWindow<R>, width: u32, height: u32) {
    if window.label() == MENU_LABEL {
        set_menu_size(&app, width, height);
    }
}

#[tauri::command]
pub fn tray_menu_hide<R: Runtime>(app: AppHandle<R>, window: WebviewWindow<R>) {
    if window.label() == MENU_LABEL {
        hide_menu(&app);
    }
}

fn act<R: Runtime>(app: &AppHandle<R>, id: &str, native: bool) {
    quick::for_a_moment(app);
    if let Some(s) = shell(app) {
        s.act(app, id, native);
        // the Göster/Gizle label follows the window within a tick
        s.kick();
    }
}

// ------------------------------------------------------------------ the icon

/// The native menu (only when the web view menu could not be created): the same entries as the page's.
fn build<R: Runtime>(app: &AppHandle<R>, look: &Look) -> tauri::Result<Menu<R>> {
    let menu = Menu::new(app)?;
    for row in &look.rows {
        match row {
            Row::Sep => menu.append(&PredefinedMenuItem::separator(app)?)?,
            Row::Item { id, label, keys, enabled } => {
                menu.append(&MenuItem::with_id(app, *id, label, *enabled, (!keys.is_empty()).then_some(keys.as_str()))?)?
            }
            Row::Theme => {
                let sub = Submenu::with_id(app, "theme", t("Tema", "Theme"), true)?;
                for (id, mode) in THEMES {
                    let text = match mode {
                        "dark" => t("Koyu", "Dark"),
                        "light" => t("Açık", "Light"),
                        _ => t("Sistem", "System"),
                    };
                    sub.append(&CheckMenuItem::with_id(app, id, text, true, look.theme == mode, None::<&str>)?)?;
                }
                menu.append(&sub)?;
            }
        }
    }
    Ok(menu)
}

/// The smallest icon at least `want` px (the biggest when none is).
fn pick(icons: &'static Icons, want: i32) -> Option<&'static [u8]> {
    icons.iter().find(|(size, _)| *size >= want).or(icons.last()).map(|(_, png)| *png)
}

fn icon(icons: &'static Icons) -> Option<Image<'static>> {
    // SAFETY: plain query.
    let want = unsafe { GetSystemMetrics(SM_CXSMICON) };
    Image::from_bytes(pick(icons, want)?).ok()
}

/// The icon was clicked, or the pointer moves over it.
fn used<R: Runtime>(app: &AppHandle<R>, e: taskbar::Event) {
    let custom = MENU.custom.load(Ordering::Relaxed);
    let waited = e.when.elapsed();
    match e.mouse {
        Mouse::Over if custom => return warm_up(app),
        Mouse::Left => {
            quick::for_a_moment(app);
            if let Some(s) = shell(app) {
                s.show(app);
            }
        }
        Mouse::Right if custom => {
            quick::for_a_moment(app);
            if let Some(at) = e.at.or(taskbar::last_place().map(taskbar::middle)) {
                show_menu(app, at);
            }
        }
        // (the native menu, when there is one, is opened by tray-icon)
        _ => return,
    }
    let all = e.when.elapsed();
    if all >= LATE
        && let Some(s) = shell(app)
    {
        let what = if e.mouse == Mouse::Left { "window" } else { "menu" };
        let text = format!("the {what} came {} ms after the click: waited {}, shown {}", all.as_millis(), waited.as_millis(), (all - waited).as_millis());
        app_kit::log::tagged(s.dir(), "tray", &text);
    }
}

/// Makes the icon; the menu's window was made before (`make_menu_from`) or is made when the pointer comes near.
pub fn create<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let look = shell(app).map(|s| current(app, &*s));
    let mut b = TrayIconBuilder::with_id("main")
        .tooltip(look.as_ref().map_or(app_kit::app().name, |l| l.tooltip.as_str()))
        .show_menu_on_left_click(false)
        // (`taskbar` takes the clicks first; these come only should tray-icon ever send them another way, and for the
        // right button when the native menu is attached)
        .on_tray_icon_event(|tray, e| {
            let (mouse, at) = match e {
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, position, .. } => (Mouse::Left, position),
                TrayIconEvent::Click { button: MouseButton::Right, button_state: MouseButtonState::Up, position, .. } => (Mouse::Right, position),
                TrayIconEvent::Enter { position, .. } | TrayIconEvent::Move { position, .. } => (Mouse::Over, position),
                _ => return,
            };
            used(tray.app_handle(), taskbar::Event { mouse, when: Instant::now(), at: Some((at.x, at.y)) });
        })
        .on_menu_event(|app, e| act(app, e.id().as_ref(), true));
    let mut picture = Default::default();
    if let Some(i) = look.as_ref().and_then(|l| icon(l.icons)).or_else(|| app.default_window_icon().cloned()) {
        picture = (i.rgba().to_vec(), i.width());
        b = b.icon(i);
    }
    let mut text = app_kit::app().name.to_owned();
    if let Some(l) = look {
        text.clone_from(&l.tooltip);
        *lock(&MENU.tooltip) = l.tooltip;
        MENU.icons.store(l.icons.as_ptr() as usize, Ordering::Relaxed);
    }
    let tray = b.build(app)?;
    taskbar::take_over(app, &tray, picture, &text, used)?;
    if !MENU.custom.load(Ordering::Relaxed) {
        update(app);
    }
    Ok(())
}

/// Something the icon or the menu shows may have changed: the tooltip and the picture follow, and so does the menu
/// (the page hears about it even while hidden, so its size is right before it is shown; the native menu is rebuilt,
/// cheap and only on changes). Only the main thread does it: another one that waited for that with one of the locks below
/// in its hand could freeze the app.
pub fn update<R: Runtime>(app: &AppHandle<R>) {
    let Some(s) = shell(app) else { return };
    let look = current(app, &*s);
    let a = app.clone();
    let _ = app.run_on_main_thread(move || show_look(&a, look));
}

fn show_look<R: Runtime>(app: &AppHandle<R>, look: Look) {
    let Some(tray) = app.tray_by_id("main") else { return };
    if MENU.icons.swap(look.icons.as_ptr() as usize, Ordering::Relaxed) != look.icons.as_ptr() as usize
        && let Some(i) = icon(look.icons)
    {
        taskbar::picture(i.rgba().to_vec(), i.width());
    }
    {
        let mut said = lock(&MENU.tooltip);
        if *said != look.tooltip {
            taskbar::tip(&look.tooltip);
            said.clone_from(&look.tooltip);
        }
    }
    let mut pushed = lock(&MENU.pushed);
    if pushed.as_ref() == Some(&look.state) {
        return;
    }
    if MENU.custom.load(Ordering::Relaxed) {
        let _ = app.emit_to(MENU_LABEL, &app_kit::app().event("menu-state"), &look.state);
    } else if let Ok(menu) = build(app, &look) {
        let _ = tray.set_menu(Some(menu));
    }
    *pushed = Some(look.state);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_top_of_the_menu_follows_the_window_and_the_offer() {
        let ids = |rows: Vec<Row>| rows.iter().map(Row::id).collect::<Vec<_>>();
        assert_eq!(ids(first_rows(None, false)), ["show"]);
        assert_eq!(ids(first_rows(Some("2.0.1"), true)), ["update", "--", "hide"]);
        let Row::Item { label, .. } = &first_rows(Some("2.0.1"), true)[0] else { panic!() };
        assert!(["Güncelle · v2.0.1", "Update · v2.0.1"].contains(&label.as_str()));
    }

    #[test]
    fn only_the_three_themes_are_menu_choices() {
        assert_eq!(theme_from_menu_id("theme:dark"), Some("dark"));
        assert_eq!(theme_from_menu_id("theme:system"), Some("system"));
        assert_eq!(theme_from_menu_id("theme:blue"), None);
        assert_eq!(theme_from_menu_id("quit"), None);
    }

    #[test]
    fn windows_gets_the_icon_it_draws_or_the_next_bigger_one() {
        const ICONS: &Icons = &[(16, b"16"), (20, b"20"), (48, b"48")];
        for (want, got) in [(16, b"16"), (18, b"20"), (20, b"20"), (24, b"48"), (64, b"48")] {
            assert_eq!(pick(ICONS, want), Some(&got[..]));
        }
        assert_eq!(pick(&[], 16), None);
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
