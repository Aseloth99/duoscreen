//! Settings (the same fields and JSON names as `src/lib/api.ts`), validation and the app folder.
//!
//! The file is `%APPDATA%\DuoScreen\settings.json`. `DUOSCREEN_HOME` moves the whole folder (tests, a second copy
//! on one PC). Every value read from disk or from the UI goes through [`Settings::sanitized`], so the engines never
//! see an out-of-range port, fps or bitrate, and through [`Settings::merged`], so one unknown or mistyped value (a
//! newer version's choice, a hand edit) only falls back to its own default instead of throwing the whole file away.
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    #[default]
    None,
    Sender,
    Receiver,
}

impl Role {
    pub fn code(self) -> u8 {
        match self {
            Role::None => 0,
            Role::Sender => 1,
            Role::Receiver => 2,
        }
    }
    pub fn from_code(c: u8) -> Role {
        match c {
            1 => Role::Sender,
            2 => Role::Receiver,
            _ => Role::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum LangPref {
    #[default]
    Auto,
    Tr,
    En,
}

/// The look of the settings window: the soft embossed "Neumorfik" (default) or frosted "Cam" (glass) panels. Only the
/// UI uses it (`data-style` on the page); it works with every theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StyleMode {
    #[default]
    Neumorphic,
    Glass,
}

/// "Renk": the colour of marks and buttons, one of the family's ten (`src/lib/prefs.ts` has their shades).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Accent {
    Cyan,
    Blue,
    #[default]
    Teal,
    Indigo,
    Violet,
    Rose,
    Orange,
    Red,
    Green,
    Yellow,
}

/// "auto" = "Keskin Yazı" (HEVC 4:4:4) when both sides do it in hardware, else H.264 4:2:0; "sharp" = Keskin Yazı
/// whenever both sides can (also a software decoder); "h264" = always H.264 4:2:0 (motion, games, weak links).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CodecPref {
    #[default]
    Auto,
    Sharp,
    H264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum FecPref {
    #[default]
    Auto,
    Off,
    Low,
    Medium,
    High,
}

impl FecPref {
    /// Fixed parity ratio, or None for automatic.
    pub fn fixed_ratio(self) -> Option<f32> {
        match self {
            FecPref::Auto => None,
            FecPref::Off => Some(0.0),
            FecPref::Low => Some(0.10),
            FecPref::Medium => Some(0.20),
            FecPref::High => Some(0.35),
        }
    }
}

/// Sender: what the other computer shows. "extend" = the virtual display (DuoScreen puts it on the desktop for the
/// session and takes it off afterwards; `captureMonitor` is not used); "mirror" = a monitor of this PC
/// (`captureMonitor`, "" = the primary one). "auto" = never chosen (settings from 1.1.5 and older, a fresh install):
/// "extend" when a virtual display driver is installed, else "mirror" (see [`DisplayMode::effective`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DisplayMode {
    #[default]
    Auto,
    Extend,
    Mirror,
}

impl DisplayMode {
    /// What a session does now: "auto" extends when there is a virtual display driver and mirrors when there is
    /// none. A monitor pinned in `captureMonitor` by an older version is no choice of mirroring: the old app had no
    /// Extend mode that worked by itself, the pin was the only way to get any picture. An explicit "extend" stays
    /// "extend" without a driver (the session then says the driver is missing instead of mirroring quietly).
    pub fn effective(self, driver_installed: bool) -> DisplayMode {
        match self {
            DisplayMode::Auto if driver_installed => DisplayMode::Extend,
            DisplayMode::Auto => DisplayMode::Mirror,
            m => m,
        }
    }
}

