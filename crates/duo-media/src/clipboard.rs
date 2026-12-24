//! "Panoyu Paylaş": text copied on one computer can be pasted on the other.
//!
//! Only plain text (CF_UNICODETEXT), at most `MAX_BYTES`. Content a password manager or another program marks as
//! private ("ExcludeClipboardContentFromMonitorProcessing", "Clipboard Viewer Ignore") is never read for sending.
//! `ClipSync` decides what goes over and keeps the two clipboards from bouncing the same text back and forth; the
//! clipboard itself is behind `Board`, so the tests never touch this PC's real clipboard (`MemoryBoard`).
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

/// The largest text sent (UTF-8 bytes); larger copies stay on their computer.
pub const MAX_BYTES: usize = 256 * 1024;

pub trait Board {
    /// Changes whenever anything is put on the clipboard.
    fn seq(&mut self) -> u32;
    /// The text on the clipboard; None without text, when it is too large or marked private.
    fn read(&mut self) -> Option<String>;
    /// Puts `text` on the clipboard. Returns the change counter right after (None: it did not work), so a copy the
    /// user makes a moment later is never mistaken for this write.
    fn write(&mut self, text: &str) -> Option<u32>;
}

/// What a session's clipboard sharing has done (for the status and the tests).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClipCounts {
    pub sent: u64,
    pub received: u64,
}

/// The decisions, apart from any clipboard: what to send, what to put on the clipboard, and what not to send back.
pub struct ClipSync {
    last_seq: u32,
    /// The text both sides have now (the last one sent or received), as a hash.
    shared: Option<u64>,
    pub counts: ClipCounts,
}

