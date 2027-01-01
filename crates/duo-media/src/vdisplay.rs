//! "Genişlet" (Extend): the virtual display joins the desktop for a session and leaves it afterwards, like Spacedesk
//! or Duet do it. Windows' own display configuration API does the work (`QueryDisplayConfig` / `SetDisplayConfig`,
//! `ChangeDisplaySettingsEx` for the virtual monitor's own mode and place); the other monitors keep their modes,
//! places and the primary choice.
//!
//! Everything that decides (which path, which mode, where it goes, how the configuration handed to Windows looks) is
//! pure and works on [`Topology`], so it is tested with made-up display setups. The calls that change anything sit
//! behind [`DisplayApi`]: the app uses [`Win32Display`], tests and `duoscreen-cli display plan` use
//! [`ReadOnlyDisplay`], which can look but refuses every change.
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{ERROR_SUCCESS, LUID};

use crate::gfx::utf16;
use crate::monitors::{looks_virtual, root_adapter_path};

/// A display mode: size in pixels and refresh rate (Hz, rounded; 0 = unknown).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

impl Mode {
    pub fn new(width: u32, height: u32, hz: u32) -> Mode {
        Mode { width, height, hz }
    }
    fn area(&self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

/// A monitor's place on the desktop (desktop pixels, the primary monitor's top-left is 0,0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeskRect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl DeskRect {
    pub fn right(&self) -> i32 {
        self.x + self.w as i32
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h as i32
    }
    fn overlaps(&self, o: &DeskRect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    /// Shares an edge (some length of it) with `o` without overlapping: Windows' rule for a monitor's place.
    fn touches(&self, o: &DeskRect) -> bool {
        let vert = (self.right() == o.x || o.right() == self.x) && self.y < o.bottom() && o.y < self.bottom();
        let horiz = (self.bottom() == o.y || o.bottom() == self.y) && self.x < o.right() && o.x < self.right();
        vert || horiz
    }
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
}

/// `DISPLAYCONFIG_PATH_MODE_IDX_INVALID`: no mode given (Windows picks one with `SDC_ALLOW_CHANGES`).
pub const NO_MODE: u32 = u32::MAX;

/// One path of `QueryDisplayConfig(QDC_ALL_PATHS)`: a source (a desktop "screen" of a graphics adapter) wired to a
/// target (a monitor output). Every source/target pair an adapter could drive is listed, active or not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathView {
    /// The adapter's LUID (high << 32 | low).
    pub adapter: u64,
    pub source_id: u32,
    pub target_id: u32,
    pub active: bool,
    /// A monitor is connected to the target (for a virtual display driver: its monitor exists).
    pub target_available: bool,
    /// The target belongs to a virtual display driver (IddCx: a root-enumerated adapter, or a typical name).
    pub virtual_target: bool,
    /// "Linux FHD", "MSI MAG341CQ"
    pub monitor_name: String,
    /// `\\?\DISPLAY#LNX0000#...`: the id `monitors::MonitorInfo` uses.
    pub monitor_path: String,
    /// The source's GDI name ("\\.\DISPLAY2").
    pub gdi_name: String,
    /// Indices into the mode array ([`NO_MODE`] = none).
    pub source_mode: u32,
    pub target_mode: u32,
    /// An active path's place on the desktop (its source mode).
    pub rect: Option<DeskRect>,
    pub hz: u32,
}

impl PathView {
    fn same_target(&self, o: &PathView) -> bool {
        self.adapter == o.adapter && self.target_id == o.target_id
    }
}

/// What `QueryDisplayConfig(QDC_ALL_PATHS)` said, readable and as Windows gave it (to hand back changed).
#[derive(Clone, Default)]
pub struct Topology {
    pub paths: Vec<PathView>,
    pub mode_count: usize,
    raw_paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    raw_modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

impl std::fmt::Debug for Topology {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Topology").field("paths", &self.paths).field("mode_count", &self.mode_count).finish()
    }
}

impl Topology {
    /// A made-up display setup (tests, fakes): no raw arrays, so it can never be applied.
    pub fn fake(paths: Vec<PathView>, mode_count: usize) -> Topology {
        Topology { paths, mode_count, ..Default::default() }
    }

    /// The active monitors' places.
    pub fn desktop(&self) -> Vec<DeskRect> {
        self.paths.iter().filter(|p| p.active).filter_map(|p| p.rect).collect()
    }

    /// The primary monitor's place (the one at 0,0).
    pub fn primary(&self) -> Option<DeskRect> {
        self.desktop().into_iter().find(|r| r.x == 0 && r.y == 0)
    }

    /// The active virtual path, if the virtual display is part of the desktop.
    pub fn active_virtual(&self) -> Option<&PathView> {
        self.paths.iter().find(|p| p.active && p.virtual_target)
    }
}

/// Where the virtual display stands in a [`Topology`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualTarget {
    /// Part of the desktop already (index of its active path).
    Active(usize),
    /// Its monitor exists but is not on the desktop: this path (a free source of its adapter) would show it.
    Inactive(usize),
    /// No virtual monitor (no driver, or the driver has no monitor).
    Missing,
}

/// Finds the virtual display and, when it is off, the path that turns it on: a source of the same adapter that no
/// active path uses (the lowest such source id, which is what Windows itself picks).
pub fn find_virtual(t: &Topology) -> VirtualTarget {
    if let Some(i) = t.paths.iter().position(|p| p.active && p.virtual_target) {
        return VirtualTarget::Active(i);
    }
    let used = |p: &PathView| t.paths.iter().any(|a| a.active && a.adapter == p.adapter && a.source_id == p.source_id);
    let busy_target = |p: &PathView| t.paths.iter().any(|a| a.active && a.same_target(p));
    let mut best: Option<usize> = None;
    for (i, p) in t.paths.iter().enumerate() {
        if !p.virtual_target || !p.target_available || p.active || busy_target(p) || used(p) {
            continue;
        }
        // the first virtual target (lowest target id), on its lowest free source
        let better = match best {
            None => true,
            Some(b) => {
                let q = &t.paths[b];
                (p.target_id, p.source_id) < (q.target_id, q.source_id) && (p.adapter == q.adapter || p.target_id < q.target_id)
            }
        };
        if better {
            best = Some(i);
        }
    }
    best.map(VirtualTarget::Inactive).unwrap_or(VirtualTarget::Missing)
}

/// The configuration handed to `SetDisplayConfig`: which of the queried paths (by index), active or not, with mode
/// indices into `modes` (indices of the queried mode array, in the new order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPlan {
    pub paths: Vec<PlanPath>,
    pub modes: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanPath {
    pub raw: usize,
    pub active: bool,
    pub source_mode: u32,
    pub target_mode: u32,
}

