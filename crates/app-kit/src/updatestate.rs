//! Where an update stands: which version is on offer, what is happening to it (nothing / downloading / downloaded /
//! installing / failed), whether anybody wants it installed right now, and what an install waits for.
//!
//! Each app says what its moments are:
//! * `session`: something an install would cut off (a transfer, a job, an open form). A downloaded update waits until
//!   it is over, or goes in at once with "Install Now".
//! * `window`: the main window is on screen, or the user is active. Only the automatic mode waits for a quiet moment;
//!   an update the user asked for does not.
//!
//! The periodic check, the background download of the automatic mode, Settings > Updates and the tray menu all look
//! at (and press buttons on) this one machine, so there is exactly one download at a time. No windows, no network and
//! no clock in here, which is what makes the rules testable (see the tests); lib.rs runs the worker thread that asks
//! it what to do next.

use crate::updater::{Downloaded, Offer, UpdErr};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Serialised as `{"state": "failed", "error": "..."}` (`error` only for a failure).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(tag = "state", content = "error", rename_all = "camelCase")]
pub enum Phase {
    #[default]
    Idle,
    Downloading,
    /// Downloaded and verified, waiting: for the session to end, for the window to be hidden (automatic mode), or for
    /// the install that is about to start.
    Ready,
    Installing,
    Failed(String),
}

/// What the app is doing right now, as far as an install is concerned.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Moment {
    /// Something is going on that an install would cut off.
    pub session: bool,
    /// The main window is on screen, or the user is active (the automatic mode waits).
    pub window: bool,
}

/// What `start` did.
#[derive(Debug, PartialEq)]
pub enum Start {
    /// A new job was begun: the caller must run `lib.rs::run_update_job` on a thread.
    Spawn,
    /// A job is already running (and, for the user's press, will install as soon as it may).
    Joined,
    /// Already installing.
    Installing,
    NoOffer,
    /// The user said "Later" to this very version: the automatic mode leaves it alone (only the button installs it).
    Declined,
}

/// What the worker should do next.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// Nothing to install (the offer is gone, or it was put off): end the job.
    Stop,
    /// No download for the offered version yet.
    Download,
    /// Downloaded, but not now (a session is running, or the automatic mode waits for the window to close).
    Wait,
    Install,
}

/// What became of a finished download.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Ready,
    /// The offer changed while it was coming in: that file is no use, ask again what to do.
    Stale,
    /// The user stopped it; the job is over.
    Cancelled,
    /// It failed; the job is over (the phase says why).
    Failed,
}

/// What a downloaded (or downloading) update waits for before it is installed, for the UI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Waiting {
    Nothing,
    /// Something is going on: the install comes when it is over (or with "Install Now").
    Session,
    /// The automatic mode waits for a quiet moment.
    Window,
}

impl Waiting {
    pub fn code(self) -> &'static str {
        match self {
            Waiting::Nothing => "",
            Waiting::Session => "session",
            Waiting::Window => "window",
        }
    }
}

/// Everything the UI shows about updates (Settings > Updates, the title-bar indicator); the JSON of the
/// "..://update" event and of `get_update` (`UpdateStatus` in src/lib/api.ts).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub current: String,
    pub offer: Option<Offer>,
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
    pub waiting_for: &'static str,
    pub updated_from: String,
    pub dev: bool,
}

#[derive(Default)]
struct Inner {
    offer: Option<Offer>,
    phase: Phase,
    pkg: Option<Downloaded>,
    /// A worker thread is alive (downloading, waiting or installing).
    job: bool,
    /// The job was begun by the automatic mode (it waits for a quiet moment unless `install_now`).
    auto: bool,
    /// The user pressed Update: install as soon as the download is verified and no session runs.
    install_now: bool,
    /// The user pressed "Install Now" while a session runs: install even though it ends the session.
    force: bool,
    /// The download was gone before it could go in, and is fetched once more (see `next_step`).
    again: bool,
    /// The user stopped the download, but the worker has not noticed yet (it may sit in a stalled read).
    cancelling: bool,
    /// The version the user said "Later" to (lib.rs keeps it in a file, so it survives a restart). The automatic mode
    /// skips exactly this version; a newer one is handled as usual again, and "Update" always works.
    declined: Option<String>,
    /// Bytes received / expected (0 = unknown) of the running download.
    done: u64,
    total: u64,
}

