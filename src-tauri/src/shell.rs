//! The app's answers to app-shell (the tray, the window, the update) and to the engine (the start with Windows).
use std::path::Path;
use std::sync::atomic::Ordering;

use app_kit::autostart;
use app_kit::updatestate::Moment;
use app_shell::{Shell, tray, update::Updates};
use duo_core::config::ThemeMode;
use duo_engine::status::Phase;
use tauri::{AppHandle, Manager};

use crate::AppState;

/// A session is running: sharing, showing the other PC's screen, connecting or pairing. An install would end it.
fn session_busy(phase: Phase, pairing_open: bool) -> bool {
    matches!(phase, Phase::Streaming | Phase::Paused | Phase::Connecting | Phase::Pairing) || pairing_open
}

fn theme(mode: &str) -> ThemeMode {
    match mode {
        "dark" => ThemeMode::Dark,
        "light" => ThemeMode::Light,
        _ => ThemeMode::System,
    }
}

impl Shell for AppState {
    fn dir(&self) -> &Path {
        &self.dir
    }

    fn updates(&self) -> &Updates {
        &self.update
    }

    fn quitting(&self) -> bool {
        self.quitting.load(Ordering::Relaxed)
    }

    fn flag(&self, setting: &str) -> bool {
        let s = self.svc.settings();
        match setting {
            "auto_update_check" => s.auto_check_updates,
            "auto_update_install" => s.auto_install_updates,
            _ => false,
        }
    }

    /// Never while a session runs.
    fn moment(&self, window: bool) -> Moment {
        let st = self.svc.status();
        // (also between two sessions of one: a setting changed and the picture waits for the new one)
        Moment { session: session_busy(st.session().phase, st.pairing().active) || self.svc.holds_picture(), window }
    }

    /// (A session that "Şimdi Kur" interrupted says goodbye to the other PC.)
    fn quit(&self, app: &AppHandle) {
        crate::quit(app);
    }

    fn stays_ahead(&self) -> bool {
        self.svc.stands_ahead()
    }

    fn look(&self, window_visible: bool) -> tray::Look {
        crate::tray::look(&self.svc.state(), window_visible, self.update.offer().map(|o| o.version))
    }

    fn act(&self, app: &AppHandle, id: &str, native: bool) {
        let svc = self.svc.clone();
        match id {
            "show" | "hide" if native => crate::window::toggle(app),
            "show" => crate::window::show(app),
            "hide" => {
                if let Some(w) = app.get_webview_window("main") {
                    crate::window::hide(&w);
                }
            }
            "settings" => crate::window::open_settings(app),
            "update" => crate::window::open_update(app),
            "quit" => crate::quit(app),
            "stream" => {
                svc.show_stream();
            }
            // what may wait on the engine does not hold the tray up
            "share" => in_the_background(move || {
                svc.toggle_sharing();
            }),
            "mode" => in_the_background(move || {
                svc.toggle_display_mode();
            }),
            "files" => in_the_background(move || {
                crate::pick_and_send(&svc, false, 0);
            }),
            other => {
                let Some(mode) = tray::theme_from_menu_id(other) else { return };
                in_the_background(move || {
                    let mut s = svc.settings();
                    s.theme = theme(mode);
                    svc.save_settings(s);
                });
            }
        }
    }

    fn kick(&self) {
        self.kick.fetch_add(1, Ordering::Relaxed);
    }

    fn update_answered(&self, _app: &AppHandle) {}
}

fn in_the_background(job: impl FnOnce() + Send + 'static) {
    std::thread::spawn(job);
}

/// "Açılışta Başlat" for the engine: always in the tray.
pub struct RunValue;

impl duo_engine::service::Autostart for RunValue {
    fn is_enabled(&self) -> bool {
        autostart::is_enabled()
    }

    fn set_enabled(&self, on: bool) -> Result<bool, String> {
        autostart::set_enabled(on, true)
    }
}

/// The installed copy goes: a virtual screen a crashed run left on goes off before the program does, or nothing would
/// ever turn it off again. (Another copy that still runs looks after its own.)
pub fn leave(_install_dir: &Path) {
    use std::sync::Arc;

    use duo_engine::extend::{Extend, FILE, Memo};
    use duo_media::vdisplay::{OfferedModesOnly, Win32Display};
    let dir = duo_core::config::app_dir();
    if Memo::load(&dir.join(FILE)).attached_by_app && !app_kit::tektik::instance_running() {
        Extend::new(Arc::new(Win32Display), Arc::new(OfferedModesOnly), &dir).recover();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn the_trays_themes_are_the_settings_own() {
        assert_eq!(["system", "dark", "light"].map(theme), [ThemeMode::System, ThemeMode::Dark, ThemeMode::Light]);
    }
}
