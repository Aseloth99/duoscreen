//! The global shortcut (Ctrl+Alt+D by default): a thread of its own holds it with Windows while the setting is on
//! and reports each press. Another program may own the same keys: then the state is TAKEN (the settings page says
//! so) and the registration is tried again every few seconds.
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT};
use windows::Win32::UI::WindowsAndMessaging::{MsgWaitForMultipleObjects, PeekMessageW, MSG, PM_REMOVE, QS_ALLINPUT, WM_HOTKEY};

/// Ctrl+Alt+D ("DuoScreen").
pub const DEFAULT: (HOT_KEY_MODIFIERS, u32) = (HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0), 0x44);
const ID: i32 = 0x0D50;
const RETRY: Duration = Duration::from_secs(10);

/// The shortcut's state: not wanted (or not tried yet), held by DuoScreen, wanted but another program owns it.
pub const OFF: u8 = 0;
pub const HELD: u8 = 1;
pub const TAKEN: u8 = 2;

/// Runs until `stop`: holds `keys` while `wanted()` is true and calls `pressed()` on every press (on this thread).
pub fn run(keys: (HOT_KEY_MODIFIERS, u32), wanted: impl Fn() -> bool, pressed: impl Fn(), stop: &AtomicBool, state: &AtomicU8) {
    let register = || unsafe { RegisterHotKey(None, ID, keys.0 | MOD_NOREPEAT, keys.1) }.is_ok();
    run_with(register, RETRY, wanted, pressed, stop, state);
}

/// `run` with the registration given (the tests stand in "another program owns the keys").
fn run_with(register: impl Fn() -> bool, retry: Duration, wanted: impl Fn() -> bool, pressed: impl Fn(), stop: &AtomicBool, state: &AtomicU8) {
    let mut registered = false;
    let mut last_try: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        let want = wanted();
        if want && !registered && last_try.is_none_or(|t| t.elapsed() >= retry) {
            last_try = Some(Instant::now());
            registered = register();
            state.store(if registered { HELD } else { TAKEN }, Ordering::Relaxed);
        } else if !want && registered {
            unsafe {
                let _ = UnregisterHotKey(None, ID);
            }
            registered = false;
            state.store(OFF, Ordering::Relaxed);
        } else if !want {
            last_try = None;
            state.store(OFF, Ordering::Relaxed);
        }
        unsafe {
            let _ = MsgWaitForMultipleObjects(None, false, 250, QS_ALLINPUT);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_HOTKEY && msg.wParam.0 == ID as usize {
                    pressed();
                }
            }
        }
    }
    if registered {
        unsafe {
            let _ = UnregisterHotKey(None, ID);
        }
    }
    state.store(OFF, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use windows::Win32::UI::Input::KeyboardAndMouse::MOD_SHIFT;

    #[test]
    fn the_shortcut_is_held_only_while_wanted_and_let_go_at_the_end() {
        // Ctrl+Alt+Shift+F24: no keyboard has it, so no program owns it and the test never presses anything
        let keys = (HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0), 0x87);
        let (stop, state, want) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU8::new(OFF)), Arc::new(AtomicBool::new(true)));
        let (s2, a2, w2) = (stop.clone(), state.clone(), want.clone());
        let t = std::thread::spawn(move || run(keys, || w2.load(Ordering::Relaxed), || {}, &s2, &a2));
        let wait = |v: u8| {
            let t0 = Instant::now();
            while state.load(Ordering::Relaxed) != v {
                assert!(t0.elapsed() < Duration::from_secs(3), "the state never became {v}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait(HELD);
        want.store(false, Ordering::Relaxed);
        wait(OFF);
        want.store(true, Ordering::Relaxed);
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap();
        assert_eq!(state.load(Ordering::Relaxed), OFF);
        // let go for real: this thread can take the same keys now
        unsafe {
            assert!(RegisterHotKey(None, 7, keys.0 | MOD_NOREPEAT, keys.1).is_ok());
            let _ = UnregisterHotKey(None, 7);
        }
    }

    #[test]
    fn keys_owned_by_another_program_say_so_and_are_tried_again() {
        use std::sync::atomic::AtomicU32;
        let (stop, state, tries) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU8::new(OFF)), Arc::new(AtomicU32::new(0)));
        let (s2, a2, t2) = (stop.clone(), state.clone(), tries.clone());
        // the first two tries fail (another owner), the third succeeds
        let t = std::thread::spawn(move || {
            let register = || t2.fetch_add(1, Ordering::Relaxed) >= 2;
            run_with(register, Duration::from_millis(100), || true, || {}, &s2, &a2)
        });
        let t0 = Instant::now();
        while state.load(Ordering::Relaxed) != TAKEN {
            assert!(t0.elapsed() < Duration::from_secs(3), "never TAKEN");
            std::thread::sleep(Duration::from_millis(5));
        }
        while state.load(Ordering::Relaxed) != HELD {
            assert!(t0.elapsed() < Duration::from_secs(5), "never held after the owner let go");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(tries.load(Ordering::Relaxed), 3, "tried again only after the pause");
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap();
        assert_eq!(state.load(Ordering::Relaxed), OFF);
    }
}
