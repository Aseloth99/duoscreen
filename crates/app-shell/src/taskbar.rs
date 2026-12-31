//! The icon by the clock, without the app ever waiting for the taskbar.
//!
//! Asking Windows where the icon stands, or giving the icon a new picture or text, is a question to the taskbar's own
//! window, and the caller waits for the answer: 7 s when the taskbar does not answer, twice as long as it is busy when it
//! does, up to 23 s for a new picture (measured, Dec 2026; another program may draw the taskbar, and a busy PC stops it
//! for seconds). tray-icon asks from the thread the windows live on, three times per click, and drops the click when no
//! answer comes. So a click opened the window late or not at all, now and then.
//!
//! Here one thread of its own talks to the taskbar (`talk`), the clicks are taken from the icon's window before
//! tray-icon sees them (`proc`), and they are handed over by a second thread (`carry`) without asking anybody anything.
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use tauri::tray::TrayIcon;
use tauri::{AppHandle, Runtime, WebviewWindow};
use windows::Win32::Foundation::{ERROR_SUCCESS, ERROR_TIMEOUT, GetLastError, HWND, LPARAM, LRESULT, POINT, SetLastError, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Shell::{
    DefSubclassProc, ITaskbarList2, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_MESSAGE,
    NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, SetWindowSubclass, Shell_NotifyIconGetRect, Shell_NotifyIconW,
    TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIcon, DestroyIcon, GetCursorPos, GetWindowThreadProcessId, HICON, IsWindow, RegisterWindowMessageW, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN,
    WM_RBUTTONUP,
};
use windows::core::w;

/// The message tray-icon asks the taskbar to send (its `WM_USER_TRAYICON`). Should a later version choose another one,
/// nothing arrives here and its own events work as they always did: apps keep handling those too.
const CALLBACK: u32 = 6002;
const SUBCLASS: usize = 0x7472_6179;
/// While the pointer moves over the icon the app hears about it this often.
const OVER_EVERY: Duration = Duration::from_millis(100);
/// The taskbar did not take a new picture or text: when to try again.
const AGAIN_AFTER: Duration = Duration::from_secs(4);

/// left, top, right, bottom in physical pixels
pub type Place = [i32; 4];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mouse {
    Left,
    Right,
    /// The pointer moves over the icon.
    Over,
}

#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub mouse: Mouse,
    /// When the taskbar's message was looked at.
    pub when: Instant,
    /// Where the pointer was then (None: Windows did not say).
    pub at: Option<(f64, f64)>,
}

#[derive(Clone, Default)]
struct Picture {
    rgba: Vec<u8>,
    size: u32,
}

/// What the taskbar is still to be told or asked. Later wishes replace earlier ones.
#[derive(Default)]
struct Wishes {
    picture: Option<Picture>,
    tip: Option<String>,
    /// The taskbar is a new one: it knows nothing of the icon.
    anew: bool,
    /// Where is the icon?
    place: bool,
}

impl Wishes {
    fn none(&self) -> bool {
        self.picture.is_none() && self.tip.is_none() && !self.anew && !self.place
    }

    /// What did not get through goes back, unless something newer is waiting already.
    fn put_back(&mut self, old: Wishes) {
        self.picture = self.picture.take().or(old.picture);
        self.tip = self.tip.take().or(old.tip);
        self.anew |= old.anew;
    }
}

struct Known {
    wishes: Wishes,
    place: Option<Place>,
    /// Counts the answers to "where is it".
    answers: u64,
}

static KNOWN: Mutex<Known> =
    Mutex::new(Known { wishes: Wishes { picture: None, tip: None, anew: false, place: false }, place: None, answers: 0 });
static CHANGED: Condvar = Condvar::new();
static CARRY: OnceLock<Sender<Event>> = OnceLock::new();
static RESTART: AtomicU32 = AtomicU32::new(0);
/// tray-icon's number for the icon, as the taskbar's messages give it (0: none came yet).
static NUMBER: AtomicU32 = AtomicU32::new(0);
static RIGHT_STAYS: AtomicBool = AtomicBool::new(false);

fn known() -> MutexGuard<'static, Known> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner())
}

