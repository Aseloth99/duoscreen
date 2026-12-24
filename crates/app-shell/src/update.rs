//! The update that offers itself and, when it may, installs itself (the download and the exchange of the exe are
//! `app_kit::updater`, the state machine is `app_kit::updatestate`): the periodic check only OFFERS an update (the
//! indicator in the title bar, the tray entry, Settings > Updates); the download starts when the user presses
//! "Güncelle" or, with "Install Updates Automatically" on, by itself in the background; the install replaces the exe
//! and restarts the app with the same arguments. When it may go in is the app's own rule (`Shell::moment`).
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use app_kit::updatestate::{self, UpdateState, UpdateStatus};
use app_kit::{log, updater};
use tauri::{AppHandle, Runtime};

use crate::{Shell, shell, start};

/// The state machine and what goes with it; the app's state holds it.
pub struct Updates {
    state: UpdateState,
    /// The version the user said "Later" to is kept here.
    declined_file: PathBuf,
    /// The version this one replaced a moment ago ("" = a normal start).
    pub updated_from: String,
}

impl std::ops::Deref for Updates {
    type Target = UpdateState;
    fn deref(&self) -> &UpdateState {
        &self.state
    }
}

impl Updates {
    /// At the start: what the user declined, and whether this start is the first one of a new version. `dir`: where
    /// the declined version is kept; `log_dir`: where the log is.
    pub fn restore(dir: &Path, log_dir: &Path) -> Updates {
        let version = app_kit::app().version;
        let declined_file = dir.join(updater::DECLINED_FILE);
        let state = UpdateState::new();
        state.set_declined(updater::read_declined(&declined_file, version));
        let args: Vec<String> = std::env::args().collect();
        let updated_from = updater::updated_from(&args).filter(|v| v != version).unwrap_or_default();
        if !updated_from.is_empty() {
            log::tagged(log_dir, "updater", &format!("updated from {updated_from} to {version}"));
        }
        Updates { state, declined_file, updated_from }
    }

    fn remember_declined(&self, version: Option<&str>) {
        updater::write_declined(&self.declined_file, version);
    }
}

fn log_line<R: Runtime>(s: &dyn Shell<R>, text: &str) {
    log::tagged(s.dir(), "updater", text);
}

/// What the page shows. `window`: the app's window is on screen.
pub fn status<R: Runtime>(s: &dyn Shell<R>, window: bool) -> UpdateStatus {
    s.updates().status(s.moment(window), app_kit::app().version, &s.updates().updated_from, cfg!(debug_assertions))
}

/// Does an offer download and install by itself? Only with both "Check for Updates Automatically" and "Install
/// Updates Automatically" on, or when the server calls the update mandatory. Never without a checksum to verify
/// against, and not the version the user said "Later" to (unless it is mandatory).
fn automatic_install(auto_check: bool, auto_install: bool, mandatory: bool, has_checksum: bool, declined: bool) -> bool {
    ((auto_check && auto_install && !declined) || mandatory) && has_checksum
}

/// The first automatic check after start-up (the network may still be coming up at login).
const FIRST_CHECK: Duration = Duration::from_secs(45);
/// How often the background check asks the server.
const CHECK_EVERY: u64 = 4 * 3600;
/// After a check that failed, the next try comes this much later.
const CHECK_RETRY: u64 = 3600;

fn periodic_check_due(auto_check: bool, last: u64, now: u64) -> bool {
    auto_check && now.saturating_sub(last) >= CHECK_EVERY
}

fn check_stamp(ok: bool, now: u64) -> u64 {
    if ok { now } else { now.saturating_sub(CHECK_EVERY - CHECK_RETRY) }
}

fn apply_offer<R: Runtime>(app: &AppHandle<R>, s: &Arc<dyn Shell<R>>, offer: Option<updater::Offer>) -> Option<String> {
    let version = offer.as_ref().map(|o| o.version.clone());
    let (auto_check, auto_install) = (s.flag("auto_update_check"), s.flag("auto_update_install"));
    let up = s.updates();
    // A development build never replaces itself.
    let automatic = !cfg!(debug_assertions)
        && offer.as_ref().is_some_and(|o| {
            automatic_install(auto_check, auto_install, o.mandatory, o.sha256.is_some(), up.is_declined(&o.version, o.mandatory))
        });
    up.set_offer(offer);
    s.update_answered(app);
    s.update_moved();
    if automatic && up.start(false) == updatestate::Start::Spawn {
        spawn_job(app, s);
    }
    version
}

