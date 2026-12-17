//! "Sunum Modu: Paylaşırken Bildirimleri Gizle": while a session shows this screen on the other computer, no notice
//! should pop up on it.
//!
//! **What it does not do: switch Windows' "Rahatsız Etme" / Focus Assist itself.** Windows has no documented way for
//! an app to turn it on: it lives in undocumented WNF state (`WNF_SHEL_QUIETHOURS_*`) and the shell's private
//! CloudStore data, whose layout changes between Windows builds; writing those could leave the user's notifications
//! off for good after a crash, or break with an update. So DuoScreen only uses what is documented and safe:
//! - its own notices (the "Dosya Aktarımı" toast) wait while the session runs and the last one is shown when it ends
//!   ([`ToastGate`]);
//! - it asks Windows, read only (`SHQueryUserNotificationState`), whether Windows already holds notifications back
//!   (Focus Assist / quiet time where Windows reports it, presentation mode, a full-screen app);
//! - when it does not, and the shared screen is a mirrored one (Windows' notifications appear there), the status card
//!   suggests turning on "Rahatsız Etme" with a button that opens Windows' own page for it (`ms-settings:quiethours`).
//!
//! Since nothing of Windows is changed, there is nothing to restore after a session or a crash (no marker file like
//! extend.json is needed): the gate is in memory and goes with the process.
use serde::Serialize;

use crate::status::Phase;
use duo_core::config::Role;

/// Asks Windows (read only) whether it holds notifications back now; None = it could not be asked.
pub trait NotificationOs {
    fn windows_holds_notifications(&self) -> Option<bool>;
}

/// The real one: `SHQueryUserNotificationState`.
pub struct WindowsNotifications;

impl NotificationOs for WindowsNotifications {
    fn windows_holds_notifications(&self) -> Option<bool> {
        duo_media::sched::notifications_held()
    }
}

/// What the UI shows and the app does (JSON names = api.ts `Presentation`).
#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PresentationStatus {
    /// The setting is on and a session runs: DuoScreen's own notices wait until it ends.
    pub active: bool,
    /// Windows' own notifications on the shared screen: "held" (Windows already holds them back), "hint" (they may
    /// show: the card suggests "Rahatsız Etme"), "" (not shared, or not active).
    pub windows: String,
}

/// The status now: `enabled` = the setting, `mirror` = the sender shares a monitor of this PC ("Yansıt"; while
/// extending, Windows' notifications appear on the primary monitor, not on the shared virtual one).
pub fn status(enabled: bool, role: Role, phase: Phase, mirror: bool, os: &dyn NotificationOs) -> PresentationStatus {
    let session = matches!(phase, Phase::Streaming | Phase::Paused);
    if !enabled || !session || role == Role::None {
        return PresentationStatus::default();
    }
    let windows = if role == Role::Sender && mirror {
        match os.windows_holds_notifications() {
            Some(true) => "held",
            _ => "hint",
        }
    } else {
        ""
    };
    PresentationStatus { active: true, windows: windows.into() }
}

/// DuoScreen's own notices while presenting: the newest one waits and is shown when the session ends (if no newer
/// outcome replaced it meanwhile); older ones are not news any more.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToastGate {
    held: Option<u64>,
}

impl ToastGate {
    /// Outcome `seq` wants a notice: true = show it now; false = it waits (`active`).
    pub fn offer(&mut self, seq: u64, active: bool) -> bool {
        if active {
            self.held = Some(seq);
            false
        } else {
            self.held = None;
            true
        }
    }

    /// Called on every tick with the newest outcome's number: true = show the waiting notice now (once).
    pub fn release(&mut self, active: bool, newest: u64) -> bool {
        if active {
            return false;
        }
        matches!(self.held.take(), Some(s) if s == newest)
    }

    pub fn holding(&self) -> bool {
        self.held.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A fake Windows: says what it is told and counts the questions (nothing is ever changed).
    struct FakeOs {
        held: Option<bool>,
        asked: Cell<u32>,
    }
    impl NotificationOs for FakeOs {
        fn windows_holds_notifications(&self) -> Option<bool> {
            self.asked.set(self.asked.get() + 1);
            self.held
        }
    }
    fn os(held: Option<bool>) -> FakeOs {
        FakeOs { held, asked: Cell::new(0) }
    }

    #[test]
    fn active_only_with_the_setting_and_a_running_session() {
        let o = os(Some(false));
        for ph in [Phase::Idle, Phase::Searching, Phase::Connecting, Phase::Pairing, Phase::Error] {
            assert_eq!(status(true, Role::Sender, ph, true, &o), PresentationStatus::default(), "{ph:?}");
        }
        assert_eq!(status(false, Role::Sender, Phase::Streaming, true, &o), PresentationStatus::default());
        assert_eq!(o.asked.get(), 0, "Windows is not even asked then");
        assert!(status(true, Role::Sender, Phase::Streaming, true, &o).active);
        assert!(status(true, Role::Sender, Phase::Paused, true, &o).active, "the picture closed over there, the session runs");
        assert!(status(true, Role::Receiver, Phase::Streaming, false, &o).active, "the receiver's own notices wait too");
    }

    #[test]
    fn the_rahatsiz_etme_hint_only_where_windows_notifications_would_be_shared() {
        // mirroring: Windows' notifications land on the shared screen
        assert_eq!(status(true, Role::Sender, Phase::Streaming, true, &os(Some(false))).windows, "hint");
        assert_eq!(status(true, Role::Sender, Phase::Streaming, true, &os(None)).windows, "hint", "not known: the hint");
        assert_eq!(status(true, Role::Sender, Phase::Streaming, true, &os(Some(true))).windows, "held");
        // extending: they appear on the primary monitor, not on the virtual one
        let o = os(Some(false));
        assert_eq!(status(true, Role::Sender, Phase::Streaming, false, &o).windows, "");
        // the receiver shows the other computer's screen, not its own
        assert_eq!(status(true, Role::Receiver, Phase::Streaming, true, &o).windows, "");
        assert_eq!(o.asked.get(), 0);
    }

    #[test]
    fn the_newest_notice_waits_for_the_session_end_and_shows_once() {
        let mut g = ToastGate::default();
        // no session: at once
        assert!(g.offer(1, false));
        assert!(!g.release(false, 1), "nothing waits");
        // during a session: two outcomes, the newer replaces the older
        assert!(!g.offer(2, true));
        assert!(!g.offer(3, true));
        assert!(g.holding());
        assert!(!g.release(true, 3), "still presenting");
        // the session ends: shown once
        assert!(g.release(false, 3));
        assert!(!g.release(false, 3));
        assert!(!g.holding());
        // a waiting notice that a newer outcome (not wanted as a notice) replaced is not shown
        assert!(!g.offer(4, true));
        assert!(!g.release(false, 5));
        assert!(!g.holding(), "forgotten, not kept for later");
        // the app quits or crashes while one waits: nothing of Windows was changed, nothing to restore
    }
}
