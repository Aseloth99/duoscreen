//! Monitors with their real names ("VDD by MTT", "DELL U2720Q") and which GPU output they are, so the user can
//! pick the virtual display to share (sender) or the screen to show on (receiver).
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::ERROR_SUCCESS;

use crate::gfx::{list_adapters, utf16};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    /// Stable id: the monitor's device path (survives reboots and reordering), else the GDI name.
    pub id: String,
    pub name: String,
    /// "\\.\DISPLAY3"
    pub gdi_name: String,
    pub adapter_index: usize,
    pub output_index: usize,
    pub adapter_name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub hz: u32,
    pub primary: bool,
    /// Made by a virtual display driver (IddCx): the one to share.
    pub virtual_display: bool,
}

/// Names a virtual display driver typically uses (MTT VDD, IddSample-based drivers, SudoVDA, Parsec, ...).
pub fn looks_virtual(name: &str, path: &str) -> bool {
    let s = format!("{} {}", name, path).to_lowercase();
    ["vdd", "virtual", "mtt1337", "iddsample", "idd_", "sudovda", "sudomaker", "parsec", "linuxgsm"]
        .iter()
        .any(|k| s.contains(k))
}

struct PathNames {
    gdi: String,
    friendly: String,
    path: String,
    hz: u32,
    /// The monitor hangs off a root-enumerated adapter (no hardware behind it): a virtual display driver.
    on_virtual_adapter: bool,
}

/// Whether a display adapter is root-enumerated (`\\?\ROOT#...`): software made it, not a graphics card. Virtual
/// display drivers (IddCx) are; their monitors may carry any name (the 2023 MTT driver's is "Linux FHD").
fn adapter_is_virtual(id: windows::Win32::Foundation::LUID) -> bool {
    let mut a = DISPLAYCONFIG_ADAPTER_NAME::default();
    a.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME;
    a.header.size = std::mem::size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32;
    a.header.adapterId = id;
    if unsafe { DisplayConfigGetDeviceInfo(&mut a.header) } != 0 {
        return false;
    }
    root_adapter_path(&utf16(&a.adapterDevicePath))
}

/// `\\?\ROOT#UNKNOWN#0000#{...}` (an IddCx driver) yes; `\\?\PCI#VEN_10DE...` no. Microsoft's basic and remote
/// display adapters are root devices too but have no monitor to extend to.
pub fn root_adapter_path(path: &str) -> bool {
    let p = path.to_ascii_uppercase();
    let p = p.trim_start_matches(['\\', '?']);
    p.starts_with("ROOT#") && !p.starts_with("ROOT#BASICDISPLAY") && !p.contains("REMOTEDISPLAY")
}

fn display_config_names() -> Vec<PathNames> {
    let mut out = vec![];
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
            return out;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None)
            != ERROR_SUCCESS
        {
            return out;
        }
        paths.truncate(np as usize);
        for p in &paths {
            let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            src.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            src.header.adapterId = p.sourceInfo.adapterId;
            src.header.id = p.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
                continue;
            }
            let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            tgt.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            tgt.header.adapterId = p.targetInfo.adapterId;
            tgt.header.id = p.targetInfo.id;
            let (friendly, path) = if DisplayConfigGetDeviceInfo(&mut tgt.header) == 0 {
                (utf16(&tgt.monitorFriendlyDeviceName), utf16(&tgt.monitorDevicePath))
            } else {
                (String::new(), String::new())
            };
            let r = p.targetInfo.refreshRate;
            let hz = if r.Denominator > 0 { ((r.Numerator as f64 / r.Denominator as f64).round()) as u32 } else { 0 };
            let on_virtual_adapter = adapter_is_virtual(p.targetInfo.adapterId);
            out.push(PathNames { gdi: utf16(&src.viewGdiDeviceName), friendly, path, hz, on_virtual_adapter });
        }
    }
    out
}

/// Where a monitor ("\\.\DISPLAY3") stands on the desktop now (x, y, width, height): cheap enough to ask many times a
/// second. None: it is not there any more.
pub fn place_of(gdi: &str) -> Option<(i32, i32, u32, u32)> {
    use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsExW, DEVMODEW, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS};
    let name: Vec<u16> = gdi.encode_utf16().chain(Some(0)).collect();
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe {
        if !EnumDisplaySettingsExW(windows::core::PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm, ENUM_DISPLAY_SETTINGS_FLAGS(0)).as_bool() || dm.dmPelsWidth == 0 {
            return None;
        }
        let p = dm.Anonymous1.Anonymous2.dmPosition;
        Some((p.x, p.y, dm.dmPelsWidth, dm.dmPelsHeight))
    }
}