/// The active paths `keep` (indices), the mode array cut down to the modes they use and renumbered. Untouched
/// paths keep their modes exactly; a path without modes (just turned on) gets [`NO_MODE`] and Windows picks.
fn plan_with(t: &Topology, keep: &[usize]) -> ConfigPlan {
    let mut modes: Vec<usize> = vec![];
    let mut map = |idx: u32| -> u32 {
        if idx == NO_MODE || idx as usize >= t.mode_count {
            return NO_MODE;
        }
        match modes.iter().position(|m| *m == idx as usize) {
            Some(p) => p as u32,
            None => {
                modes.push(idx as usize);
                (modes.len() - 1) as u32
            }
        }
    };
    let mut paths = vec![];
    for &i in keep {
        let p = &t.paths[i];
        let (s, g) = if p.active { (map(p.source_mode), map(p.target_mode)) } else { (NO_MODE, NO_MODE) };
        paths.push(PlanPath { raw: i, active: true, source_mode: s, target_mode: g });
    }
    ConfigPlan { paths, modes }
}

/// Every active path as it is, plus `add` turned on (Windows picks its mode; [`set_mode`] places it afterwards).
pub fn plan_attach(t: &Topology, add: usize) -> ConfigPlan {
    let mut keep: Vec<usize> = (0..t.paths.len()).filter(|&i| t.paths[i].active && !t.paths[add].same_target(&t.paths[i])).collect();
    keep.push(add);
    plan_with(t, &keep)
}

/// Every active path as it is, without the virtual display's.
pub fn plan_detach(t: &Topology) -> ConfigPlan {
    let keep: Vec<usize> = (0..t.paths.len()).filter(|&i| t.paths[i].active && !t.paths[i].virtual_target).collect();
    plan_with(t, &keep)
}

/// The mode for the virtual display: the receiver's own (`want`) if the driver offers it (the refresh rate nearest
/// to `want`'s, a higher one on a tie), else the offered mode of the same aspect ratio nearest in size (a larger one
/// on a tie), else the one the receiver shows the most of (see [`seen_pixels`]; the one nearest in size on a tie). None
/// when nothing is offered.
pub fn choose_mode(offered: &[Mode], want: Mode) -> Option<Mode> {
    let valid: Vec<Mode> = offered.iter().copied().filter(|m| m.width > 0 && m.height > 0).collect();
    if valid.is_empty() {
        return None;
    }
    let hz_pick = |cands: Vec<Mode>| -> Option<Mode> {
        cands.into_iter().min_by_key(|m| ((m.hz as i64 - want.hz as i64).abs(), std::cmp::Reverse(m.hz)))
    };
    let exact: Vec<Mode> = valid.iter().copied().filter(|m| m.width == want.width && m.height == want.height).collect();
    if !exact.is_empty() {
        return hz_pick(exact);
    }
    if want.width > 0 && want.height > 0 {
        let same_ratio = |m: &Mode| {
            // equal within 1 %: 1366x768 and 1920x1080 are both "16:9"
            let a = m.width as f64 / m.height as f64;
            let b = want.width as f64 / want.height as f64;
            (a / b - 1.0).abs() < 0.01
        };
        let ratio: Vec<Mode> = valid.iter().copied().filter(same_ratio).collect();
        if let Some(size) = ratio.iter().min_by_key(|m| ((m.area() as i64 - want.area() as i64).abs(), std::cmp::Reverse(m.area()))) {
            let size = (size.width, size.height);
            return hz_pick(ratio.into_iter().filter(|m| (m.width, m.height) == size).collect());
        }
    }
    let best = valid.iter().max_by_key(|m| (seen_pixels(**m, want), std::cmp::Reverse((m.area() as i64 - want.area() as i64).abs())))?;
    let size = (best.width, best.height);
    hz_pick(valid.iter().copied().filter(|m| (m.width, m.height) == size).collect())
}

/// How much of a picture of `m`'s size a screen of `want`'s size really shows: it is fitted into the screen (black bars
/// where the shapes differ), and made smaller it loses detail, made larger it gains none. So a 16:10 screen gets
/// 2560x1440 (bars of 5 % above and below) and not the larger 3440x1440 (bars of 16 %). An unknown screen: the largest.
fn seen_pixels(m: Mode, want: Mode) -> u64 {
    let scale = match want {
        Mode { width: 0, .. } | Mode { height: 0, .. } => 1.0,
        _ => (want.width as f64 / m.width as f64).min(want.height as f64 / m.height as f64).min(1.0),
    };
    // (in thousands: two that show the same must come out the same)
    (m.area() as f64 * scale * scale / 1000.0).round() as u64
}

/// On which side of the primary monitor the virtual display stands ("Ekranın Yeri").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
    Above,
    Below,
}

fn primary_of(others: &[DeskRect]) -> DeskRect {
    others.iter().find(|r| r.x == 0 && r.y == 0).copied().unwrap_or_default()
}

/// Where the virtual display goes: where the user put it last time (`remembered`, desktop pixels with the primary at
/// 0,0) if that place still fits (touches a monitor, covers none), else on the `side` they had it on ([`place_on`]).
pub fn place(others: &[DeskRect], size: (u32, u32), remembered: Option<(i32, i32)>, side: Side) -> (i32, i32) {
    match remembered {
        Some((x, y)) if fits(others, size, x, y) => (x, y),
        _ => place_on(others, size, side),
    }
}

fn fits(others: &[DeskRect], size: (u32, u32), x: i32, y: i32) -> bool {
    let r = DeskRect { x, y, w: size.0, h: size.1 };
    !others.iter().any(|o| r.overlaps(o)) && (others.is_empty() || others.iter().any(|o| r.touches(o)))
}

/// The place on `side` of the primary monitor, their top (or left) edges aligned; if another monitor is already there,
/// beyond the outermost monitor on that side.
pub fn place_on(others: &[DeskRect], size: (u32, u32), side: Side) -> (i32, i32) {
    let (w, h) = (size.0 as i32, size.1 as i32);
    let beside = |r: DeskRect| match side {
        Side::Left => (r.x - w, r.y),
        Side::Right => (r.right(), r.y),
        Side::Above => (r.x, r.y - h),
        Side::Below => (r.x, r.bottom()),
    };
    let (x, y) = beside(primary_of(others));
    if fits(others, size, x, y) {
        return (x, y);
    }
    // (the monitor nearest to the aligned edge among equals, so that the result does not depend on their order)
    let outermost = match side {
        Side::Left => others.iter().min_by_key(|r| (r.x, r.y)),
        Side::Right => others.iter().min_by_key(|r| (-r.right(), r.y)),
        Side::Above => others.iter().min_by_key(|r| (r.y, r.x)),
        Side::Below => others.iter().min_by_key(|r| (-r.bottom(), r.x)),
    };
    outermost.map_or((0, 0), |r| beside(*r))
}

