//! The desktop notice: a card at the bottom right, above the taskbar, for what happens while the main window is not on
//! screen. A web view window of its own (`toast`, src/routes/toast/+page.svelte, the app's own look), made only when
//! there is something to say and destroyed when it goes, so it costs nothing in between. It never takes the focus.
//! While the main window is open, that one shows the same things instead (the app's `notify`).
//!
//! The same message within a few seconds is not shown twice (1.x's rule).
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Runtime};

/// The window (tauri.conf.json, `"create": false`).
pub const TOAST_LABEL: &str = "toast";
/// Logical size, the transparent frame for the shadow included. Same numbers as the page's.
const TOAST_W: f64 = 384.0;
const TOAST_H: f64 = 120.0;
/// Distance from the work area's corner (logical px).
const TOAST_GAP: f64 = 4.0;
/// The same text again within this long is not shown again.
const REPEAT_GAP: Duration = Duration::from_secs(4);

/// One message: a key of the UI's dictionary and its argument (the page translates, so the text follows the
/// language). `kind`: "success", "error", "warn" or "info" (the coloured strip). `action`: what its button does,
/// "" = no button, "update" = open the update, "show" = open the window. `ms`: how long it stays (the page pauses the
/// timer while the pointer is on it).
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Toast {
    pub seq: u64,
    pub kind: &'static str,
    pub key: String,
    pub arg: String,
    pub action: &'static str,
    /// What "folder" shows in Explorer ("" = the download folder).
    pub path: String,
    pub ms: u32,
}

/// How long a message stays: 3 s, 5 s with a button, 6 s for an error (1.x: 3 s / 5 s with an action).
pub fn duration_ms(kind: &str, action: &str) -> u32 {
    if !action.is_empty() {
        5000
    } else if kind == "error" {
        6000
    } else {
        3000
    }
}

/// The notices of this run. Kept in `AppState`.
pub struct Toasts {
    current: Mutex<Option<Toast>>,
    seq: AtomicU64,
    last: Mutex<Option<(String, Instant)>>,
}

impl Default for Toasts {
    fn default() -> Self {
        Self::new()
    }
}

impl Toasts {
    pub fn new() -> Self {
        Self { current: Mutex::new(None), seq: AtomicU64::new(0), last: Mutex::new(None) }
    }

    /// A new message, or None when the same one was just shown.
    pub fn make(&self, kind: &'static str, key: &str, arg: &str, action: &'static str, now: Instant) -> Option<Toast> {
        let same = format!("{kind}\u{1}{key}\u{1}{arg}");
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref().is_some_and(|(k, at)| *k == same && now.saturating_duration_since(*at) < REPEAT_GAP) {
            return None;
        }
        *last = Some((same, now));
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        Some(Toast { seq, kind, key: key.into(), arg: arg.into(), action, path: String::new(), ms: duration_ms(kind, action) })
    }

    /// What the notice window shows (it asks when it loads).
    pub fn current(&self) -> Option<Toast> {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn clear(&self) {
        self.set(None);
    }

    pub fn set(&self, t: Option<Toast>) {
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = t;
    }
}

/// Makes the notice window, or tells the open one what to show now (it hears `toast`; a new one asks when it loads).
pub fn show<R: Runtime>(app: &AppHandle<R>, view: &serde_json::Value) {
    if let Some(w) = app.get_webview_window(TOAST_LABEL) {
        let _ = app.emit_to(TOAST_LABEL, &app_kit::app().event("toast"), view);
        show_quietly(&w);
        return;
    }
    let Some(cfg) = app.config().app.windows.iter().find(|w| w.label == TOAST_LABEL).cloned() else { return };
    let (app1, app2) = (app.clone(), app.clone());
    // Windows are made on the main thread, but never inside one of its events, and this may be called from one (the
    // main window's closing says "it goes on in the tray"): a web view made there waits for the event loop, which
    // waits for it, and the app stands still. So another thread asks, and the loop makes it when it is free.
    std::thread::spawn(move || {
        let _ = app1.run_on_main_thread(move || {
            if app2.get_webview_window(TOAST_LABEL).is_some() {
                return;
            }
            let Ok(w) = tauri::WebviewWindowBuilder::from_config(&app2, &cfg).and_then(|b| b.build()) else { return };
            place(&w, TOAST_H);
            show_quietly(&w);
        });
    });
}

/// Bottom right of the main screen's work area, `height` logical px high (never higher than the screen).
fn place<R: Runtime>(w: &tauri::WebviewWindow<R>, height: f64) {
    let Some(mon) = w.app_handle().primary_monitor().ok().flatten() else { return };
    let scale = mon.scale_factor();
    let wa = mon.work_area();
    let (w_px, h_px) = ((TOAST_W * scale).round(), (height * scale).round().min(wa.size.height as f64));
    let x = wa.position.x as f64 + wa.size.width as f64 - w_px - TOAST_GAP * scale;
    let y = wa.position.y as f64 + wa.size.height as f64 - h_px - TOAST_GAP * scale;
    let _ = w.set_size(PhysicalSize::new(w_px as u32, h_px as u32));
    let _ = w.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
}

/// The page measured its cards (logical px, the shadow frame included): the window grows upwards.
pub fn set_height<R: Runtime>(app: &AppHandle<R>, height: u32) {
    if let Some(w) = app.get_webview_window(TOAST_LABEL) {
        place(&w, f64::from(height.clamp(60, 1200)));
    }
}

/// Shown without taking the focus from what the user is doing (SW_SHOWNOACTIVATE; `show()` would activate it).
fn show_quietly<R: Runtime>(w: &tauri::WebviewWindow<R>) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNOACTIVATE, ShowWindow};
    match w.hwnd() {
        // SAFETY: the window's own handle.
        Ok(h) => unsafe {
            let _ = ShowWindow(windows::Win32::Foundation::HWND(h.0 as _), SW_SHOWNOACTIVATE);
        },
        Err(_) => {
            let _ = w.show();
        }
    }
}

/// Nothing left to say: the window and its web view are destroyed.
pub fn hide<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window(TOAST_LABEL) {
        let _ = w.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (It froze the whole app once: the notice made while the main window was closing.)
    #[test]
    fn the_window_is_never_made_inside_an_event_of_the_loop() {
        let src = include_str!("toast.rs");
        // (only the function itself: this test's own words must not answer for it)
        let show = &src[src.find("\npub fn show<R: Runtime>(").expect("show")..];
        let show = &show[..show.find("\n}\n").expect("its end")];
        assert!(show.find("thread::spawn").expect("a thread asks") < show.find("run_on_main_thread").expect("the loop makes it"));
    }

    #[test]
    fn the_same_message_is_not_shown_twice_in_a_row() {
        let t = Toasts::new();
        let now = Instant::now();
        let a = t.make("info", "received", "rapor.pdf", "", now).unwrap();
        assert_eq!((a.seq, a.ms), (1, 3000));
        assert!(t.make("info", "received", "rapor.pdf", "", now + Duration::from_secs(1)).is_none());
        // another text, or the same one a while later, is shown
        assert_eq!(t.make("error", "launch_not_found", "x.exe", "", now + Duration::from_secs(1)).unwrap().seq, 2);
        assert!(t.make("error", "launch_not_found", "x.exe", "", now + Duration::from_secs(6)).is_some());
    }

    #[test]
    fn durations_follow_the_kind_and_the_button() {
        assert_eq!(duration_ms("info", ""), 3000);
        assert_eq!(duration_ms("success", "update"), 5000);
        assert_eq!(duration_ms("error", ""), 6000);
    }
}
