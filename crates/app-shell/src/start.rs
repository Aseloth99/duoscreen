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
    wait_for(pid, Duration::from_secs(15));
}

/// Until the process is gone, at most this long. Whether it is.
fn wait_for(pid: u32, limit: Duration) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    let begun = Instant::now();
    loop {
        // SAFETY: a handle we open and close here.
        match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
            Ok(h) => unsafe {
                let gone = WaitForSingleObject(h, limit.saturating_sub(begun.elapsed()).as_millis() as u32) == WAIT_OBJECT_0;
                let _ = CloseHandle(h);
                return gone;
            },
            // One that runs as administrator may refuse to be waited for; that it refuses says that it is there.
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                if begun.elapsed() >= limit {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return true,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_waited_for() {
        let mut child = std::process::Command::new("ping").args(["-n", "2", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        assert!(!wait_for(child.id(), Duration::from_millis(50)), "still there");
        assert!(wait_for(child.id(), Duration::from_secs(10)));
        child.wait().unwrap();
        let begun = Instant::now();
        // the system's own process refuses, as an administrator's may: it is there for as long as we ask
        assert!(!wait_for(4, Duration::from_millis(200)) && begun.elapsed() >= Duration::from_millis(200));
        assert!(wait_for(0xFFFF_FFF0, Duration::from_secs(5)), "nobody has this number");
    }
}
