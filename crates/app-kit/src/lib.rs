//! What the desktop apps share and nobody should have to fix five times: the self-update (`updater`, `updatestate`),
//! the unattended install (`tektik`), the command line's JSON lines (`cli_io`), the announcement line
//! (`remote_notice`), the start with Windows (`autostart`), its file dialogs (`dialogs`), its log
//! (`log`), where its libraries come from (`libraries`) and the languages (`lang`). The parts that need Tauri are in the crate next door, app-shell.
//!
//! An app says who it is once, at the top of its crate:
//!
//! ```ignore
//! app_kit::app! {
//!     name: "SampleApp",
//!     version: env!("CARGO_PKG_VERSION"),
//!     identifier: "com.sampleapp.app",
//!     shortcut_id: "SampleApp.App",
//!     env: "SAMPLEAPP",
//!     events: "sa",
//!     language: || app_kit::lang::setting_in(&config_file(), &["language"]),
//! }
//! ```
//!
//! That is a function the linker looks for, so an app that forgets it does not build, and nothing here has to be
//! started first (tests included).
use std::ffi::OsString;
use std::path::Path;

pub mod autostart;
pub mod cli_io;
pub mod dialogs;
pub mod lang;
pub mod libraries;
pub mod log;
pub mod procs;
pub mod remote_notice;
pub mod tektik;
pub mod updater;
pub mod updatestate;

pub struct App {
    /// The name on the update server, of the exe, the shortcuts and the folders ("SampleApp").
    pub name: &'static str,
    /// The name people see where it is another one: the shortcuts, Settings > Apps, the installer's messages. An app that
    /// was renamed keeps `name` (its folders, its exe and its place on the update server); not said = `name`.
    pub title: &'static str,
    pub version: &'static str,
    /// tauri.conf.json `identifier`.
    pub identifier: &'static str,
    /// The app's folder in %LOCALAPPDATA% where the previous version waits after an update; not said = `name`.
    pub folder: &'static str,
    /// The id the shortcuts carry: the AppUserModelID the app sets for itself, or a pinned icon stops merging with
    /// the window.
    pub shortcut_id: &'static str,
    /// The start of the app's environment variables ("SAMPLEAPP" for `SAMPLEAPP_HOME`).
    pub env: &'static str,
    /// The start of its events' names ("sa" for `sa://update`): the page listens for them.
    pub events: &'static str,
    /// The language setting as it is on disk ("auto", "tr", "en"), read without changing anything: the unattended
    /// install asks before the app has started.
    pub language: fn() -> String,
    /// The installed copy in this folder is being removed: what else the app has put into the system goes too.
    pub removed: fn(&Path),
    /// Something to add to "remove it from this computer?" (what stays, and how it goes too).
    pub removal_note: fn(turkish: bool) -> String,
}

impl App {
    /// What an app does not say about itself.
    pub const UNSAID: App = App {
        name: "",
        title: "",
        version: "",
        identifier: "",
        folder: "",
        shortcut_id: "",
        env: "",
        events: "",
        language: String::new,
        removed: |_| {},
        removal_note: |_| String::new(),
    };

    /// The name to show.
    pub fn shown(&self) -> &'static str {
        if self.title.is_empty() { self.name } else { self.title }
    }

    /// `SAMPLEAPP_<what>` of this process, if it says anything.
    pub fn env(&self, what: &str) -> Option<OsString> {
        std::env::var_os(format!("{}_{what}", self.env)).filter(|v| !v.is_empty())
    }

    /// The name of one of its events: `sa://<what>`.
    pub fn event(&self, what: &str) -> String {
        format!("{}://{what}", self.events)
    }
}

unsafe extern "Rust" {
    safe fn app_kit_app() -> &'static App;
}

/// The app this process is.
pub fn app() -> &'static App {
    app_kit_app()
}

/// Says who the app is (see the top of this file; `removed` and `removal_note` only where there is something to say).
#[macro_export]
macro_rules! app {
    ($($body:tt)*) => {
        #[unsafe(no_mangle)]
        fn app_kit_app() -> &'static $crate::App {
            static APP: $crate::App = $crate::App { $($body)* ..$crate::App::UNSAID };
            &APP
        }
    };
}

#[cfg(test)]
mod sample {
    crate::app! {
        name: "SampleApp",
        version: "2.0.0",
        identifier: "com.sampleapp.app",
        shortcut_id: "SampleApp.App",
        env: "SAMPLEAPP",
        events: "sa",
        language: || "tr".into(),
    }
}