pub const DEFAULT_PORT: u16 = 39500;
pub const FPS_CHOICES: [u32; 3] = [30, 60, 120];
/// "Ekran Boyutu" choices (the extended screen's shorter side); 0 = the monitor's own resolution.
pub const SCREEN_SIZES: [u32; 7] = [0, 720, 900, 1080, 1200, 1440, 1800];
pub const MIN_MBPS: u32 = 5;
pub const MAX_MBPS: u32 = 150;
pub const NAME_MAX_CHARS: usize = 40;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub role: Role,
    pub device_name: String,
    pub lang: LangPref,
    pub theme: ThemeMode,
    pub style: StyleMode,
    pub accent: Accent,
    pub autostart: bool,
    pub auto_connect: bool,
    /// Sender: "Genişlet" (the virtual display) or "Yansıt" (`capture_monitor`); see [`DisplayMode`].
    pub display_mode: DisplayMode,
    /// Sender, "Yansıt" only: the monitor to mirror by id ("" = the primary one). Ignored while extending.
    pub capture_monitor: String,
    pub present_monitor: String,
    /// Receiver: "Ekran Boyutu": the size of the extended screen the sender makes for this computer, by its shorter
    /// side (one of [`SCREEN_SIZES`], the aspect ratio of this monitor kept); 0 = this monitor's own resolution. A
    /// smaller screen shows everything larger (a high-resolution laptop at 1080p instead of tiny text at 2880x1620),
    /// scaled up to the full monitor here. Each receiver keeps its own choice; senders before 1.3 ignore it.
    pub screen_size: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    pub max_bitrate_mbps: u32,
    pub codec: CodecPref,
    pub fec: FecPref,
    pub base_port: u16,
    pub high_priority: bool,
    pub allow_tearing: bool,
    pub software_decode: bool,
    /// Sender: "Yazılımla Kodla": Microsoft's H.264 encoder on the CPU instead of the graphics card's (for a driver
    /// whose encoder misbehaves). Off by default: the software encoder is used by itself only when no hardware one
    /// opens. At most 1080p and 60 fps.
    pub software_encode: bool,
    /// Sender: "Diğer Bilgisayardan Kontrol": the receiver's mouse and keyboard may use the shared screen (while its
    /// full-screen picture has the focus). Off by default; only paired computers over the encrypted channel.
    pub allow_input: bool,
    /// "Pilde Tasarruf": while this PC (or, for a sender, the receiver) runs on its battery, the picture is limited to
    /// 30 frames per second. Default on.
    pub battery_saver: bool,
    /// Sender: "Bağlantı kötüyse çözünürlüğü düşür": when the bitrate and the frame rate are already at their floors
    /// and the picture is still mush, the stream goes down in steps (e.g. 2160p -> 1440p -> 1080p, never below
    /// 1080p) and back up when the link has room (`duo_core::rate`). Only with a receiver that follows a size change.
    /// Default on.
    pub adaptive_resolution: bool,
    /// "Kısayol Tuşu": Ctrl+Alt+D starts / stops sharing (sender) or opens the picture again (receiver). Default on.
    pub hotkey: bool,
    /// "Panoyu Paylaş": text copied on one computer can be pasted on the other during a session. Works only when
    /// both computers have it on. Off by default.
    pub clipboard: bool,
    /// "Dosya Aktarımı": during a session, files and folders dropped on DuoScreen (the full-screen picture, the
    /// window, the tray's "Dosya Gönder…") go to the other computer's Downloads\DuoScreen folder. Works only when
    /// both computers have it on. Default on. Nothing received is ever opened by itself.
    pub file_transfer: bool,
    /// Sender: "Sesi Diğer Bilgisayarda Çal": this PC's sound (what its speakers play) is also played on the receiver
    /// during a session. Its own speakers keep playing. Off by default.
    pub audio_to_peer: bool,
    /// "Sunum Modu: Paylaşırken Bildirimleri Gizle": while a session runs, DuoScreen's own notices wait until it ends,
    /// and a mirroring sender's card suggests Windows' "Rahatsız Etme" (`duo_engine::presentation`). Off by default.
    pub presentation_mode: bool,
    /// "Güncellemeleri Otomatik Denetle": ask macik.com.tr shortly after start-up and every four hours. Default on.
    pub auto_check_updates: bool,
    /// "Güncellemeleri Otomatik Kur": download a new version in the background and install it when no session runs
    /// and the window is hidden. Default on (a version a session is using is never replaced mid-session).
    pub auto_install_updates: bool,
    /// Networks whose "Ortak ağ" warning the user closed with "Bir Daha Gösterme" (their names, at most 16).
    pub hidden_network_warnings: Vec<String>,
    /// "Kodla Bağlan": the relay that carries the two sides' sealed address lists. Hidden (not in the UI): "" =
    /// ntfy.sh; an https:// address (a self-hosted relay) or http:// on this PC (tests). See
    /// `duo_engine::rendezvous::relay_base`.
    pub rendezvous_url: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            role: Role::None,
            device_name: String::new(),
            lang: LangPref::Auto,
            theme: ThemeMode::System,
            style: StyleMode::Neumorphic,
            accent: Accent::Teal,
            autostart: true,
            auto_connect: true,
            display_mode: DisplayMode::Auto,
            capture_monitor: String::new(),
            present_monitor: String::new(),
            screen_size: 0,
            max_width: 0,
            max_height: 0,
            max_fps: 60,
            max_bitrate_mbps: 40,
            codec: CodecPref::Auto,
            fec: FecPref::Auto,
            base_port: DEFAULT_PORT,
            high_priority: true,
            allow_tearing: false,
            software_decode: false,
            software_encode: false,
            allow_input: false,
            battery_saver: true,
            adaptive_resolution: true,
            hotkey: true,
            clipboard: false,
            file_transfer: true,
            audio_to_peer: false,
            presentation_mode: false,
            auto_check_updates: true,
            auto_install_updates: true,
            hidden_network_warnings: vec![],
            rendezvous_url: String::new(),
        }
    }
}

