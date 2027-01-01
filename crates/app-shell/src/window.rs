//! The main window: its own title bar's buttons, and hiding to the tray instead of closing.
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::utils::config::WindowConfig;
use tauri::{AppHandle, Emitter, Manager, Runtime, WebviewWindow, WebviewWindowBuilder, WindowEvent};

use crate::shell;

/// The main window's label (tauri.conf.json).
pub const MAIN: &str = "main";

/// Tells the window's WebView2 whether anyone can see it. Marked invisible, Chromium stops drawing the page: CSS
/// animations and requestAnimationFrame pause and the WebView2 GPU process idles; events and timers still run, so the
/// page is up to date when it comes back (a hidden page that keeps drawing burns a core).
pub fn set_webview_visible<R: Runtime>(window: &WebviewWindow<R>, visible: bool) {
    let _ = window.with_webview(move |wv| unsafe {
        let _ = wv.controller().SetIsVisible(visible);
    });
}

/// The builder of a window of tauri.conf.json, for every window of every app: without the browser's own keys. The page is
/// not a web page: F5 and Ctrl+R would load it again and forget what is being written, Ctrl+P would print it. Copy,
/// paste and the page's own shortcuts go on working. (A debug build keeps the keys. They are said to the builder: a
/// WebView2 that has begun its first page takes this setting only with the next one.)
fn builder<'a, R: Runtime>(app: &'a AppHandle<R>, cfg: &WindowConfig) -> tauri::Result<WebviewWindowBuilder<'a, R, AppHandle<R>>> {
    let b = WebviewWindowBuilder::from_config(app, cfg)?.browser_accelerator_keys(cfg!(debug_assertions));
    if cfg.label != MAIN {
        return Ok(b);
    }
    // (on a small or strongly magnified screen the window's own buttons would lie outside of it)
    let b = b.prevent_overflow();
    let Some((width, height)) = app.primary_monitor().ok().flatten().and_then(|m| {
        let room = m.work_area().size.to_logical::<f64>(m.scale_factor());
        smallest(cfg, room.width, room.height)
    }) else {
        return Ok(b);
    };
    Ok(b.min_inner_size(width, height))
}

/// The smallest size a window may have where there is less room than its own smallest size; none = its own is fine.
fn smallest(cfg: &WindowConfig, width: f64, height: f64) -> Option<(f64, f64)> {
    let (w, h) = (cfg.min_width?, cfg.min_height?);
    (width > 0.0 && height > 0.0 && (w > width || h > height)).then(|| (w.min(width), h.min(height)))
}

/// Makes a window of tauri.conf.json; a see-through one stays it (`clear`). That it gets no button on the taskbar is said
/// by `taskbar`: the window library would wait for the taskbar, here and whenever that one starts anew.
pub fn make<R: Runtime>(app: &AppHandle<R>, cfg: &WindowConfig) -> tauri::Result<WebviewWindow<R>> {
    let w = builder(app, cfg)?.skip_taskbar(false).build()?;
    if cfg.skip_taskbar {
        crate::taskbar::no_button(&w);
    }
    if cfg.transparent {
        crate::clear::keep_window(&w);
        if cfg.resizable && !cfg.decorations {
            crate::grip::keep_window(&w);
        }
    }
    Ok(w)
}

fn on_screen<R: Runtime>(w: &WebviewWindow<R>) -> bool {
    w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false)
}

/// The main window is on screen (not hidden, not minimised).
pub fn visible<R: Runtime>(app: &AppHandle<R>) -> bool {
    app.get_webview_window(MAIN).is_some_and(|w| on_screen(&w))
}

pub fn hide<R: Runtime>(window: &WebviewWindow<R>) {
    let _ = window.hide();
    set_webview_visible(window, false);
}

/// Shows the main window (restoring a minimised one, keeping it maximised if it was) and brings it to the front.
pub fn show<R: Runtime>(app: &AppHandle<R>) {
    crate::quick::for_a_moment(app);
    if let Some(w) = app.get_webview_window(MAIN) {
        set_webview_visible(&w, true);
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
    if let Some(s) = shell(app) {
        s.kick();
    }
}

pub fn toggle<R: Runtime>(app: &AppHandle<R>) {
    match app.get_webview_window(MAIN).filter(on_screen) {
        Some(w) => hide(&w),
        None => show(app),
    }
}

/// The tray's "Güncelle · vX": the window, on Settings > Updates. Nothing is installed by the click itself.
pub fn open_update<R: Runtime>(app: &AppHandle<R>) {
    show(app);
    let _ = app.emit(&app_kit::app().event("open-update"), ());
}

pub fn open_settings<R: Runtime>(app: &AppHandle<R>) {
    show(app);
    let _ = app.emit(&app_kit::app().event("open-settings"), ());
}

fn went_to_tray<R: Runtime>(app: &AppHandle<R>) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if let Some(s) = shell(app)
        && !SAID.swap(true, Ordering::Relaxed)
    {
        s.went_to_tray(app);
    }
}

/// The X (and Alt+F4) hides the window to the tray; "Çıkış" ends the app. A minimised window draws nothing.
pub fn stays_in_tray<R: Runtime>(w: &WebviewWindow<R>) {
    let w2 = w.clone();
    w.on_window_event(move |e| match e {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            hide(&w2);
            went_to_tray(w2.app_handle());
        }
        WindowEvent::Resized(_) => set_webview_visible(&w2, on_screen(&w2)),
        _ => {}
    });
}

// ------------------------------------------------------------------ the title bar's buttons

#[tauri::command]
pub fn window_minimize<R: Runtime>(window: WebviewWindow<R>) {
    let _ = window.minimize();
    set_webview_visible(&window, false);
}

#[tauri::command]
pub fn window_toggle_maximize<R: Runtime>(window: WebviewWindow<R>) {
    if window.is_maximized().unwrap_or(false) {
        let _ = window.unmaximize();
    } else {
        let _ = window.maximize();
    }
}

#[tauri::command]
pub fn window_hide<R: Runtime>(app: AppHandle<R>, window: WebviewWindow<R>) {
    hide(&window);
    if window.label() == MAIN {
        went_to_tray(&app);
    }
}

#[tauri::command]
pub fn window_start_drag<R: Runtime>(window: WebviewWindow<R>) {
    let _ = window.start_dragging();
}

#[tauri::command]
pub fn quit_app<R: Runtime>(app: AppHandle<R>) {
    match shell(&app) {
        Some(s) => s.quit(&app),
        None => app.exit(0),
    }
}

#[cfg(test)]
mod tests {
    use super::{WindowConfig, smallest};

    #[test]
    fn a_window_is_never_forced_to_be_larger_than_the_screen() {
        let cfg = WindowConfig { min_width: Some(900.0), min_height: Some(600.0), ..Default::default() };
        assert_eq!(smallest(&cfg, 1024.0, 720.0), None);
        assert_eq!(smallest(&cfg, 911.0, 485.0), Some((900.0, 485.0)), "1366 x 768 at 150 %");
        assert_eq!(smallest(&cfg, 800.0, 560.0), Some((800.0, 560.0)));
        assert_eq!(smallest(&cfg, 0.0, 0.0), None, "a screen that says nothing about itself");
        assert_eq!(smallest(&WindowConfig::default(), 100.0, 100.0), None);
    }
}