/// The side of the primary monitor `r` stands on (also when the user moved it in Windows' own settings); None when it is
/// the primary one itself. Diagonally, left and right win: that is where one looks.
pub fn side_of(others: &[DeskRect], r: DeskRect) -> Option<Side> {
    let p = primary_of(others);
    if r.right() <= p.x {
        Some(Side::Left)
    } else if r.x >= p.right() {
        Some(Side::Right)
    } else if r.bottom() <= p.y {
        Some(Side::Above)
    } else if r.y >= p.bottom() {
        Some(Side::Below)
    } else {
        None
    }
}

// ------------------------------------------------------------------------------------------------ the driver

/// Makes the virtual display driver offer a mode it does not offer yet (its own settings). Behind a trait: how it is
/// done depends on the driver and its version.
pub trait DriverModes: Send + Sync + std::fmt::Debug {
    /// Ok(true) when the driver now offers `want`; Ok(false) when this driver cannot be told (then only the modes it
    /// already offers are used, see [`choose_mode`]).
    fn ensure_mode(&self, want: Mode) -> Result<bool>;
}

/// The driver's settings are not changed: the closest mode it already offers is used.
#[derive(Debug)]
pub struct OfferedModesOnly;

impl DriverModes for OfferedModesOnly {
    fn ensure_mode(&self, _want: Mode) -> Result<bool> {
        Ok(false)
    }
}

/// Which virtual display driver is installed (by its hardware id, never by the monitor's name).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverKind {
    /// The 2023 MTT / IddSample build (`root\iddsampledriver`): reads `C:\IddSampleDriver\option.txt` when the
    /// device starts (line 1 = monitor count, then "W, H, Hz" lines). No pipe.
    IddSample,
    /// Virtual Display Driver 24.10+ (`Root\MttVDD`): `vdd_settings.xml` (default `C:\VirtualDisplayDriver`).
    MttVdd,
    Other,
}

pub fn driver_kind(hardware_id: &str) -> DriverKind {
    let h = hardware_id.to_ascii_lowercase();
    if h.contains("iddsampledriver") {
        DriverKind::IddSample
    } else if h.contains("mttvdd") {
        DriverKind::MttVdd
    } else {
        DriverKind::Other
    }
}

/// `option.txt` with `want` added as a "W, H, Hz" line when it is not there yet (None = already offered). Lines are
/// never removed and the first one (the monitor count) is left as it is.
pub fn option_txt_with(text: &str, want: Mode) -> Option<String> {
    let has = text.lines().skip(1).any(|l| {
        let v: Vec<u32> = l.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        v.len() >= 3 && (v[0], v[1], v[2]) == (want.width, want.height, want.hz)
    });
    if has {
        return None;
    }
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = text.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(nl);
    }
    out.push_str(&format!("{}, {}, {}{nl}", want.width, want.height, want.hz));
    Some(out)
}

/// `vdd_settings.xml` with `want` added inside `<resolutions>` when it is not there yet (None = already offered or
/// no `<resolutions>` element to add to). Nothing else in the file changes.
pub fn vdd_xml_with(text: &str, want: Mode) -> Option<String> {
    let entry = |w: u32, h: u32, r: u32| format!("<width>{w}</width><height>{h}</height><refresh_rate>{r}</refresh_rate>");
    let squashed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if squashed.contains(&entry(want.width, want.height, want.hz)) {
        return None;
    }
    let at = text.find("</resolutions>")?;
    let item = format!(
        "    <resolution>\n        <width>{}</width>\n        <height>{}</height>\n        <refresh_rate>{}</refresh_rate>\n    </resolution>\n    ",
        want.width, want.height, want.hz
    );
    Some(format!("{}{}{}", &text[..at], item, &text[at..]))
}

/// A virtual display driver's device: `ROOT\UNKNOWN\0000` and its hardware id (`root\iddsampledriver`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverDevice {
    pub instance_id: String,
    pub hardware_id: String,
    pub kind: DriverKind,
}

/// The file the driver reads its modes from, and the same file with `want` added (None = it offers `want` already).
pub fn driver_file_change(kind: DriverKind, text: &str, want: Mode) -> Option<String> {
    match kind {
        DriverKind::IddSample => option_txt_with(text, want),
        DriverKind::MttVdd => vdd_xml_with(text, want),
        DriverKind::Other => None,
    }
}

/// The installed virtual display driver's device, found by hardware id under `HKLM\SYSTEM\CurrentControlSet\Enum\
/// ROOT` (read only).
pub fn find_driver_device() -> Option<DriverDevice> {
    use windows::Win32::System::Registry::*;
    let base = "SYSTEM\\CurrentControlSet\\Enum\\ROOT";
    let sub_keys = |path: &str| -> Vec<String> {
        let mut out = vec![];
        unsafe {
            let w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let mut k = HKEY::default();
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, windows::core::PCWSTR(w.as_ptr()), None, KEY_READ, &mut k) != ERROR_SUCCESS {
                return out;
            }
            for i in 0..4096u32 {
                let mut buf = [0u16; 256];
                let mut n = buf.len() as u32;
                if RegEnumKeyExW(k, i, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut n, None, None, None, None) != ERROR_SUCCESS {
                    break;
                }
                out.push(String::from_utf16_lossy(&buf[..n as usize]));
            }
            let _ = RegCloseKey(k);
        }
        out
    };
    let hardware_ids = |path: &str| -> Vec<String> {
        unsafe {
            let w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let v: Vec<u16> = "HardwareID".encode_utf16().chain(Some(0)).collect();
            let mut buf = vec![0u16; 1024];
            let mut n = (buf.len() * 2) as u32;
            let r = RegGetValueW(HKEY_LOCAL_MACHINE, windows::core::PCWSTR(w.as_ptr()), windows::core::PCWSTR(v.as_ptr()), RRF_RT_REG_MULTI_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut n));
            if r != ERROR_SUCCESS {
                return vec![];
            }
            buf.truncate(n as usize / 2);
            String::from_utf16_lossy(&buf).split('\0').filter(|s| !s.is_empty()).map(|s| s.to_string()).collect()
        }
    };
    for class in sub_keys(base) {
        for inst in sub_keys(&format!("{base}\\{class}")) {
            for hw in hardware_ids(&format!("{base}\\{class}\\{inst}")) {
                let kind = driver_kind(&hw);
                if kind != DriverKind::Other {
                    return Some(DriverDevice { instance_id: format!("ROOT\\{class}\\{inst}"), hardware_id: hw, kind });
                }
            }
        }
    }
    None
}

/// Where the driver keeps its modes: `C:\IddSampleDriver\option.txt` (2023 build) or `vdd_settings.xml` in the
/// folder its `VDDPATH` registry value names (default `C:\VirtualDisplayDriver`).
pub fn driver_settings_file(kind: DriverKind) -> Option<std::path::PathBuf> {
    match kind {
        DriverKind::IddSample => Some("C:\\IddSampleDriver\\option.txt".into()),
        DriverKind::MttVdd => {
            let dir = vdd_path().unwrap_or_else(|| "C:\\VirtualDisplayDriver".into());
            Some(std::path::Path::new(&dir).join("vdd_settings.xml"))
        }
        DriverKind::Other => None,
    }
}