impl Settings {
    /// "Varsayılanlara Sıfırla": as on the first day, except what this computer is to the other one (its role, its name,
    /// the port both sides must agree on, which screen, extended or mirrored, and whether they connect by themselves:
    /// a reset must not begin to share the screen), the start with Windows, and what the settings page does not show.
    pub fn reset(&self) -> Settings {
        Settings {
            role: self.role,
            device_name: self.device_name.clone(),
            base_port: self.base_port,
            autostart: self.autostart,
            auto_connect: self.auto_connect,
            display_mode: self.display_mode,
            capture_monitor: self.capture_monitor.clone(),
            present_monitor: self.present_monitor.clone(),
            hidden_network_warnings: self.hidden_network_warnings.clone(),
            rendezvous_url: self.rendezvous_url.clone(),
            ..Settings::default()
        }
    }

    /// A copy with every field inside its allowed range; `fallback_name` fills an empty device name.
    pub fn sanitized(&self, fallback_name: &str) -> Settings {
        let mut s = self.clone();
        let name: String = s.device_name.trim().chars().filter(|c| !c.is_control()).take(NAME_MAX_CHARS).collect();
        s.device_name = if name.is_empty() {
            fallback_name.chars().filter(|c| !c.is_control()).take(NAME_MAX_CHARS).collect()
        } else {
            name
        };
        if s.device_name.is_empty() {
            s.device_name = "DuoScreen".into();
        }
        // a cap of 0 means "none"; otherwise at least 640x360, even, at most 8K
        let cap = |v: u32, lo: u32| if v == 0 { 0 } else { (v.clamp(lo, 7680)) & !1 };
        s.max_width = cap(s.max_width, 640);
        s.max_height = cap(s.max_height, 360);
        if !SCREEN_SIZES.contains(&s.screen_size) {
            s.screen_size = 0;
        }
        s.max_fps = *FPS_CHOICES.iter().min_by_key(|f| (**f as i64 - s.max_fps as i64).abs()).unwrap_or(&60);
        s.max_bitrate_mbps = s.max_bitrate_mbps.clamp(MIN_MBPS, MAX_MBPS);
        if !(1024..=65000).contains(&s.base_port) {
            s.base_port = DEFAULT_PORT;
        }
        s.capture_monitor = s.capture_monitor.chars().take(256).collect();
        s.present_monitor = s.present_monitor.chars().take(256).collect();
        s.hidden_network_warnings.retain(|n| !n.trim().is_empty());
        s.hidden_network_warnings.dedup();
        let skip = s.hidden_network_warnings.len().saturating_sub(16);
        s.hidden_network_warnings = s.hidden_network_warnings.iter().skip(skip).map(|n| n.chars().take(256).collect()).collect();
        s.rendezvous_url = s.rendezvous_url.trim().chars().filter(|c| !c.is_control()).take(200).collect();
        s
    }

    pub fn discovery_port(&self) -> u16 {
        self.base_port
    }
    pub fn control_port(&self) -> u16 {
        self.base_port + 1
    }
    pub fn media_port(&self) -> u16 {
        self.base_port + 2
    }

