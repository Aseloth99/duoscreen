//! "Genişlet" for the sender: the virtual display is put on the desktop when a session starts and taken off when it
//! really ends, only if DuoScreen put it there.
//!
//! - Start: off -> turned on (right of the primary monitor, or where the user put it last time), in the mode
//!   nearest to the receiver's screen; already on (the user's own doing) -> used as it is, never touched.
//! - "Ekranın Yeri": left, right, above or below the primary monitor, on the user's click, at once and from then on
//!   ([`Extend::move_to`]). Moving it in Windows' own settings is noticed and remembered just the same.
//! - End: "Durdur", the receiver's user ending it, a role change, quitting -> off at once; a dropped connection ->
//!   off after [`GRACE_US`] unless a session is back by then. A paused session (Esc on the receiver) is a running
//!   session: the monitor stays.
//! - `extend.json` in the app folder says whether DuoScreen turned it on (written before the change): after a
//!   crash the next start turns it off again. It also keeps where the user moved it.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use duo_media::vdisplay::{self, find_virtual, place, place_on, plan_attach, plan_detach, side_of, DeskRect, DisplayApi, DriverModes, Mode, Side, VirtualTarget};
use serde::{Deserialize, Serialize};

/// A dropped connection keeps the virtual display this long for the reconnection.
pub const GRACE_US: u64 = 20_000_000;

pub const FILE: &str = "extend.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Memo {
    /// DuoScreen turned the virtual display on and has not turned it off yet.
    pub attached_by_app: bool,
    /// Its monitor id (device path).
    pub monitor: String,
    /// Where it was on the desktop the last time (the primary monitor at 0,0), to put it there again.
    pub position: Option<(i32, i32)>,
    /// On which side of the primary monitor the user has it: for when `position` no longer fits (it comes back in
    /// another size, a monitor went), and the choice made while it is off.
    pub side: Option<Side>,
}

impl Memo {
    pub fn load(path: &Path) -> Memo {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }
    fn save(&self, path: &Path) -> std::io::Result<()> {
        duo_core::config::write_atomic(path, &serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)
    }
}

/// What the app does at start-up about a virtual display a crashed run may have left on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    /// DuoScreen had turned it on and it is still on, with no session: off.
    Detach,
    /// DuoScreen had turned it on but it is off already (the user, a reboot): only the note goes.
    Forget,
    Nothing,
}

pub fn startup_action(attached_by_app: bool, virtual_active: bool, session: bool) -> Startup {
    match (attached_by_app, virtual_active, session) {
        (false, _, _) | (_, _, true) => Startup::Nothing,
        (true, true, false) => Startup::Detach,
        (true, false, false) => Startup::Forget,
    }
}

/// Whether the virtual display goes off now: a release was asked for, its time has come and no session is live.
pub fn release_due(release_at: Option<u64>, now: u64, live: bool) -> bool {
    release_at.is_some_and(|t| now >= t) && !live
}

/// What the status card and Settings show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtendStatus {
    pub attached_by_app: bool,
    pub width: u32,
    pub height: u32,
    /// The last attach that went wrong ("" = none).
    pub error: String,
    /// The receiver's screen in the last session, and whether the virtual display got exactly that mode (if not,
    /// Settings offers "Çözünürlüğü Ekle": the driver is told to offer it, see [`Extend::add_mode`]).
    pub wanted: Option<Mode>,
    pub exact: bool,
    /// "Ekranın Yeri": where it stands now, or will the next time.
    pub side: Side,
}

impl Default for ExtendStatus {
    fn default() -> Self {
        ExtendStatus { attached_by_app: false, width: 0, height: 0, error: String::new(), wanted: None, exact: false, side: Side::Right }
    }
}

/// The virtual display found and on the desktop for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    pub monitor: String,
    pub mode: Mode,
    pub attached_by_app: bool,
}

struct State {
    memo: Memo,
    /// Windows refused the place the display was to have: where it put it is not the user's choice.
    refused: bool,
    release_at: Option<u64>,
    status: ExtendStatus,
}

pub struct Extend {
    api: Arc<dyn DisplayApi>,
    driver: Arc<dyn DriverModes>,
    file: PathBuf,
    /// One change of the display setup at a time (the sender loop attaches, housekeeping releases).
    st: Mutex<State>,
}