fn vdd_path() -> Option<String> {
    use windows::Win32::System::Registry::*;
    unsafe {
        let k: Vec<u16> = "SOFTWARE\\MikeTheTech\\VirtualDisplayDriver".encode_utf16().chain(Some(0)).collect();
        let v: Vec<u16> = "VDDPATH".encode_utf16().chain(Some(0)).collect();
        let mut buf = vec![0u16; 520];
        let mut n = (buf.len() * 2) as u32;
        let r = RegGetValueW(HKEY_LOCAL_MACHINE, windows::core::PCWSTR(k.as_ptr()), windows::core::PCWSTR(v.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut n));
        if r != ERROR_SUCCESS {
            return None;
        }
        buf.truncate((n as usize / 2).saturating_sub(1));
        Some(String::from_utf16_lossy(&buf)).filter(|s| !s.trim().is_empty())
    }
}

/// The real driver: adds the mode to its settings file and restarts the device so it reads them (one UAC prompt:
/// copying into the driver's folder and `pnputil /restart-device` need administrator rights). Only on the user's
/// action ("Çözünürlüğü Ekle"), never by itself during a session; never the driver's pipe (its reload crashes).
#[derive(Debug)]
pub struct VddDriver;

impl DriverModes for VddDriver {
    fn ensure_mode(&self, want: Mode) -> Result<bool> {
        if want.width == 0 || want.height == 0 {
            bail!("no mode");
        }
        let dev = find_driver_device().ok_or_else(|| anyhow!(duo_core::lang::t("sanal ekran sürücüsü bulunamadı", "no virtual display driver")))?;
        let file = driver_settings_file(dev.kind).ok_or_else(|| anyhow!("unknown driver: {}", dev.hardware_id))?;
        let text = std::fs::read(&file).map(|b| String::from_utf8_lossy(&b).into_owned())?;
        let Some(new) = driver_file_change(dev.kind, &text, want) else { return Ok(true) };
        // written next to nothing of the driver's: a temp copy, moved in by the elevated step
        let tmp = std::env::temp_dir().join(format!("duoscreen-vdd-{}.tmp", std::process::id()));
        std::fs::write(&tmp, new.as_bytes())?;
        let windows = system_folder()?;
        let args = elevated_args(&windows, &tmp, &file, &dev.instance_id);
        let r = run_elevated(&windows, "cmd.exe", &args);
        let _ = std::fs::remove_file(&tmp);
        r?;
        Ok(true)
    }
}

/// `cmd /c copy /y "<tmp>" "<file>" && "<windows>\pnputil.exe" /restart-device "<instance>"`: the one elevated step.
pub fn elevated_args(windows: &std::path::Path, tmp: &std::path::Path, file: &std::path::Path, instance: &str) -> String {
    format!("/d /c copy /y \"{}\" \"{}\" >nul && \"{}\" /restart-device \"{}\"", tmp.display(), file.display(), windows.join("pnputil.exe").display(), instance)
}

/// Windows' own programs (C:\Windows\System32), asked of Windows: the environment can be changed by any program.
fn system_folder() -> Result<std::path::PathBuf> {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 260];
    // SAFETY: the call writes at most the buffer's length.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        bail!("no system folder");
    }
    Ok(String::from_utf16_lossy(&buf[..n]).into())
}