    /// `base` with every field of the JSON object `v` that is valid on its own. A field that is missing, unknown
    /// to this version, of the wrong type or an unknown choice ("style": "frosted") keeps `base`'s value; the
    /// other fields are still taken. None when `v` is not an object.
    pub fn merged(base: &Settings, v: &serde_json::Value) -> Option<Settings> {
        let obj = v.as_object()?;
        let mut out = serde_json::to_value(base).ok()?;
        for (k, val) in obj {
            let Some(slot) = out.get_mut(k) else { continue };
            let old = std::mem::replace(slot, val.clone());
            if serde_json::from_value::<Settings>(out.clone()).is_err() {
                out[k] = old;
            }
        }
        serde_json::from_value(out).ok()
    }

    /// Reads the file; a missing file gives the defaults. A field this version cannot read falls back to its
    /// default alone (see [`Settings::merged`]); a file that is not a JSON object at all is kept as `.bad` and the
    /// defaults are used (the app must start either way).
    pub fn load(path: &Path, fallback_name: &str) -> (Settings, LoadNote) {
        match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (Settings::default().sanitized(fallback_name), LoadNote::Fresh)
            }
            Err(e) => (Settings::default().sanitized(fallback_name), LoadNote::Unreadable(e.to_string())),
            Ok(bytes) => {
                let parsed = serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|e| e.to_string()).and_then(|v| {
                    Settings::merged(&Settings::default(), &v).ok_or_else(|| "not a JSON object".to_string())
                });
                match parsed {
                    Ok(s) => (s.sanitized(fallback_name), LoadNote::Loaded),
                    Err(e) => {
                        let _ = std::fs::rename(path, path.with_extension("json.bad"));
                        (Settings::default().sanitized(fallback_name), LoadNote::Corrupt(e))
                    }
                }
            }
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        write_atomic(path, &json)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadNote {
    Fresh,
    Loaded,
    Corrupt(String),
    Unreadable(String),
}

/// `DUOSCREEN_HOME`, else `%APPDATA%\DuoScreen` (Windows) / `$XDG_CONFIG_HOME/duoscreen` or `~/.config/duoscreen`.
pub fn app_dir() -> PathBuf {
    if let Some(h) = std::env::var_os("DUOSCREEN_HOME") {
        return PathBuf::from(h);
    }
    if cfg!(windows) {
        if let Some(a) = std::env::var_os("APPDATA") {
            return PathBuf::from(a).join("DuoScreen");
        }
    } else {
        if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
            let p = PathBuf::from(x);
            if p.is_absolute() {
                return p.join("duoscreen");
            }
        }
        if let Some(h) = std::env::var_os("HOME") {
            return PathBuf::from(h).join(".config").join("duoscreen");
        }
    }
    std::env::temp_dir().join("DuoScreen")
}

