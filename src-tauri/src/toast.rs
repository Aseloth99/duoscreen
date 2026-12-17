//! "Dosya Aktarımı"'s small notice: "3 dosya geldi — Klasörü Aç" at the bottom right, above the taskbar. A web view
//! window of its own (`toast`, `src/routes/toast/+page.svelte`, the app's own look and theme), made only when there is
//! something to say and destroyed when it goes (8 s, its X, or "Klasörü Aç"), so it costs nothing in between. It never
//! takes the focus. Nothing received is opened: the button opens the folder in Explorer.
use std::sync::Arc;

use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize};

use crate::AppState;

/// The window (tauri.conf.json, `"create": false`).
pub const TOAST_LABEL: &str = "toast";
/// The notice shown again with a new outcome while it is still open (payload: none; the page reads the state).
pub const TOAST_EVENT: &str = "duo://toast";
/// Logical size, the transparent frame for the shadow included. Same numbers as the page's.
const TOAST_W: f64 = 384.0;
const TOAST_H: f64 = 120.0;
/// Distance from the work area's corner (logical px).
const TOAST_GAP: f64 = 4.0;

/// Whether an outcome (the state's `files.last`) gets a notice. Files that came in always do (the user may not be
/// looking at DuoScreen at all); a send of this PC's only when the window that started it is not open, and never on a
/// receiver whose full-screen picture is showing (the picture's own overlay already said it).
pub fn wanted(state: &Value, window_visible: bool) -> bool {
    let last = &state["files"]["last"];
    if last.is_null() {
        return false;
    }
    if last["incoming"].as_bool().unwrap_or(false) {
        return true;
    }
    let picture_up = state["settings"]["role"] == "receiver"
        && matches!(state["session"]["phase"].as_str(), Some("streaming"))
        && !state["session"]["streamHidden"].as_bool().unwrap_or(false);
    !window_visible && !picture_up
}

/// The sequence number of the state's last outcome (0 = none yet).
pub fn seq(state: &Value) -> u64 {
    state["files"]["last"]["seq"].as_u64().unwrap_or(0)
}

/// Shows the notice for the state's last outcome (makes the window, or tells the open one to read it again).
pub fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(TOAST_LABEL) {
        let _ = app.emit_to(TOAST_LABEL, TOAST_EVENT, ());
        show_quietly(&w);
        return;
    }
    let Some(cfg) = app.config().app.windows.iter().find(|w| w.label == TOAST_LABEL).cloned() else { return };
    let app2 = app.clone();
    // windows are made on the main thread
    let _ = app.run_on_main_thread(move || {
        let Ok(w) = tauri::WebviewWindowBuilder::from_config(&app2, &cfg).and_then(|b| b.build()) else { return };
        if let Some(mon) = app2.primary_monitor().ok().flatten() {
            let scale = mon.scale_factor();
            let wa = mon.work_area();
            let (w_px, h_px) = ((TOAST_W * scale).round(), (TOAST_H * scale).round());
            let x = wa.position.x as f64 + wa.size.width as f64 - w_px - TOAST_GAP * scale;
            let y = wa.position.y as f64 + wa.size.height as f64 - h_px - TOAST_GAP * scale;
            let _ = w.set_size(PhysicalSize::new(w_px as u32, h_px as u32));
            let _ = w.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
        }
        show_quietly(&w);
    });
}

/// Shown without taking the focus from what the user is doing (SW_SHOWNOACTIVATE; `show()` would activate it).
fn show_quietly(w: &tauri::WebviewWindow) {
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNOACTIVATE};
    match w.hwnd() {
        Ok(h) => unsafe {
            let _ = ShowWindow(windows::Win32::Foundation::HWND(h.0 as _), SW_SHOWNOACTIVATE);
        },
        Err(_) => {
            let _ = w.show();
        }
    }
}