/// Runs Windows' own `<windows>\<exe> args` as administrator (UAC) and waits for it. By its whole path and in its own folder:
/// a bare "cmd.exe" would be looked for where DuoScreen was started first (Downloads), and run with every right.
fn run_elevated(windows: &std::path::Path, exe: &str, args: &str) -> Result<()> {
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SEE_MASK_NO_CONSOLE, SHELLEXECUTEINFOW};
    let verb: Vec<u16> = "runas".encode_utf16().chain(Some(0)).collect();
    let wide = |p: &std::path::Path| -> Vec<u16> { std::os::windows::ffi::OsStrExt::encode_wide(p.as_os_str()).chain(Some(0)).collect() };
    let (file, folder) = (wide(&windows.join(exe)), wide(windows));
    let params: Vec<u16> = args.encode_utf16().chain(Some(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NO_CONSOLE,
        lpVerb: windows::core::PCWSTR(verb.as_ptr()),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpParameters: windows::core::PCWSTR(params.as_ptr()),
        lpDirectory: windows::core::PCWSTR(folder.as_ptr()),
        nShow: 0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| anyhow!(crate::win_err(&e)))?;
        if info.hProcess.is_invalid() {
            bail!("no process");
        }
        WaitForSingleObject(info.hProcess, 60_000);
        let mut code = 0u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = windows::Win32::Foundation::CloseHandle(info.hProcess);
        if code != 0 {
            bail!("exit {code}");
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------------ Windows

/// The calls that look at and change the display setup.
pub trait DisplayApi: Send + Sync + std::fmt::Debug {
    /// `QueryDisplayConfig(QDC_ALL_PATHS)` with names.
    fn query(&self) -> Result<Topology>;
    /// The modes an active source (GDI name) can be set to.
    fn modes(&self, gdi: &str) -> Vec<Mode>;
    /// Hands `plan` (built from `t`) to `SetDisplayConfig`.
    fn apply(&self, t: &Topology, plan: &ConfigPlan) -> Result<()>;
    /// The virtual display's mode and place.
    fn set_mode(&self, gdi: &str, mode: Mode, pos: (i32, i32)) -> Result<()>;
    /// Before the virtual display goes: the mouse pointer leaves it (to the primary monitor's middle).
    fn park_pointer(&self, from: DeskRect);
    /// After it went: windows left on no monitor at all come to the primary one (Windows moves most by itself).
    fn rescue_windows(&self) -> usize;
}

/// The real thing.
#[derive(Debug)]
pub struct Win32Display;

/// Looks like [`Win32Display`] and refuses every change (tests, `display plan`).
#[derive(Debug)]
pub struct ReadOnlyDisplay;

impl DisplayApi for ReadOnlyDisplay {
    fn query(&self) -> Result<Topology> {
        query()
    }
    fn modes(&self, gdi: &str) -> Vec<Mode> {
        source_modes(gdi)
    }
    fn apply(&self, _t: &Topology, _plan: &ConfigPlan) -> Result<()> {
        bail!("read only")
    }
    fn set_mode(&self, _gdi: &str, _mode: Mode, _pos: (i32, i32)) -> Result<()> {
        bail!("read only")
    }
    fn park_pointer(&self, _from: DeskRect) {}
    fn rescue_windows(&self) -> usize {
        0
    }
}

impl DisplayApi for Win32Display {
    fn query(&self) -> Result<Topology> {
        query()
    }
    fn modes(&self, gdi: &str) -> Vec<Mode> {
        source_modes(gdi)
    }
    fn apply(&self, t: &Topology, plan: &ConfigPlan) -> Result<()> {
        apply(t, plan)
    }
    fn set_mode(&self, gdi: &str, mode: Mode, pos: (i32, i32)) -> Result<()> {
        set_mode(gdi, mode, pos)
    }
    fn park_pointer(&self, from: DeskRect) {
        park_pointer(from)
    }
    fn rescue_windows(&self) -> usize {
        rescue_windows()
    }
}

fn luid(l: LUID) -> u64 {
    ((l.HighPart as u32 as u64) << 32) | l.LowPart as u64
}

fn adapter_path(id: LUID) -> String {
    let mut a = DISPLAYCONFIG_ADAPTER_NAME::default();
    a.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME;
    a.header.size = std::mem::size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32;
    a.header.adapterId = id;
    if unsafe { DisplayConfigGetDeviceInfo(&mut a.header) } != 0 {
        return String::new();
    }
    utf16(&a.adapterDevicePath)
}

fn target_names(id: LUID, target: u32) -> (String, String) {
    let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    tgt.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    tgt.header.adapterId = id;
    tgt.header.id = target;
    if unsafe { DisplayConfigGetDeviceInfo(&mut tgt.header) } != 0 {
        return (String::new(), String::new());
    }
    (utf16(&tgt.monitorFriendlyDeviceName), utf16(&tgt.monitorDevicePath))
}

fn source_name(id: LUID, source: u32) -> String {
    let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
    src.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
    src.header.adapterId = id;
    src.header.id = source;
    if unsafe { DisplayConfigGetDeviceInfo(&mut src.header) } != 0 {
        return String::new();
    }
    utf16(&src.viewGdiDeviceName)
}

/// `QueryDisplayConfig(QDC_ALL_PATHS)`, read only.
pub fn query() -> Result<Topology> {
    use std::collections::HashMap;
    let (mut paths, mut modes) = (vec![], vec![]);
    // the setup may change between the two calls: then the buffers are too small, and it is asked again
    for _ in 0..4 {
        let (mut np, mut nm) = (0u32, 0u32);
        let r = unsafe { GetDisplayConfigBufferSizes(QDC_ALL_PATHS, &mut np, &mut nm) };
        if r != ERROR_SUCCESS {
            bail!("GetDisplayConfigBufferSizes: {}", r.0);
        }
        paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        let r = unsafe { QueryDisplayConfig(QDC_ALL_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) };
        if r == ERROR_SUCCESS {
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            break;
        }
        // ERROR_INSUFFICIENT_BUFFER (122): again
        if r.0 != 122 {
            bail!("QueryDisplayConfig: {}", r.0);
        }
        paths.clear();
    }
    let mut virt_adapter: HashMap<u64, bool> = HashMap::new();
    let mut names: HashMap<(u64, u32), (String, String)> = HashMap::new();
    let mut gdi: HashMap<(u64, u32), String> = HashMap::new();
    let mut out = Vec::with_capacity(paths.len());
    for p in &paths {
        let (sa, ta) = (luid(p.sourceInfo.adapterId), luid(p.targetInfo.adapterId));
        let on_root = *virt_adapter.entry(ta).or_insert_with(|| root_adapter_path(&adapter_path(p.targetInfo.adapterId)));
        let (name, path) = names.entry((ta, p.targetInfo.id)).or_insert_with(|| target_names(p.targetInfo.adapterId, p.targetInfo.id)).clone();
        let gdi_name = gdi.entry((sa, p.sourceInfo.id)).or_insert_with(|| source_name(p.sourceInfo.adapterId, p.sourceInfo.id)).clone();
        let active = p.flags & DISPLAYCONFIG_PATH_ACTIVE_FLAG != 0;
        let (sm, tm) = unsafe { (p.sourceInfo.Anonymous.modeInfoIdx, p.targetInfo.Anonymous.modeInfoIdx) };
        let rect = (active && (sm as usize) < modes.len())
            .then(|| &modes[sm as usize])
            .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
            .map(|m| unsafe {
                let s = m.Anonymous.sourceMode;
                DeskRect { x: s.position.x, y: s.position.y, w: s.width, h: s.height }
            });
        let rr = p.targetInfo.refreshRate;
        let hz = if rr.Denominator > 0 { (rr.Numerator as f64 / rr.Denominator as f64).round() as u32 } else { 0 };
        out.push(PathView {
            adapter: ta,
            source_id: p.sourceInfo.id,
            target_id: p.targetInfo.id,
            active,
            target_available: p.targetInfo.targetAvailable.as_bool(),
            virtual_target: on_root || (!name.is_empty() && looks_virtual(&name, &path)),
            monitor_name: name,
            monitor_path: path,
            gdi_name,
            source_mode: sm,
            target_mode: tm,
            rect,
            hz,
        });
    }
    let mode_count = modes.len();
    Ok(Topology { paths: out, mode_count, raw_paths: paths, raw_modes: modes })
}

/// `DISPLAYCONFIG_PATH_ACTIVE` (wingdi.h).
const DISPLAYCONFIG_PATH_ACTIVE_FLAG: u32 = 0x1;

/// The paths and modes `plan` describes, as Windows wants them.
fn materialize(t: &Topology, plan: &ConfigPlan) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    if t.raw_paths.len() != t.paths.len() || t.raw_modes.len() != t.mode_count {
        bail!("not a queried display setup");
    }
    let modes = plan.modes.iter().map(|&i| t.raw_modes.get(i).copied().ok_or_else(|| anyhow!("mode {i}"))).collect::<Result<Vec<_>>>()?;
    let mut paths = vec![];
    for pp in &plan.paths {
        let mut p = *t.raw_paths.get(pp.raw).ok_or_else(|| anyhow!("path {}", pp.raw))?;
        p.flags = if pp.active { DISPLAYCONFIG_PATH_ACTIVE_FLAG } else { 0 };
        p.sourceInfo.Anonymous.modeInfoIdx = pp.source_mode;
        p.targetInfo.Anonymous.modeInfoIdx = pp.target_mode;
        paths.push(p);
    }
    Ok((paths, modes))
}

/// `SetDisplayConfig` with the supplied paths: applied now and saved as Windows' own setup for this set of monitors
/// (so it also stays after the computer sleeps; DuoScreen undoes it at the end of the session, and after a crash at
/// its next start).
fn apply(t: &Topology, plan: &ConfigPlan) -> Result<()> {
    let (paths, modes) = materialize(t, plan)?;
    let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE;
    let r = unsafe { SetDisplayConfig(Some(&paths), Some(&modes), flags) };
    if r != 0 {
        bail!("SetDisplayConfig: {r}");
    }
    Ok(())
}

/// The modes an active source offers (`EnumDisplaySettingsEx`), each size and rate once, read only.
pub fn source_modes(gdi: &str) -> Vec<Mode> {
    use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsExW, DEVMODEW, ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE};
    let name: Vec<u16> = gdi.encode_utf16().chain(Some(0)).collect();
    let mut out: Vec<Mode> = vec![];
    for i in 0..4096u32 {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let ok = unsafe { EnumDisplaySettingsExW(windows::core::PCWSTR(name.as_ptr()), ENUM_DISPLAY_SETTINGS_MODE(i), &mut dm, ENUM_DISPLAY_SETTINGS_FLAGS(0)) };
        if !ok.as_bool() {
            break;
        }
        // 32-bit colour only (the 8/16-bit entries are the same sizes again)
        if dm.dmBitsPerPel != 0 && dm.dmBitsPerPel < 32 {
            continue;
        }
        let m = Mode::new(dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency);
        if !out.contains(&m) {
            out.push(m);
        }
    }
    out
}