/// Write to `<path>.tmp`, then rename over the target: a crash never leaves half a file behind.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
pub(crate) mod testdir {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    /// A fresh folder under the system temp dir, removed on drop.
    pub struct TempDir(pub PathBuf);
    impl TempDir {
        pub fn new(tag: &str) -> TempDir {
            let p = std::env::temp_dir()
                .join(format!("duoscreen-test-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testdir::TempDir;
    use super::*;

    #[test]
    fn defaults_match_the_ui_contract() {
        let s = Settings::default();
        let v = serde_json::to_value(&s).unwrap();
        for key in [
            "role", "deviceName", "lang", "theme", "style", "accent", "autostart", "autoConnect", "displayMode", "captureMonitor",
            "presentMonitor", "maxWidth", "maxHeight", "maxFps", "maxBitrateMbps", "codec", "fec", "basePort",
            "highPriority", "allowTearing", "softwareDecode", "allowInput", "batterySaver", "adaptiveResolution", "hotkey", "clipboard", "fileTransfer", "autoCheckUpdates",
            "autoInstallUpdates", "hiddenNetworkWarnings", "audioToPeer", "presentationMode", "rendezvousUrl",
        ] {
            assert!(v.get(key).is_some(), "missing {key}");
        }
        assert_eq!(v["role"], "none");
        assert_eq!(v["codec"], "auto");
        assert_eq!(v["fec"], "auto");
        assert_eq!(v["displayMode"], "auto");
        assert_eq!(v["theme"], "system");
        assert_eq!(v["style"], "neumorphic");
        assert_eq!(v["accent"], "teal");
        assert_eq!(v["basePort"], 39500);
        assert_eq!(v["maxFps"], 60);
        assert!(s.autostart && s.auto_connect && s.high_priority && !s.allow_tearing);
        assert!(s.auto_check_updates && s.auto_install_updates, "updates: checked and installed by themselves");
        assert!(s.file_transfer && !s.clipboard, "files on by default, the clipboard off");
        assert!(!s.audio_to_peer && !s.presentation_mode, "sound to the other computer and presentation mode: off by default");
        assert_eq!((s.discovery_port(), s.control_port(), s.media_port()), (39500, 39501, 39502));
    }

    #[test]
    fn sanitizing_clamps_everything() {
        let s = Settings {
            device_name: "  \u{7}".into(),
            max_width: 100,
            max_height: 99_999,
            max_fps: 75,
            max_bitrate_mbps: 1000,
            base_port: 80,
            ..Settings::default()
        }
        .sanitized("KASA");
        assert_eq!(s.device_name, "KASA");
        assert_eq!(s.max_width, 640);
        assert_eq!(s.max_height, 7680);
        assert_eq!(s.max_fps, 60, "75 is nearest to 60");
        assert_eq!(s.max_bitrate_mbps, MAX_MBPS);
        assert_eq!(s.base_port, DEFAULT_PORT);
        let s = Settings { max_fps: 200, max_bitrate_mbps: 0, max_width: 1921, ..Settings::default() }.sanitized("x");
        assert_eq!((s.max_fps, s.max_bitrate_mbps, s.max_width), (120, MIN_MBPS, 1920));
        let long = "ş".repeat(100);
        assert_eq!(Settings { device_name: long, ..Settings::default() }.sanitized("x").device_name.chars().count(), 40);
        assert_eq!(Settings::default().sanitized("").device_name, "DuoScreen");
    }

    #[test]
    fn unknown_and_missing_fields_are_tolerated() {
        let s: Settings = serde_json::from_str(r#"{"role":"receiver","maxFps":30,"futureField":1}"#).unwrap();
        assert_eq!(s.role, Role::Receiver);
        assert_eq!(s.max_fps, 30);
        assert_eq!(s.base_port, DEFAULT_PORT, "missing fields take the default");
        // the plain derive refuses an unknown choice; `merged` (the file and the UI go through it) keeps the rest
        assert!(serde_json::from_str::<Settings>(r#"{"role":"admin"}"#).is_err());
        let v = serde_json::json!({"role": "receiver", "theme": "purple", "style": "frosted", "maxFps": "fast", "basePort": 39600});
        let m = Settings::merged(&Settings::default(), &v).unwrap();
        assert_eq!(
            (m.role, m.theme, m.style, m.max_fps, m.base_port),
            (Role::Receiver, ThemeMode::System, StyleMode::Neumorphic, 60, 39600)
        );
        let base = Settings { style: StyleMode::Glass, ..Settings::default() };
        let kept = Settings::merged(&base, &serde_json::json!({"style": 7})).unwrap();
        assert_eq!(kept.style, StyleMode::Glass, "a bad value keeps the current one");
        let set = Settings::merged(&base, &serde_json::json!({"style": "neumorphic"})).unwrap();
        assert_eq!(set.style, StyleMode::Neumorphic);
        assert!(Settings::merged(&base, &serde_json::json!([1, 2])).is_none());
    }

    #[test]
    fn screen_size_takes_only_its_choices_and_a_1_2_0_file_has_none() {
        // 1.2.0's settings have neither "screenSize" nor "softwareEncode": the monitor's size, the graphics card
        let s = Settings::merged(&Settings::default(), &serde_json::json!({"role": "receiver", "softwareDecode": true})).unwrap();
        assert_eq!((s.screen_size, s.software_encode), (0, false));
        for ok in SCREEN_SIZES {
            assert_eq!(Settings { screen_size: ok, ..Settings::default() }.sanitized("PC").screen_size, ok);
        }
        // anything else (a hand edit, a size of a newer version) is the monitor's own size
        for bad in [1, 719, 1081, 4320, u32::MAX] {
            assert_eq!(Settings { screen_size: bad, ..Settings::default() }.sanitized("PC").screen_size, 0, "{bad}");
        }
        let v = serde_json::to_value(Settings { screen_size: 1080, software_encode: true, ..Settings::default() }).unwrap();
        assert_eq!((v["screenSize"].as_u64(), v["softwareEncode"].as_bool()), (Some(1080), Some(true)));
    }

    #[test]
    fn a_reset_keeps_what_this_computer_is_to_the_other_one() {
        let changed = Settings {
            role: Role::Receiver,
            device_name: "Salon".into(),
            base_port: 39600,
            autostart: false,
            auto_connect: false,
            display_mode: DisplayMode::Mirror,
            capture_monitor: "DISPLAY1".into(),
            hidden_network_warnings: vec!["Ev".into()],
            rendezvous_url: "https://relay.example".into(),
            theme: ThemeMode::Dark,
            style: StyleMode::Glass,
            accent: Accent::Rose,
            max_fps: 120,
            allow_input: true,
            clipboard: true,
            file_transfer: false,
            auto_check_updates: false,
            present_monitor: "DISPLAY2".into(),
            ..Settings::default()
        };
        let r = changed.reset();
        assert_eq!((r.role, r.device_name.as_str(), r.base_port, r.autostart), (Role::Receiver, "Salon", 39600, false));
        assert!(!r.auto_connect && r.display_mode == DisplayMode::Mirror, "sharing does not begin by itself");
        assert_eq!((r.capture_monitor.as_str(), r.present_monitor.as_str()), ("DISPLAY1", "DISPLAY2"));
        assert_eq!((r.hidden_network_warnings.len(), r.rendezvous_url.as_str()), (1, "https://relay.example"));
        let d = Settings::default();
        let first_day = Settings {
            role: d.role,
            device_name: d.device_name.clone(),
            base_port: d.base_port,
            autostart: d.autostart,
            auto_connect: d.auto_connect,
            display_mode: d.display_mode,
            capture_monitor: d.capture_monitor.clone(),
            present_monitor: d.present_monitor.clone(),
            hidden_network_warnings: d.hidden_network_warnings.clone(),
            rendezvous_url: d.rendezvous_url.clone(),
            ..r.clone()
        };
        assert_eq!(first_day, d, "everything else is as on the first day");
        assert_eq!(r.reset(), r);
    }

    #[test]
    fn a_settings_file_from_before_the_style_setting_loads_whole() {
        // every field the first build wrote, no "style"
        let d = TempDir::new("old");
        let p = d.0.join("settings.json");
        let old = serde_json::json!({
            "role": "sender", "deviceName": "KASA", "lang": "tr", "theme": "dark", "autostart": false,
            "autoConnect": false, "captureMonitor": "\\\\.\\DISPLAY3", "presentMonitor": "", "maxWidth": 1920,
            "maxHeight": 1080, "maxFps": 120, "maxBitrateMbps": 80, "codec": "sharp", "fec": "high", "basePort": 39600,
            "highPriority": false, "allowTearing": true, "softwareDecode": true
        });
        std::fs::write(&p, serde_json::to_vec_pretty(&old).unwrap()).unwrap();
        let (s, note) = Settings::load(&p, "PC");
        assert_eq!(note, LoadNote::Loaded);
        let want = Settings {
            role: Role::Sender,
            device_name: "KASA".into(),
            lang: LangPref::Tr,
            theme: ThemeMode::Dark,
            style: StyleMode::Neumorphic,
            accent: Accent::Teal,
            autostart: false,
            auto_connect: false,
            // not in older files: never chosen, decided by whether a virtual display driver is there
            display_mode: DisplayMode::Auto,
            capture_monitor: "\\\\.\\DISPLAY3".into(),
            present_monitor: String::new(),
            // not in older files: the monitor's own size
            screen_size: 0,
            max_width: 1920,
            max_height: 1080,
            max_fps: 120,
            max_bitrate_mbps: 80,
            codec: CodecPref::Sharp,
            fec: FecPref::High,
            base_port: 39600,
            high_priority: false,
            allow_tearing: true,
            software_decode: true,
            // not in older files: the graphics card's encoder
            software_encode: false,
            // not in older files: control stays off until the user turns it on; power saving on
            allow_input: false,
            battery_saver: true,
            adaptive_resolution: true,
            hotkey: true,
            clipboard: false,
            // not in older files: on, like for a fresh install
            file_transfer: true,
            // not in older files: off, like for a fresh install
            audio_to_peer: false,
            presentation_mode: false,
            // not in the file of the first build: on, like for a fresh install
            auto_check_updates: true,
            auto_install_updates: true,
            hidden_network_warnings: vec![],
            // not in older files: the public relay
            rendezvous_url: String::new(),
        };
        assert_eq!(s, want);
        assert!(!p.with_extension("json.bad").exists());
        // saved again, everything is still there and the new field is added
        s.save(&p).unwrap();
        let back: serde_json::Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        for (k, v) in old.as_object().unwrap() {
            assert_eq!(&back[k], v, "{k}");
        }
        assert_eq!(back["style"], "neumorphic");
        // an unknown style (a newer version, a hand edit) is the default look; nothing else is lost
        std::fs::write(&p, r#"{"role":"receiver","deviceName":"Laptop","style":"aurora","theme":"light"}"#).unwrap();
        let (s, note) = Settings::load(&p, "PC");
        assert_eq!(note, LoadNote::Loaded);
        assert_eq!(
            (s.role, s.device_name.as_str(), s.style, s.theme),
            (Role::Receiver, "Laptop", StyleMode::Neumorphic, ThemeMode::Light)
        );
        std::fs::write(&p, r#"{"style":"glass"}"#).unwrap();
        assert_eq!(Settings::load(&p, "PC").0.style, StyleMode::Glass);
    }

    #[test]
    fn load_save_roundtrip_and_corrupt_file() {
        let d = TempDir::new("cfg");
        let p = d.0.join("settings.json");
        let (s, note) = Settings::load(&p, "PC");
        assert_eq!(note, LoadNote::Fresh);
        assert_eq!(s.device_name, "PC");
        let s2 = Settings { role: Role::Sender, max_bitrate_mbps: 25, ..s };
        s2.save(&p).unwrap();
        let (back, note) = Settings::load(&p, "PC");
        assert_eq!(note, LoadNote::Loaded);
        assert_eq!(back, s2);
        assert!(!p.with_extension("tmp").exists());
        std::fs::write(&p, b"{not json").unwrap();
        let (s3, note) = Settings::load(&p, "PC");
        assert!(matches!(note, LoadNote::Corrupt(_)));
        assert_eq!(s3.role, Role::None);
        assert!(p.with_extension("json.bad").exists(), "the broken file is kept for a look");
    }

    #[test]
    fn app_dir_honours_the_override() {
        // only read here (no set_var: tests run in parallel); the override path is exercised by the engine tests
        let d = app_dir();
        assert!(d.is_absolute() || d.starts_with(std::env::temp_dir()));
    }

    #[test]
    fn display_mode_and_the_settings_of_older_versions() {
        use DisplayMode::*;
        // never chosen: extend with a virtual display driver, mirror without one
        assert_eq!((Auto.effective(true), Auto.effective(false)), (Extend, Mirror));
        // chosen: kept, with or without a driver
        assert_eq!((Extend.effective(false), Extend.effective(true)), (Extend, Extend));
        assert_eq!((Mirror.effective(true), Mirror.effective(false)), (Mirror, Mirror));
        // the user's 1.1.5 file: the physical monitor pinned, no displayMode -> "auto" (extend with the driver); the
        // pin is kept for the day the user picks "Yansıt"
        let old = serde_json::json!({"role": "sender", "captureMonitor": "\\\\?\\DISPLAY#MSI3CB4#5&1#{e6f07b5f}"});
        let s = Settings::merged(&Settings::default(), &old).unwrap();
        assert_eq!(s.display_mode, Auto);
        assert_eq!(s.display_mode.effective(true), Extend);
        assert_eq!(s.capture_monitor, "\\\\?\\DISPLAY#MSI3CB4#5&1#{e6f07b5f}");
        // an explicit choice survives a save and a load; an unknown one (a newer version) is "auto"
        let m = Settings::merged(&Settings::default(), &serde_json::json!({"displayMode": "mirror"})).unwrap();
        assert_eq!(m.display_mode, Mirror);
        assert_eq!(serde_json::to_value(&m).unwrap()["displayMode"], "mirror");
        let u = Settings::merged(&m, &serde_json::json!({"displayMode": "hologram"})).unwrap();
        assert_eq!(u.display_mode, Mirror, "a bad value keeps the current one");
        assert_eq!(Settings::merged(&Settings::default(), &serde_json::json!({"displayMode": 3})).unwrap().display_mode, Auto);
    }

    #[test]
    fn role_codes_roundtrip() {
        for r in [Role::None, Role::Sender, Role::Receiver] {
            assert_eq!(Role::from_code(r.code()), r);
        }
        assert_eq!(Role::from_code(77), Role::None);
        assert_eq!(FecPref::Medium.fixed_ratio(), Some(0.20));
        assert_eq!(FecPref::Auto.fixed_ratio(), None);
    }
}