fn wish(f: impl FnOnce(&mut Wishes)) {
    f(&mut known().wishes);
    CHANGED.notify_all();
}

/// A new picture for the icon: `size` x `size` pixels, RGBA. Returns at once.
pub fn picture(rgba: Vec<u8>, size: u32) {
    if size > 0 && rgba.len() == (size * size * 4) as usize {
        wish(|w| w.picture = Some(Picture { rgba, size }));
    }
}

/// A new text for the icon. Returns at once.
pub fn tip(text: &str) {
    wish(|w| w.tip = Some(text.to_owned()));
}

/// Where the icon was when the taskbar last said so.
pub fn last_place() -> Option<Place> {
    known().place
}

/// Where the icon is now; the last known place when the taskbar does not answer within `patience`.
pub fn place(patience: Duration) -> Option<Place> {
    let mut k = known();
    let asked = k.answers;
    k.wishes.place = true;
    CHANGED.notify_all();
    let (k, _) = CHANGED.wait_timeout_while(k, patience, |k| k.answers == asked).unwrap_or_else(|e| e.into_inner());
    k.place
}

/// Is the pointer on the icon (going by the last known place)?
pub fn pointer_on_it() -> bool {
    matches!((last_place(), pointer()), (Some(p), Some(at)) if holds(p, at))
}

pub fn middle(p: Place) -> (f64, f64) {
    ((p[0] + p[2]) as f64 / 2.0, (p[1] + p[3]) as f64 / 2.0)
}

fn holds(p: Place, (x, y): (f64, f64)) -> bool {
    (p[0] as f64..p[2] as f64).contains(&x) && (p[1] as f64..p[3] as f64).contains(&y)
}

fn pointer() -> Option<(f64, f64)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok().map(|_| (p.x as f64, p.y as f64))
}

/// Takes the icon over: `on` hears its clicks, on the main thread and like any other event. `picture` and `text` are what
/// the icon shows now (a new taskbar is told them again).
pub fn take_over<R: Runtime>(
    app: &AppHandle<R>,
    tray: &TrayIcon<R>,
    picture: (Vec<u8>, u32),
    text: &str,
    on: impl Fn(&AppHandle<R>, Event) + Send + Sync + 'static,
) -> tauri::Result<()> {
    let hwnd = tray.with_inner_tray_icon(|t| t.window_handle() as isize)?;
    let (tx, rx) = channel::<Event>();
    if CARRY.set(tx).is_err() {
        return Ok(());
    }
    RESTART.store(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }, Ordering::SeqCst);
    let (first, tip) = (Picture { rgba: picture.0, size: picture.1 }, text.to_owned());
    std::thread::Builder::new()
        .name("taskbar".into())
        .spawn(move || talk(hwnd, Told { picture: Some(first), tip, icon: None, id: 0 }))?;
    let app2 = app.clone();
    std::thread::Builder::new().name("taskbar-clicks".into()).spawn(move || {
        crate::quick::thread();
        let on = std::sync::Arc::new(on);
        for e in rx {
            let (on, app) = (on.clone(), app2.clone());
            let _ = app2.run_on_main_thread(move || on(&app, e));
        }
    })?;
    // the icon may not be there: a taskbar that was busy when the app started did not take it, and nobody would say it again
    wish(|w| {
        w.tip.get_or_insert_with(|| text.to_owned());
    });
    app.run_on_main_thread(move || {
        // a click must not wait behind ordinary work
        crate::quick::thread();
        let _ = unsafe { SetWindowSubclass(HWND(hwnd as _), Some(proc), SUBCLASS, 0) };
    })?;
    Ok(())
}

/// The icon has a native menu: tray-icon opens it, so the right button stays its own.
pub fn leave_right_clicks() {
    RIGHT_STAYS.store(true, Ordering::SeqCst);
}

enum Window {
    NoButton,
    FullScreen(bool),
}

/// The windows without a button: a new taskbar is told about them again.
static WITHOUT: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// The window gets no button on the taskbar.
pub fn no_button<R: Runtime>(w: &WebviewWindow<R>) {
    let Ok(hwnd) = w.hwnd().map(|h| h.0 as isize) else { return };
    {
        let mut all = WITHOUT.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|&h| h != hwnd && ours(h));
        all.push(hwnd);
    }
    about(hwnd, Window::NoButton);
}