/// One check at a time: a manual check during the periodic one would otherwise ask twice at once.
static ONE_CHECK: Mutex<()> = Mutex::new(());

/// Asks the server; the version on offer, if any.
pub fn check<R: Runtime>(app: &AppHandle<R>) -> Result<Option<String>, String> {
    let _one_at_a_time = ONE_CHECK.lock().unwrap_or_else(|e| e.into_inner());
    let s = shell(app).ok_or("no state yet")?;
    let offer = updater::check(app_kit::app().version)?;
    Ok(apply_offer(app, &s, offer))
}

fn fetch<R: Runtime>(s: &dyn Shell<R>, offer: &updater::Offer) -> Result<updater::Downloaded, updater::UpdErr> {
    if let Ok(exe) = std::env::current_exe() {
        updater::check_writable(&exe)?;
    }
    let cancel = s.updates().cancel_flag();
    let mut throttle = updater::Throttle::new(Duration::from_millis(200));
    updater::download(offer, &cancel, |done, total| {
        if (total > 0 && done >= total) || throttle.due(Instant::now()) {
            s.updates().set_progress(done, total);
            s.update_moved();
        }
    })
}

fn spawn_job<R: Runtime>(app: &AppHandle<R>, s: &Arc<dyn Shell<R>>) {
    let (app, s) = (app.clone(), s.clone());
    let _ = std::thread::Builder::new().name("update-job".into()).spawn(move || {
        job(&app, &*s);
        s.update_moved();
    });
}

/// The worker behind "Güncelle" and the automatic mode: download if there is no file for the offered version yet,
/// then install at the right moment. Only one runs at a time; the state machine says what to do next.
fn job<R: Runtime>(app: &AppHandle<R>, s: &dyn Shell<R>) {
    use updatestate::{Outcome, Step, Waiting};
    let up = s.updates();
    while !s.quitting() {
        s.update_moved();
        match up.next_step(s.moment(s.window_visible(app))) {
            Step::Stop => return up.end_job(),
            Step::Wait => std::thread::sleep(Duration::from_millis(500)),
            Step::Download => {
                let Some(offer) = up.begin_download() else { continue };
                let result = fetch(s, &offer);
                if let Err(e) = &result
                    && *e != updater::UpdErr::Cancelled
                {
                    log_line(s, &format!("download of {} failed: {e}", offer.version));
                }
                match up.finish_download(result) {
                    Outcome::Cancelled | Outcome::Failed => return,
                    Outcome::Ready if up.waiting(s.moment(s.window_visible(app))) == Waiting::Window => s.update_waits(&offer.version),
                    _ => {}
                }
            }
            Step::Install => {
                let Some(pkg) = up.begin_install() else { continue };
                if let Err(e) = install_and_exit(app, s, &pkg) {
                    log_line(s, &format!("install of {} failed: {e}", pkg.version));
                    up.install_failed(e.ui());
                }
                return;
            }
        }
    }
}

fn install_and_exit<R: Runtime>(app: &AppHandle<R>, s: &dyn Shell<R>, pkg: &updater::Downloaded) -> Result<(), updater::UpdErr> {
    log_line(s, &format!("installing {} over {}", pkg.version, app_kit::app().version));
    start::set_exiting_for_update(true);
    if let Err(e) = s.install(app, pkg) {
        start::set_exiting_for_update(false);
        return Err(e);
    }
    s.quit(app);
    Ok(())
}