impl Extend {
    pub fn new(api: Arc<dyn DisplayApi>, driver: Arc<dyn DriverModes>, dir: &Path) -> Extend {
        let file = dir.join(FILE);
        let memo = Memo::load(&file);
        // (a note of before "Ekranın Yeri": only the last position, the side is read off it)
        let side = memo.side.or_else(|| memo.position.and_then(|(x, y)| api.query().ok().and_then(|t| side_at(&t, x, y)))).unwrap_or(Side::Right);
        let status = ExtendStatus { side, ..Default::default() };
        Extend { api, driver, file, st: Mutex::new(State { memo, refused: false, release_at: None, status }) }
    }

    pub fn status(&self) -> ExtendStatus {
        self.st.lock().map(|s| s.status.clone()).unwrap_or_default()
    }

    /// At start-up (no session yet): a virtual display a crashed run left on goes off.
    pub fn recover(&self) {
        let Ok(t) = self.api.query() else { return };
        let mut st = match self.st.lock() {
            Ok(s) => s,
            Err(_) => return,
        };
        match startup_action(st.memo.attached_by_app, t.active_virtual().is_some(), false) {
            Startup::Detach => {
                let _ = self.detach_locked(&mut st);
            }
            Startup::Forget => {
                st.memo.attached_by_app = false;
                let _ = st.memo.save(&self.file);
            }
            Startup::Nothing => {}
        }
    }

    /// The session starts: the virtual display on the desktop (`want` = the receiver's screen). Returns its id.
    pub fn prepare(&self, want: Option<Mode>) -> Result<Prepared, String> {
        let mut st = self.st.lock().map_err(|_| "lock".to_string())?;
        st.release_at = None;
        st.refused = false;
        let r = self.prepare_locked(&mut st, want);
        let side = st.status.side;
        let exact = |m: Mode| want.is_some_and(|w| (w.width, w.height) == (m.width, m.height));
        match &r {
            Ok(p) => {
                st.status = ExtendStatus { attached_by_app: p.attached_by_app, width: p.mode.width, height: p.mode.height, error: String::new(), wanted: want, exact: exact(p.mode), side }
            }
            Err(e) => st.status = ExtendStatus { error: e.clone(), wanted: want, side, ..Default::default() },
        }
        Self::look(&mut st, self.api.query().ok().as_ref());
        r
    }

    /// "Ekranın Yeri": the virtual display goes to that side of the primary monitor, now if it is on (also one the user
    /// turned on: this is their click) and every time it comes on from now on.
    pub fn move_to(&self, side: Side) -> Result<(), String> {
        let mut st = self.st.lock().map_err(|_| "lock".to_string())?;
        let t = self.api.query().map_err(|e| format!("{e:#}"))?;
        let mut position = None;
        if let Some((p, r)) = t.active_virtual().and_then(|p| Some((p, p.rect?))) {
            if (r.x, r.y) == (0, 0) {
                // (the primary monitor is where the desktop begins: Windows would have to make another one primary)
                return Err(duo_core::lang::t(
                    "sanal ekran şu an Windows'un ana ekranı; önce Windows'un ekran ayarlarında başka bir ekranı ana ekran yapın",
                    "the virtual screen is Windows' main display now; make another one the main display in Windows' display settings first",
                )
                .into());
            }
            let to = place_on(&others(&t), (r.w, r.h), side);
            if to != (r.x, r.y) {
                self.api.set_mode(&p.gdi_name, Mode::new(r.w, r.h, p.hz), to).map_err(|e| format!("{e:#}"))?;
            }
            position = Some(to);
        }
        st.refused = false;
        st.memo.position = position;
        st.memo.side = Some(side);
        st.status.side = side;
        st.memo.save(&self.file).map_err(|e| e.to_string())
    }

    /// Where the virtual display stands now: the user may have moved it in Windows' own settings.
    pub fn look_again(&self) {
        let t = self.api.query().ok();
        if let Ok(mut st) = self.st.lock() {
            Self::look(&mut st, t.as_ref());
        }
    }

    fn look(st: &mut State, t: Option<&vdisplay::Topology>) {
        let Some(r) = t.and_then(|t| t.active_virtual()).and_then(|p| p.rect).filter(|_| !st.refused) else { return };
        if let Some(side) = t.and_then(|t| side_of(&others(t), r)) {
            st.status.side = side;
            st.memo.side = Some(side);
            st.memo.position = Some((r.x, r.y));
        }
    }

