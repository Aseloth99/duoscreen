//! Time: QueryPerformanceCounter in microseconds (same clock for every process on the PC) and a precise sleep
//! that does not spin (a high-resolution waitable timer: ~0.5 ms accuracy, no busy loop).
use std::sync::OnceLock;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject};

static FREQ: OnceLock<i64> = OnceLock::new();

pub fn now_us() -> u64 {
    let f = *FREQ.get_or_init(|| {
        let mut f = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut f);
        }
        f.max(1)
    });
    let mut c = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut c);
    }
    ((c as i128) * 1_000_000 / (f as i128)) as u64
}

const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
const TIMER_ALL_ACCESS: u32 = 0x001F_0003;

/// One per thread that paces work (sender's network thread, capture loop).
pub struct PreciseSleeper {
    timer: Option<HANDLE>,
}

unsafe impl Send for PreciseSleeper {}

impl Default for PreciseSleeper {
    fn default() -> Self {
        Self::new()
    }
}

impl PreciseSleeper {
    pub fn new() -> Self {
        // Windows 10 1803+: high resolution timer without changing the system timer resolution
        let timer = unsafe {
            CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS).ok()
        };
        PreciseSleeper { timer }
    }

    pub fn is_high_resolution(&self) -> bool {
        self.timer.is_some()
    }

    /// Sleeps until `target` (µs on [`now_us`]'s clock). Returns at once if it already passed.
    pub fn sleep_until(&self, target: u64) {
        let now = now_us();
        if target <= now {
            return;
        }
        self.sleep_for(target - now);
    }

    pub fn sleep_for(&self, us: u64) {
        if us == 0 {
            return;
        }
        if let Some(t) = self.timer {
            let due: i64 = -((us as i64) * 10);
            unsafe {
                if SetWaitableTimer(t, &due, 0, None, None, false).is_ok() {
                    let _ = WaitForSingleObject(t, 1000);
                    return;
                }
            }
        }
        std::thread::sleep(Duration::from_micros(us));
    }
}

impl Drop for PreciseSleeper {
    fn drop(&mut self) {
        if let Some(t) = self.timer.take() {
            unsafe {
                let _ = CloseHandle(t);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_moves_forward() {
        let a = now_us();
        std::thread::sleep(Duration::from_millis(2));
        assert!(now_us() >= a + 1500);
    }

    #[test]
    fn precise_sleep_is_close_and_never_early() {
        let s = PreciseSleeper::new();
        let mut late_all = vec![];
        for _ in 0..20 {
            let t0 = now_us();
            s.sleep_until(t0 + 2_000);
            let late = now_us() as i64 - (t0 as i64 + 2_000);
            assert!(late >= -100, "woke {late} µs early");
            late_all.push(late);
        }
        // the point is "not 15.6 ms" (the default timer tick); a busy machine (builds running) may hold up a wake-up
        // or two, so the median is what is judged, not the worst one
        late_all.sort_unstable();
        let median = late_all[late_all.len() / 2];
        assert!(median < 6_000, "median lateness {median} µs, all {late_all:?} (high-res timer: {})", s.is_high_resolution());
    }
}
