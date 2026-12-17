//! Scheduling: process priority, MMCSS thread characteristics and "keep the display awake while streaming".
//!
//! Only safe levels are used: ABOVE_NORMAL for the process (never HIGH or REALTIME, which can starve the system),
//! and MMCSS tasks, which Windows itself bounds (the MMCSS service throttles them so other threads still run).
use windows::core::HSTRING;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, GetCurrentProcess, SetPriorityClass,
    ABOVE_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
};

/// Above-normal priority for the whole process (on) or back to normal (off). Returns whether it worked.
pub fn set_process_priority(raised: bool) -> bool {
    let class = if raised { ABOVE_NORMAL_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS };
    unsafe { SetPriorityClass(GetCurrentProcess(), class).is_ok() }
}

/// The calling thread joins an MMCSS task ("Capture", "Playback", "Games", ...) until dropped.
pub struct MmcssGuard(HANDLE);

impl MmcssGuard {
    pub fn join(task: &str) -> Option<MmcssGuard> {
        let mut index = 0u32;
        unsafe { AvSetMmThreadCharacteristicsW(&HSTRING::from(task), &mut index).ok().map(MmcssGuard) }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

/// 1 ms timer resolution for this process while alive (socket timeouts and sleeps of the media threads; the
/// default 15.6 ms tick would delay loss repair). Windows 10 2004+ applies it to this process only.
pub struct TimerResolution(());

impl TimerResolution {
    pub fn one_ms() -> TimerResolution {
        unsafe {
            windows::Win32::Media::timeBeginPeriod(1);
        }
        TimerResolution(())
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        unsafe {
            windows::Win32::Media::timeEndPeriod(1);
        }
    }
}

/// This PC runs on its battery now (a laptop off the charger). Read-only; false when Windows cannot tell.
pub fn on_battery() -> bool {
    let mut s = windows::Win32::System::Power::SYSTEM_POWER_STATUS::default();
    unsafe { windows::Win32::System::Power::GetSystemPowerStatus(&mut s).is_ok() && s.ACLineStatus == 0 }
}

/// The battery as Windows reports it (read only): off the charger, the level (None = no battery or unknown) and
/// whether Windows' battery saver is on (`SystemStatusFlag`, Windows 10 and later).
pub fn power_reading() -> duo_core::power::PowerReading {
    let mut s = windows::Win32::System::Power::SYSTEM_POWER_STATUS::default();
    if unsafe { windows::Win32::System::Power::GetSystemPowerStatus(&mut s).is_err() } {
        return duo_core::power::PowerReading::default();
    }
    // BatteryFlag 128 = no system battery; 255 = unknown; BatteryLifePercent 255 = unknown
    let has_battery = s.BatteryFlag != 128 && s.BatteryFlag != 255;
    duo_core::power::PowerReading {
        on_battery: s.ACLineStatus == 0,
        percent: (has_battery && s.BatteryLifePercent <= 100).then_some(s.BatteryLifePercent),
        saver: s.SystemStatusFlag == 1,
    }
}

/// Whether Windows itself holds notifications back now (SHQueryUserNotificationState, documented and read only):
/// presentation mode, quiet time / Focus Assist where Windows reports it that way, a full-screen game or app. None =
/// it could not be asked. Nothing is changed.
pub fn notifications_held() -> Option<bool> {
    use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_APP, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_QUIET_TIME, QUNS_RUNNING_D3D_FULL_SCREEN};
    let s = unsafe { SHQueryUserNotificationState() }.ok()?;
    Some([QUNS_PRESENTATION_MODE, QUNS_QUIET_TIME, QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_APP].contains(&s))
}

/// Keeps the display and the system awake while the calling thread lives (or until called with false).
/// It is a request of this process, not a setting: Windows forgets it when the thread or the process ends.
pub fn keep_awake(on: bool) {
    unsafe {
        let flags = if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { ES_CONTINUOUS };
        let _ = SetThreadExecutionState(flags);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_status_reads() {
        // a desktop PC is never on battery; a laptop may be either: only that the call works
        let _ = on_battery();
        let r = power_reading();
        assert!(r.percent.is_none_or(|p| p <= 100));
        let _ = notifications_held();
    }

    #[test]
    fn mmcss_join_and_leave() {
        // the MMCSS service may be disabled on some systems; then joining returns None and that is fine
        if let Some(g) = MmcssGuard::join("Capture") {
            drop(g);
        }
        assert!(MmcssGuard::join("No Such Task 123").is_none());
    }
}