/// Every monitor attached to the desktop.
pub fn list_monitors() -> Vec<MonitorInfo> {
    let names = display_config_names();
    let mut out = vec![];
    let Ok(adapters) = list_adapters() else { return out };
    let mut seen = std::collections::HashSet::new();
    for a in adapters.iter().filter(|a| !a.software) {
        for o in a.outputs.iter().filter(|o| o.attached) {
            // a monitor shows up once per adapter on hybrid laptops; keep the first (the one that drives it)
            if !seen.insert(o.device_name.clone()) {
                continue;
            }
            let n = names.iter().find(|n| n.gdi.eq_ignore_ascii_case(&o.device_name));
            let friendly = n.map(|n| n.friendly.clone()).filter(|s| !s.is_empty());
            let path = n.map(|n| n.path.clone()).unwrap_or_default();
            let name = friendly.clone().unwrap_or_else(|| o.device_name.trim_start_matches("\\\\.\\").to_string());
            out.push(MonitorInfo {
                id: if path.is_empty() { o.device_name.clone() } else { path.clone() },
                virtual_display: looks_virtual(&name, &path) || n.is_some_and(|n| n.on_virtual_adapter),
                name,
                gdi_name: o.device_name.clone(),
                adapter_index: a.index,
                output_index: o.index,
                adapter_name: a.name.clone(),
                x: o.x,
                y: o.y,
                width: o.w.max(0) as u32,
                height: o.h.max(0) as u32,
                hz: n.map(|n| n.hz).unwrap_or(0),
                primary: o.x == 0 && o.y == 0,
            });
        }
    }
    out
}

/// Where the virtual display stands (read only here; "Genişlet" turns it on and off for sessions, see `vdisplay`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum VirtualState {
    /// No virtual display driver on this PC.
    #[default]
    None,
    /// A driver is there (and maybe its monitor), but the monitor is not part of the desktop (turned off in the
    /// display settings, or "Show only on 1").
    Off,
    /// The virtual monitor is part of the desktop: it can be shared.
    On,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualDisplay {
    pub state: VirtualState,
    /// The driver's name ("Virtual Display Driver by MTT") when one is installed.
    pub driver: String,
    /// The virtual monitor's name (as listed) when Windows knows one.
    pub monitor: String,
}

/// Decides the state from what was found (pure: tested without a display setup).
pub fn virtual_state(active: Option<&str>, inactive: Option<&str>, driver: Option<&str>) -> VirtualDisplay {
    let driver = driver.unwrap_or_default().to_string();
    match (active, inactive) {
        (Some(m), _) => VirtualDisplay { state: VirtualState::On, driver, monitor: m.to_string() },
        (None, Some(m)) => VirtualDisplay { state: VirtualState::Off, driver, monitor: m.to_string() },
        (None, None) if !driver.is_empty() => VirtualDisplay { state: VirtualState::Off, driver, monitor: String::new() },
        _ => VirtualDisplay::default(),
    }
}

/// A virtual monitor Windows knows but does not show: an available target with no active path
/// (`QueryDisplayConfig(QDC_ALL_PATHS)`, read only).
/// `DISPLAYCONFIG_PATH_ACTIVE` (wingdi.h).
const PATH_ACTIVE: u32 = 0x1;

fn inactive_virtual_target() -> Option<String> {
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ALL_PATHS, &mut np, &mut nm) != ERROR_SUCCESS {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ALL_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) != ERROR_SUCCESS {
            return None;
        }
        paths.truncate(np as usize);
        let key = |p: &DISPLAYCONFIG_PATH_INFO| (p.targetInfo.adapterId.LowPart, p.targetInfo.adapterId.HighPart, p.targetInfo.id);
        let active: std::collections::HashSet<_> = paths.iter().filter(|p| p.flags & PATH_ACTIVE != 0).map(key).collect();
        for p in paths.iter().filter(|p| p.targetInfo.targetAvailable.as_bool() && !active.contains(&key(p))) {
            let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            tgt.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            tgt.header.adapterId = p.targetInfo.adapterId;
            tgt.header.id = p.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut tgt.header) != 0 {
                continue;
            }
            let (name, path) = (utf16(&tgt.monitorFriendlyDeviceName), utf16(&tgt.monitorDevicePath));
            if looks_virtual(&name, &path) || adapter_is_virtual(p.targetInfo.adapterId) {
                return Some(if name.is_empty() { "Virtual Display".into() } else { name });
            }
        }
    }
    None
}

