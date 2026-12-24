//! The start and the end of the process.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use app_kit::updater;
use windows::core::HSTRING;

/// When this process started (a clean exit after a while proves an updated version works).
static STARTED: OnceLock<Instant> = OnceLock::new();
/// The app is exiting to install an update: the exe on disk is already the NEW one, so this exit must not "confirm" it.
static EXITING_FOR_UPDATE: AtomicBool = AtomicBool::new(false);

/// The first thing in `run`, after the command line and the unattended install.
pub fn begin() {
    STARTED.get_or_init(Instant::now);
}

/// How long this process has been running.
pub fn up() -> Duration {
    STARTED.get().map(Instant::elapsed).unwrap_or_default()
}

pub fn exiting_for_update() -> bool {
    EXITING_FOR_UPDATE.load(Ordering::SeqCst)
}

pub(crate) fn set_exiting_for_update(yes: bool) {
    EXITING_FOR_UPDATE.store(yes, Ordering::SeqCst);
}

/// `--wait-pid <pid>`: the instance that started this one (an update, a restart) is given time to end first, or the
/// single instance would hand this start over to it.
pub fn wait_for_previous_instance() {
    let args: Vec<String> = std::env::args().collect();
    let Some(pid) = updater::arg_value(&args, "--wait-pid").and_then(|p| p.parse::<u32>().ok()) else {
        return;
    };
    // SAFETY: a handle we open and close here.
    unsafe {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, 15_000);
            let _ = CloseHandle(h);
        }
    }
}

/// The taskbar puts the window under the same button as its (pinned) shortcut.
pub fn set_app_id() {
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    // SAFETY: a string that lives until the call returns.
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(app_kit::app().shortcut_id)) };
}

/// What the last update left behind is kept until this version has run for a minute.
pub fn confirm_after_a_minute() {
    if cfg!(debug_assertions) {
        return;
    }
    std::thread::spawn(|| {
        for _ in 0..30 {
            std::thread::sleep(Duration::from_secs(60));
            if updater::confirm_healthy() {
                break;
            }
        }
    });
}

/// At the very end: a clean exit after a while proves the version works.
pub fn confirm_on_exit() {
    if !cfg!(debug_assertions) && updater::healthy_on_exit(up(), exiting_for_update()) {
        updater::confirm_healthy();
    }
}