fn ours(hwnd: isize) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(HWND(hwnd as _), Some(&mut pid)) };
    pid == std::process::id()
}

/// The window fills the screen (or no longer does): the taskbar goes out of its way.
pub fn full_screen(hwnd: isize, yes: bool) {
    about(hwnd, Window::FullScreen(yes));
}

/// Both make the caller wait as long as the taskbar is busy (measured), so they are said from a thread of their own, one
/// after the other. (The progress on the button does not wait.)
fn about(hwnd: isize, what: Window) {
    static SAY: OnceLock<Sender<(isize, Window)>> = OnceLock::new();
    let tx = SAY.get_or_init(|| {
        let (tx, rx) = channel::<(isize, Window)>();
        let _ = std::thread::Builder::new().name("taskbar-windows".into()).spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            for (hwnd, what) in rx {
                let Ok(list) = CoCreateInstance::<_, ITaskbarList2>(&TaskbarList, None, CLSCTX_INPROC_SERVER) else { continue };
                let hwnd = HWND(hwnd as _);
                let _ = list.HrInit().and_then(|()| match what {
                    Window::NoButton => list.DeleteTab(hwnd),
                    Window::FullScreen(yes) => list.MarkFullscreenWindow(hwnd, yes),
                });
            }
        });
        tx
    });
    let _ = tx.send((hwnd, what));
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    if msg == CALLBACK {
        NUMBER.store(wp.0 as u32, Ordering::Relaxed);
        if matches!(lp.0 as u32, WM_RBUTTONDOWN | WM_RBUTTONUP) && RIGHT_STAYS.load(Ordering::Relaxed) {
            return unsafe { DefSubclassProc(hwnd, msg, wp, lp) };
        }
        let mouse = match lp.0 as u32 {
            WM_LBUTTONUP => Some(Mouse::Left),
            WM_RBUTTONUP => Some(Mouse::Right),
            WM_MOUSEMOVE => Some(Mouse::Over),
            _ => None,
        };
        if let Some(mouse) = mouse {
            hand_over(Event { mouse, when: Instant::now(), at: pointer() });
        }
        return LRESULT(0);
    }
    if msg != 0 && msg == RESTART.load(Ordering::Relaxed) {
        wish(|w| w.anew = true);
        let again = WITHOUT.lock().map(|all| all.clone()).unwrap_or_default();
        again.into_iter().filter(|&h| ours(h)).for_each(|h| about(h, Window::NoButton));
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

fn hand_over(e: Event) {
    static LAST_OVER: Mutex<Option<Instant>> = Mutex::new(None);
    if e.mouse == Mouse::Over {
        let mut last = LAST_OVER.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| e.when.duration_since(t) < OVER_EVERY) {
            return;
        }
        *last = Some(e.when);
        // a click may follow: by then the place is known
        wish(|w| w.place = true);
    }
    if let Some(tx) = CARRY.get() {
        let _ = tx.send(e);
    }
}

/// What the taskbar was told last.
struct Told {
    picture: Option<Picture>,
    tip: String,
    /// The handle behind `picture`: it has to live as long as the taskbar may draw it.
    icon: Option<HICON>,
    /// tray-icon's number for the icon (it does not tell; 0: not found out yet)
    id: u32,
}