/// The virtual display driver's adapter, if one is installed (`EnumDisplayDevices`, read only).
fn virtual_driver() -> Option<String> {
    use windows::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
    for i in 0..32u32 {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(windows::core::PCWSTR::null(), i, &mut dd, 0) }.as_bool() {
            break;
        }
        let (name, id) = (utf16(&dd.DeviceString), utf16(&dd.DeviceID));
        if is_virtual_adapter(&name, &id) {
            return Some(name);
        }
    }
    None
}

/// An adapter made by a virtual display driver: its name ("Virtual Display Driver by MTT", "IddSampleDriver
/// Device", "Parsec Virtual Display Adapter") or a root-enumerated device id (no hardware behind it).
pub fn is_virtual_adapter(name: &str, device_id: &str) -> bool {
    let n = name.to_lowercase();
    let root = device_id.to_ascii_uppercase().starts_with("ROOT\\");
    // the Microsoft Basic Display / Remote Display adapters are no virtual monitors to extend to
    let microsoft = n.contains("microsoft") || n.contains("remote display") || n.contains("uzak masa");
    !microsoft && (looks_virtual(&n, "") || n.contains("idd") || (root && n.contains("display")))
}

/// Where the virtual display stands now (see [`VirtualState`]). Cheap enough for every few seconds.
pub fn virtual_display(list: &[MonitorInfo]) -> VirtualDisplay {
    let active = list.iter().find(|m| m.virtual_display).map(|m| m.name.clone());
    let inactive = if active.is_none() { inactive_virtual_target() } else { None };
    virtual_state(active.as_deref(), inactive.as_deref(), virtual_driver().as_deref())
}

/// The monitor to capture: the one the user picked, else the first virtual display, else the primary one.
pub fn pick_capture<'a>(list: &'a [MonitorInfo], wanted: &str) -> Option<&'a MonitorInfo> {
    if !wanted.is_empty() {
        if let Some(m) = list.iter().find(|m| m.id == wanted || m.gdi_name == wanted) {
            return Some(m);
        }
    }
    list.iter().find(|m| m.virtual_display).or_else(|| list.iter().find(|m| m.primary)).or_else(|| list.first())
}

/// "Yansıt": the monitor picked, else the primary one (never the virtual display by itself).
pub fn pick_mirror<'a>(list: &'a [MonitorInfo], wanted: &str) -> Option<&'a MonitorInfo> {
    if !wanted.is_empty() {
        if let Some(m) = list.iter().find(|m| m.id == wanted || m.gdi_name == wanted) {
            return Some(m);
        }
    }
    list.iter().find(|m| m.primary).or_else(|| list.first())
}

/// "Genişlet": the virtual display (`id` when known), never another monitor: a missing virtual display is an error,
/// not a quiet mirror of the main screen.
pub fn pick_extend<'a>(list: &'a [MonitorInfo], id: &str) -> Option<&'a MonitorInfo> {
    list.iter().find(|m| m.virtual_display && !id.is_empty() && m.id == id).or_else(|| list.iter().find(|m| m.virtual_display))
}