impl Inner {
    /// The offer is the version the user put off (a mandatory update can't be put off).
    fn offer_declined(&self) -> bool {
        match (&self.offer, &self.declined) {
            (Some(o), Some(d)) => !o.mandatory && o.version == *d,
            _ => false,
        }
    }

    fn clear_wish(&mut self) {
        self.install_now = false;
        self.force = false;
    }
}

pub struct UpdateState {
    inner: Mutex<Inner>,
    /// Read by the download between two chunks.
    cancel: Arc<AtomicBool>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self::new()
    }
}

fn discard(pkg: Option<Downloaded>) {
    if let Some(p) = pkg {
        let _ = std::fs::remove_file(p.path);
    }
}

impl UpdateState {
    pub fn new() -> Self {
        Self { inner: Mutex::new(Inner::default()), cancel: Arc::new(AtomicBool::new(false)) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn offer(&self) -> Option<Offer> {
        self.lock().offer.clone()
    }

    pub fn phase(&self) -> Phase {
        self.lock().phase.clone()
    }

    /// What an earlier run remembered (None / an empty text = nothing).
    pub fn set_declined(&self, version: Option<String>) {
        self.lock().declined = version.filter(|v| !v.is_empty());
    }

    /// Is this the version the user put off? (A mandatory update can't be put off.)
    pub fn is_declined(&self, version: &str, mandatory: bool) -> bool {
        !mandatory && self.lock().declined.as_deref() == Some(version)
    }

    /// "Later": the offered version is remembered, and an automatic job that is downloading it or waiting to install
    /// it stops (the indicator and the tray entry stay; a download that is already here is kept for the button).
    /// Returns the version when this is news (to be saved), None otherwise: nothing on offer, a mandatory update, an
    /// install that is already running, or the same version put off again.
    pub fn decline(&self) -> Option<String> {
        let mut g = self.lock();
        let offer = g.offer.as_ref()?;
        if offer.mandatory || g.phase == Phase::Installing {
            return None;
        }
        let version = offer.version.clone();
        g.clear_wish();
        if g.phase == Phase::Downloading {
            g.cancelling = true;
            g.phase = Phase::Idle;
            self.cancel.store(true, Ordering::SeqCst);
        }
        if g.declined.as_deref() == Some(version.as_str()) {
            return None;
        }
        g.declined = Some(version.clone());
        Some(version)
    }

    /// The flag the download polls.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    /// The download's progress (bytes so far, expected total or 0).
    pub fn set_progress(&self, done: u64, total: u64) {
        let mut g = self.lock();
        g.done = done;
        g.total = total;
    }

    /// A server answer. Returns whether the offer itself changed.
    pub fn set_offer(&self, offer: Option<Offer>) -> bool {
        let mut g = self.lock();
        let changed = g.offer != offer;
        let version = |o: &Option<Offer>| o.as_ref().map(|o| o.version.clone());
        let new_version = version(&offer);
        // A download of another version than the one on offer is of no use any more.
        if g.pkg.as_ref().map(|p| Some(p.version.clone())).is_some_and(|v| v != new_version) && g.phase != Phase::Installing {
            discard(g.pkg.take());
        }
        // A result (error / "downloaded") that belonged to another version is stale.
        if !g.job && matches!(g.phase, Phase::Failed(_) | Phase::Ready) && version(&g.offer) != new_version {
            g.phase = Phase::Idle;
        }
        g.offer = offer;
        changed
    }

    /// "Update" pressed (`manual`) or the automatic mode wants the update. The caller starts the worker on `Spawn`.
    pub fn start(&self, manual: bool) -> Start {
        let mut g = self.lock();
        if g.offer.is_none() {
            return Start::NoOffer;
        }
        if g.phase == Phase::Installing {
            return Start::Installing;
        }
        if g.cancelling {
            // The user stopped the download a moment ago and the worker is still winding down. The automatic mode
            // respects that; a new press of the button takes the stop back: the same download simply goes on.
            if !manual {
                return Start::Joined;
            }
            g.cancelling = false;
            g.install_now = true;
            g.declined = None;
            g.phase = Phase::Downloading;
            self.cancel.store(false, Ordering::SeqCst);
            return Start::Joined;
        }
        if manual {
            g.install_now = true;
            // The button takes a "Later" back.
            g.declined = None;
        } else if g.offer_declined() {
            return Start::Declined;
        }
        if g.job {
            return Start::Joined;
        }
        g.job = true;
        g.again = false;
        g.auto = !manual;
        self.cancel.store(false, Ordering::SeqCst);
        let have = g.pkg.as_ref().map(|p| &p.version) == g.offer.as_ref().map(|o| &o.version);
        g.phase = if have { Phase::Ready } else { Phase::Downloading };
        if !have {
            g.done = 0;
            g.total = 0;
        }
        Start::Spawn
    }

    /// "Install Now" while a session holds a downloaded update back: install it anyway (the session ends). Only for a
    /// download that is here and waiting; returns whether that was the case.
    pub fn force_install(&self) -> bool {
        let mut g = self.lock();
        if g.phase != Phase::Ready || !g.job {
            return false;
        }
        g.force = true;
        g.install_now = true;
        g.declined = None;
        true
    }

    /// The worker asks what to do.
    pub fn next_step(&self, m: Moment) -> Step {
        let mut g = self.lock();
        // Put off by the user: an automatic job has nothing to do with this version any more.
        if !g.install_now && !g.cancelling && g.offer_declined() {
            return Step::Stop;
        }
        match (&g.offer, &g.pkg) {
            (None, _) => Step::Stop,
            // It may wait for days, and %TEMP% gets cleaned: fetched again instead of failing. Only once per job: what
            // takes it away every time (a virus scanner) must not make this an endless download.
            (Some(o), Some(p)) if p.version == o.version && !g.again && !p.path.exists() => {
                g.again = true;
                Step::Download
            }
            (Some(o), Some(p)) if p.version == o.version => {
                let wanted = g.install_now || (g.auto && !m.window);
                if g.force || (wanted && !m.session) {
                    Step::Install
                } else {
                    Step::Wait
                }
            }
            (Some(_), _) => Step::Download,
        }
    }

    /// What the install waits for right now (shown while downloading and once downloaded).
    pub fn waiting(&self, m: Moment) -> Waiting {
        let g = self.lock();
        if !matches!(g.phase, Phase::Downloading | Phase::Ready) || g.force {
            return Waiting::Nothing;
        }
        if m.session {
            Waiting::Session
        } else if !g.install_now && g.auto && m.window {
            Waiting::Window
        } else {
            Waiting::Nothing
        }
    }

    /// Everything the UI shows, at this moment.
    pub fn status(&self, m: Moment, current: &str, updated_from: &str, dev: bool) -> UpdateStatus {
        let waiting = self.waiting(m);
        let g = self.lock();
        UpdateStatus {
            current: current.to_string(),
            offer: g.offer.clone(),
            phase: g.phase.clone(),
            done: g.done,
            total: g.total,
            waiting_for: waiting.code(),
            updated_from: updated_from.to_string(),
            dev,
        }
    }

    /// The worker is about to download; what it should fetch (None: the offer is gone).
    pub fn begin_download(&self) -> Option<Offer> {
        let mut g = self.lock();
        let offer = g.offer.clone()?;
        discard(g.pkg.take());
        if !g.cancelling {
            g.phase = Phase::Downloading;
        }
        g.done = 0;
        g.total = 0;
        Some(offer)
    }

    /// The worker's download is over.
    pub fn finish_download(&self, result: Result<Downloaded, UpdErr>) -> Outcome {
        let mut g = self.lock();
        let stopped = |g: &mut Inner, cancel: &AtomicBool| {
            g.cancelling = false;
            g.job = false;
            g.clear_wish();
            g.phase = Phase::Idle;
            cancel.store(false, Ordering::SeqCst);
        };
        match result {
            Err(UpdErr::Cancelled) if g.cancelling => {
                stopped(&mut g, &self.cancel);
                Outcome::Cancelled
            }
            // The stop was taken back (see `start`) just as the worker noticed it: carry on from the top.
            Err(UpdErr::Cancelled) => Outcome::Stale,
            // Finished (or failed) at the very moment the user stopped it: the stop wins.
            r if g.cancelling => {
                discard(r.ok());
                stopped(&mut g, &self.cancel);
                Outcome::Cancelled
            }
            Err(e) => {
                g.phase = Phase::Failed(e.ui());
                g.job = false;
                g.clear_wish();
                Outcome::Failed
            }
            Ok(p) => {
                if g.offer.as_ref().map(|o| &o.version) != Some(&p.version) {
                    discard(Some(p));
                    return Outcome::Stale;
                }
                g.pkg = Some(p);
                g.phase = Phase::Ready;
                Outcome::Ready
            }
        }
    }

    /// The worker is about to install: the download to install (None: it is gone / not the offered version).
    pub fn begin_install(&self) -> Option<Downloaded> {
        let mut g = self.lock();
        let p = g.pkg.clone()?;
        if g.offer.as_ref().map(|o| &o.version) != Some(&p.version) {
            return None;
        }
        g.phase = Phase::Installing;
        Some(p)
    }

    /// Installing failed: the old version keeps running, the error is shown, "Try Again" starts from scratch.
    pub fn install_failed(&self, error: String) {
        let mut g = self.lock();
        discard(g.pkg.take());
        g.phase = Phase::Failed(error);
        g.job = false;
        g.clear_wish();
    }

    /// The offer is gone (or put off) while a job was waiting: nothing to do any more.
    pub fn end_job(&self) {
        let mut g = self.lock();
        g.job = false;
        g.clear_wish();
        g.cancelling = false;
        if !matches!(g.phase, Phase::Failed(_)) {
            g.phase = Phase::Idle;
        }
    }

    /// "Cancel" during the download. The UI goes back to "idle" at once; the worker follows when its read returns
    /// (a stalled connection may take a while).
    pub fn cancel(&self) -> bool {
        let mut g = self.lock();
        if g.phase != Phase::Downloading {
            return false;
        }
        g.cancelling = true;
        g.clear_wish();
        g.phase = Phase::Idle;
        self.cancel.store(true, Ordering::SeqCst);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn offer(version: &str) -> Offer {
        Offer {
            version: version.into(),
            notes: String::new(),
            size: Some(1000),
            url: "https://macik.com.tr/x".into(),
            sha256: Some("a".repeat(64)),
            mandatory: false,
        }
    }

    /// A downloaded exe whose file really exists (so that "dropped" can be seen).
    fn pkg(version: &str, name: &str) -> Downloaded {
        let path: PathBuf = std::env::temp_dir().join(format!("kit_state_{}_{name}.pkg", std::process::id()));
        std::fs::write(&path, b"MZ").unwrap();
        Downloaded { version: version.into(), path, sha256: "b".repeat(64) }
    }

    fn with_offer(v: &str) -> UpdateState {
        let s = UpdateState::new();
        s.set_offer(Some(offer(v)));
        s
    }

    const QUIET: Moment = Moment { session: false, window: false };
    const WINDOW: Moment = Moment { session: false, window: true };
    const SESSION: Moment = Moment { session: true, window: false };
    const SESSION_WINDOW: Moment = Moment { session: true, window: true };

    /// The state with the offer downloaded and the job waiting.
    fn downloaded(manual: bool, name: &str) -> UpdateState {
        let s = with_offer("1.1.0");
        assert_eq!(s.start(manual), Start::Spawn);
        assert_eq!(s.begin_download().unwrap().version, "1.1.0");
        assert_eq!(s.finish_download(Ok(pkg("1.1.0", name))), Outcome::Ready);
        s
    }

    #[test]
    fn nothing_to_start_without_an_offer() {
        let s = UpdateState::new();
        assert_eq!(s.start(true), Start::NoOffer);
        assert_eq!(s.start(false), Start::NoOffer);
        assert_eq!(s.phase(), Phase::Idle);
        assert_eq!(s.next_step(QUIET), Step::Stop);
        assert!(!s.cancel());
        assert!(!s.force_install());
    }

    // ---------------------------------------------------------------- never during a session

    #[test]
    fn the_users_update_waits_while_a_session_runs_and_goes_in_when_it_ends() {
        let s = downloaded(true, "defer_manual");
        assert_eq!(s.next_step(SESSION), Step::Wait, "sharing: the install waits");
        assert_eq!(s.next_step(SESSION_WINDOW), Step::Wait);
        assert_eq!(s.phase(), Phase::Ready, "shown as pending");
        assert_eq!(s.waiting(SESSION), Waiting::Session);
        assert_eq!(s.waiting(SESSION_WINDOW), Waiting::Session);
        // the session ends: the user asked for it, so it goes in at once, window open or not
        assert_eq!(s.waiting(WINDOW), Waiting::Nothing);
        assert_eq!(s.next_step(WINDOW), Step::Install);
        assert_eq!(s.begin_install().unwrap().version, "1.1.0");
        discard(s.begin_install());
    }

    #[test]
    fn the_automatic_install_waits_for_the_session_and_then_for_the_window() {
        let s = downloaded(false, "defer_auto");
        assert_eq!(s.next_step(SESSION), Step::Wait);
        assert_eq!(s.waiting(SESSION), Waiting::Session);
        assert_eq!(s.next_step(WINDOW), Step::Wait, "session over, but the user is looking at the window");
        assert_eq!(s.waiting(WINDOW), Waiting::Window);
        assert_eq!(s.next_step(QUIET), Step::Install, "no session, window hidden");
        discard(s.begin_install());
    }

    #[test]
    fn install_now_ends_the_session_only_when_the_user_says_so() {
        let s = downloaded(false, "force");
        assert_eq!(s.next_step(SESSION), Step::Wait);
        // nothing forces an install that is not downloaded and waiting
        let fresh = with_offer("1.1.0");
        assert!(!fresh.force_install(), "no job");
        fresh.start(true);
        assert!(!fresh.force_install(), "still downloading");
        // "Install Now" on the waiting one
        assert!(s.force_install());
        assert_eq!(s.waiting(SESSION), Waiting::Nothing, "no longer waiting");
        assert_eq!(s.next_step(SESSION_WINDOW), Step::Install);
        discard(s.begin_install());
    }

    #[test]
    fn a_failure_clears_install_now() {
        let s = downloaded(true, "force_fail");
        assert!(s.force_install());
        assert!(s.begin_install().is_some());
        s.install_failed("not_writable: denied".into());
        assert_eq!(s.phase(), Phase::Failed("not_writable: denied".into()));
        // the automatic mode tries again later, and it waits for the session again
        assert_eq!(s.start(false), Start::Spawn);
        s.begin_download();
        assert_eq!(s.finish_download(Ok(pkg("1.1.0", "force_fail2"))), Outcome::Ready);
        assert_eq!(s.next_step(SESSION), Step::Wait, "the earlier Install Now does not carry over");
        discard(s.begin_install());
    }

    #[test]
    fn the_download_itself_runs_during_a_session_and_says_what_comes_after() {
        let s = with_offer("1.1.0");
        assert_eq!(s.start(true), Start::Spawn);
        assert_eq!(s.next_step(SESSION), Step::Download, "downloading does not disturb the session");
        s.begin_download();
        s.set_progress(4_000, 10_000);
        assert_eq!(s.waiting(SESSION), Waiting::Session, "the UI says the install will wait");
        assert_eq!(s.waiting(QUIET), Waiting::Nothing);
        let st = s.status(SESSION, "1.0.0", "", false);
        assert_eq!((st.done, st.total, st.waiting_for), (4_000, 10_000, "session"));
    }

    #[test]
    fn the_status_reaches_the_ui_as_one_object() {
        let s = with_offer("1.1.0");
        let v = serde_json::to_value(s.status(QUIET, "1.0.0", "0.9.0", false)).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "current": "1.0.0",
                "offer": {"version": "1.1.0", "notes": "", "size": 1000, "mandatory": false},
                "phase": {"state": "idle"},
                "done": 0, "total": 0, "waitingFor": "", "updatedFrom": "0.9.0", "dev": false,
            })
        );
        let none = serde_json::to_value(UpdateState::new().status(QUIET, "1.0.0", "", true)).unwrap();
        assert_eq!(none["offer"], serde_json::Value::Null);
        assert_eq!(none["dev"], true);
    }

