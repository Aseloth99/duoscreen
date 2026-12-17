//! DuoScreen media on Windows: capture (Desktop Duplication + pointer), Media Foundation hardware encode and
//! hardware/software decode, Direct3D 11 presentation with a separately drawn cursor, scheduling helpers.
//!
//! The picture never leaves the GPU on the fast path: capture texture -> video processor (BGRA -> NV12) -> encoder
//! MFT; decoder MFT -> video processor (NV12 -> BGRA) -> swap chain. Only the software decoder (no usable GPU decoder
//! on the second PC) goes through system memory.
pub mod audio;
pub mod caps;
pub mod capture;
pub mod clipboard;
pub mod clock;
pub mod crashlog;
pub mod decode;
pub mod encode;
pub mod gfx;
pub mod hotkey;
pub mod input;
pub mod monitors;
pub mod overlay;
pub mod present;
pub mod shellfiles;
pub mod sched;
pub mod stages;
pub mod synth;
pub mod vdisplay;
pub mod yuv;

use windows::Win32::Media::MediaFoundation::{MFStartup, MFSTARTUP_FULL, MF_VERSION};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

/// Moves COM interfaces to another thread. Everything here runs in the multithreaded apartment and the D3D11
/// device is multithread-protected, so the interfaces are safe to use from the thread they are moved to.
pub struct AssertSend<T>(pub T);
unsafe impl<T> Send for AssertSend<T> {}

/// Releases objects (codec MFTs, their device managers) a few seconds later on a background thread. A driver's
/// codec may still run a work item of its own right after it was shut down; if its last reference goes away at
/// that moment, that work item touches freed memory (seen as a rare crash in an RTWorkQ thread pool thread while
/// sessions ended in the loopback tests). Holding the reference a little longer costs nothing.
pub fn release_later<T: 'static>(x: T) {
    use std::sync::mpsc::{channel, Sender};
    use std::sync::{Mutex, OnceLock};
    type Item = (u64, Box<dyn Send>);
    static TX: OnceLock<Mutex<Sender<Item>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = channel::<Item>();
        let _ = std::thread::Builder::new().name("duo-release-later".into()).spawn(move || {
            com_init();
            let mut held: std::collections::VecDeque<Item> = Default::default();
            loop {
                match rx.recv_timeout(std::time::Duration::from_millis(250)) {
                    Ok(i) => held.push_back(i),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => break,
                }
                let now = clock::now_us();
                while held.front().is_some_and(|h| h.0 <= now) {
                    held.pop_front();
                }
            }
        });
        Mutex::new(tx)
    });
    let item: Item = (clock::now_us() + 3_000_000, Box::new(AssertSend(x)));
    if let Ok(t) = tx.lock() {
        let _ = t.send(item);
    }
}

/// At the start of every thread that touches COM / Media Foundation.
pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

/// Once per process.
pub fn init() -> anyhow::Result<()> {
    com_init();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
    Ok(())
}

/// Per-monitor DPI awareness for the process (Desktop Duplication's BGRA path and correct monitor sizes need it).
/// The app's manifest does the same; this is for the command-line tool. Harmless if already set.
pub fn set_dpi_aware() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
}

/// Readable text of a Windows error (HRESULT message in the system language, plus the code).
pub fn win_err(e: &windows::core::Error) -> String {
    let m = e.message();
    let m = m.trim();
    if m.is_empty() {
        format!("0x{:08X}", e.code().0 as u32)
    } else {
        format!("{m} (0x{:08X})", e.code().0 as u32)
    }
}