/// The monitor to show the picture on (receiver): the one picked, else the primary one.
pub fn pick_present<'a>(list: &'a [MonitorInfo], wanted: &str) -> Option<&'a MonitorInfo> {
    if !wanted.is_empty() {
        if let Some(m) = list.iter().find(|m| m.id == wanted || m.gdi_name == wanted) {
            return Some(m);
        }
    }
    list.iter().find(|m| m.primary).or_else(|| list.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str, primary: bool, virt: bool) -> MonitorInfo {
        MonitorInfo {
            id: id.into(),
            name: id.into(),
            gdi_name: format!("\\\\.\\{id}"),
            adapter_index: 0,
            output_index: 0,
            adapter_name: String::new(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            hz: 60,
            primary,
            virtual_display: virt,
        }
    }

    #[test]
    fn virtual_names() {
        assert!(looks_virtual("VDD by MTT", ""));
        assert!(looks_virtual("Generic", r"\\?\DISPLAY#MTT1337#5&2a3b&0&UID256#{e6f07b5f}"));
        assert!(looks_virtual("SudoMaker Virtual Display", ""));
        assert!(!looks_virtual("DELL U2720Q", r"\\?\DISPLAY#DELA0B1#..."));
    }

    #[test]
    fn capture_choice_prefers_the_pick_then_the_virtual_display() {
        let list = vec![m("A", true, false), m("B", false, true), m("C", false, false)];
        assert_eq!(pick_capture(&list, "C").unwrap().id, "C");
        assert_eq!(pick_capture(&list, "").unwrap().id, "B");
        assert_eq!(pick_capture(&list, "gone").unwrap().id, "B", "a monitor that disappeared falls back");
        assert_eq!(pick_present(&list, "").unwrap().id, "A");
        assert_eq!(pick_present(&list, "\\\\.\\C").unwrap().id, "C");
        assert!(pick_capture(&[], "").is_none());
        // "Yansıt": the pick, else the primary (not the virtual display); "Genişlet": the virtual display only
        assert_eq!(pick_mirror(&list, "").unwrap().id, "A");
        assert_eq!(pick_mirror(&list, "C").unwrap().id, "C");
        assert_eq!(pick_mirror(&list, "gone").unwrap().id, "A");
        assert_eq!(pick_extend(&list, "").unwrap().id, "B");
        assert_eq!(pick_extend(&list, "B").unwrap().id, "B");
        assert_eq!(pick_extend(&list, "A").unwrap().id, "B", "a physical monitor is never extended to");
        assert!(pick_extend(&[m("A", true, false)], "A").is_none(), "no virtual display: nothing, not the main screen");
    }

    #[test]
    fn the_virtual_display_state() {
        let v = virtual_state(Some("VDD by MTT"), None, Some("Virtual Display Driver by MTT"));
        assert_eq!((v.state, v.monitor.as_str()), (VirtualState::On, "VDD by MTT"));
        let v = virtual_state(None, Some("VDD by MTT"), Some("Virtual Display Driver by MTT"));
        assert_eq!(v.state, VirtualState::Off, "known to Windows, not on the desktop");
        let v = virtual_state(None, None, Some("Virtual Display Driver by MTT"));
        assert_eq!((v.state, v.monitor.as_str()), (VirtualState::Off, ""), "driver without a monitor yet");
        assert_eq!(virtual_state(None, None, None), VirtualDisplay::default());
        assert_eq!(virtual_state(None, None, None).state, VirtualState::None);
        assert_eq!(serde_json::to_value(VirtualState::Off).unwrap(), "off");
    }

    #[test]
    fn root_adapters_are_virtual() {
        assert!(root_adapter_path(r"\\?\ROOT#UNKNOWN#0000#{5b45201d-f2f2-4f3b-85bb-30ff1f953599}"));
        assert!(root_adapter_path(r"\\?\root#display#0000#{5b45201d-f2f2-4f3b-85bb-30ff1f953599}"));
        assert!(!root_adapter_path(r"\\?\PCI#VEN_10DE&DEV_2786&SUBSYS_51371462&REV_A1#4&8fc2ab9&0&0009#{5b45201d}"));
        assert!(!root_adapter_path(r"\\?\ROOT#BasicDisplay#0000#{5b45201d}"));
        assert!(!root_adapter_path(r"\\?\SWD#RemoteDisplayEnum#RdpIdd_IndirectDisplay&SessionId_0001#{5b45201d}"));
        assert!(!root_adapter_path(""));
    }

    #[test]
    fn virtual_adapters() {
        assert!(is_virtual_adapter("Virtual Display Driver by MTT", r"ROOT\UNKNOWN\0000"));
        assert!(is_virtual_adapter("IddSampleDriver Device", r"ROOT\DISPLAY\0000"));
        assert!(is_virtual_adapter("Parsec Virtual Display Adapter", r"ROOT\DISPLAY\0001"));
        assert!(!is_virtual_adapter("NVIDIA GeForce RTX 4070", r"PCI\VEN_10DE&DEV_2786"));
        assert!(!is_virtual_adapter("AMD Radeon(TM) Graphics", r"PCI\VEN_1002&DEV_13C0"));
        assert!(!is_virtual_adapter("Microsoft Basic Display Adapter", r"ROOT\BasicDisplay"));
        assert!(!is_virtual_adapter("Microsoft Remote Display Adapter", r"SWD\RemoteDisplayEnum"));
    }

    /// What this PC reports (read only; printed for the record).
    #[test]
    fn virtual_display_detection_does_not_fail() {
        let list = list_monitors();
        let v = virtual_display(&list);
        eprintln!("virtual display here: {v:?}; monitors: {:?}", list.iter().map(|m| (&m.name, m.virtual_display)).collect::<Vec<_>>());
        if v.state == VirtualState::On {
            assert!(list.iter().any(|m| m.virtual_display));
        }
    }

    #[test]
    fn listing_does_not_fail() {
        // on a CI box without displays this is empty; on a desktop every entry has a size
        for mon in list_monitors() {
            assert!(mon.width > 0 && mon.height > 0, "{mon:?}");
            assert!(!mon.id.is_empty());
        }
    }
}