/// The notice goes (its timer ran out, its X, or "Klasörü Aç"): the window and its web view are destroyed.
pub fn hide(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(TOAST_LABEL) {
        let _ = w.destroy();
    }
}

/// "Sunum Modu": a session runs with presentation mode on, so DuoScreen's notices wait (`presentation.active`).
pub fn presenting(state: &Value) -> bool {
    state["presentation"]["active"].as_bool().unwrap_or(false)
}

/// Every 100 ms from the emitter (with the state it just read): a new outcome shows the notice when it is wanted;
/// while presenting it waits and comes when the session ends (if it is still the newest).
pub fn tick(app: &AppHandle, state: &Arc<AppState>, st: &Value, window_visible: bool) {
    let s = seq(st);
    let before = state.toast_seq.swap(s, std::sync::atomic::Ordering::Relaxed);
    let Ok(mut gate) = state.toast_gate.lock() else { return };
    if decide(&mut gate, s, before, presenting(st), wanted(st, window_visible)) {
        show(app);
    }
}

/// Whether to show the notice now: a new outcome (`seq` past `before`) that is wanted shows at once or waits in
/// `gate`; a waiting one shows once presenting is over and it is still the newest (and still wanted).
pub fn decide(gate: &mut duo_engine::presentation::ToastGate, seq: u64, before: u64, presenting: bool, wanted: bool) -> bool {
    if seq > before && before != u64::MAX {
        return wanted && gate.offer(seq, presenting);
    }
    gate.release(presenting, seq) && wanted
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn st(role: &str, phase: &str, hidden: bool, last: Value) -> Value {
        json!({ "settings": { "role": role }, "session": { "phase": phase, "streamHidden": hidden }, "files": { "last": last } })
    }

    #[test]
    fn files_that_came_in_always_get_a_notice_a_send_only_when_nobody_sees_it_otherwise() {
        let came = json!({ "incoming": true, "ok": true, "seq": 3 });
        let went = json!({ "incoming": false, "ok": true, "seq": 4 });
        // files from the other computer: always, window open or not, picture up or not
        assert!(wanted(&st("sender", "streaming", false, came.clone()), true));
        assert!(wanted(&st("receiver", "streaming", false, came.clone()), false));
        // this PC's send: the window shows it when open
        assert!(!wanted(&st("sender", "streaming", false, went.clone()), true));
        assert!(wanted(&st("sender", "streaming", false, went.clone()), false), "sent from the tray, window closed");
        // a receiver with its picture up: the overlay said it
        assert!(!wanted(&st("receiver", "streaming", false, went.clone()), false));
        assert!(wanted(&st("receiver", "streaming", true, went.clone()), false), "picture closed with Esc");
        assert!(!wanted(&st("sender", "idle", false, Value::Null), false), "nothing happened");
        assert_eq!(seq(&st("sender", "idle", false, went)), 4);
        assert_eq!(seq(&json!({})), 0);
    }

    #[test]
    fn while_presenting_the_notice_waits_for_the_end_of_the_session() {
        let mut g = duo_engine::presentation::ToastGate::default();
        // the first look at the state never shows an old outcome
        assert!(!decide(&mut g, 3, u64::MAX, false, true));
        // a new outcome, no presentation: at once
        assert!(decide(&mut g, 4, 3, false, true));
        // presenting: it waits ...
        assert!(!decide(&mut g, 5, 4, true, true));
        assert!(!decide(&mut g, 5, 5, true, true));
        // ... and comes once the session is over, once
        assert!(decide(&mut g, 5, 5, false, true));
        assert!(!decide(&mut g, 5, 5, false, true));
        // an outcome nobody wants a notice for never shows, waiting or not
        assert!(!decide(&mut g, 6, 5, true, false));
        assert!(!decide(&mut g, 6, 6, false, false));
        assert!(presenting(&json!({ "presentation": { "active": true } })));
        assert!(!presenting(&json!({})));
    }
}