    // ---------------------------------------------------------------- one download, one install

    #[test]
    fn only_one_download_at_a_time_and_the_users_press_joins_an_automatic_one() {
        let s = with_offer("1.1.0");
        assert_eq!(s.start(false), Start::Spawn);
        assert_eq!(s.phase(), Phase::Downloading);
        assert_eq!(s.start(false), Start::Joined);
        assert_eq!(s.start(true), Start::Joined);
        assert_eq!(s.start(true), Start::Joined, "pressing twice is harmless");
        assert_eq!(s.begin_download().unwrap().version, "1.1.0");
        assert_eq!(s.finish_download(Ok(pkg("1.1.0", "join"))), Outcome::Ready);
        assert_eq!(s.next_step(WINDOW), Step::Install, "the user pressed: window open or not");
        assert_eq!(s.begin_install().unwrap().version, "1.1.0");
        assert_eq!(s.phase(), Phase::Installing);
        assert_eq!(s.start(true), Start::Installing, "no second install");
        discard(s.begin_install());
    }

    #[test]
    fn cancel_stops_a_download_and_the_ui_is_idle_at_once() {
        let s = with_offer("1.1.0");
        assert_eq!(s.start(true), Start::Spawn);
        s.begin_download();
        let flag = s.cancel_flag();
        assert!(s.cancel());
        assert!(flag.load(Ordering::SeqCst), "the download is told");
        assert_eq!(s.phase(), Phase::Idle);
        assert!(!s.cancel(), "nothing left to cancel");
        assert_eq!(s.finish_download(Err(UpdErr::Cancelled)), Outcome::Cancelled);
        assert!(s.offer().is_some(), "the offer stays: the indicator and the tray entry remain");
        assert_eq!(s.start(true), Start::Spawn, "a new press starts afresh");
        assert!(!flag.load(Ordering::SeqCst), "the flag was reset");
    }