/// The one thread that waits for the taskbar.
fn talk(hwnd: isize, mut told: Told) {
    // (it shares a lock with the thread the windows live on)
    crate::quick::thread();
    let hwnd = HWND(hwnd as _);
    let mut pause = Duration::ZERO;
    loop {
        let todo = {
            let mut k = known();
            if pause.is_zero() {
                k = CHANGED.wait_while(k, |k| k.wishes.none()).unwrap_or_else(|e| e.into_inner());
            } else {
                // (a question for the place ends the pause)
                k = CHANGED.wait_timeout_while(k, pause, |k| !k.wishes.place).unwrap_or_else(|e| e.into_inner()).0;
            }
            std::mem::take(&mut k.wishes)
        };
        pause = Duration::ZERO;
        match NUMBER.load(Ordering::Relaxed) {
            0 if told.id == 0 => told.id = number(hwnd),
            0 => {}
            seen => told.id = seen,
        }
        if todo.place {
            let place = ask_place(hwnd, told.id);
            let mut k = known();
            k.place = place.or(k.place);
            k.answers += 1;
            drop(k);
            CHANGED.notify_all();
        }
        let new_picture = todo.picture.is_some();
        let new_tip = todo.tip.is_some();
        if !(new_picture || new_tip || todo.anew) {
            continue;
        }
        if let Some(p) = &todo.picture {
            told.picture = Some(p.clone());
        }
        if let Some(t) = &todo.tip {
            told.tip.clone_from(t);
        }
        let old = if new_picture || told.icon.is_none() {
            let made = told.picture.as_ref().and_then(make_icon);
            std::mem::replace(&mut told.icon, made)
        } else {
            None
        };
        let done = if todo.anew {
            say(NIM_DELETE, hwnd, &told, NOTIFY_ICON_DATA_FLAGS(0));
            say(NIM_ADD, hwnd, &told, NIF_MESSAGE | NIF_ICON | NIF_TIP)
        } else {
            let mut flags = NOTIFY_ICON_DATA_FLAGS(0);
            if new_picture {
                flags |= NIF_ICON;
            }
            if new_tip {
                flags |= NIF_TIP;
            }
            let ok = say(NIM_MODIFY, hwnd, &told, flags);
            let busy = !ok && unsafe { GetLastError() } == ERROR_TIMEOUT;
            // not there at all (the taskbar came later than the app, or lost it): it is put there
            // (or the app is on its way out and has just taken it away)
            ok || (!busy && unsafe { IsWindow(Some(hwnd)) }.as_bool() && say(NIM_ADD, hwnd, &told, NIF_MESSAGE | NIF_ICON | NIF_TIP))
        };
        if done {
            if let Some(old) = old {
                let _ = unsafe { DestroyIcon(old) };
            }
        } else {
            // (the taskbar may still show the old one)
            if let Some(old) = old {
                if let Some(unused) = told.icon.replace(old) {
                    let _ = unsafe { DestroyIcon(unused) };
                }
            }
            known().wishes.put_back(todo);
            pause = AGAIN_AFTER;
        }
    }
}

fn data(hwnd: HWND, id: u32) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: id, uCallbackMessage: CALLBACK, ..Default::default() }
}

fn say(what: NOTIFY_ICON_MESSAGE, hwnd: HWND, told: &Told, mut flags: NOTIFY_ICON_DATA_FLAGS) -> bool {
    let mut d = data(hwnd, told.id);
    match told.icon {
        Some(i) => d.hIcon = i,
        None => flags &= !NIF_ICON,
    }
    d.uFlags = flags;
    d.szTip = short(&told.tip);
    // (a timeout of before must not be taken for one of this call)
    unsafe { SetLastError(ERROR_SUCCESS) };
    unsafe { Shell_NotifyIconW(what, &d) }.as_bool()
}

/// At most 127 UTF-16 units, never half a character.
fn short(text: &str) -> [u16; 128] {
    let mut out = [0; 128];
    let mut n = 0;
    for c in text.chars() {
        let mut two = [0; 2];
        let u = c.encode_utf16(&mut two);
        if n + u.len() > 127 {
            break;
        }
        out[n..n + u.len()].copy_from_slice(u);
        n += u.len();
    }
    out
}

fn ask_place(hwnd: HWND, id: u32) -> Option<Place> {
    let who = NOTIFYICONIDENTIFIER { cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32, hWnd: hwnd, uID: id, ..Default::default() };
    let r = unsafe { Shell_NotifyIconGetRect(&who) }.ok()?;
    (r.right > r.left && r.bottom > r.top).then_some([r.left, r.top, r.right, r.bottom])
}

/// tray-icon counts: the builder's own name takes 1, the first icon is 2. Asked for all the same (changing nothing),
/// unless the taskbar does not answer at all.
fn number(hwnd: HWND) -> u32 {
    for id in [2u32, 1, 3, 4] {
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data(hwnd, id)) }.as_bool() {
            return id;
        }
        if unsafe { GetLastError() } == ERROR_TIMEOUT {
            break;
        }
    }
    2
}

