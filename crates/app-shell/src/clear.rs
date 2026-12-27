//! The windows stay see-through around their rounded card. Two things of Windows' own can put a frame there:
//!
//! 1. The program that puts all windows on the screen (dwm.exe) can end and start again, after a fault of its own or of
//!    the graphics driver. It has then forgotten which windows are see-through: a black frame around every window that was
//!    open. tao asks for it once, when it makes the window, so it is asked for again here. Windows does not promise to say
//!    that this happened, so a window on the screen also looks for itself every two seconds.
//! 2. Under everything the page shows, Windows keeps an old-fashioned drawing surface for the window. Nothing of ours is
//!    ever drawn there, but whatever gets there once (from Windows, the web engine, a program that hooks into others)
//!    stays: a white frame, which even keeps its old size when the window grows. So it is wiped; black without opacity is
//!    "nothing" there.

use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use tauri::{Runtime, WebviewWindow};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND, DwmEnableBlurBehindWindow};
use windows::Win32::Graphics::Gdi::{BLACKNESS, CreateRectRgn, DCX_CACHE, DeleteObject, GetDCEx, PatBlt, ReleaseDC};
use windows::Win32::System::RemoteDesktop::{WTS_CURRENT_SERVER_HANDLE, WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory, WTSGetActiveConsoleSessionId};
use windows::Win32::System::Threading::{GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, IsWindowVisible, KillTimer, SetTimer, WM_ACTIVATE, WM_DISPLAYCHANGE, WM_DWMCOMPOSITIONCHANGED, WM_NCDESTROY, WM_SHOWWINDOW, WM_SIZE, WM_TIMER,
};

/// Ours among the window's subclasses and timers.
const ID: usize = 0x4c75;
/// Once more this long after the start, and after dwm.exe has come back (it may not have been listening yet).
const AGAIN_MS: u32 = 1000;
/// The timer with which a window on the screen looks whether dwm.exe is still the same.
const LOOK: usize = 0x4c76;
const LOOK_MS: u32 = 2000;

/// dwm.exe as it was last seen (0: not looked for yet, or it is just beginning), and how often it began anew since.
static SEEN: AtomicU32 = AtomicU32::new(0);
static ROUND: AtomicU32 = AtomicU32::new(0);
/// Looked for in vain: some systems hide it.
static VAIN: AtomicU32 = AtomicU32::new(0);
/// The list of all processes was last read then. Now and then it is read in any case: a program that holds on to the dwm.exe
/// that ended makes its number look alive.
static LISTED: Mutex<Option<Instant>> = Mutex::new(None);
const LIST_AGAIN: Duration = Duration::from_secs(120);

/// Its process number in our session.
fn dwm() -> Option<u32> {
    let mut list = std::ptr::null_mut::<WTS_PROCESS_INFOW>();
    let mut count = 0;
    // SAFETY: Windows makes the list and it is given back here; the names in it live as long as it does.
    unsafe {
        WTSEnumerateProcessesW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut list, &mut count).ok()?;
        let all = std::slice::from_raw_parts(list, count as usize);
        let me = GetCurrentProcessId();
        let session = all.iter().find(|p| p.ProcessId == me).map_or_else(|| WTSGetActiveConsoleSessionId(), |p| p.SessionId);
        // (the youngest: the list is in the order they began)
        let found = all.iter().rev().find(|p| p.SessionId == session && !p.pProcessName.is_null() && p.pProcessName.to_string().is_ok_and(|n| n.eq_ignore_ascii_case("dwm.exe"))).map(|p| p.ProcessId);
        WTSFreeMemory(list.cast());
        found
    }
}

/// Does a process with this number run? (It belongs to somebody else: that we may not open it is answer enough.)
fn runs(pid: u32) -> bool {
    // SAFETY: a handle opened and closed here.
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => {
                _ = CloseHandle(h);
                true
            }
            Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
        }
    }
}

/// How often dwm.exe began anew since we look.
fn round() -> u32 {
    let pid = SEEN.load(SeqCst);
    let mut listed = LISTED.lock().unwrap_or_else(PoisonError::into_inner);
    if pid != 0 && runs(pid) && listed.is_some_and(|at| at.elapsed() < LIST_AGAIN) {
        return ROUND.load(SeqCst);
    }
    *listed = Some(Instant::now());
    if VAIN.load(SeqCst) < 30 {
        match dwm() {
            Some(new) => {
                VAIN.store(0, SeqCst);
                // (the first look is no news)
                if SEEN.swap(new, SeqCst) != new && pid != 0 {
                    ROUND.fetch_add(1, SeqCst);
                }
            }
            None => _ = VAIN.fetch_add(1, SeqCst),
        }
    }
    ROUND.load(SeqCst)
}

/// For trials: takes this process for dwm.exe. When it ends, the windows do what they do when dwm.exe has begun anew.
#[doc(hidden)]
pub fn take_for_dwm(pid: u32) {
    SEEN.store(pid, SeqCst);
}