/// One monitor's mode and place (`ChangeDisplaySettingsEx` on that monitor alone; the others are not touched).
fn set_mode(gdi: &str, mode: Mode, pos: (i32, i32)) -> Result<()> {
    use windows::Win32::Graphics::Gdi::*;
    let name: Vec<u16> = gdi.encode_utf16().chain(Some(0)).collect();
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_POSITION | if mode.hz > 0 { DM_DISPLAYFREQUENCY } else { DEVMODE_FIELD_FLAGS(0) };
    dm.dmPelsWidth = mode.width;
    dm.dmPelsHeight = mode.height;
    dm.dmDisplayFrequency = mode.hz;
    dm.Anonymous1.Anonymous2.dmPosition = windows::Win32::Foundation::POINTL { x: pos.0, y: pos.1 };
    unsafe {
        let r = ChangeDisplaySettingsExW(windows::core::PCWSTR(name.as_ptr()), Some(&dm), None, CDS_UPDATEREGISTRY | CDS_NORESET, None);
        if r != DISP_CHANGE_SUCCESSFUL {
            bail!("ChangeDisplaySettingsEx: {}", r.0);
        }
        // applies what was stored above (only this monitor's change is pending)
        let r = ChangeDisplaySettingsExW(windows::core::PCWSTR::null(), None, None, CDS_TYPE(0), None);
        if r != DISP_CHANGE_SUCCESSFUL {
            bail!("ChangeDisplaySettingsEx (apply): {}", r.0);
        }
    }
    Ok(())
}

/// The mouse pointer off a monitor that is about to go (to the middle of the primary one).
fn park_pointer(from: DeskRect) {
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SetCursorPos, SM_CXSCREEN, SM_CYSCREEN};
    unsafe {
        let mut pt = windows::Win32::Foundation::POINT::default();
        if GetCursorPos(&mut pt).is_ok() && from.contains(pt.x, pt.y) {
            let _ = SetCursorPos(GetSystemMetrics(SM_CXSCREEN) / 2, GetSystemMetrics(SM_CYSCREEN) / 2);
        }
    }
}