fn make_icon(p: &Picture) -> Option<HICON> {
    let (bgra, mask) = planes(&p.rgba, p.size as usize);
    unsafe { CreateIcon(None, p.size as i32, p.size as i32, 1, 32, mask.as_ptr(), bgra.as_ptr()) }.ok()
}

/// The colours the way Windows wants them, and which pixels are see-through (one bit each, rows of whole words).
fn planes(rgba: &[u8], size: usize) -> (Vec<u8>, Vec<u8>) {
    let row = size.div_ceil(16) * 2;
    let mut mask = vec![0u8; row * size];
    let mut bgra = Vec::with_capacity(rgba.len());
    for (i, p) in rgba.chunks_exact(4).enumerate() {
        bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        if p[3] == 0 {
            let (x, y) = (i % size, i / size);
            mask[y * row + x / 8] |= 0x80 >> (x % 8);
        }
    }
    (bgra, mask)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `CALLBACK`, `number` and "the handle of the icon's window" are how tray-icon 0.27.0 works. A new version: read its
    /// Windows part again, try the clicks for real, then change the number here.
    #[test]
    fn tray_icon_is_the_version_that_was_looked_at() {
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let apps = here.ancestors().nth(2).unwrap();
        let mut places = vec![here.to_owned(), apps.to_owned()];
        places.extend(std::fs::read_dir(apps).unwrap().flatten().map(|d| d.path()));
        let locks = places.iter().flat_map(|p| [p.join("Cargo.lock"), p.join("src-tauri/Cargo.lock")]);
        let mut seen = 0;
        for lock in locks {
            let Ok(text) = std::fs::read_to_string(&lock) else { continue };
            let mut lines = text.lines().skip_while(|l| *l != "name = \"tray-icon\"").skip(1);
            let Some(version) = lines.next() else { continue };
            seen += 1;
            assert_eq!(version, "version = \"0.27.0\"", "{}", lock.display());
        }
        assert!(seen > 0, "no Cargo.lock was found");
    }

    #[test]
    fn a_wish_that_did_not_get_through_never_beats_a_newer_one() {
        let mut w = Wishes { tip: Some("new".into()), ..Default::default() };
        w.put_back(Wishes { tip: Some("old".into()), picture: Some(Picture { rgba: vec![1; 4], size: 1 }), anew: true, place: true });
        assert_eq!(w.tip.as_deref(), Some("new"));
        assert!(w.picture.is_some() && w.anew && !w.place, "a question for the place is not asked twice");
        assert!(Wishes::default().none());
    }

    #[test]
    fn a_text_is_cut_between_characters() {
        let long = "ş".repeat(126) + "🙂x";
        let s = short(&long);
        assert_eq!(s[125], 'ş' as u16);
        assert_eq!(s[126], 0, "half a smiley is no character");
        assert_eq!(short("ab")[..3], [97, 98, 0]);
    }

    #[test]
    fn colours_and_see_through_pixels() {
        let (bgra, mask) = planes(&[1, 2, 3, 255, 4, 5, 6, 0, 7, 8, 9, 9, 0, 0, 0, 0], 2);
        assert_eq!(bgra[..8], [3, 2, 1, 255, 6, 5, 4, 0]);
        assert_eq!(mask, [0b0100_0000, 0, 0b0100_0000, 0]);
        assert_eq!(planes(&[0; 24 * 24 * 4], 24).1.len(), 24 * 4, "rows of whole words");
    }

    #[test]
    fn the_icon_is_where_the_pointer_is() {
        assert!(holds([10, 20, 30, 40], (10.0, 39.0)));
        assert!(!holds([10, 20, 30, 40], (30.0, 39.0)) && !holds([10, 20, 30, 40], (15.0, 19.0)));
    }

    /// The taskbar does not answer (here: nobody asks it): whoever wants to know the place gets on with it.
    #[test]
    fn nobody_waits_longer_than_they_are_ready_to() {
        let t = Instant::now();
        assert_eq!(place(Duration::from_millis(60)), None);
        assert!((60..600).contains(&(t.elapsed().as_millis() as u64)), "{:?}", t.elapsed());
        known().wishes = Wishes::default();
    }
}