/// Wipes the surface under the page.
pub fn wipe(h: isize) {
    let w = HWND(h as _);
    let mut r = RECT::default();
    // SAFETY: a device context got and given back here; a window that is gone has no size and no context.
    unsafe {
        if GetClientRect(w, &mut r).is_err() {
            return;
        }
        // (not cut out where the page lies: it is a window of its own over the whole of this one)
        let dc = GetDCEx(Some(w), None, DCX_CACHE);
        if !dc.is_invalid() {
            _ = PatBlt(dc, 0, 0, r.right, r.bottom, BLACKNESS);
            ReleaseDC(Some(w), dc);
        }
    }
}

/// Tells dwm.exe that what is not drawn in this window is not there (the same words as tao's; an empty region: no blur).
fn ask(w: HWND) {
    // SAFETY: a region made and deleted here; for a window that is gone the call only fails.
    unsafe {
        let region = CreateRectRgn(0, 0, -1, -1);
        let bb = DWM_BLURBEHIND { dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION, fEnable: true.into(), hRgnBlur: region, fTransitionOnMaximized: false.into() };
        _ = DwmEnableBlurBehindWindow(w, &raw const bb);
        _ = DeleteObject(region.into());
    }
}

/// `seen`: the round this window knows of.
unsafe extern "system" fn proc(w: HWND, m: u32, a: WPARAM, b: LPARAM, _: usize, seen: usize) -> LRESULT {
    // SAFETY: called by Windows for the window this was put on; it goes with the window.
    unsafe {
        if m == WM_TIMER && a.0 == ID {
            _ = KillTimer(Some(w), ID);
            ask(w);
            wipe(w.0 as isize);
            return LRESULT(0);
        }
        if m == WM_TIMER && a.0 == LOOK {
            let now = round() as usize;
            if now != seen {
                _ = SetWindowSubclass(w, Some(proc), ID, now);
                ask(w);
                wipe(w.0 as isize);
                SetTimer(Some(w), ID, AGAIN_MS, None);
            }
            // (nobody sees it: it asks when it is shown)
            if !IsWindowVisible(w).as_bool() {
                _ = KillTimer(Some(w), LOOK);
            }
            return LRESULT(0);
        }
        if m == WM_NCDESTROY {
            _ = RemoveWindowSubclass(w, Some(proc), ID);
        }
        let r = DefSubclassProc(w, m, a, b);
        match m {
            WM_DWMCOMPOSITIONCHANGED => {
                ask(w);
                wipe(w.0 as isize);
                SetTimer(Some(w), ID, AGAIN_MS, None);
            }
            // (a window hidden in the tray may have missed the message)
            WM_ACTIVATE | WM_SHOWWINDOW | WM_DISPLAYCHANGE => {
                ask(w);
                wipe(w.0 as isize);
                if m == WM_SHOWWINDOW && a.0 != 0 {
                    SetTimer(Some(w), LOOK, LOOK_MS, None);
                }
            }
            WM_SIZE => wipe(w.0 as isize),
            _ => {}
        }
        r
    }
}

/// Keeps a window made with `transparent` see-through for as long as it lives. On the window's own thread. (Tauri's own
/// "focused" would not do: it says nothing while the page has the keys.)
pub fn keep(h: isize) {
    // SAFETY: a function that lives as long as the program.
    unsafe {
        if SetWindowSubclass(HWND(h as _), Some(proc), ID, ROUND.load(SeqCst) as usize).as_bool() {
            // once the page has begun: whatever was drawn there while everything started
            SetTimer(Some(HWND(h as _)), ID, AGAIN_MS, None);
            SetTimer(Some(HWND(h as _)), LOOK, LOOK_MS, None);
        }
    }
}

/// The same for a window of Tauri's, from any thread.
pub fn keep_window<R: Runtime>(w: &WebviewWindow<R>) {
    let Ok(h) = w.hwnd().map(|h| h.0 as isize) else { return };
    _ = w.run_on_main_thread(move || keep(h));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dwm_beginning_anew_is_noticed_once() {
        let real = dwm().expect("this session has one");
        assert!(runs(real) && runs(std::process::id()) && !runs(0xFFFF_FFF0));
        // the first look is no news
        assert_eq!((round(), SEEN.load(SeqCst)), (0, real));
        let mut other = std::process::Command::new("cmd").args(["/c", "pause"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap();
        take_for_dwm(other.id());
        assert_eq!(round(), 0);
        other.kill().unwrap();
        other.wait().unwrap();
        let id = other.id();
        drop(other);
        // Windows, or a watcher, may hold on to it for a moment
        let t = Instant::now();
        while runs(id) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!((round(), SEEN.load(SeqCst), round()), (1, real, 1));
        // somebody holds on to the old one: the list tells
        take_for_dwm(std::process::id());
        assert_eq!(round(), 1);
        *LISTED.lock().unwrap() = Instant::now().checked_sub(LIST_AGAIN);
        assert_eq!((round(), SEEN.load(SeqCst)), (2, real));
        let t = Instant::now();
        for _ in 0..50 {
            dwm().unwrap();
        }
        eprintln!("one look at the list: {:?}, at the number: {:?}", t.elapsed() / 50, { let t = Instant::now(); (0..1000).for_each(|_| _ = runs(real)); t.elapsed() / 1000 });
    }
}