    #[test]
    fn pressing_update_again_while_the_cancelled_download_winds_down_just_goes_on() {
        let s = with_offer("1.1.0");
        s.start(true);
        s.begin_download();
        assert!(s.cancel());
        assert_eq!(s.start(false), Start::Joined, "the automatic mode does not undo a cancel");
        assert_eq!(s.phase(), Phase::Idle);
        assert_eq!(s.start(true), Start::Joined, "no second worker next to the old one");
        assert_eq!(s.phase(), Phase::Downloading);
        assert_eq!(s.finish_download(Ok(pkg("1.1.0", "again"))), Outcome::Ready);
        assert_eq!(s.next_step(QUIET), Step::Install);
        discard(s.begin_install());
    }

    #[test]
    fn a_download_that_finishes_just_as_the_user_cancels_is_thrown_away() {
        let s = with_offer("1.1.0");
        s.start(true);
        s.begin_download();
        assert!(s.cancel());
        let p = pkg("1.1.0", "race");
        let path = p.path.clone();
        assert_eq!(s.finish_download(Ok(p)), Outcome::Cancelled);
        assert!(!path.exists(), "no half-wanted download stays in %TEMP%");
        assert_eq!(s.next_step(QUIET), Step::Download);
    }

    #[test]
    fn a_failure_shows_up_and_retry_starts_again() {
        let s = with_offer("1.1.0");
        assert_eq!(s.start(true), Start::Spawn);
        s.begin_download();
        assert_eq!(s.finish_download(Err(UpdErr::Checksum)), Outcome::Failed);
        assert_eq!(s.phase(), Phase::Failed("checksum".into()));
        assert!(s.offer().is_some(), "the offer stays so that the user can try again");
        assert_eq!(s.start(true), Start::Spawn, "Try Again");
        assert_eq!(s.phase(), Phase::Downloading);
    }