/// Visible top-level windows that are on no monitor at all (Windows normally moves them when a monitor goes; some
/// programs put themselves back) come to the primary monitor's work area, their size kept as far as it fits.
fn rescue_windows() -> usize {
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY};
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> windows::core::BOOL {
        let list = &mut *(lp.0 as *mut Vec<HWND>);
        list.push(hwnd);
        true.into()
    }
    let mut list: Vec<HWND> = vec![];
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut list as *mut _ as isize));
        let primary = MonitorFromPoint(windows::Win32::Foundation::POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(primary, &mut mi).as_bool() {
            return 0;
        }
        let work = mi.rcWork;
        let mut moved = 0;
        for h in list {
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                continue;
            }
            let mut r = RECT::default();
            if GetWindowRect(h, &mut r).is_err() || r.right <= r.left || r.bottom <= r.top {
                continue;
            }
            if !MonitorFromRect(&r, MONITOR_DEFAULTTONULL).is_invalid() {
                continue;
            }
            let (w, hgt) = ((r.right - r.left).min(work.right - work.left), (r.bottom - r.top).min(work.bottom - work.top));
            let x = work.left + ((work.right - work.left) - w) / 2;
            let y = work.top + ((work.bottom - work.top) - hgt) / 2;
            if SetWindowPos(h, None, x, y, w, hgt, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS).is_ok() {
                moved += 1;
            }
        }
        moved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path of a made-up setup.
    fn path(adapter: u64, source: u32, target: u32, active: bool, virt: bool) -> PathView {
        PathView {
            adapter,
            source_id: source,
            target_id: target,
            active,
            target_available: true,
            virtual_target: virt,
            monitor_name: if virt { "Linux FHD".into() } else { "MSI MAG341CQ".into() },
            monitor_path: format!("\\\\?\\DISPLAY#{}#{target}", if virt { "LNX0000" } else { "MSI3CB4" }),
            gdi_name: format!("\\\\.\\DISPLAY{}", source + 1),
            source_mode: NO_MODE,
            target_mode: NO_MODE,
            rect: None,
            hz: 0,
        }
    }

    /// This PC as it is: the MSI 3440x1440 monitor on the graphics card (two sources x two targets there), the MTT
    /// virtual monitor on its own root adapter (four sources), off.
    fn this_pc() -> Topology {
        let mut v = vec![];
        let mut msi = path(1, 0, 100, true, false);
        msi.source_mode = 1;
        msi.target_mode = 0;
        msi.rect = Some(DeskRect { x: 0, y: 0, w: 3440, h: 1440 });
        msi.hz = 144;
        v.push(msi);
        v.push(path(1, 1, 100, false, false));
        let mut hdmi = path(1, 0, 101, false, false);
        hdmi.target_available = false;
        v.push(hdmi);
        for s in 0..4 {
            v.push(path(2, s, 200, false, true));
        }
        Topology::fake(v, 2)
    }

    #[test]
    fn the_virtual_monitor_is_found_off_and_turned_on_through_a_free_source() {
        let t = this_pc();
        assert_eq!(find_virtual(&t), VirtualTarget::Inactive(3), "its adapter's first source");
        let plan = plan_attach(&t, 3);
        // the MSI path exactly as it was (its modes renumbered from 0), the virtual one added without modes
        assert_eq!(
            plan.paths,
            vec![
                PlanPath { raw: 0, active: true, source_mode: 0, target_mode: 1 },
                PlanPath { raw: 3, active: true, source_mode: NO_MODE, target_mode: NO_MODE },
            ]
        );
        assert_eq!(plan.modes, vec![1, 0]);
    }

    #[test]
    fn an_active_virtual_monitor_is_reported_and_taken_off_alone() {
        let mut t = this_pc();
        t.paths[4].active = true;
        t.paths[4].source_mode = 2;
        t.paths[4].target_mode = 3;
        t.paths[4].rect = Some(DeskRect { x: 3440, y: 0, w: 1920, h: 1080 });
        t.mode_count = 4;
        assert_eq!(find_virtual(&t), VirtualTarget::Active(4));
        assert_eq!(t.active_virtual().unwrap().monitor_name, "Linux FHD");
        let plan = plan_detach(&t);
        assert_eq!(plan.paths, vec![PlanPath { raw: 0, active: true, source_mode: 0, target_mode: 1 }]);
        assert_eq!(plan.modes, vec![1, 0], "the virtual display's modes are not handed back");
    }

    #[test]
    fn a_source_another_monitor_uses_is_not_taken() {
        // a driver whose adapter also drives an active monitor on source 0 (two virtual monitors, one on)
        let mut v = vec![path(1, 0, 100, true, false)];
        v[0].rect = Some(DeskRect { x: 0, y: 0, w: 1920, h: 1080 });
        let mut on = path(2, 0, 200, true, false); // the user's own second virtual-adapter monitor, not "virtual"
        on.rect = Some(DeskRect { x: 1920, y: 0, w: 1920, h: 1080 });
        v.push(on);
        v.push(path(2, 0, 201, false, true));
        v.push(path(2, 1, 201, false, true));
        let t = Topology::fake(v, 0);
        assert_eq!(find_virtual(&t), VirtualTarget::Inactive(3));
        // nothing to show it on: the monitor is gone (driver without a monitor) or there is no driver
        let mut gone = this_pc();
        for p in gone.paths.iter_mut().filter(|p| p.virtual_target) {
            p.target_available = false;
        }
        assert_eq!(find_virtual(&gone), VirtualTarget::Missing);
        let none = Topology::fake(this_pc().paths.into_iter().filter(|p| !p.virtual_target).collect(), 2);
        assert_eq!(find_virtual(&none), VirtualTarget::Missing);
        assert_eq!(none.primary(), Some(DeskRect { x: 0, y: 0, w: 3440, h: 1440 }));
    }

    #[test]
    fn the_closest_mode() {
        let mtt = [
            Mode::new(800, 600, 60),
            Mode::new(1366, 768, 60),
            Mode::new(1920, 1080, 60),
            Mode::new(1920, 1080, 120),
            Mode::new(2560, 1440, 60),
            Mode::new(3840, 2160, 60),
            Mode::new(1920, 1200, 60),
        ];
        // offered: that one, the refresh rate nearest
        assert_eq!(choose_mode(&mtt, Mode::new(1920, 1080, 60)), Some(Mode::new(1920, 1080, 60)));
        assert_eq!(choose_mode(&mtt, Mode::new(1920, 1080, 144)), Some(Mode::new(1920, 1080, 120)));
        assert_eq!(choose_mode(&mtt, Mode::new(1920, 1080, 90)), Some(Mode::new(1920, 1080, 120)), "a tie: the higher rate");
        // not offered: the same shape nearest in size (2880x1620 is 16:9 -> 2560x1440)
        assert_eq!(choose_mode(&mtt, Mode::new(2880, 1620, 60)), Some(Mode::new(2560, 1440, 60)));
        assert_eq!(choose_mode(&mtt, Mode::new(1600, 900, 60)), Some(Mode::new(1366, 768, 60)), "nearer in size than 1920x1080");
        // 16:10 -> 1920x1200
        assert_eq!(choose_mode(&mtt, Mode::new(2560, 1600, 60)), Some(Mode::new(1920, 1200, 60)));
        // no such shape (3:2): the one the screen shows the most of
        assert_eq!(choose_mode(&mtt, Mode::new(3000, 2000, 60)), Some(Mode::new(3840, 2160, 60)));
        // a 16:10 laptop and a driver with wide modes only (Jan 2027: it got 3440x1440, a third of the laptop stayed black)
        let wide = [(1920, 1080), (2560, 1080), (2560, 1440), (3440, 1440)].map(|(w, h)| [Mode::new(w, h, 60), Mode::new(w, h, 120)]).concat();
        assert_eq!(choose_mode(&wide, Mode::new(2880, 1800, 120)), Some(Mode::new(2560, 1440, 120)));
        assert_eq!(choose_mode(&wide, Mode::new(3440, 1440, 60)), Some(Mode::new(3440, 1440, 60)), "a wide screen keeps its own");
        assert_eq!(choose_mode(&wide, Mode::new(1920, 1200, 60)), Some(Mode::new(1920, 1080, 60)), "as much to see as with 2560x1440, and sharp");
        // held upright: every wide mode fills the same strip, the nearest in size is used
        assert_eq!(choose_mode(&wide, Mode::new(1200, 1920, 60)), Some(Mode::new(1920, 1080, 60)));
        // the receiver's size unknown: the largest
        assert_eq!(choose_mode(&mtt, Mode::default()), Some(Mode::new(3840, 2160, 60)));
        assert_eq!(choose_mode(&[], Mode::new(1920, 1080, 60)), None);
        assert_eq!(choose_mode(&[Mode::new(0, 0, 0)], Mode::new(1920, 1080, 60)), None);
    }

    #[test]
    fn the_place_right_of_the_primary_or_where_the_user_put_it() {
        let msi = DeskRect { x: 0, y: 0, w: 3440, h: 1440 };
        let right = Side::Right;
        assert_eq!(place(&[msi], (1920, 1080), None, right), (3440, 0));
        // the user moved it left of the primary, bottoms aligned: kept
        assert_eq!(place(&[msi], (1920, 1080), Some((-1920, 360)), right), (-1920, 360));
        // a remembered place that no longer touches anything, or covers a monitor: the default
        assert_eq!(place(&[msi], (1920, 1080), Some((5000, 0)), right), (3440, 0));
        assert_eq!(place(&[msi], (1920, 1080), Some((100, 100)), right), (3440, 0));
        // another monitor right of the primary already: right of the rightmost one
        let side = DeskRect { x: 3440, y: 0, w: 1920, h: 1080 };
        assert_eq!(place(&[msi, side], (2560, 1440), None, right), (5360, 0));
        // a primary that is not the leftmost (a monitor on its left): still right of it
        let left = DeskRect { x: -1920, y: 0, w: 1920, h: 1080 };
        assert_eq!(place(&[left, msi], (1920, 1080), None, right), (3440, 0));
        assert_eq!(place(&[], (1920, 1080), None, right), (0, 0));
        // it was 3440 wide on the left and comes back 2560 wide: there is a gap now, so the left side anew (not the right)
        assert_eq!(place(&[msi], (2560, 1440), Some((-3440, 0)), Side::Left), (-2560, 0));
    }

    #[test]
    fn each_side_of_the_primary_and_back() {
        let main = DeskRect { x: 0, y: 0, w: 3840, h: 2160 };
        let size = (2560, 1440);
        let sides = [Side::Left, Side::Right, Side::Above, Side::Below];
        let at = |others: &[DeskRect], s: Side| {
            let (x, y) = place_on(others, size, s);
            let r = DeskRect { x, y, w: size.0, h: size.1 };
            assert!(fits(others, size, x, y), "{s:?} among {others:?}: {r:?}");
            assert_eq!(side_of(others, r), Some(s), "{r:?}");
            (x, y)
        };
        assert_eq!(sides.map(|s| at(&[main], s)), [(-2560, 0), (3840, 0), (0, -1440), (0, 2160)]);
        // every side is taken: beyond the monitor that is there, whatever their order
        let mut all = vec![
            DeskRect { x: -1920, y: 300, w: 1920, h: 1080 },
            DeskRect { x: 3840, y: -200, w: 1920, h: 1080 },
            DeskRect { x: 500, y: -1080, w: 1920, h: 1080 },
            DeskRect { x: 700, y: 2160, w: 1920, h: 1080 },
            main,
        ];
        let want = [(-4480, 300), (5760, -200), (500, -2520), (700, 3240)];
        assert_eq!(sides.map(|s| at(&all, s)), want);
        all.reverse();
        assert_eq!(sides.map(|s| at(&all, s)), want);
        // moved by hand in Windows' settings: a corner counts as left / right, the primary itself as no side
        assert_eq!(side_of(&[main], DeskRect { x: -2560, y: 2000, w: 2560, h: 1440 }), Some(Side::Left));
        assert_eq!(side_of(&[main], DeskRect { x: 3000, y: 2160, w: 2560, h: 1440 }), Some(Side::Below));
        assert_eq!(side_of(&[main], DeskRect { x: 0, y: 0, w: 2560, h: 1440 }), None);
    }

    #[test]
    fn the_driver_files_only_grow() {
        assert_eq!(driver_kind(r"root\iddsampledriver"), DriverKind::IddSample);
        assert_eq!(driver_kind(r"Root\MttVDD"), DriverKind::MttVdd);
        assert_eq!(driver_kind(r"PCI\VEN_10DE"), DriverKind::Other);
        let opt = "1\r\n1920, 1080, 60\r\n3440, 1440, 120\r\n";
        assert_eq!(option_txt_with(opt, Mode::new(1920, 1080, 60)), None);
        assert_eq!(option_txt_with(opt, Mode::new(2880, 1620, 60)).unwrap(), "1\r\n1920, 1080, 60\r\n3440, 1440, 120\r\n2880, 1620, 60\r\n");
        // the count line "1" alone is no mode; a file without a final newline gets one first
        assert_eq!(option_txt_with("1\n1920,1080,60", Mode::new(1, 1, 1)).unwrap(), "1\n1920,1080,60\n1, 1, 1\n");
        let xml = "<vdd_settings>\n  <resolutions>\n    <resolution>\n      <width>1920</width>\n      <height>1080</height>\n      <refresh_rate>60</refresh_rate>\n    </resolution>\n  </resolutions>\n</vdd_settings>\n";
        assert_eq!(vdd_xml_with(xml, Mode::new(1920, 1080, 60)), None);
        let x = vdd_xml_with(xml, Mode::new(2880, 1620, 60)).unwrap();
        assert!(x.starts_with(&xml[..xml.find("</resolutions>").unwrap()]) && x.ends_with("</resolutions>\n</vdd_settings>\n"));
        assert!(x.contains("<width>2880</width>") && x.contains("<width>1920</width>"));
        assert_eq!(vdd_xml_with("<vdd_settings/>", Mode::new(1, 1, 1)), None);
    }

    #[test]
    fn the_elevated_step_and_the_driver_found_here() {
        let windows = system_folder().unwrap();
        assert!(windows.join("cmd.exe").is_file() && windows.join("pnputil.exe").is_file());
        let a = elevated_args(std::path::Path::new("C:\\Windows\\System32"), std::path::Path::new("C:\\T\\x.tmp"), std::path::Path::new("C:\\IddSampleDriver\\option.txt"), "ROOT\\UNKNOWN\\0000");
        assert_eq!(a, "/d /c copy /y \"C:\\T\\x.tmp\" \"C:\\IddSampleDriver\\option.txt\" >nul && \"C:\\Windows\\System32\\pnputil.exe\" /restart-device \"ROOT\\UNKNOWN\\0000\"");
        // the same line really runs (without the rights, and with a tool that only answers): the quotes survive cmd
        let dir = std::env::temp_dir().join(format!("duo elevated {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a b.tmp"), "x").unwrap();
        let line = elevated_args(&windows, &dir.join("a b.tmp"), &dir.join("c d.txt"), "ROOT").replace("pnputil.exe\" /restart-device", "where.exe\" /q");
        let done = std::os::windows::process::CommandExt::raw_arg(&mut std::process::Command::new(windows.join("cmd.exe")), line.replace("\"ROOT\"", "\"cmd.exe\"")).status().unwrap();
        let copied = std::fs::read_to_string(dir.join("c d.txt"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(done.success() && copied.unwrap() == "x");
        assert_eq!(driver_settings_file(DriverKind::IddSample).unwrap(), std::path::PathBuf::from("C:\\IddSampleDriver\\option.txt"));
        assert!(driver_settings_file(DriverKind::MttVdd).unwrap().ends_with("vdd_settings.xml"));
        assert_eq!(driver_file_change(DriverKind::Other, "1\n", Mode::new(1, 1, 1)), None);
        // read only: what this PC has (printed for the record)
        eprintln!("virtual display driver here: {:?}", find_driver_device());
    }

    #[test]
    fn rects() {
        let a = DeskRect { x: 0, y: 0, w: 100, h: 100 };
        assert!(a.touches(&DeskRect { x: 100, y: 50, w: 10, h: 10 }));
        assert!(!a.touches(&DeskRect { x: 100, y: 100, w: 10, h: 10 }), "a corner is no edge");
        assert!(a.overlaps(&DeskRect { x: 99, y: 0, w: 10, h: 10 }));
        assert!(a.contains(0, 99) && !a.contains(100, 0));
    }

    #[test]
    fn a_made_up_setup_is_never_applied() {
        let t = this_pc();
        let plan = plan_attach(&t, 3);
        assert!(materialize(&t, &plan).is_err());
        assert!(ReadOnlyDisplay.apply(&t, &plan).is_err());
        assert!(ReadOnlyDisplay.set_mode("\\\\.\\DISPLAY9", Mode::new(1920, 1080, 60), (0, 0)).is_err());
    }

    /// This PC, read only: the query works and agrees with the monitor list.
    #[test]
    fn the_real_setup_reads() {
        // the monitor list is in physical pixels only for a DPI-aware process (like the app and the CLI)
        crate::set_dpi_aware();
        let Ok(t) = query() else { return };
        let active: Vec<&PathView> = t.paths.iter().filter(|p| p.active).collect();
        eprintln!("{} paths, {} active, virtual: {:?}", t.paths.len(), active.len(), find_virtual(&t));
        for p in &active {
            assert!(p.rect.is_some(), "{p:?}");
        }
        let list = crate::monitors::list_monitors();
        for m in &list {
            if let Some(p) = active.iter().find(|p| p.monitor_path == m.id) {
                let r = p.rect.unwrap();
                assert_eq!((r.x, r.y, r.w, r.h), (m.x, m.y, m.width, m.height), "{}", m.name);
            }
        }
    }
}
