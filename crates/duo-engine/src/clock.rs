//! Time and thread scheduling for the platform-independent parts of the engine (protocol, sessions, sockets).
//!
//! On Windows these are exactly `duo_media`'s (QueryPerformanceCounter, the high-resolution waitable timer, MMCSS and
//! the 1 ms timer resolution). Elsewhere (the Android receiver, `crates/duo-android`) a monotonic clock and plain
//! sleeps stand in; the scheduling hints do nothing there.
#[cfg(windows)]
pub use duo_media::clock::{now_us, PreciseSleeper};
#[cfg(windows)]
pub use duo_media::sched::{MmcssGuard, TimerResolution};

#[cfg(not(windows))]
pub use portable::*;

#[cfg(not(windows))]
mod portable {
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    static START: OnceLock<Instant> = OnceLock::new();

    /// Microseconds on a monotonic clock (the same clock for every thread of the process). The epoch is arbitrary;
    /// the other side's clock is related to it by `duo_core::link::ClockOffset`.
    pub fn now_us() -> u64 {
        // starts at 1 s so that "0" never looks like a real time
        START.get_or_init(Instant::now).elapsed().as_micros() as u64 + 1_000_000
    }

    /// A sleep until a point on [`now_us`]'s clock (the OS timer here: about 0.1 ms late on Linux / Android).
    #[derive(Default)]
    pub struct PreciseSleeper;

    impl PreciseSleeper {
        pub fn new() -> Self {
            PreciseSleeper
        }

        pub fn is_high_resolution(&self) -> bool {
            true
        }

        pub fn sleep_until(&self, target: u64) {
            let now = now_us();
            if target > now {
                self.sleep_for(target - now);
            }
        }

        pub fn sleep_for(&self, us: u64) {
            if us > 0 {
                std::thread::sleep(Duration::from_micros(us));
            }
        }
    }

    /// Windows' MMCSS task: nothing to join elsewhere.
    pub struct MmcssGuard;

    impl MmcssGuard {
        pub fn join(_task: &str) -> Option<MmcssGuard> {
            None
        }
    }

    /// Windows' 1 ms timer resolution: the default elsewhere.
    pub struct TimerResolution;

    impl TimerResolution {
        pub fn one_ms() -> TimerResolution {
            TimerResolution
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_moves_forward_and_sleeps_are_never_early() {
        let a = now_us();
        assert!(a > 0);
        let s = PreciseSleeper::new();
        let t0 = now_us();
        s.sleep_until(t0 + 2_000);
        assert!(now_us() >= t0 + 1_900, "woke early");
        assert!(now_us() > a);
    }
}
