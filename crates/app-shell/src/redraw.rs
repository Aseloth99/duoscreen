//! When dwm.exe ends and begins again, the web engine's drawing process often stays stuck in a call to the one that is
//! gone. The engine notices that only after about two minutes; until then every window of ours that is open, or is opened,
//! is black. So the drawing process is sent away at once: the engine starts another, and the page is there again.
//! (Seen on 2 January 2027, and in every crash report before: each time the engine's own guard, 1:45 to 2:16 minutes late.)

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Mutex, Once, PoisonError, mpsc};
use std::time::{Duration, Instant};

use tauri::webview::PlatformWebview;
use tauri::{Manager, Runtime, WebviewWindow};
use webview2_com::ExecuteScriptCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::{COREWEBVIEW2_PROCESS_KIND_GPU, ICoreWebView2Environment8};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindowVisible};
use windows::core::{HSTRING, Interface};

/// dwm.exe is given this long to be ready; a drawing process that starts before it would hang like the last.
const WAIT: Duration = Duration::from_millis(1500);
/// The engine is given this long to start another one; on a busy computer it takes its time.
const ANOTHER: Duration = Duration::from_secs(12);
/// A page on the screen that has not drawn in this time is stuck.
const STUCK: Duration = Duration::from_secs(4);
/// A new one can hang, too. It is looked after this often, then left to the engine's own guard.
const TRIES: u32 = 3;

type Ask = Box<dyn FnOnce(PlatformWebview) + Send>;

/// A page of the app: the window it lies in, and the way to the engine's own objects behind it (on their own thread).
pub struct Page {
    pub window: isize,
    pub with: Box<dyn Fn(Ask)>,
}

type Pages = Box<dyn Fn() -> Vec<Page> + Send + Sync>;
static PAGES: Mutex<Vec<Pages>> = Mutex::new(Vec::new());
static BUSY: AtomicBool = AtomicBool::new(false);

/// From now on these pages are brought back when dwm.exe begins anew (`clear` notices it). Asked each time. Only for an app
/// with windows that Tauri does not count among its `webview_windows`.
pub fn pages(all: impl Fn() -> Vec<Page> + Send + Sync + 'static) {
    PAGES.lock().unwrap_or_else(PoisonError::into_inner).push(Box::new(all));
}

/// The same for Tauri's own, all of them with the first.
pub(crate) fn watch<R: Runtime>(w: &WebviewWindow<R>) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let app = w.app_handle().clone();
        pages(move || {
            app.webview_windows().into_values().filter_map(|w| Some(Page { window: w.hwnd().ok()?.0 as isize, with: Box::new(move |ask| _ = w.with_webview(ask)) })).collect()
        });
    });
}

/// dwm.exe is another than a moment ago.
pub(crate) fn began_anew() {
    if !BUSY.swap(true, SeqCst) {
        std::thread::spawn(|| {
            refresh();
            BUSY.store(false, SeqCst);
        });
    }
}

fn all() -> Vec<Page> {
    PAGES.lock().unwrap_or_else(PoisonError::into_inner).iter().flat_map(|l| l()).collect()
}

fn on_screen(window: isize) -> bool {
    let h = HWND(window as _);
    // SAFETY: plain questions; a window that is gone is not visible.
    unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() }
}

