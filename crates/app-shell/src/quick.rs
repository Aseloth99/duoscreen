//! A click has to open the window on a busy PC too. A program that puts itself above the others (a game, a render) and
//! keeps every core busy leaves nothing for an ordinary one: the click waited for seconds, until Windows' own rescue for
//! starved threads. So the thread the windows live on goes ahead of ordinary work (`thread`), and when a window opens the
//! whole program does for a moment, its web views too (`for_a_moment`). After that they are ordinary programs again: what
//! they work on must not disturb a game. (Work that is to stay behind the other programs in that moment as well runs at
//! THREAD_PRIORITY_LOWEST: one step below normal would be above an ordinary program then.)
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Runtime};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetCurrentThread, GetPriorityClass, NORMAL_PRIORITY_CLASS, OpenProcess,
    PROCESS_CREATION_FLAGS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, SetPriorityClass, SetThreadPriority,
    THREAD_PRIORITY_HIGHEST,
};

use crate::shell;

/// How long a window has to open, from the last click on.
const MOMENT: Duration = Duration::from_secs(5);

/// Until when, while somebody looks after it.
static UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// This thread goes ahead of ordinary work.
pub fn thread() {
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
}

/// A window opens: the program and its web views go ahead of ordinary programs for `MOMENT`.
pub fn for_a_moment<R: Runtime>(app: &AppHandle<R>) {
    let mut until = UNTIL.lock().unwrap_or_else(|e| e.into_inner());
    let looked_after = until.replace(Instant::now() + MOMENT).is_some();
    if looked_after {
        return;
    }
    // (at once: the thread below would have to wait its turn as well)
    let own = moved(unsafe { GetCurrentProcess() }, NORMAL_PRIORITY_CLASS, ABOVE_NORMAL_PRIORITY_CLASS);
    let app = app.clone();
    let look_after = move || {
        thread();
        let mut views: HashMap<u32, HANDLE> = HashMap::new();
        let mut wait = Duration::from_millis(40);
        loop {
            // Chromium keeps the page of a hidden window at idle and makes it ordinary a little later: looked at again and again
            for pid in web_views(&processes(), std::process::id()) {
                if let Some(&h) = views.get(&pid) {
                    moved(h, NORMAL_PRIORITY_CLASS, ABOVE_NORMAL_PRIORITY_CLASS);
                } else if let Ok(h) = unsafe { OpenProcess(PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
                    if moved(h, NORMAL_PRIORITY_CLASS, ABOVE_NORMAL_PRIORITY_CLASS) {
                        views.insert(pid, h);
                    } else {
                        let _ = unsafe { CloseHandle(h) };
                    }
                }
            }
            std::thread::sleep(wait);
            wait = (wait * 2).min(Duration::from_millis(640));
            let mut until = UNTIL.lock().unwrap_or_else(|e| e.into_inner());
            if until.is_some_and(|t| Instant::now() < t) {
                continue;
            }
            // (still under the lock: the next click begins anew)
            for (_, h) in views.drain() {
                moved(h, ABOVE_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS);
                let _ = unsafe { CloseHandle(h) };
            }
            if own && !shell(&app).is_some_and(|s| s.stays_ahead()) {
                moved(unsafe { GetCurrentProcess() }, ABOVE_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS);
            }
            *until = None;
            return;
        }
    };
    if std::thread::Builder::new().name("quick".into()).spawn(look_after).is_err() {
        if own {
            moved(unsafe { GetCurrentProcess() }, ABOVE_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS);
        }
        *until = None;
    }
}

/// Only a process that is at `from` is moved: somebody who gave it another place meant it.
fn moved(process: HANDLE, from: PROCESS_CREATION_FLAGS, to: PROCESS_CREATION_FLAGS) -> bool {
    unsafe { GetPriorityClass(process) == from.0 && SetPriorityClass(process, to).is_ok() }
}

/// pid, the one that started it, exe name
type Process = (u32, u32, String);

fn processes() -> Vec<Process> {
    let mut out = Vec::new();
    // SAFETY: a snapshot of our own, read with a structure that says its size, and closed.
    unsafe {
        let Ok(all) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut p = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(all, &mut p).is_ok();
        while more {
            let end = p.szExeFile.iter().position(|&c| c == 0).unwrap_or(p.szExeFile.len());
            out.push((p.th32ProcessID, p.th32ParentProcessID, String::from_utf16_lossy(&p.szExeFile[..end])));
            more = Process32NextW(all, &mut p).is_ok();
        }
        let _ = CloseHandle(all);
    }
    out
}

/// The WebView2 processes `root` runs its own windows with. Not everything it started: a browser opened from it is a
/// child too, and the user's.
fn web_views(all: &[Process], root: u32) -> HashSet<u32> {
    let mut out = HashSet::from([root]);
    loop {
        let before = out.len();
        for (pid, parent, name) in all {
            if name.eq_ignore_ascii_case("msedgewebview2.exe") && out.contains(parent) {
                out.insert(*pid);
            }
        }
        if out.len() == before {
            out.remove(&root);
            return out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_web_views_of_this_program_go_ahead_with_it() {
        let p = |pid, parent, name: &str| (pid, parent, name.to_owned());
        // (the page's process stands before the one that started it)
        let all = [
            p(30, 20, "msedgewebview2.exe"),
            p(10, 1, "App.exe"),
            p(20, 10, "msedgewebview2.exe"),
            p(21, 10, "msedge.exe"),
            p(31, 21, "msedgewebview2.exe"),
            p(40, 11, "msedgewebview2.exe"),
        ];
        assert_eq!(web_views(&all, 10), HashSet::from([20, 30]));
        assert!(web_views(&all, 99).is_empty());
        assert!(processes().iter().any(|p| p.0 == std::process::id()));
    }

    #[test]
    fn a_process_somebody_moved_stays_where_it_is() {
        let me = unsafe { GetCurrentProcess() };
        let now = PROCESS_CREATION_FLAGS(unsafe { GetPriorityClass(me) });
        let other = if now == ABOVE_NORMAL_PRIORITY_CLASS { NORMAL_PRIORITY_CLASS } else { ABOVE_NORMAL_PRIORITY_CLASS };
        assert!(!moved(me, other, now));
        assert_eq!(unsafe { GetPriorityClass(me) }, now.0);
    }
}