/// The check that comes by itself: 45 s after the start, then every four hours.
pub fn spawn_loop<R: Runtime>(app: &AppHandle<R>) {
    if cfg!(debug_assertions) {
        return;
    }
    let (Some(s), app) = (shell(app), app.clone()) else { return };
    let stamp = s.dir().join("update_check.txt");
    let _ = std::thread::Builder::new().name("update-check".into()).spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        let mut first = true;
        while !s.quitting() {
            let last = std::fs::read_to_string(&stamp).ok().and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(0);
            let now = updater::now_secs();
            let auto = s.flag("auto_update_check");
            if (first && auto) || periodic_check_due(auto, last, now) {
                let record = match check(&app) {
                    Ok(_) => check_stamp(true, now),
                    Err(e) => {
                        log_line(&*s, &format!("check failed: {e}"));
                        check_stamp(false, now)
                    }
                };
                let _ = std::fs::write(&stamp, record.to_string());
            }
            first = false;
            std::thread::sleep(Duration::from_secs(3600));
        }
    });
}

// ------------------------------------------------------------------ what the page asks for

#[tauri::command]
pub fn get_update<R: Runtime>(app: AppHandle<R>) -> Option<UpdateStatus> {
    shell(&app).map(|s| status(&*s, s.window_visible(&app)))
}

/// "Güncellemeleri Denetle". Returns "up_to_date", "offer:<version>" or "dev" (a development build never updates).
#[tauri::command(async)]
pub fn check_update_now<R: Runtime>(app: AppHandle<R>) -> Result<String, String> {
    if cfg!(debug_assertions) {
        return Ok("dev".into());
    }
    Ok(match check(&app)? {
        Some(v) => format!("offer:{v}"),
        None => "up_to_date".into(),
    })
}

/// "Güncelle": download (or join the download that is already running), then install and restart as soon as nothing
/// is in the way. A user's update does not wait for a quiet moment.
#[tauri::command]
pub fn start_update<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let s = shell(&app).ok_or("no_offer")?;
    match s.updates().start(true) {
        updatestate::Start::NoOffer => return Err("no_offer".into()),
        updatestate::Start::Spawn => spawn_job(&app, &s),
        updatestate::Start::Joined | updatestate::Start::Installing | updatestate::Start::Declined => {}
    }
    s.updates().remember_declined(None);
    s.update_moved();
    Ok(())
}

/// "Şimdi Güncelle" while something is in the way.
#[tauri::command]
pub fn install_update_now<R: Runtime>(app: AppHandle<R>) -> bool {
    let Some(s) = shell(&app) else { return false };
    let forced = s.updates().force_install();
    if forced {
        s.updates().remember_declined(None);
    }
    forced
}

#[tauri::command]
pub fn cancel_update<R: Runtime>(app: AppHandle<R>) -> bool {
    let Some(s) = shell(&app) else { return false };
    let done = s.updates().cancel();
    s.update_moved();
    done
}

/// "Sonra"
#[tauri::command]
pub fn decline_update<R: Runtime>(app: AppHandle<R>) -> bool {
    let Some(s) = shell(&app) else { return false };
    let declined = s.updates().decline();
    if let Some(version) = &declined {
        s.updates().remember_declined(Some(version));
    }
    s.update_moved();
    declined.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_automatic_install_needs_both_settings_and_a_checksum() {
        assert!(automatic_install(true, true, false, true, false));
        assert!(!automatic_install(true, false, false, true, false));
        assert!(!automatic_install(false, true, false, true, false));
        assert!(!automatic_install(true, true, false, false, false), "nothing to verify against");
        assert!(!automatic_install(true, true, false, true, true), "the user said Later");
        assert!(automatic_install(false, false, true, true, true), "mandatory");
        assert!(!automatic_install(false, false, true, false, false));
    }

    #[test]
    fn the_periodic_check_and_its_retry() {
        assert!(periodic_check_due(true, 0, CHECK_EVERY));
        assert!(!periodic_check_due(false, 0, CHECK_EVERY * 9));
        assert!(!periodic_check_due(true, 100, 100 + CHECK_EVERY - 1));
        let now = 1_000_000;
        assert_eq!(check_stamp(true, now), now);
        assert!(periodic_check_due(true, check_stamp(false, now), now + CHECK_RETRY));
        assert!(!periodic_check_due(true, check_stamp(false, now), now + CHECK_RETRY - 1));
    }
}