fn hash(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

impl ClipSync {
    /// What is on the clipboard when the session starts stays there: only what is copied from now on goes over.
    pub fn new(board: &mut impl Board) -> ClipSync {
        ClipSync::starting_at(board.seq())
    }

    /// `new` with the clipboard's change counter read earlier (when the sharing was started, on another thread).
    pub fn starting_at(seq: u32) -> ClipSync {
        ClipSync { last_seq: seq, shared: None, counts: ClipCounts::default() }
    }

    /// Every few hundred milliseconds: the text to send, if this side's user copied something new.
    pub fn poll(&mut self, board: &mut impl Board) -> Option<String> {
        let seq = board.seq();
        if seq == self.last_seq {
            return None;
        }
        self.last_seq = seq;
        // something this side does not send (a picture, a password, too much text) replaced the shared text: the
        // same text copied again later goes over again
        let Some(text) = board.read().filter(|t| !t.is_empty() && t.len() <= MAX_BYTES) else {
            self.shared = None;
            return None;
        };
        // the text that just came from the other side (put back by a clipboard tool, or copied again): it has it
        let h = hash(&text);
        if self.shared == Some(h) {
            return None;
        }
        self.shared = Some(h);
        self.counts.sent += 1;
        Some(text)
    }

    /// Text from the other side.
    pub fn incoming(&mut self, board: &mut impl Board, text: &str) {
        if text.is_empty() || text.len() > MAX_BYTES {
            return;
        }
        let h = hash(text);
        if self.shared == Some(h) {
            return;
        }
        if let Some(seq) = board.write(text) {
            self.shared = Some(h);
            self.counts.received += 1;
            // our own write is not a copy of this side's user
            self.last_seq = seq;
        }
    }
}

/// A clipboard in memory (the tests and the loopback check).
#[derive(Debug, Default)]
pub struct MemoryBoard {
    pub seq: u32,
    pub text: Option<String>,
    /// Marked private by a password manager.
    pub private: bool,
    /// Texts written by the sharing, in order.
    pub writes: Vec<String>,
}

impl MemoryBoard {
    /// The user copies `text` here.
    pub fn copy(&mut self, text: &str) {
        self.seq += 1;
        self.text = Some(text.to_string());
        self.private = false;
    }
}

pub type SharedBoard = Arc<Mutex<MemoryBoard>>;

impl Board for SharedBoard {
    fn seq(&mut self) -> u32 {
        self.lock().map(|b| b.seq).unwrap_or(0)
    }

    fn read(&mut self) -> Option<String> {
        let b = self.lock().ok()?;
        if b.private {
            return None;
        }
        b.text.clone().filter(|t| t.len() <= MAX_BYTES)
    }

    fn write(&mut self, text: &str) -> Option<u32> {
        let mut b = self.lock().ok()?;
        b.seq += 1;
        b.text = Some(text.to_string());
        b.private = false;
        b.writes.push(text.to_string());
        Some(b.seq)
    }
}

pub use system::{system_seq, SystemBoard};

/// How often the clipboard's change counter is looked at (one cheap call; the text is read only after a change). In this
/// crate's tests so rarely that an answer "at the next poll" stands out on the busiest computer.
pub const POLL: std::time::Duration = std::time::Duration::from_millis(if cfg!(test) { 6000 } else { 300 });
const WM_APP_WAKE: u32 = 0x8000 + 0x51;

/// The sharing thread: watches `board`, hands the user's new copies to `out` (false = the connection is gone) and
/// puts the texts arriving on `rx` on the clipboard, until `rx` is closed. It keeps its message queue served: once
/// it has written, its window owns the clipboard, and Windows sends the owner a message whenever another program
/// copies (that program waits for the answer). `thread_id` is set for `wake`.
pub fn serve<B: Board>(mut board: B, seq: u32, rx: std::sync::mpsc::Receiver<String>, out: impl Fn(String) -> bool, thread_id: &std::sync::atomic::AtomicU32) {
    use std::sync::mpsc::TryRecvError;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MsgWaitForMultipleObjects, PeekMessageW, MSG, PM_NOREMOVE, PM_REMOVE, QS_ALLINPUT};
    let mut sync = ClipSync::starting_at(seq);
    let mut msg = MSG::default();
    unsafe {
        // the queue exists before anyone posts to it
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        thread_id.store(GetCurrentThreadId(), std::sync::atomic::Ordering::Release);
    }
    let mut next_poll = std::time::Instant::now() + POLL;
    loop {
        let wait = next_poll.saturating_duration_since(std::time::Instant::now()).as_millis() as u32;
        unsafe {
            let _ = MsgWaitForMultipleObjects(None, false, wait, QS_ALLINPUT);
            // sent messages (the clipboard owner's) are answered inside PeekMessage
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if !msg.hwnd.is_invalid() {
                    DispatchMessageW(&msg);
                }
            }
        }
        loop {
            match rx.try_recv() {
                Ok(text) => sync.incoming(&mut board, &text),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if std::time::Instant::now() >= next_poll {
            next_poll = std::time::Instant::now() + POLL;
            if let Some(text) = sync.poll(&mut board) {
                if !out(text) {
                    return;
                }
            }
        }
    }
}

/// Wakes the `serve` thread (new text arrived, or it should end).
pub fn wake(thread_id: u32) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW;
    if thread_id != 0 {
        unsafe {
            let _ = PostThreadMessageW(thread_id, WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

mod system {
    use super::{Board, MAX_BYTES};
    use windows::core::{w, HSTRING};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};

    /// This PC's clipboard, through a message-only window of its own (a clipboard written without an owner window
    /// may refuse the data). Create, use and drop it on one thread.
    pub struct SystemBoard {
        hwnd: HWND,
        private_formats: [u32; 2],
    }

    // SAFETY: the window handle is only a value here; the owner thread contract is documented above
    unsafe impl Send for SystemBoard {}

    impl SystemBoard {
        pub fn new() -> Option<SystemBoard> {
            unsafe {
                // the thread in the title: one per session thread, and the tests find their own
                let title = HSTRING::from(format!("DuoScreen clipboard {}", windows::Win32::System::Threading::GetCurrentThreadId()));
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    &title,
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
                .ok()?;
                let private_formats = [
                    RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")),
                    RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
                ];
                Some(SystemBoard { hwnd, private_formats })
            }
        }

        /// Another program may hold the clipboard for a moment.
        fn open(&self) -> bool {
            for _ in 0..10 {
                if unsafe { OpenClipboard(Some(self.hwnd)) }.is_ok() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        }
    }

    #[cfg(test)]
    impl SystemBoard {
        /// Adds the marker a password manager puts next to a secret it copies.
        pub(super) fn mark_private(&self) -> bool {
            unsafe {
                let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, 4) else { return false };
                if !self.open() {
                    let _ = GlobalFree(Some(mem));
                    return false;
                }
                let ok = SetClipboardData(self.private_formats[0], Some(HANDLE(mem.0))).is_ok();
                let _ = CloseClipboard();
                if !ok {
                    let _ = GlobalFree(Some(mem));
                }
                ok
            }
        }

        /// Leaves the clipboard empty.
        pub(super) fn clear(&self) -> bool {
            unsafe {
                if !self.open() {
                    return false;
                }
                let ok = EmptyClipboard().is_ok();
                let _ = CloseClipboard();
                ok
            }
        }
    }

    impl Drop for SystemBoard {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }

    /// This PC's clipboard change counter (any thread, no window needed).
    pub fn system_seq() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    impl Board for SystemBoard {
        fn seq(&mut self) -> u32 {
            system_seq()
        }

        fn read(&mut self) -> Option<String> {
            unsafe {
                if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
                    return None;
                }
                if !self.open() {
                    return None;
                }
                let text = (|| {
                    if self.private_formats.iter().any(|&f| f != 0 && IsClipboardFormatAvailable(f).is_ok()) {
                        return None;
                    }
                    let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
                    let mem = HGLOBAL(h.0);
                    let units = (GlobalSize(mem) / 2).min(MAX_BYTES + 1);
                    let p = GlobalLock(mem) as *const u16;
                    if p.is_null() {
                        return None;
                    }
                    let all = std::slice::from_raw_parts(p, units);
                    // up to the terminating zero; none within the limit = too large
                    let text = all.iter().position(|&c| c == 0).map(|n| String::from_utf16_lossy(&all[..n]));
                    let _ = GlobalUnlock(mem);
                    text.filter(|t| t.len() <= MAX_BYTES)
                })();
                let _ = CloseClipboard();
                text
            }
        }

        fn write(&mut self, text: &str) -> Option<u32> {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).ok()?;
                let p = GlobalLock(mem) as *mut u16;
                if p.is_null() {
                    let _ = GlobalFree(Some(mem));
                    return None;
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                let _ = GlobalUnlock(mem);
                if !self.open() {
                    let _ = GlobalFree(Some(mem));
                    return None;
                }
                let ok = EmptyClipboard().is_ok() && SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0))).is_ok();
                let _ = CloseClipboard();
                if !ok {
                    // not taken by the clipboard: still ours to free
                    let _ = GlobalFree(Some(mem));
                    return None;
                }
                Some(system_seq())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board() -> SharedBoard {
        Arc::new(Mutex::new(MemoryBoard::default()))
    }

    /// Two sides wired to each other directly: what one sends, the other receives.
    fn pump(a: &mut (ClipSync, SharedBoard), b: &mut (ClipSync, SharedBoard)) {
        for _ in 0..3 {
            if let Some(t) = a.0.poll(&mut a.1) {
                b.0.incoming(&mut b.1, &t);
            }
            if let Some(t) = b.0.poll(&mut b.1) {
                a.0.incoming(&mut a.1, &t);
            }
        }
    }

    #[test]
    fn a_copy_goes_over_once_and_never_comes_back() {
        let (mut ba, mut bb) = (board(), board());
        ba.lock().unwrap().copy("before the session");
        let mut a = (ClipSync::new(&mut ba), ba.clone());
        let mut b = (ClipSync::new(&mut bb), bb.clone());
        pump(&mut a, &mut b);
        assert!(bb.lock().unwrap().writes.is_empty(), "what was there before the session stays on its computer");

        ba.lock().unwrap().copy("merhaba dünya");
        pump(&mut a, &mut b);
        assert_eq!(bb.lock().unwrap().writes, ["merhaba dünya"]);
        assert!(ba.lock().unwrap().writes.is_empty(), "not bounced back");

        bb.lock().unwrap().copy("öbür taraftan");
        pump(&mut a, &mut b);
        assert_eq!(ba.lock().unwrap().writes, ["öbür taraftan"]);
        assert_eq!(bb.lock().unwrap().writes.len(), 1);
        assert_eq!((a.0.counts, b.0.counts), (ClipCounts { sent: 1, received: 1 }, ClipCounts { sent: 1, received: 1 }));
    }

    #[test]
    fn a_clipboard_tool_putting_the_same_text_back_sends_nothing() {
        let (mut ba, mut bb) = (board(), board());
        let mut a = (ClipSync::new(&mut ba), ba.clone());
        let mut b = (ClipSync::new(&mut bb), bb.clone());
        ba.lock().unwrap().copy("x");
        pump(&mut a, &mut b);
        // Windows' clipboard history or a tool re-sets the received text on b: a new sequence number, same text
        bb.lock().unwrap().copy("x");
        // and a's user copies the same text once more
        ba.lock().unwrap().copy("x");
        pump(&mut a, &mut b);
        assert_eq!(bb.lock().unwrap().writes, ["x"]);
        assert!(ba.lock().unwrap().writes.is_empty());
        assert_eq!(a.0.counts.sent + b.0.counts.sent, 1);
    }

    #[test]
    fn the_same_text_copied_again_after_something_else_goes_over_again() {
        let (mut ba, mut bb) = (board(), board());
        let mut a = (ClipSync::new(&mut ba), ba.clone());
        let mut b = (ClipSync::new(&mut bb), bb.clone());
        ba.lock().unwrap().copy("x");
        pump(&mut a, &mut b);
        assert_eq!(bb.lock().unwrap().writes, ["x"]);
        // both users copy something that is not sent (a picture: no text here)
        bb.lock().unwrap().copy("");
        ba.lock().unwrap().copy("");
        pump(&mut a, &mut b);
        // a's user copies "x" once more: b's clipboard holds the picture now, so "x" must go again
        ba.lock().unwrap().copy("x");
        pump(&mut a, &mut b);
        assert_eq!(bb.lock().unwrap().writes, ["x", "x"]);
        assert_eq!(a.0.counts.sent, 2);
        assert!(ba.lock().unwrap().writes.is_empty(), "still not bounced back");
    }

    #[test]
    fn private_empty_and_huge_texts_stay() {
        let (mut ba, mut bb) = (board(), board());
        let mut a = (ClipSync::new(&mut ba), ba.clone());
        let mut b = (ClipSync::new(&mut bb), bb.clone());
        {
            let mut g = ba.lock().unwrap();
            g.copy("parola123");
            g.private = true;
        }
        pump(&mut a, &mut b);
        ba.lock().unwrap().copy("");
        pump(&mut a, &mut b);
        ba.lock().unwrap().copy(&"a".repeat(MAX_BYTES + 1));
        pump(&mut a, &mut b);
        assert!(bb.lock().unwrap().writes.is_empty());
        // too large from the other side (an older or a broken peer) is not written either
        b.0.incoming(&mut b.1, &"b".repeat(MAX_BYTES + 1));
        assert!(bb.lock().unwrap().writes.is_empty());
        // the largest allowed goes
        ba.lock().unwrap().copy(&"ç".repeat(MAX_BYTES / 2));
        pump(&mut a, &mut b);
        assert_eq!(bb.lock().unwrap().writes.len(), 1);
    }

    /// Another program copying sends the clipboard owner (the sharing thread's window) a message and waits for the
    /// answer: the thread must answer at once, not at its next poll. Only the window is used here, not the clipboard.
    #[test]
    fn the_sharing_thread_answers_its_window_at_once() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use windows::core::HSTRING;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, SendMessageTimeoutW, HWND_MESSAGE, SMTO_ABORTIFHUNG, WM_NULL};
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let tid = Arc::new(AtomicU32::new(0));
        let t2 = tid.clone();
        let t = std::thread::spawn(move || {
            let b = SystemBoard::new().expect("window");
            serve(b, system_seq(), rx, |_| true, &t2)
        });
        let t0 = std::time::Instant::now();
        while tid.load(Ordering::Acquire) == 0 {
            assert!(t0.elapsed().as_secs() < 3);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let title = HSTRING::from(format!("DuoScreen clipboard {}", tid.load(Ordering::Acquire)));
        let hwnd = unsafe { FindWindowExW(Some(HWND_MESSAGE), None, windows::core::w!("STATIC"), &title) }.expect("its window");
        for _ in 0..5 {
            let t1 = std::time::Instant::now();
            let mut res = 0usize;
            let r = unsafe { SendMessageTimeoutW(hwnd, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 2000, Some(&mut res)) };
            assert!(r.0 != 0, "answered");
            assert!(t1.elapsed() < POLL / 6, "answered at once: {:?}", t1.elapsed());
            std::thread::sleep(std::time::Duration::from_millis(70));
        }
        drop(tx);
        wake(tid.load(Ordering::Acquire));
        let t2 = std::time::Instant::now();
        t.join().unwrap();
        assert!(t2.elapsed() < POLL / 4, "woken, it ends at once");
    }

    /// The real clipboard code, read and write, without touching the user's clipboard: this test binary runs once more
    /// as a child that moves to a non-interactive window station (invisible, with a clipboard of its own, not the
    /// one of the user's desktop, WinSta0) and does the work there (`system_board_child`), leaving it empty.
    #[test]
    fn the_system_board_reads_and_writes_in_a_window_station_of_its_own() {
        // the user's clipboard: only its change counter is read, before and after
        let users = system_seq();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["clipboard::tests::system_board_child", "--exact", "--ignored", "--nocapture", "--test-threads=1"])
            .env("DUO_CLIPBOARD_CHILD", "1")
            .output()
            .unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success() && text.contains("1 passed"), "child: {text}");
        assert_eq!(system_seq(), users, "the user's clipboard was not changed");
    }

    #[test]
    #[ignore = "run by the_system_board_reads_and_writes_in_a_window_station_of_its_own, in a window station of its own"]
    fn system_board_child() {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::StationsAndDesktops::{CreateDesktopW, CreateWindowStationW, SetProcessWindowStation, SetThreadDesktop, DESKTOP_CONTROL_FLAGS};
        // never on the user's own window station
        assert!(std::env::var("DUO_CLIPBOARD_CHILD").is_ok(), "only as the child");
        const GENERIC_ALL: u32 = 0x1000_0000;
        unsafe {
            // unnamed: Windows names it (a normal user may not create named ones)
            let ws = CreateWindowStationW(windows::core::PCWSTR::null(), 0, GENERIC_ALL, None).expect("window station");
            SetProcessWindowStation(ws).expect("use it");
            let desk = CreateDesktopW(windows::core::w!("Test"), None, None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL, None).expect("desktop");
            SetThreadDesktop(desk).expect("this thread on it");
        }
        // before anything is written: this process really is on the new window station, not the user's WinSta0
        let name = unsafe {
            use windows::Win32::System::StationsAndDesktops::{GetProcessWindowStation, GetUserObjectInformationW, UOI_NAME};
            let ws = GetProcessWindowStation().expect("window station");
            let mut buf = [0u16; 128];
            GetUserObjectInformationW(HANDLE(ws.0), UOI_NAME, Some(buf.as_mut_ptr().cast()), 256, None).expect("its name");
            String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)])
        };
        assert!(!name.is_empty() && !name.eq_ignore_ascii_case("WinSta0"), "on {name}");
        eprintln!("window station {name}");
        let mut b = SystemBoard::new().expect("window");
        let s0 = b.seq();
        let text = "Merhaba\r\nğüşıöç İ · 😀 · \"tırnak\"";
        let s1 = b.write(text).expect("written");
        assert_ne!(s1, s0);
        assert_eq!(b.seq(), s1);
        assert_eq!(b.read().as_deref(), Some(text), "the same text back, every character");
        // what a password manager marks is never read
        assert!(b.mark_private());
        assert_eq!(b.read(), None);
        // larger than the limit: stays
        let big = "x".repeat(MAX_BYTES + 1);
        b.write(&big).expect("written");
        assert_eq!(b.read(), None);
        let just = "y".repeat(MAX_BYTES);
        b.write(&just).expect("written");
        assert_eq!(b.read().map(|t| t.len()), Some(MAX_BYTES));
        // and through the sharing logic: a write is not taken for a copy of this side's user
        let mut sync = ClipSync::new(&mut b);
        sync.incoming(&mut b, "from the other side");
        assert_eq!(sync.poll(&mut b), None);
        assert_eq!(b.read().as_deref(), Some("from the other side"));
        // this window station's clipboard (shared by this logon's background processes) is left empty
        assert!(b.clear());
        assert_eq!(b.read(), None);
    }

    /// Only the sequence number is read here: the tests never read or change this PC's real clipboard (the user's
    /// clipboard, shared with the remote desktop client).
    #[test]
    fn the_system_board_opens_and_reports_a_sequence_number() {
        let mut b = SystemBoard::new().expect("message-only window");
        let _ = b.seq();
        drop(b);
    }
}
