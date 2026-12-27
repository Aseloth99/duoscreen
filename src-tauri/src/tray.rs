//! What DuoScreen's tray icon and its menu show; the icon, the menu's window and the native fallback are app-shell's
//! (`tray` there). The entries: "Güncelle · vX" when an update is on offer, Göster/Gizle, Ayarlar, the role's main action (sender:
//! start/stop sharing; receiver: open the picture again), the display mode, files, Tema and Çıkış.
use app_kit::lang::t;
use app_shell::tray::{Look, Row, first_rows};
use serde::Serialize;
use serde_json::Value;

/// The shortcut of the session entry, as the page writes it too.
pub const HOTKEY: &str = "Ctrl+Alt+D";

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
    /// Sender with a virtual display driver: what is shared now, "extend" or "mirror" (the entry switches to the
    /// other one); "" = no switch (a receiver, or no driver: only mirroring is possible).
    pub display_mode: String,
    /// The version of the update on offer.
    pub offer: Option<String>,
    /// The settings the page dresses itself in: "system" / "dark" / "light", "neumorphic" / "glass", "auto" / "tr" / "en".
    pub theme: String,
    pub style: String,
    /// "Renk", by its name in prefs.ts (the page shows an unknown one as its default).
    pub accent: String,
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
    let driver = matches!(state["virtualDisplay"]["state"].as_str(), Some("on") | Some("off"));
    let display_mode = if role == "sender" && driver { pick(&state["displayMode"], &["extend", "mirror"], "") } else { String::new() };
    MenuState {
        display_mode,
        window_visible,
        sharing,
        stream_hidden,
        files,
        hotkey: state["hotkeyActive"].as_bool().unwrap_or(false),
        offer: offer.filter(|v| !v.is_empty()),
        theme: pick(&settings["theme"], &["system", "dark", "light"], "system"),
        style: pick(&settings["style"], &["glass"], "neumorphic"),
        accent: settings["accent"].as_str().unwrap_or("teal").to_string(),
        lang: pick(&settings["lang"], &["tr", "en"], "auto"),
        role,
    }
}

/// The same entries, in the same order, as the page's (src/lib/traymenu.ts).
pub fn rows(ms: &MenuState) -> Vec<Row> {
    let mut rows = first_rows(ms.offer.as_deref(), ms.window_visible);
    // (before a role is chosen there is only the welcome screen)
    let chosen = ms.role != "none";
    if chosen {
        rows.push(Row::settings());
        rows.push(Row::Sep);
    }
    let keys = if ms.hotkey { HOTKEY } else { "" };
    match ms.role.as_str() {
        "sender" => {
            let share = if ms.sharing { t("Paylaşımı Durdur", "Stop Sharing") } else { t("Paylaşımı Başlat", "Start Sharing") };
            rows.push(Row::with_keys("share", share, keys));
            // "Genişlet" <-> "Yansıt" in one click (a running session starts again with the other one)
            if !ms.display_mode.is_empty() {
                let other = if ms.display_mode == "extend" { t("Ana Ekranı Yansıt", "Mirror the Main Screen") } else { t("Ekranı Genişlet", "Extend the Screen") };
                rows.push(Row::item("mode", other));
            }
        }
        // shown on the receiver like the native menu always did, usable once the picture was closed with Esc
        "receiver" => rows.push(Row::with_keys("stream", t("Görüntüyü Yeniden Aç", "Open the Picture Again"), keys).usable(ms.stream_hidden)),
        _ => {}
    }
    // a tray icon is no drop target: files to the other computer are chosen here (or dropped on the window)
    if ms.files {
        rows.push(Row::item("files", t("Dosya Gönder…", "Send Files…")));
    }
    if chosen {
        rows.push(Row::Sep);
    }
    rows.push(Row::Theme);
    rows.push(Row::Sep);
    rows.push(Row::quit());
    rows
}