    #[test]
    fn a_newer_offer_replaces_a_waiting_download() {
        let s = downloaded(false, "stale1");
        assert_eq!(s.next_step(SESSION), Step::Wait);
        assert!(s.set_offer(Some(offer("1.2.0"))));
        assert_eq!(s.next_step(QUIET), Step::Download, "the worker fetches the new one");
        assert_eq!(s.begin_download().unwrap().version, "1.2.0");
        assert_eq!(s.finish_download(Ok(pkg("1.2.0", "stale2"))), Outcome::Ready);
        assert_eq!(s.next_step(QUIET), Step::Install);
        assert_eq!(s.begin_install().unwrap().version, "1.2.0");
        discard(s.begin_install());
    }

    #[test]
    fn a_download_that_was_cleaned_away_while_it_waited_is_fetched_again_but_not_for_ever() {
        for moment in [WINDOW, QUIET] {
            let s = downloaded(false, "cleaned");
            s.next_step(WINDOW);
            let lose = |s: &UpdateState| std::fs::remove_file(&s.lock().pkg.as_ref().unwrap().path).unwrap();
            lose(&s);
            assert_eq!(s.next_step(moment), Step::Download, "not an error, and not only when it is wanted");
            assert_eq!(s.begin_download().unwrap().version, "1.1.0");
            assert_eq!(s.phase(), Phase::Downloading);
            assert_eq!(s.finish_download(Ok(pkg("1.1.0", "cleaned2"))), Outcome::Ready);
            assert_eq!(s.next_step(WINDOW), Step::Wait);
            assert_eq!(s.next_step(QUIET), Step::Install);
            // something takes it away every time: the install says so
            lose(&s);
            assert_eq!(s.next_step(QUIET), Step::Install);
            s.install_failed("io".into());
            // "Try Again" is a new job
            assert_eq!(s.start(true), Start::Spawn);
            assert_eq!(s.next_step(QUIET), Step::Download);
        }
    }