    /// "Çözünürlüğü Ekle" (the user's action, between sessions or before the next one): the driver is told to offer
    /// the receiver's screen size (its settings file + a device restart, one UAC prompt). Ok(true) = done.
    pub fn add_mode(&self) -> Result<bool, String> {
        let want = self.status().wanted.ok_or_else(|| duo_core::lang::t("alıcının ekranı henüz bilinmiyor", "the receiver's screen is not known yet").to_string())?;
        self.driver.ensure_mode(want).map_err(|e| format!("{e:#}"))
    }

    fn prepare_locked(&self, st: &mut State, want: Option<Mode>) -> Result<Prepared, String> {
        let t = self.api.query().map_err(|e| format!("{e:#}"))?;
        let add = match find_virtual(&t) {
            VirtualTarget::Missing => {
                return Err(duo_core::lang::t("sanal ekran bulunamadı (sürücü kurulu değil ya da ekranı yok)", "no virtual display (no driver, or the driver has no monitor)").into())
            }
            VirtualTarget::Active(i) => {
                // on already: ours from a session before (the grace period), or the user's own, used as it is
                let p = &t.paths[i];
                let r = p.rect.unwrap_or_default();
                let cur = Mode::new(r.w, r.h, p.hz);
                // ours, and the receiver now asks for another size ("Ekran Boyutu" changed, the session reconnected):
                // the nearest mode the driver offers, as when it is turned on (a display the user turned on is never
                // resized)
                let target = want.filter(|_| st.memo.attached_by_app).and_then(|w| vdisplay::choose_mode(&self.api.modes(&p.gdi_name), w));
                if let Some(m) = target.filter(|m| (m.width, m.height) != (cur.width, cur.height) || (m.hz != cur.hz && m.hz > 0)) {
                    // where it is now, if the new size still fits there, else on the same side
                    let others = others(&t);
                    let pos = place(&others, (m.width, m.height), Some((r.x, r.y)), side_of(&others, r).unwrap_or(st.status.side));
                    if self.api.set_mode(&p.gdi_name, m, pos).is_ok() {
                        return Ok(Prepared { monitor: p.monitor_path.clone(), mode: m, attached_by_app: true });
                    }
                }
                return Ok(Prepared { monitor: p.monitor_path.clone(), mode: cur, attached_by_app: st.memo.attached_by_app });
            }
            VirtualTarget::Inactive(i) => i,
        };
        // (the driver's own modes change only on the user's action, `add_mode`: it needs a UAC prompt and a device
        // restart; here the nearest mode it offers is used)
        // the note first: a crash right after the change still turns it off at the next start
        st.memo.attached_by_app = true;
        st.memo.monitor = t.paths[add].monitor_path.clone();
        st.memo.save(&self.file).map_err(|e| e.to_string())?;
        if let Err(e) = self.api.apply(&t, &plan_attach(&t, add)) {
            st.memo.attached_by_app = false;
            let _ = st.memo.save(&self.file);
            return Err(format!("{e:#}"));
        }
        // it shows up in a moment
        let mut on = None;
        for _ in 0..40 {
            if let Ok(t2) = self.api.query() {
                if let Some(p) = t2.active_virtual() {
                    on = Some((t2.clone(), p.clone()));
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let (t2, p) = on.ok_or_else(|| duo_core::lang::t("sanal ekran açılmadı", "the virtual display did not come on").to_string())?;
        let cur = p.rect.unwrap_or_default();
        let offered = self.api.modes(&p.gdi_name);
        let mode = want
            .and_then(|w| vdisplay::choose_mode(&offered, w))
            .unwrap_or(Mode::new(cur.w, cur.h, p.hz));
        let pos = place(&others(&t2), (mode.width, mode.height), st.memo.position, st.status.side);
        if (mode.width, mode.height, cur.x, cur.y) != (cur.w, cur.h, pos.0, pos.1) || (mode.hz != p.hz && mode.hz > 0) {
            // a mode it refuses still leaves a working (Windows-chosen) one
            st.refused = self.api.set_mode(&p.gdi_name, mode, pos).is_err();
        }
        Ok(Prepared { monitor: p.monitor_path.clone(), mode, attached_by_app: true })
    }

    /// The session ended. `now_too`: a real end ("Durdur", the other user, quitting); else a dropped connection
    /// that may come back within [`GRACE_US`].
    pub fn session_ended(&self, now: u64, now_too: bool) {
        if let Ok(mut st) = self.st.lock() {
            if st.memo.attached_by_app {
                let at = if now_too { now } else { now + GRACE_US };
                st.release_at = Some(st.release_at.map_or(at, |r| r.min(at)));
            }
        }
    }

    /// Every half second: off when its time has come and no session is live (streaming or paused).
    pub fn tick(&self, now: u64, live: bool) {
        if let Ok(mut st) = self.st.lock() {
            if release_due(st.release_at, now, live) {
                st.release_at = None;
                let _ = self.detach_locked(&mut st);
            }
        }
    }

    /// Off now (quitting, role change), if DuoScreen turned it on.
    pub fn release_now(&self) {
        if let Ok(mut st) = self.st.lock() {
            st.release_at = None;
            if st.memo.attached_by_app {
                let _ = self.detach_locked(&mut st);
            }
        }
    }

    fn detach_locked(&self, st: &mut State) -> Result<(), String> {
        let t = self.api.query().map_err(|e| format!("{e:#}"))?;
        if let Some(p) = t.active_virtual() {
            let r = p.rect.unwrap_or_default();
            // where the user left it, for the next time
            Self::look(st, Some(&t));
            self.api.park_pointer(r);
            self.api.apply(&t, &plan_detach(&t)).map_err(|e| format!("{e:#}"))?;
            self.api.rescue_windows();
        }
        st.memo.attached_by_app = false;
        st.status = ExtendStatus { wanted: st.status.wanted, exact: st.status.exact, side: st.status.side, ..Default::default() };
        st.memo.save(&self.file).map_err(|e| e.to_string())
    }
}

/// The monitors that are on, without the virtual one.
fn others(t: &vdisplay::Topology) -> Vec<DeskRect> {
    t.paths.iter().filter(|q| q.active && !q.virtual_target).filter_map(|q| q.rect).collect()
}

/// The side a virtual display with its corner at `x`, `y` stood on (its size is not known any more: one pixel does).
fn side_at(t: &vdisplay::Topology, x: i32, y: i32) -> Option<Side> {
    side_of(&others(t), DeskRect { x, y, w: 1, h: 1 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use duo_media::vdisplay::{ConfigPlan, PathView, Topology, NO_MODE};

    /// The display setup in memory: applying a plan turns paths on and off like Windows would.
    #[derive(Debug)]
    struct Fake {
        t: Mutex<Topology>,
        log: Mutex<Vec<String>>,
        modes: Vec<Mode>,
        /// Windows refuses a new mode or place.
        refuses: std::sync::atomic::AtomicBool,
    }

    impl Fake {
        fn new(virtual_on: bool) -> Fake {
            let mut msi = PathView {
                adapter: 1,
                active: true,
                target_available: true,
                monitor_path: "MSI".into(),
                gdi_name: "\\\\.\\DISPLAY1".into(),
                source_mode: 0,
                target_mode: 1,
                rect: Some(DeskRect { x: 0, y: 0, w: 3440, h: 1440 }),
                hz: 144,
                ..Default::default()
            };
            msi.monitor_name = "MSI".into();
            let mut paths = vec![msi];
            for s in 0..2 {
                paths.push(PathView {
                    adapter: 2,
                    source_id: s,
                    target_id: 9,
                    target_available: true,
                    virtual_target: true,
                    monitor_path: "LNX".into(),
                    gdi_name: format!("\\\\.\\DISPLAY{}", s + 2),
                    source_mode: NO_MODE,
                    target_mode: NO_MODE,
                    ..Default::default()
                });
            }
            if virtual_on {
                paths[1].active = true;
                paths[1].rect = Some(DeskRect { x: -1920, y: 0, w: 1920, h: 1080 });
            }
            Fake { t: Mutex::new(Topology::fake(paths, 2)), log: Mutex::new(vec![]), modes: vec![Mode::new(1920, 1080, 60), Mode::new(2560, 1440, 60), Mode::new(2560, 1440, 120)], refuses: Default::default() }
        }
        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
        fn on(&self) -> Option<DeskRect> {
            self.t.lock().unwrap().active_virtual().and_then(|p| p.rect)
        }
    }

    impl DisplayApi for Fake {
        fn query(&self) -> anyhow::Result<Topology> {
            Ok(self.t.lock().unwrap().clone())
        }
        fn modes(&self, _gdi: &str) -> Vec<Mode> {
            self.modes.clone()
        }
        fn apply(&self, t: &Topology, plan: &ConfigPlan) -> anyhow::Result<()> {
            let mut new = t.clone();
            for (i, p) in new.paths.iter_mut().enumerate() {
                let keep = plan.paths.iter().any(|x| x.raw == i);
                if keep && !p.active {
                    p.rect = Some(DeskRect { x: 3440, y: 0, w: 1920, h: 1080 }); // Windows' own pick
                }
                p.active = keep;
                if !keep {
                    p.rect = None;
                }
            }
            *self.t.lock().unwrap() = Topology::fake(new.paths, t.mode_count);
            self.log.lock().unwrap().push(format!("apply {}", plan.paths.len()));
            Ok(())
        }
        fn set_mode(&self, gdi: &str, mode: Mode, pos: (i32, i32)) -> anyhow::Result<()> {
            anyhow::ensure!(!self.refuses.load(std::sync::atomic::Ordering::Relaxed), "refused");
            let mut t = self.t.lock().unwrap();
            if let Some(p) = t.paths.iter_mut().find(|p| p.active && p.gdi_name == gdi) {
                p.rect = Some(DeskRect { x: pos.0, y: pos.1, w: mode.width, h: mode.height });
                p.hz = mode.hz;
            }
            self.log.lock().unwrap().push(format!("mode {}x{}@{} at {},{}", mode.width, mode.height, mode.hz, pos.0, pos.1));
            Ok(())
        }
        fn park_pointer(&self, _from: DeskRect) {
            self.log.lock().unwrap().push("park".into());
        }
        fn rescue_windows(&self) -> usize {
            0
        }
    }

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("duoscreen-extend-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_crash_and_start_up_decisions() {
        assert_eq!(startup_action(true, true, false), Startup::Detach);
        assert_eq!(startup_action(true, false, false), Startup::Forget);
        assert_eq!(startup_action(false, true, false), Startup::Nothing, "the user's own: left alone");
        assert_eq!(startup_action(true, true, true), Startup::Nothing, "a session uses it");
        assert!(!release_due(None, 10, false));
        assert!(!release_due(Some(20), 10, false));
        assert!(release_due(Some(10), 10, false));
        assert!(!release_due(Some(10), 30, true), "a live (also a paused) session keeps it");
    }

    #[test]
    fn attached_for_the_session_and_taken_off_after_it() {
        let d = dir("a");
        let fake = Arc::new(Fake::new(false));
        let x = Extend::new(fake.clone(), Arc::new(vdisplay::OfferedModesOnly), &d);
        let p = x.prepare(Some(Mode::new(2880, 1620, 60))).unwrap();
        // 2880x1620 is not offered: the same shape nearest in size, right of the primary
        assert_eq!((p.monitor.as_str(), p.mode, p.attached_by_app), ("LNX", Mode::new(2560, 1440, 60), true));
        assert_eq!(fake.on(), Some(DeskRect { x: 3440, y: 0, w: 2560, h: 1440 }));
        assert_eq!(fake.log(), ["apply 2", "mode 2560x1440@60 at 3440,0"]);
        let st = x.status();
        assert_eq!((st.wanted, st.exact, st.width), (Some(Mode::new(2880, 1620, 60)), false, 2560), "Settings offers to add 2880x1620");
        assert_eq!(x.add_mode(), Ok(false), "the stub driver cannot be told");
        assert!(Memo::load(&d.join(FILE)).attached_by_app, "noted before anything changed");
        // a dropped connection: kept through the grace period, and a session coming back cancels the release
        x.session_ended(1_000, false);
        x.tick(1_000 + GRACE_US - 1, false);
        assert!(fake.on().is_some());
        x.prepare(Some(Mode::new(2880, 1620, 60))).unwrap();
        x.tick(1_000 + GRACE_US + 1, false);
        assert!(fake.on().is_some(), "the new session holds it");
        assert_eq!(fake.log().len(), 2, "nothing changed for the second session");
        // paused (live) at the deadline: kept; the real end: off at once, the pointer parked first
        x.session_ended(5_000, false);
        x.tick(5_000 + GRACE_US, true);
        assert!(fake.on().is_some());
        x.session_ended(6_000, true);
        x.tick(6_000, false);
        assert_eq!(fake.on(), None);
        assert_eq!(&fake.log()[2..], ["park", "apply 1"]);
        let m = Memo::load(&d.join(FILE));
        assert!(!m.attached_by_app);
        assert_eq!(m.position, Some((3440, 0)));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_new_screen_size_resizes_ours_on_the_reconnection() {
        // "Ekran Boyutu" changed on the receiver: the session reconnects within the grace period with another size
        let d = dir("e");
        let fake = Arc::new(Fake::new(false));
        let x = Extend::new(fake.clone(), Arc::new(vdisplay::OfferedModesOnly), &d);
        x.prepare(Some(Mode::new(2560, 1440, 60))).unwrap();
        assert_eq!(fake.on(), Some(DeskRect { x: 3440, y: 0, w: 2560, h: 1440 }));
        x.session_ended(1_000, false);
        let p = x.prepare(Some(Mode::new(1920, 1080, 60))).unwrap();
        assert_eq!((p.mode, p.attached_by_app), (Mode::new(1920, 1080, 60), true));
        assert_eq!(fake.on(), Some(DeskRect { x: 3440, y: 0, w: 1920, h: 1080 }), "resized where it was");
        let st = x.status();
        assert!(st.exact && st.width == 1920, "no 'Çözünürlüğü Ekle' for a size the driver offers: {st:?}");
        assert_eq!(fake.log().last().map(String::as_str), Some("mode 1920x1080@60 at 3440,0"));
        // the same size again: nothing changes
        let n = fake.log().len();
        x.prepare(Some(Mode::new(1920, 1080, 60))).unwrap();
        assert_eq!(fake.log().len(), n);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_users_own_virtual_display_is_never_touched() {
        let d = dir("b");
        let fake = Arc::new(Fake::new(true));
        let x = Extend::new(fake.clone(), Arc::new(vdisplay::OfferedModesOnly), &d);
        let p = x.prepare(Some(Mode::new(2560, 1440, 60))).unwrap();
        assert_eq!((p.mode, p.attached_by_app), (Mode::new(1920, 1080, 0), false), "used as it is");
        x.session_ended(0, true);
        x.tick(1, false);
        x.release_now();
        x.recover();
        assert!(fake.log().is_empty(), "{:?}", fake.log());
        assert!(fake.on().is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_crash_left_it_on_and_the_next_start_takes_it_off() {
        let d = dir("c");
        let fake = Arc::new(Fake::new(true));
        Memo { attached_by_app: true, monitor: "LNX".into(), position: Some((-1920, 0)), ..Default::default() }.save(&d.join(FILE)).unwrap();
        let x = Extend::new(fake.clone(), Arc::new(vdisplay::OfferedModesOnly), &d);
        x.recover();
        assert_eq!(fake.on(), None);
        assert!(!Memo::load(&d.join(FILE)).attached_by_app);
        // and the next session puts it where the user had it (left of the primary)
        x.prepare(Some(Mode::new(1920, 1080, 60))).unwrap();
        assert_eq!(fake.on(), Some(DeskRect { x: -1920, y: 0, w: 1920, h: 1080 }));
        // the note without the monitor on (a reboot): only the note goes
        let fake2 = Arc::new(Fake::new(false));
        Memo { attached_by_app: true, ..Default::default() }.save(&d.join(FILE)).unwrap();
        Extend::new(fake2.clone(), Arc::new(vdisplay::OfferedModesOnly), &d).recover();
        assert!(fake2.log().is_empty());
        assert!(!Memo::load(&d.join(FILE)).attached_by_app);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_users_side_now_and_every_time() {
        let d = dir("f");
        let fake = Arc::new(Fake::new(false));
        let x = Extend::new(fake.clone(), Arc::new(vdisplay::OfferedModesOnly), &d);
        assert_eq!(x.status().side, Side::Right, "never chosen");
        // chosen while it is off: nothing changes on the desktop, the next session has it there
        x.move_to(Side::Left).unwrap();
        assert!(fake.log().is_empty());
        x.prepare(Some(Mode::new(1920, 1080, 60))).unwrap();
        assert_eq!(fake.on(), Some(DeskRect { x: -1920, y: 0, w: 1920, h: 1080 }));
        assert_eq!(x.status().side, Side::Left);
        // while it is on: moved at once, its size and rate kept; the same side again changes nothing
        x.move_to(Side::Above).unwrap();
        assert_eq!(fake.log().last().map(String::as_str), Some("mode 1920x1080@60 at 0,-1080"));
        let n = fake.log().len();
        x.move_to(Side::Above).unwrap();
        assert_eq!(fake.log().len(), n);
        // the receiver wants another size: bigger, and still above (it does not jump to the right)
        x.prepare(Some(Mode::new(2560, 1440, 60))).unwrap();
        assert_eq!(fake.on(), Some(DeskRect { x: 0, y: -1440, w: 2560, h: 1440 }));
        // dragged to the left in Windows' settings: noticed, and a new start of the program still knows it
        fake.set_mode("\\\\.\\DISPLAY2", Mode::new(2560, 1440, 60), (-2560, 200)).unwrap();
        x.look_again();
        assert_eq!(x.status().side, Side::Left);
        x.session_ended(0, true);
        x.tick(1, false);
        assert_eq!((fake.on(), x.status().side), (None, Side::Left));
        let y = Extend::new(fake.clone(), Arc::new(vdisplay::OfferedModesOnly), &d);
        assert_eq!(y.status().side, Side::Left);
        y.prepare(Some(Mode::new(2560, 1440, 60))).unwrap();
        assert_eq!(fake.on(), Some(DeskRect { x: -2560, y: 200, w: 2560, h: 1440 }), "exactly where it was");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_place_changed_or_refused_by_windows() {
        let d = dir("h");
        let fake = Arc::new(Fake::new(false));
        let x = Extend::new(fake.clone(), Arc::new(vdisplay::OfferedModesOnly), &d);
        x.move_to(Side::Left).unwrap();
        // refused: it works where Windows put it, and that is not taken for the user's wish
        fake.refuses.store(true, std::sync::atomic::Ordering::Relaxed);
        x.prepare(Some(Mode::new(1920, 1080, 60))).unwrap();
        assert_eq!(fake.on().map(|r| r.x), Some(3440));
        x.look_again();
        assert_eq!(x.status().side, Side::Left);
        x.release_now();
        fake.refuses.store(false, std::sync::atomic::Ordering::Relaxed);
        x.prepare(Some(Mode::new(1920, 1080, 60))).unwrap();
        assert_eq!((fake.on().map(|r| r.x), x.status().side), (Some(-1920), Side::Left));
        // put above in Windows' settings, then turned off there too: the next session has it above, as the page says
        fake.set_mode("\\\\.\\DISPLAY2", Mode::new(1920, 1080, 60), (300, -1080)).unwrap();
        x.look_again();
        let off = fake.query().unwrap();
        fake.apply(&off, &plan_detach(&off)).unwrap();
        x.prepare(Some(Mode::new(1920, 1080, 60))).unwrap();
        assert_eq!((fake.on().map(|r| (r.x, r.y)), x.status().side), (Some((300, -1080)), Side::Above));
        // it is Windows' main display: moving it would make another one the main display, so that is not done
        for (gdi, pos) in [("\\\\.\\DISPLAY1", (1920, 0)), ("\\\\.\\DISPLAY2", (0, 0))] {
            fake.set_mode(gdi, Mode::new(1920, 1080, 60), pos).unwrap();
        }
        let n = fake.log().len();
        assert!(x.move_to(Side::Right).is_err());
        assert_eq!((fake.log().len(), x.status().side), (n, Side::Above));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_note_of_an_older_version_still_tells_the_side() {
        let d = dir("g");
        std::fs::write(d.join(FILE), br#"{"attachedByApp": false, "monitor": "LNX", "position": [-3440, 0]}"#).unwrap();
        let fake = Arc::new(Fake::new(false));
        let x = Extend::new(fake.clone(), Arc::new(vdisplay::OfferedModesOnly), &d);
        assert_eq!(x.status().side, Side::Left);
        // it was wider then: on the left again, not on the right
        x.prepare(Some(Mode::new(2560, 1440, 60))).unwrap();
        assert_eq!(fake.on(), Some(DeskRect { x: -2560, y: 0, w: 2560, h: 1440 }));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn no_virtual_display_is_an_error_not_a_mirror() {
        let d = dir("d");
        let fake = Fake::new(false);
        fake.t.lock().unwrap().paths.retain(|p| !p.virtual_target);
        let x = Extend::new(Arc::new(fake), Arc::new(vdisplay::OfferedModesOnly), &d);
        assert!(x.prepare(None).is_err());
        assert!(!x.status().error.is_empty());
        assert!(!Memo::load(&d.join(FILE)).attached_by_app);
        let _ = std::fs::remove_dir_all(&d);
    }
}