/// The icon (the app's own) and the menu for the engine's state (`Service::state`).
pub fn look(state: &Value, window_visible: bool, offer: Option<String>) -> Look {
    let ms = menu_state(state, window_visible, offer);
    let peer = state["session"]["peerName"].as_str().unwrap_or("");
    let tooltip = match state["session"]["phase"].as_str() {
        Some("streaming") if !peer.is_empty() => format!("DuoScreen — {peer}"),
        _ => "DuoScreen".into(),
    };
    Look { rows: rows(&ms), theme: ms.theme.clone(), tooltip, icons: &[], state: serde_json::json!(ms) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_sender_with_a_driver_gets_the_extend_mirror_switch() {
        let st = |role: &str, vd: &str, mode: &str| json!({ "settings": { "role": role }, "virtualDisplay": { "state": vd }, "displayMode": mode });
        let ids = |v: &Value| -> Vec<&'static str> {
            rows(&menu_state(v, true, None)).iter().filter_map(|r| if let Row::Item { id, .. } = r { Some(*id) } else { None }).collect()
        };
        assert_eq!(ids(&st("sender", "on", "extend")), ["hide", "settings", "share", "mode", "quit"]);
        assert_eq!(menu_state(&st("sender", "off", "mirror"), true, None).display_mode, "mirror");
        // no driver: only mirroring, nothing to switch; a receiver never has it
        assert!(!ids(&st("sender", "none", "mirror")).contains(&"mode"));
        assert!(!ids(&st("receiver", "on", "extend")).contains(&"mode"));
        assert_eq!(menu_state(&st("sender", "on", "auto"), true, None).display_mode, "", "only an effective mode");
        let ms = menu_state(&st("sender", "on", "extend"), true, None);
        assert!(["Ana Ekranı Yansıt", "Mirror the Main Screen"].contains(&label("mode", &ms).as_str()));
        let ms = menu_state(&st("sender", "on", "mirror"), true, None);
        assert!(["Ekranı Genişlet", "Extend the Screen"].contains(&label("mode", &ms).as_str()));
    }

    fn label(id: &str, ms: &MenuState) -> String {
        rows(ms).into_iter().find_map(|r| match r {
            Row::Item { id: i, label, .. } if i == id => Some(label),
            _ => None,
        }).unwrap_or_default()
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
                Row::Item { id, enabled, keys, .. } => format!("{id}{}{}", if enabled { "" } else { "(off)" }, if keys.is_empty() { "" } else { "+keys" }),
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
                // no "virtualDisplay" in this state: no driver, nothing to switch to
                display_mode: String::new(),
                offer: None,
                theme: "dark".into(),
                style: "glass".into(),
                accent: "teal".into(),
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
        assert_eq!(ids(&sender), ["hide", "settings", "--", "share+keys", "--", "theme", "--", "quit"]);
        let hidden_window = MenuState { window_visible: false, ..sender.clone() };
        assert_eq!(ids(&hidden_window)[0], "show");
        let offered = MenuState { offer: Some("1.2.0".into()), ..sender.clone() };
        assert_eq!(ids(&offered), ["update", "--", "hide", "settings", "--", "share+keys", "--", "theme", "--", "quit"]);
        let no_key = MenuState { hotkey: false, ..sender };
        assert_eq!(ids(&no_key)[3], "share", "no shortcut hint while Windows has not given it");
    }

    #[test]
    fn send_files_is_offered_while_a_session_moves_files() {
        let on = json!({ "session": { "files": true } });
        let tx = menu_state(&engine("sender", "streaming", on.clone()), true, None);
        assert!(tx.files);
        assert_eq!(ids(&tx), ["hide", "settings", "--", "share+keys", "files", "--", "theme", "--", "quit"]);
        let rx = menu_state(&engine("receiver", "paused", on.clone()), true, None);
        assert_eq!(ids(&rx), ["hide", "settings", "--", "stream(off)+keys", "files", "--", "theme", "--", "quit"], "also with the picture closed");
        // no session, or the other computer does not take files: not offered
        assert!(!menu_state(&engine("sender", "searching", on), true, None).files);
        assert!(!menu_state(&engine("sender", "streaming", json!({})), true, None).files);
        assert!(label("files", &tx).ends_with('…'));
    }

    #[test]
    fn the_receiver_entry_is_there_but_only_usable_after_esc() {
        let showing = menu_state(&engine("receiver", "streaming", json!({})), false, None);
        assert_eq!(ids(&showing), ["show", "settings", "--", "stream(off)+keys", "--", "theme", "--", "quit"]);
        let hidden = menu_state(&engine("receiver", "paused", json!({ "session": { "streamHidden": true } })), false, None);
        assert_eq!(ids(&hidden)[3], "stream+keys");
    }

    #[test]
    fn no_role_yet_means_no_session_entry() {
        let first = menu_state(&engine("none", "idle", json!({})), true, None);
        assert_eq!(ids(&first), ["hide", "theme", "--", "quit"]);
    }

    #[test]
    fn the_tooltip_names_the_other_computer_only_while_it_shows_the_picture() {
        let named = json!({ "session": { "peerName": "Salon" } });
        assert_eq!(look(&engine("sender", "streaming", named.clone()), true, None).tooltip, "DuoScreen — Salon");
        assert_eq!(look(&engine("sender", "paused", named), true, None).tooltip, "DuoScreen");
        assert_eq!(look(&engine("sender", "streaming", json!({})), true, None).tooltip, "DuoScreen");
    }
}