    #[test]
    fn a_download_that_arrives_after_the_offer_changed_is_not_used() {
        let s = with_offer("1.1.0");
        s.start(true);
        s.begin_download();
        s.set_offer(Some(offer("1.2.0")));
        let late = pkg("1.1.0", "late");
        let path = late.path.clone();
        assert_eq!(s.finish_download(Ok(late)), Outcome::Stale);
        assert!(!path.exists());
        assert!(s.begin_install().is_none(), "never a download that is not the offered version");
    }

    #[test]
    fn a_withdrawn_offer_ends_the_job() {
        let s = downloaded(false, "gone");
        assert!(s.set_offer(None));
        assert_eq!(s.next_step(QUIET), Step::Stop);
        s.end_job();
        assert_eq!(s.phase(), Phase::Idle);
        assert_eq!(s.start(true), Start::NoOffer);
    }

    #[test]
    fn later_stops_the_automatic_install_of_exactly_that_version() {
        let s = downloaded(false, "later");
        assert_eq!(s.next_step(WINDOW), Step::Wait);
        assert_eq!(s.decline(), Some("1.1.0".into()));
        assert!(s.is_declined("1.1.0", false));
        assert!(!s.is_declined("1.1.0", true), "a mandatory update can't be put off");
        assert_eq!(s.next_step(QUIET), Step::Stop, "window hidden, no session: still no install");
        s.end_job();
        assert_eq!(s.start(false), Start::Declined);
        assert_eq!(s.decline(), None, "putting the same version off again is not news");
        // the button still works, with the download that is already here
        assert_eq!(s.start(true), Start::Spawn);
        assert_eq!(s.phase(), Phase::Ready);
        assert_eq!(s.next_step(QUIET), Step::Install);
        discard(s.begin_install());
        // a newer version than the declined one is handled as usual again
        let s = with_offer("1.1.0");
        s.decline();
        assert!(s.set_offer(Some(offer("1.2.0"))));
        assert_eq!(s.start(false), Start::Spawn);
    }

    #[test]
    fn the_phase_reaches_the_ui_as_state_and_error() {
        let j = |p: Phase| serde_json::to_value(p).unwrap();
        assert_eq!(j(Phase::Idle), serde_json::json!({"state": "idle"}));
        assert_eq!(j(Phase::Ready), serde_json::json!({"state": "ready"}));
        assert_eq!(j(Phase::Failed("checksum".into())), serde_json::json!({"state": "failed", "error": "checksum"}));
    }
}
