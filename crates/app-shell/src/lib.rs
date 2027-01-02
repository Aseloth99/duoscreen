//! The Tauri side of what the desktop apps share: the tray icon and its menu window (`tray`), the main window's own
//! buttons and the way it hides (`window`), the notice at the bottom right (`toast`), the update that offers and
//! installs itself (`update`), what keeps the windows see-through (`clear`)
//! and their pages drawn (`redraw`) when Windows starts its own drawing anew, where the main
//! window is taken hold of to change its size (`grip`), what lets nothing wait for the taskbar
//! (`taskbar`) or behind busier programs (`quick`) and what happens right at the start and the end of the process (`start`).
//!
//! The app's state answers the questions of `Shell` and is managed twice: as itself, and as `Arc<dyn Shell>`.
use std::path::Path;
use std::sync::Arc;

use app_kit::updater;
use app_kit::updatestate::Moment;
use tauri::{AppHandle, Manager, Runtime, WebviewWindow, Wry};

pub mod clear;
pub mod grip;
pub mod quick;
pub mod redraw;
pub mod start;
pub mod taskbar;
pub mod toast;
pub mod tray;
pub mod update;
pub mod window;

pub trait Shell<R: Runtime = Wry>: Send + Sync + 'static {
    /// The folder of the log and of the time of the last update check.
    fn dir(&self) -> &Path;
    fn updates(&self) -> &update::Updates;
    /// The app is on its way out.
    fn quitting(&self) -> bool;
    /// "auto_update_check", "auto_update_install"
    fn flag(&self, setting: &str) -> bool;
    /// May an update go in now? `window`: the app's window is on screen.
    fn moment(&self, window: bool) -> Moment;
    /// Ends the app in order.
    fn quit(&self, app: &AppHandle<R>);

    // The next three belong to `tray`: an app with its own tray leaves them alone.

    /// The menu and the icon as they should be now.
    fn look(&self, _window_visible: bool) -> tray::Look {
        tray::Look::default()
    }
    /// An entry of the tray's menu was chosen. `native`: from the native menu, whose Göster/Gizle label may be older
    /// than the window's state (it is built ahead), so there it toggles.
    fn act(&self, _app: &AppHandle<R>, _id: &str, _native: bool) {}
    /// Something the emitter compares may have changed without the state's version changing (the window was shown).
    fn kick(&self) {}

    /// The app itself wants its process above the ordinary programs now: `quick` leaves it there.
    fn stays_ahead(&self) -> bool {
        false
    }

    fn window_visible(&self, app: &AppHandle<R>) -> bool {
        window::visible(app)
    }
    /// A single click on the tray icon.
    fn show(&self, app: &AppHandle<R>) {
        window::show(app);
    }
    /// The first time in this run that the X hid the window: where the app went.
    fn went_to_tray(&self, _app: &AppHandle<R>) {}
    /// Makes the menu's window if that is left until somebody needs it (None: it was made at the start).
    fn make_menu(&self, _app: &AppHandle<R>) -> Option<tauri::Result<WebviewWindow<R>>> {
        None
    }

    /// The server answered (an offer or none, and perhaps an announcement).
    fn update_answered(&self, app: &AppHandle<R>);
    /// The update's state may have changed; apps whose emitter compares it need nothing here.
    fn update_moved(&self) {}
    /// The new version is ready but waits for the window to close.
    fn update_waits(&self, _version: &str) {}
    /// Puts the new exe in place and starts it. A hidden window comes back hidden, an open one open.
    fn install(&self, app: &AppHandle<R>, pkg: &updater::Downloaded) -> Result<(), updater::UpdErr> {
        updater::install_and_relaunch(pkg, app_kit::app().version, !self.window_visible(app))
    }
}

/// The app's state, once it is managed.
pub fn shell<R: Runtime>(app: &AppHandle<R>) -> Option<Arc<dyn Shell<R>>> {
    app.try_state::<Arc<dyn Shell<R>>>().map(|s| s.inner().clone())
}

/// The state is there from now on, as itself and as what this crate asks.
pub fn manage<R: Runtime, S: Shell<R>>(app: &AppHandle<R>, state: &Arc<S>) {
    app.manage(state.clone());
    app.manage::<Arc<dyn Shell<R>>>(state.clone());
}

#[cfg(test)]
mod sample;