impl Page {
    /// Asks something of the engine and waits for the answer; not for ever, it may be stuck itself.
    fn ask<T: Send + 'static>(&self, ask: impl FnOnce(&PlatformWebview, mpsc::Sender<T>) + Send + 'static) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        (self.with)(Box::new(move |v| ask(&v, tx)));
        rx.recv_timeout(Duration::from_secs(3)).ok()
    }

    /// The engine's drawing processes (one, as a rule).
    fn drawing(&self) -> Vec<u32> {
        self.ask(|v, tx| {
            let mut found = Vec::new();
            // SAFETY: the engine's own interfaces, on the thread they belong to.
            unsafe {
                if let Ok(l) = v.environment().cast::<ICoreWebView2Environment8>().and_then(|e| e.GetProcessInfos()) {
                    let mut n = 0;
                    _ = l.Count(&raw mut n);
                    for p in (0..n).filter_map(|i| l.GetValueAtIndex(i).ok()) {
                        let (mut kind, mut pid) = (Default::default(), 0);
                        if p.Kind(&raw mut kind).is_ok() && kind == COREWEBVIEW2_PROCESS_KIND_GPU && p.ProcessId(&raw mut pid).is_ok() && pid > 0 {
                            found.push(pid as u32);
                        }
                    }
                }
            }
            _ = tx.send(found);
        })
        .unwrap_or_default()
    }

    fn script(&self, text: &'static str) -> Option<String> {
        self.ask(move |v, tx| {
            let done = ExecuteScriptCompletedHandler::create(Box::new(move |_, answer| {
                _ = tx.send(answer);
                Ok(())
            }));
            // SAFETY: as above; the text lives until the call returns.
            unsafe {
                if let Ok(core) = v.controller().CoreWebView2() {
                    _ = core.ExecuteScript(&HSTRING::from(text), &done);
                }
            }
        })
    }

    /// Does it reach the screen? Nothing: it cannot be told (not on the screen, no answer, or it says itself that it rests).
    fn draws(&self) -> Option<bool> {
        if !on_screen(self.window) || self.script("window.__drawn=0;requestAnimationFrame(()=>requestAnimationFrame(()=>{window.__drawn=1}));document.visibilityState")? != "\"visible\"" {
            return None;
        }
        std::thread::sleep(STUCK);
        let drawn = self.script("window.__drawn")?;
        on_screen(self.window).then_some(drawn == "1")
    }

    /// It draws although nobody sees it: as long as no page is shown, the engine puts off starting another drawing
    /// process, and the person who then opens the window waits for it.
    fn wake(&self) {
        // SAFETY: as above.
        (self.with)(Box::new(|v| unsafe {
            _ = v.controller().SetIsVisible(true);
        }));
    }

    /// It draws when its window is on the screen, and only then. Asked and said in one go on the window's own thread,
    /// where the window is shown, too.
    fn settle(&self) {
        let window = self.window;
        // SAFETY: as above.
        (self.with)(Box::new(move |v| unsafe {
            _ = v.controller().SetIsVisible(on_screen(window));
        }));
    }
}

fn send_away(pid: u32) {
    // SAFETY: a handle opened and closed here. (Ending with 0 is "finished" to the engine, not a crash: after a few crashes
    // it would go on without the graphics card.)
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            _ = TerminateProcess(h, 0);
            _ = CloseHandle(h);
        }
    }
}

fn refresh() {
    // (one process draws for all of them; the first page that answers names it)
    let now = || all().iter().map(Page::drawing).find(|l| !l.is_empty()).unwrap_or_default();
    for _ in 0..TRIES {
        std::thread::sleep(WAIT);
        let old = now();
        old.iter().copied().for_each(send_away);
        let woken = (!all().iter().any(|p| on_screen(p.window))).then(|| all().into_iter().next()).flatten().inspect(Page::wake);
        let began = Instant::now();
        while began.elapsed() < ANOTHER && !now().iter().any(|p| !old.contains(p)) {
            std::thread::sleep(Duration::from_millis(300));
        }
        if let Some(p) = woken {
            // (long enough for its first pictures; then again, should the window have been shown just then)
            std::thread::sleep(STUCK);
            p.settle();
            std::thread::sleep(WAIT);
            p.settle();
        }
        // (a page that lies under another window may have stopped by itself: one that draws is enough)
        let told: Vec<bool> = all().iter().filter_map(Page::draws).collect();
        if told.is_empty() || told.contains(&true) {
            return;
        }
    }
}
