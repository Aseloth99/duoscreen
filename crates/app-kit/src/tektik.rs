//! Unattended ("Katılımsız") install and removal (Windows; per user, never asks for admin rights). The same module
//! as the family's other Rust apps; the same behaviour as SampleApp 1.x's `tektik.py` (same folder, same entry).
//!
//! A downloaded file whose name contains "Katılımsız" (SampleApp-Katılımsız.exe, also with the browser's " (1)",
//! ASCII "Katilimsiz", a "Kat_l_ms_z" fallback name, and the first name "TekTik") installs
//! itself without a question and starts the installed copy:
//!   - %LOCALAPPDATA%\Programs\SampleApp\SampleApp.exe
//!   - a Start menu and a desktop shortcut with the app id `SampleApp.App` (1.x's, which the app still sets: a pinned
//!     icon merges with the window, also one that 1.x made)
//!   - an entry in Settings > Apps (HKCU; "Uninstall" runs `SampleApp.exe --kaldir`)
//!
//! Under any other name the same exe is the portable app: both downloads are one file. An installed copy that
//! updated itself fixes the listed version on its next start. Removing it keeps the settings (%APPDATA%\SampleApp).
//!
//! Testing: TEKTIK_TEST_KOK=<dir> puts the install folder, the shortcuts and the registry (kayit.json) under that
//! folder, does not start the installed copy, answers every question with yes and logs the messages: nothing on the
//! system changes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const KALDIR: &str = "--kaldir";
pub const SESSIZ: &str = "--sessiz";
const PUBLISHER: &str = "macik.com.tr";
const ABOUT_URL: &str = "https://macik.com.tr";
const TEST_ENV: &str = "TEKTIK_TEST_KOK";
#[cfg(windows)]
const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum RegVal {
    Dword(u32),
    Text(String),
}

pub type Entry = BTreeMap<String, RegVal>;

fn app() -> &'static str {
    crate::app().name
}

#[cfg(windows)]
fn uninstall_key() -> String {
    format!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{}", app())
}

/// "katılımsız" (or the first name "tektik") in the file name: case, spaces, dashes and the Turkish ı / İ do not
/// matter, and a name whose Turkish letters became one other sign ("Kat_l_ms_z", "Kat.l.ms.z") counts too.
pub fn is_tektik_name(path: &Path) -> bool {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let marked: Vec<char> = stem
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c == 'ı' { 'i' } else { c })
        .map(|c| if c.is_ascii_lowercase() { c } else { '?' })
        .collect();
    let letters: String = marked.iter().filter(|c| c.is_ascii_lowercase()).collect();
    let pattern: Vec<char> = "kat.l.ms.z".chars().collect();
    letters.contains("katilimsiz")
        || letters.contains("tektik")
        || marked.windows(pattern.len()).any(|w| w.iter().zip(&pattern).all(|(c, p)| *p == '.' || c == p))
}

pub fn version_tuple(text: &str) -> Vec<u64> {
    let mut parts: Vec<u64> = text
        .split('.')
        .map(|p| p.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0))
        .collect();
    while parts.len() > 1 && parts.last() == Some(&0) {
        parts.pop();
    }
    parts
}

fn norm(p: &str) -> String {
    p.replace('/', "\\").to_lowercase()
}

/// Does `command` (a path, maybe quoted and followed by arguments) point inside `folder`?
pub fn inside(command: &str, folder: &Path) -> bool {
    let text = command.trim();
    let path = if let Some(rest) = text.strip_prefix('"') {
        rest.split('"').next().unwrap_or("").to_string()
    } else {
        let low = text.to_ascii_lowercase(); // same byte offsets as `text` (to_lowercase lengthens İ)
        match low.find(".exe") {
            Some(i) => text[..i + 4].to_string(),
            None => text.to_string(),
        }
    };
    let root = format!("{}\\", norm(&folder.to_string_lossy()).trim_end_matches('\\'));
    norm(&path).starts_with(&root)
}

fn same(a: &Path, b: &Path) -> bool {
    norm(&a.to_string_lossy()) == norm(&b.to_string_lossy())
}

pub struct Setup {
    pub version: String,
    pub exe: PathBuf,
    pub app_id: String,
    pub install_dir: PathBuf,
    pub start_menu: PathBuf,
    pub desktop: PathBuf,
    pub tr: bool,
    /// The name people see (`App::shown`).
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    /// "Close it, then press Retry": Retry / Cancel
    Retry,
    /// "Remove SampleApp?": Yes / No
    Confirm,
}

impl Setup {
    pub fn installed_exe(&self) -> PathBuf {
        self.install_dir.join(format!("{}.exe", app()))
    }

    pub fn shortcuts(&self) -> [PathBuf; 2] {
        self.links(&self.title)
    }

    /// The shortcuts from before the app got its new name (none for one that was never renamed).
    fn old_shortcuts(&self) -> Vec<PathBuf> {
        if self.title == app() { Vec::new() } else { self.links(app()).into() }
    }

    fn links(&self, name: &str) -> [PathBuf; 2] {
        [&self.start_menu, &self.desktop].map(|d| d.join(format!("{name}.lnk")))
    }

    /// The message in the app's language (`tr`): every text is a [Turkish, English] pair.
    pub fn text(&self, key: &str) -> String {
        #[rustfmt::skip]
        let [tr, en] = match key {
            "busy_install" => ["{app} şu an açık.\nKurulumu bitirmek için kapatın, sonra Yeniden Dene'ye basın.", "{app} is running.\nClose it to finish the installation, then press Retry."],
            "busy_remove" => ["{app} şu an açık.\nKaldırmak için kapatın, sonra Yeniden Dene'ye basın.", "{app} is running.\nClose it to remove it, then press Retry."],
            "confirm_remove" => ["{app} bu bilgisayardan kaldırılsın mı?\nAyarlarınız silinmez.", "Remove {app} from this computer?\nYour settings are kept."],
            "removed" => ["{app} kaldırıldı.", "{app} was removed."],
            "failed" => ["{app} kurulamadı; kurulmadan açılıyor.\n\n{error}", "{app} could not be installed; it opens without installing.\n\n{error}"],
            _ => ["", ""],
        };
        (if self.tr { tr } else { en }).replace("{app}", &self.title)
    }
}

pub trait System {
    fn read_uninstall(&self) -> Option<Entry>;
    fn write_uninstall(&mut self, values: &Entry) -> Result<(), String>;
    fn delete_uninstall(&mut self);
    fn delete_uninstall_value(&mut self, name: &str);
    fn run_values(&self) -> Vec<(String, String)>;
    fn delete_run(&mut self, name: &str);
    /// Processes (other than this one) whose program file is inside one of the folders.
    fn running(&self, folders: &[PathBuf]) -> Vec<u32>;
    fn launch(&mut self, exe: &Path, args: &[String]) -> Result<(), String>;
    fn delete_later(&mut self, folders: &[PathBuf]);
    fn make_shortcut(&mut self, lnk: &Path, target: &Path, app_id: &str) -> Result<(), String>;
    fn shortcut_target(&self, lnk: &Path) -> String;
    /// The app's own `removed`: what else it put into the system (nothing in a test).
    fn leave(&mut self, _install_dir: &Path) {}
}

pub trait Ui {
    fn ask(&mut self, text: &str, kind: Ask) -> bool;
    fn tell(&mut self, text: &str);
}

fn entry_values(s: &Setup, fresh: bool) -> Entry {
    let target = s.installed_exe();
    let size_kb = std::fs::metadata(&target).map(|m| (m.len() / 1024).max(1) as u32).unwrap_or(1);
    let mut e = Entry::new();
    e.insert("DisplayVersion".into(), RegVal::Text(s.version.clone()));
    e.insert("EstimatedSize".into(), RegVal::Dword(size_kb));
    if fresh {
        let t = target.display().to_string();
        let text = |v: String| RegVal::Text(v);
        e.insert("DisplayName".into(), text(s.title.clone()));
        e.insert("Publisher".into(), text(PUBLISHER.into()));
        e.insert("URLInfoAbout".into(), text(ABOUT_URL.into()));
        e.insert("DisplayIcon".into(), text(format!("{t},0")));
        e.insert("InstallLocation".into(), text(s.install_dir.display().to_string()));
        e.insert("UninstallString".into(), text(format!("\"{t}\" {KALDIR}")));
        e.insert("QuietUninstallString".into(), text(format!("\"{t}\" {KALDIR} {SESSIZ}")));
        e.insert("InstallDate".into(), text(today()));
        e.insert("NoModify".into(), RegVal::Dword(1));
        e.insert("NoRepair".into(), RegVal::Dword(1));
    }
    e
}

/// YYYYMMDD (UTC; the day the entry shows in Settings > Apps).
fn today() -> String {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0) as i64;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}")
}

/// Another install of SampleApp (a setup program, an older or a hand-made install somewhere else) may write the SAME
/// Settings > Apps entry and the same Start menu / desktop shortcut names. An entry whose folder is not ours belongs
/// to it: it is never rewritten or deleted here.
fn foreign(entry: &Option<Entry>, s: &Setup) -> bool {
    let Some(e) = entry else { return false };
    let text = |k: &str| match e.get(k) {
        Some(RegVal::Text(v)) => v.trim().trim_matches('"').to_string(),
        _ => String::new(),
    };
    let location = text("InstallLocation");
    if !location.is_empty() {
        // Both there: the file system decides (8.3 names, case); otherwise the text.
        if let (Ok(a), Ok(b)) = (std::fs::canonicalize(&location), std::fs::canonicalize(&s.install_dir)) {
            return a != b;
        }
        let dir = |p: &str| norm(p).trim_end_matches('\\').to_string();
        return dir(&location) != dir(&s.install_dir.to_string_lossy());
    }
    match e.get("UninstallString") {
        Some(RegVal::Text(u)) => !inside(u, &s.install_dir),
        _ => false,
    }
}

/// The program that foreign entry installed (its DisplayIcon: `"C:\...\pulsetray.exe"` or `C:\...\x.exe,0`),
/// if it is still there.
fn foreign_exe(entry: &Option<Entry>) -> Option<PathBuf> {
    let Some(RegVal::Text(icon)) = entry.as_ref()?.get("DisplayIcon") else { return None };
    let icon = icon.trim();
    let path = match icon.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or("").to_string(),
        None => match icon.rsplit_once(',') {
            Some((p, n)) if n.trim().parse::<i32>().is_ok() => p.to_string(),
            _ => icon.to_string(),
        },
    };
    let exe = PathBuf::from(path);
    exe.is_file().then_some(exe)
}

/// The program part of a command line: `"C:\a b\x.exe" /S` or `C:\a\x.exe /S` -> `C:\...\x.exe`.
fn command_path(cmd: &str) -> PathBuf {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        return PathBuf::from(rest.split('"').next().unwrap_or(""));
    }
    match cmd.to_ascii_lowercase().find(".exe") {
        Some(i) => PathBuf::from(&cmd[..i + 4]),
        None => PathBuf::from(cmd),
    }
}

/// Is anything of that foreign install still on disk: its program (DisplayIcon), its uninstaller (UninstallString)
/// or its folder (InstallLocation)? Any one of them keeps the entry. A missing or unusual DisplayIcon (another value
/// type is not read at all), or an exe away for a moment (an update, an antivirus hold), must not make a live install
/// look stale.
fn foreign_alive(entry: &Option<Entry>) -> bool {
    if foreign_exe(entry).is_some() {
        return true;
    }
    let Some(e) = entry else { return false };
    if let Some(RegVal::Text(u)) = e.get("UninstallString")
        && !u.trim().is_empty() && command_path(u).is_file() {
            return true;
        }
    match e.get("InstallLocation") {
        Some(RegVal::Text(l)) => {
            let l = l.trim().trim_matches('"');
            !l.is_empty() && Path::new(l).is_dir()
        }
        _ => false,
    }
}

/// A foreign entry with its install still there: the setup program's live install, never touched here. A foreign
/// entry with nothing of it left on disk is stale: ours to replace or remove.
fn theirs(entry: &Option<Entry>, s: &Setup) -> bool {
    foreign(entry, s) && foreign_alive(entry)
}

fn displayed_version(entry: &Option<Entry>) -> String {
    match entry.as_ref().and_then(|e| e.get("DisplayVersion")) {
        Some(RegVal::Text(v)) => v.clone(),
        _ => String::new(),
    }
}

/// Tek Tık: install (or repair / update) and start the installed copy. `false` = could not install: the program
/// goes on as the portable app.
pub fn install(s: &Setup, sys: &mut dyn System, ui: &mut dyn Ui, args: &[String]) -> bool {
    let target = s.installed_exe();
    let entry = sys.read_uninstall();
    // Installed with the setup program: open that copy (it updates itself) instead of a second one that would
    // take over its Settings entry and its shortcuts.
    if foreign(&entry, s) {
        if let Some(other) = foreign_exe(&entry) {
            return sys.launch(&other, args).is_ok();
        }
        // Its folder or uninstaller is there but its exe can't be found (an update in progress, an unusual
        // DisplayIcon): its entry and files are left alone, and this copy goes on as the portable app.
        if foreign_alive(&entry) {
            return false;
        }
    }
    // A stale foreign entry (nothing of it is left): replaced as a whole, and its version says nothing about ours.
    let stale = foreign(&entry, s);
    let entry = if stale { None } else { entry };
    let newer_there = target.is_file() && version_tuple(&displayed_version(&entry)) > version_tuple(&s.version);
    // The very same exe already installed (a second double-click, a re-run while it runs): just open it.
    if !newer_there && !same_file(&s.exe, &target) {
        while !sys.running(std::slice::from_ref(&s.install_dir)).is_empty() {
            if !ui.ask(&s.text("busy_install"), Ask::Retry) {
                return true; // cancelled: nothing opens
            }
        }
        let copied = (|| -> Result<(), String> {
            std::fs::create_dir_all(&s.install_dir).map_err(|e| e.to_string())?;
            let part = s.install_dir.join(format!("{}.exe.yeni", app()));
            std::fs::copy(&s.exe, &part).map_err(|e| e.to_string())?;
            std::fs::rename(&part, &target).map_err(|e| e.to_string())?;
            // CopyFileEx carried the download's "from the Internet" mark: the installed copy must not warn again.
            let _ = std::fs::remove_file(format!("{}:Zone.Identifier", target.display()));
            if stale {
                sys.delete_uninstall();
            }
            sys.write_uninstall(&entry_values(s, true))
        })();
        if let Err(e) = copied {
            ui.tell(&s.text("failed").replace("{error}", &e));
            return false;
        }
    } else if stale {
        sys.delete_uninstall();
        let _ = sys.write_uninstall(&entry_values(s, true));
    }
    // A shortcut that cannot be made does not undo the installation: the program is installed and listed.
    for lnk in s.shortcuts() {
        // A folder that is gone (a desktop redirected to OneDrive and unlinked) is not recreated.
        if lnk.parent().is_some_and(Path::is_dir) {
            let _ = sys.make_shortcut(&lnk, &target, &s.app_id);
        }
    }
    for old in s.old_shortcuts() {
        remove_ours(&old, s, sys);
    }
    // Could not start it (e.g. quarantined): the program goes on as the portable app instead of nothing at all.
    sys.launch(&target, args).is_ok()
}

/// The shortcut goes if it starts the installed copy; another one of the same name stays.
fn remove_ours(lnk: &Path, s: &Setup, sys: &dyn System) -> bool {
    lnk.is_file() && inside(&sys.shortcut_target(lnk), &s.install_dir) && std::fs::remove_file(lnk).is_ok()
}

/// The app has a new name since this copy was installed: its shortcuts and its entry get it. A shortcut the user has
/// deleted does not come back.
fn take_new_name(entry: &Option<Entry>, s: &Setup, sys: &mut dyn System) {
    let listed = entry.as_ref().and_then(|e| e.get("DisplayName"));
    if s.title == app() || listed != Some(&RegVal::Text(app().into())) {
        return;
    }
    for (old, new) in s.old_shortcuts().iter().zip(s.shortcuts()) {
        if remove_ours(old, s, sys) {
            let _ = sys.make_shortcut(&new, &s.installed_exe(), &s.app_id);
        }
    }
    let _ = sys.write_uninstall(&Entry::from([("DisplayName".to_string(), RegVal::Text(s.title.clone()))]));
}

/// Same size and bytes: the installed copy already is this very exe.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) if x.len() == y.len() => {
            matches!((std::fs::read(a), std::fs::read(b)), (Ok(p), Ok(q)) if p == q)
        }
        _ => false,
    }
}

/// The installed copy started: keep its Settings > Apps entry right.
/// - It updated itself: fix the version shown.
/// - Not listed (the setup program's uninstaller removes the shared entry; a registry cleaner) or listed under a
///   stale foreign entry: list it again, since the program is installed and runs.
/// - The setup program took the entry over (it was run after us): its values stay, except our quiet uninstall
///   command, which silent uninstallers would otherwise run instead of its own.
pub fn refresh(s: &Setup, sys: &mut dyn System) {
    if !same(&s.exe, &s.installed_exe()) {
        return;
    }
    let entry = sys.read_uninstall();
    if theirs(&entry, s) {
        if let Some(RegVal::Text(q)) = entry.as_ref().and_then(|e| e.get("QuietUninstallString"))
            && inside(q, &s.install_dir) {
                sys.delete_uninstall_value("QuietUninstallString");
            }
        return;
    }
    if entry.is_none() || foreign(&entry, s) {
        sys.delete_uninstall();
        let _ = sys.write_uninstall(&entry_values(s, true));
    } else {
        if displayed_version(&entry) != s.version {
            let _ = sys.write_uninstall(&entry_values(s, false));
        }
        take_new_name(&entry, s, sys);
    }
}

/// Removes the installed copy (the settings stay). Returns the exit code (0 = removed or cancelled).
pub fn uninstall(s: &Setup, sys: &mut dyn System, ui: &mut dyn Ui, quiet: bool) -> i32 {
    if !quiet && !ui.ask(&(s.text("confirm_remove") + &(crate::app().removal_note)(s.tr)), Ask::Confirm) {
        return 0;
    }
    while !sys.running(std::slice::from_ref(&s.install_dir)).is_empty() {
        if quiet {
            return 1;
        }
        if !ui.ask(&s.text("busy_remove"), Ask::Retry) {
            return 0;
        }
    }
    // the installed copy is closed: what the app put into the system itself goes while its program is still here
    sys.leave(&s.install_dir);
    for (name, data) in sys.run_values() {
        if inside(&data, &s.install_dir) {
            sys.delete_run(&name);
        }
    }
    for lnk in s.shortcuts().into_iter().chain(s.old_shortcuts()) {
        remove_ours(&lnk, s, sys);
    }
    if !theirs(&sys.read_uninstall(), s) {
        sys.delete_uninstall(); // the setup program's live entry (same name) stays: it uninstalls its own copy
    }
    if !quiet {
        ui.tell(&s.text("removed")); // before the delayed delete: the open box keeps this exe locked
    }
    sys.delete_later(std::slice::from_ref(&s.install_dir));
    0
}

/// A shortcut that starts the program with arguments (the Send To menu's).
pub fn make_link(lnk: &Path, target: &Path, arguments: &str) -> Result<(), String> {
    win::make_shortcut_with(lnk, target, crate::app().shortcut_id, arguments)
}

/// The shortcut is there and starts this program.
pub fn link_is(lnk: &Path, target: &Path) -> bool {
    lnk.is_file() && win::shortcut_target(lnk).eq_ignore_ascii_case(&target.to_string_lossy())
}

/// The program of a shortcut or a command line lies in this folder.
pub fn lies_in(command: &str, dir: &Path) -> bool {
    inside(command, dir)
}

/// The app runs already (its single-instance window is there).
pub fn instance_running() -> bool {
    win::instance_running(crate::app().identifier)
}

/// Called first thing in `run()`. `None` = carry on starting; `Some(code)` = this process did its job, exit.
pub fn handle() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let exe = std::env::current_exe().ok()?;
    let test_root = std::env::var_os(TEST_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
    handle_with(&args, &exe, crate::app().version, test_root)
}

pub fn handle_with(args: &[String], exe: &Path, version: &str, test_root: Option<PathBuf>) -> Option<i32> {
    if !cfg!(windows) {
        return None;
    }
    let removing = args.iter().any(|a| a == KALDIR);
    let acting = removing || is_tektik_name(exe);
    let (s, mut sys, mut ui): (Setup, Box<dyn System>, Box<dyn Ui>) = match &test_root {
        Some(root) => {
            let s = Setup {
                version: version.into(),
                exe: exe.into(),
                app_id: crate::app().shortcut_id.into(),
                install_dir: root.join("Programs").join(app()),
                start_menu: root.join("Baslat"),
                desktop: root.join("Masaustu"),
                tr: true,
                title: crate::app().shown().into(),
            };
            for d in [root.join("Baslat"), root.join("Masaustu")] {
                let _ = std::fs::create_dir_all(d);
            }
            let log = root.join("kayit.json");
            (s, Box::new(TestSystem { file: log.clone() }), Box::new(TestUi { file: log }))
        }
        None => {
            let fail = if removing { Some(1) } else { None };
            let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else { return fail };
            // (a renamed app may have to rename the shortcuts of its installed copy)
            let (start_menu, desktop) = if acting || !crate::app().title.is_empty() { win::shell_folders() } else { (PathBuf::new(), PathBuf::new()) };
            let s = Setup {
                version: version.into(),
                exe: exe.into(),
                app_id: crate::app().shortcut_id.into(),
                install_dir: local.join("Programs").join(app()),
                start_menu,
                desktop,
                // (only a process that shows a message needs it)
                tr: acting && crate::lang::ui_turkish(&(crate::app().language)()),
                title: crate::app().shown().into(),
            };
            (s, Box::new(win::WinSystem), Box::new(win::BoxUi))
        }
    };
    if removing {
        let quiet = args.iter().any(|a| a == SESSIZ);
        return Some(uninstall(&s, sys.as_mut(), ui.as_mut(), quiet));
    }
    if acting && !same(&s.exe, &s.installed_exe()) {
        return install(&s, sys.as_mut(), ui.as_mut(), args).then_some(0);
    }
    refresh(&s, sys.as_mut());
    None
}

// ------------------------------------------------------------------ TEKTIK_TEST_KOK

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Ledger {
    #[serde(default)]
    uninstall: Option<Entry>,
    #[serde(default)]
    run: BTreeMap<String, String>,
    #[serde(default)]
    log: Vec<Vec<serde_json::Value>>,
}

fn load(file: &Path) -> Ledger {
    std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save(file: &Path, l: &Ledger) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(file, serde_json::to_string_pretty(l).unwrap_or_default());
}

fn log(file: &Path, entry: Vec<serde_json::Value>) {
    let mut l = load(file);
    l.log.push(entry);
    save(file, &l);
}

struct TestSystem {
    file: PathBuf,
}

impl System for TestSystem {
    fn read_uninstall(&self) -> Option<Entry> {
        load(&self.file).uninstall
    }
    fn write_uninstall(&mut self, values: &Entry) -> Result<(), String> {
        let mut l = load(&self.file);
        l.uninstall.get_or_insert_with(Entry::new).extend(values.clone());
        save(&self.file, &l);
        Ok(())
    }
    fn delete_uninstall(&mut self) {
        let mut l = load(&self.file);
        l.uninstall = None;
        save(&self.file, &l);
    }
    fn delete_uninstall_value(&mut self, name: &str) {
        let mut l = load(&self.file);
        if let Some(e) = l.uninstall.as_mut() {
            e.remove(name);
        }
        save(&self.file, &l);
    }
    fn run_values(&self) -> Vec<(String, String)> {
        load(&self.file).run.into_iter().collect()
    }
    fn delete_run(&mut self, name: &str) {
        let mut l = load(&self.file);
        l.run.remove(name);
        save(&self.file, &l);
    }
    fn running(&self, folders: &[PathBuf]) -> Vec<u32> {
        win::processes_in(folders)
    }
    fn launch(&mut self, exe: &Path, args: &[String]) -> Result<(), String> {
        log(&self.file, vec!["launch".into(), exe.display().to_string().into(), args.into()]);
        Ok(())
    }
    fn delete_later(&mut self, folders: &[PathBuf]) {
        win::delete_after_exit(folders);
    }
    fn make_shortcut(&mut self, lnk: &Path, target: &Path, app_id: &str) -> Result<(), String> {
        win::make_shortcut(lnk, target, app_id)
    }
    fn shortcut_target(&self, lnk: &Path) -> String {
        win::shortcut_target(lnk)
    }
}

struct TestUi {
    file: PathBuf,
}

impl Ui for TestUi {
    fn ask(&mut self, text: &str, _kind: Ask) -> bool {
        log(&self.file, vec!["ask".into(), text.into()]);
        true
    }
    fn tell(&mut self, text: &str) {
        log(&self.file, vec!["tell".into(), text.into()]);
    }
}

// ------------------------------------------------------------------ Windows

#[cfg(windows)]
pub mod win {
    use super::{Ask, Entry, RegVal, System, Ui, RUN_KEY, uninstall_key};
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use windows::core::{Interface, GUID, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_SUCCESS, PROPERTYKEY};
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED, STGM,
    };
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD,
        REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
    };
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{
        IShellLinkW, SHGetKnownFolderPath, ShellLink, FOLDERID_Desktop, FOLDERID_Programs, KF_FLAG_DONT_VERIFY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, FindWindowW, MessageBoxW, ASFW_ANY, IDRETRY, IDYES, MB_ICONINFORMATION, MB_ICONQUESTION,
        MB_ICONWARNING, MB_OK, MB_RETRYCANCEL, MB_SETFOREGROUND, MB_YESNO,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn wide_path(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32EnumProcesses(pids: *mut u32, cb: u32, needed: *mut u32) -> i32;
    }

    /// The program file of a process (None: gone, or not ours to look at).
    fn exe_path(pid: u32) -> Option<String> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        if pid <= 4 {
            return None;
        }
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = vec![0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(h);
            (ok && len > 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
        }
    }

    /// A copy of this app (installed or portable, any name) is running: the single-instance plugin's message window of
    /// this identifier exists.
    pub fn instance_running(identifier: &str) -> bool {
        let class = wide(&format!("{identifier}-sic"));
        let title = wide(&format!("{identifier}-siw"));
        unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr())) }.is_ok_and(|h| !h.is_invalid())
    }

    struct Com(bool);
    impl Com {
        fn new() -> Self {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            Com(hr.is_ok()) // S_OK / S_FALSE: our count went up (RPC_E_CHANGED_MODE: someone else's apartment)
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn known_folder(id: &GUID) -> Option<PathBuf> {
        unsafe {
            // Not verified: a desktop redirected to OneDrive that is gone must not stop an install or a removal.
            let p = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).ok()?;
            let out = p.to_string().ok().map(PathBuf::from);
            CoTaskMemFree(Some(p.0 as *const _));
            out
        }
    }

    /// (Start menu Programs, Desktop): known folders, so a desktop moved to OneDrive is found too. One that cannot
    /// be resolved is an empty path: its shortcut is skipped.
    pub fn shell_folders() -> (PathBuf, PathBuf) {
        (known_folder(&FOLDERID_Programs).unwrap_or_default(), known_folder(&FOLDERID_Desktop).unwrap_or_default())
    }

    /// PROPVARIANT holding a VT_LPWSTR (the layout PROPVARIANT has for it: vt, three reserved words, the pointer).
    #[repr(C)]
    struct LpwstrVariant {
        vt: u16,
        r1: u16,
        r2: u16,
        r3: u16,
        text: *const u16,
        pad: usize,
    }

    pub fn make_shortcut(lnk: &Path, target: &Path, app_id: &str) -> Result<(), String> {
        make_shortcut_with(lnk, target, app_id, "")
    }

    pub fn make_shortcut_with(lnk: &Path, target: &Path, app_id: &str, arguments: &str) -> Result<(), String> {
        let _com = Com::new();
        let err = |e: windows::core::Error| e.message();
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(err)?;
            let t = wide_path(target);
            link.SetPath(PCWSTR(t.as_ptr())).map_err(err)?;
            if !arguments.is_empty() {
                let a = wide(arguments);
                link.SetArguments(PCWSTR(a.as_ptr())).map_err(err)?;
            }
            if let Some(dir) = target.parent() {
                let d = wide_path(dir);
                link.SetWorkingDirectory(PCWSTR(d.as_ptr())).map_err(err)?;
            }
            let desc = wide(crate::app().shown());
            link.SetDescription(PCWSTR(desc.as_ptr())).map_err(err)?;
            link.SetIconLocation(PCWSTR(t.as_ptr()), 0).map_err(err)?;
            if !app_id.is_empty() {
                let store: IPropertyStore = link.cast().map_err(err)?;
                let key = PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 };
                let id = wide(app_id);
                let value = LpwstrVariant { vt: 31, r1: 0, r2: 0, r3: 0, text: id.as_ptr(), pad: 0 };
                store.SetValue(&key, &value as *const LpwstrVariant as *const PROPVARIANT).map_err(err)?;
                store.Commit().map_err(err)?;
            }
            if let Some(dir) = lnk.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            let file: IPersistFile = link.cast().map_err(err)?;
            let l = wide_path(lnk);
            file.Save(PCWSTR(l.as_ptr()), true).map_err(err)?;
        }
        Ok(())
    }

    pub fn shortcut_target(lnk: &Path) -> String {
        let _com = Com::new();
        unsafe {
            let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else {
                return String::new();
            };
            let Ok(file) = link.cast::<IPersistFile>() else { return String::new() };
            let l = wide_path(lnk);
            if file.Load(PCWSTR(l.as_ptr()), STGM(0)).is_err() {
                return String::new();
            }
            let mut buf = vec![0u16; 1024];
            if link.GetPath(&mut buf, std::ptr::null_mut(), 4 /* SLGP_RAWPATH */).is_err() {
                return String::new();
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..len])
        }
    }

    pub fn processes_in(folders: &[PathBuf]) -> Vec<u32> {
        let roots: Vec<String> =
            folders.iter().map(|f| format!("{}\\", super::norm(&f.to_string_lossy()).trim_end_matches('\\'))).collect();
        let mut pids = vec![0u32; 4096];
        let mut used = 0u32;
        if unsafe { K32EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut used) } == 0 {
            return Vec::new();
        }
        let me = std::process::id();
        pids[..(used as usize / 4)]
            .iter()
            .copied()
            .filter(|&pid| pid != 0 && pid != me)
            .filter(|&pid| {
                exe_path(pid).is_some_and(|image| {
                    let image = super::norm(&image);
                    roots.iter().any(|r| image.starts_with(r))
                })
            })
            .collect()
    }

    /// Deletes the folders once this process has exited (a hidden cmd that tries every second for up to 40 s).
    pub fn delete_after_exit(folders: &[PathBuf]) {
        use std::os::windows::process::CommandExt;
        // cmd would expand %...% inside a path: such a folder is left in place.
        let names: Vec<String> =
            folders.iter().map(|f| f.display().to_string().replace('"', "")).filter(|n| !n.contains('%')).collect();
        if names.is_empty() {
            return;
        }
        let steps: Vec<String> = names.iter().map(|n| format!("(if exist \"{n}\" rd /s /q \"{n}\" 2>nul)")).collect();
        let gone: Vec<String> = names.iter().map(|n| format!("if not exist \"{n}\"")).collect();
        let line = format!(
            "/d /s /c \"for /l %i in (1,1,40) do @(ping -n 2 127.0.0.1 >nul & {} & {} exit)\"",
            steps.join(" & "),
            gone.join(" ")
        );
        let system_root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
        let _ = std::process::Command::new(system_root.join("System32").join("cmd.exe"))
            .raw_arg(line)
            .current_dir(&system_root)
            .creation_flags(0x0800_0000 | 0x0000_0200) // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    fn open(subkey: &str, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
        let sub = wide(subkey);
        let mut key = HKEY::default();
        let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()), None, access, &mut key) };
        (rc == ERROR_SUCCESS).then_some(key)
    }

    /// Every value of a key: (name, type, data).
    fn values(subkey: &str) -> Vec<(String, u32, Vec<u8>)> {
        let Some(key) = open(subkey, KEY_QUERY_VALUE) else { return Vec::new() };
        let mut out = Vec::new();
        for i in 0.. {
            let mut name = vec![0u16; 16_384];
            let mut name_len = name.len() as u32;
            let mut kind = 0u32;
            let mut data = vec![0u8; 65_536];
            let mut data_len = data.len() as u32;
            let rc = unsafe {
                RegEnumValueW(
                    key,
                    i,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
            if rc != ERROR_SUCCESS {
                break;
            }
            data.truncate(data_len as usize);
            out.push((String::from_utf16_lossy(&name[..name_len as usize]), kind, data));
        }
        unsafe {
            let _ = RegCloseKey(key);
        }
        out
    }

    fn text_of(data: &[u8]) -> String {
        let units: Vec<u16> = data.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let len = units.iter().position(|&c| c == 0).unwrap_or(units.len());
        String::from_utf16_lossy(&units[..len])
    }

    pub struct WinSystem;

    impl System for WinSystem {
        fn leave(&mut self, install_dir: &Path) {
            (crate::app().removed)(install_dir);
        }

        fn read_uninstall(&self) -> Option<Entry> {
            open(&uninstall_key(), KEY_QUERY_VALUE).map(|k| unsafe {
                let _ = RegCloseKey(k);
            })?;
            let mut e = Entry::new();
            for (name, kind, data) in values(&uninstall_key()) {
                if kind == REG_DWORD.0 && data.len() >= 4 {
                    e.insert(name, RegVal::Dword(u32::from_le_bytes([data[0], data[1], data[2], data[3]])));
                } else if kind == REG_SZ.0 {
                    e.insert(name, RegVal::Text(text_of(&data)));
                }
            }
            Some(e)
        }

        fn write_uninstall(&mut self, values: &Entry) -> Result<(), String> {
            let sub = wide(&uninstall_key());
            let mut key = HKEY::default();
            let rc = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(sub.as_ptr()),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut key,
                    None,
                )
            };
            if rc != ERROR_SUCCESS {
                return Err(format!("registry ({})", rc.0));
            }
            let mut result = Ok(());
            for (name, value) in values {
                let n = wide(name);
                let (kind, bytes): (REG_VALUE_TYPE, Vec<u8>) = match value {
                    RegVal::Dword(v) => (REG_DWORD, v.to_le_bytes().to_vec()),
                    RegVal::Text(t) => (REG_SZ, wide(t).iter().flat_map(|u| u.to_le_bytes()).collect()),
                };
                let rc = unsafe { RegSetValueExW(key, PCWSTR(n.as_ptr()), None, kind, Some(&bytes)) };
                if rc != ERROR_SUCCESS {
                    result = Err(format!("registry ({})", rc.0));
                }
            }
            unsafe {
                let _ = RegCloseKey(key);
            }
            result
        }

        fn delete_uninstall(&mut self) {
            let sub = wide(&uninstall_key());
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()));
                let _ = windows::Win32::System::Registry::RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()));
            }
        }

        fn delete_uninstall_value(&mut self, name: &str) {
            if let Some(key) = open(&uninstall_key(), KEY_SET_VALUE) {
                let n = wide(name);
                unsafe {
                    let _ = RegDeleteValueW(key, PCWSTR(n.as_ptr()));
                    let _ = RegCloseKey(key);
                }
            }
        }

        fn run_values(&self) -> Vec<(String, String)> {
            values(RUN_KEY)
                .into_iter()
                .filter(|(_, kind, _)| *kind == REG_SZ.0 || *kind == 2 /* REG_EXPAND_SZ */)
                .map(|(name, _, data)| (name, text_of(&data)))
                .collect()
        }

        fn delete_run(&mut self, name: &str) {
            if let Some(key) = open(RUN_KEY, KEY_SET_VALUE) {
                let n = wide(name);
                unsafe {
                    let _ = RegDeleteValueW(key, PCWSTR(n.as_ptr()));
                    let _ = RegCloseKey(key);
                }
            }
        }

        fn running(&self, folders: &[PathBuf]) -> Vec<u32> {
            processes_in(folders)
        }

        fn launch(&mut self, exe: &Path, args: &[String]) -> Result<(), String> {
            use std::os::windows::process::CommandExt;
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY); // the user double-clicked: the window may come to front
            }
            std::process::Command::new(exe)
                .args(args)
                .current_dir(exe.parent().unwrap_or(Path::new(".")))
                .creation_flags(0x0000_0008 | 0x0000_0200) // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
                .spawn()
                .map(|_| ())
                .map_err(|e| e.to_string())
        }

        fn delete_later(&mut self, folders: &[PathBuf]) {
            delete_after_exit(folders);
        }

        fn make_shortcut(&mut self, lnk: &Path, target: &Path, app_id: &str) -> Result<(), String> {
            make_shortcut(lnk, target, app_id)
        }

        fn shortcut_target(&self, lnk: &Path) -> String {
            shortcut_target(lnk)
        }
    }

    /// Plain Windows message boxes: this runs before the app (and its own windows) exist.
    pub struct BoxUi;

    impl Ui for BoxUi {
        fn ask(&mut self, text: &str, kind: Ask) -> bool {
            let (t, title) = (wide(text), wide(crate::app().shown()));
            let style = match kind {
                Ask::Retry => MB_RETRYCANCEL | MB_ICONWARNING,
                Ask::Confirm => MB_YESNO | MB_ICONQUESTION,
            };
            let r = unsafe { MessageBoxW(None, PCWSTR(t.as_ptr()), PCWSTR(title.as_ptr()), style | MB_SETFOREGROUND) };
            r == if kind == Ask::Retry { IDRETRY } else { IDYES }
        }

        fn tell(&mut self, text: &str) {
            let (t, title) = (wide(text), wide(crate::app().shown()));
            unsafe {
                MessageBoxW(None, PCWSTR(t.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND);
            }
        }
    }
}

#[cfg(not(windows))]
pub mod win {
    use std::path::{Path, PathBuf};
    pub fn processes_in(_f: &[PathBuf]) -> Vec<u32> {
        Vec::new()
    }
    pub fn delete_after_exit(_f: &[PathBuf]) {}
    pub fn make_shortcut(_l: &Path, _t: &Path, _id: &str) -> Result<(), String> {
        Err("Windows only".into())
    }
    pub fn shortcut_target(_l: &Path) -> String {
        String::new()
    }
    pub fn shell_folders() -> (PathBuf, PathBuf) {
        (PathBuf::new(), PathBuf::new())
    }
    pub struct WinSystem;
    impl super::System for WinSystem {
        fn read_uninstall(&self) -> Option<super::Entry> {
            None
        }
        fn write_uninstall(&mut self, _v: &super::Entry) -> Result<(), String> {
            Ok(())
        }
        fn delete_uninstall(&mut self) {}
        fn delete_uninstall_value(&mut self, _n: &str) {}
        fn run_values(&self) -> Vec<(String, String)> {
            Vec::new()
        }
        fn delete_run(&mut self, _n: &str) {}
        fn running(&self, _f: &[PathBuf]) -> Vec<u32> {
            Vec::new()
        }
        fn launch(&mut self, _e: &Path, _a: &[String]) -> Result<(), String> {
            Ok(())
        }
        fn delete_later(&mut self, _f: &[PathBuf]) {}
        fn make_shortcut(&mut self, _l: &Path, _t: &Path, _id: &str) -> Result<(), String> {
            Ok(())
        }
        fn shortcut_target(&self, _l: &Path) -> String {
            String::new()
        }
    }
    pub struct BoxUi;
    impl super::Ui for BoxUi {
        fn ask(&mut self, _t: &str, _k: super::Ask) -> bool {
            false
        }
        fn tell(&mut self, _t: &str) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Fake {
        entry: Option<Entry>,
        run: Vec<(String, String)>,
        launched: Vec<(PathBuf, Vec<String>)>,
        deleted: Vec<Vec<PathBuf>>,
        busy_rounds: RefCell<u32>,
        fail_shortcuts: bool,
    }

    impl System for Fake {
        fn read_uninstall(&self) -> Option<Entry> {
            self.entry.clone()
        }
        fn write_uninstall(&mut self, values: &Entry) -> Result<(), String> {
            self.entry.get_or_insert_with(Entry::new).extend(values.clone());
            Ok(())
        }
        fn delete_uninstall(&mut self) {
            self.entry = None;
        }
        fn delete_uninstall_value(&mut self, name: &str) {
            if let Some(e) = self.entry.as_mut() {
                e.remove(name);
            }
        }
        fn run_values(&self) -> Vec<(String, String)> {
            self.run.clone()
        }
        fn delete_run(&mut self, name: &str) {
            self.run.retain(|(n, _)| n != name);
        }
        fn running(&self, _folders: &[PathBuf]) -> Vec<u32> {
            let mut b = self.busy_rounds.borrow_mut();
            if *b > 0 {
                *b -= 1;
                vec![1234]
            } else {
                Vec::new()
            }
        }
        fn launch(&mut self, exe: &Path, args: &[String]) -> Result<(), String> {
            self.launched.push((exe.into(), args.to_vec()));
            Ok(())
        }
        fn delete_later(&mut self, folders: &[PathBuf]) {
            self.deleted.push(folders.to_vec());
        }
        fn make_shortcut(&mut self, lnk: &Path, target: &Path, app_id: &str) -> Result<(), String> {
            if self.fail_shortcuts {
                return Err("E_FAIL".into());
            }
            win::make_shortcut(lnk, target, app_id)
        }
        fn shortcut_target(&self, lnk: &Path) -> String {
            win::shortcut_target(lnk)
        }
    }

    #[derive(Default)]
    struct Answers {
        answers: Vec<bool>,
        asked: Vec<(String, Ask)>,
        told: Vec<String>,
    }

    impl Ui for Answers {
        fn ask(&mut self, text: &str, kind: Ask) -> bool {
            self.asked.push((text.into(), kind));
            if self.answers.is_empty() { true } else { self.answers.remove(0) }
        }
        fn tell(&mut self, text: &str) {
            self.told.push(text.into());
        }
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sampleapp-tektik-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A real PE (a shortcut can only point at a valid program) plus bytes that tell the versions apart.
    fn fake_exe(path: &Path, tag: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
        let mut bytes = std::fs::read(root.join("System32").join("PING.EXE")).unwrap();
        bytes.extend_from_slice(tag);
        std::fs::write(path, bytes).unwrap();
    }

    fn setup(dir: &Path) -> Setup {
        let download = dir.join("Downloads").join("SampleApp-Katılımsız (1).exe");
        fake_exe(&download, b"new");
        for d in ["Start", "Desktop"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        Setup {
            version: "1.0.21".into(),
            exe: download,
            app_id: crate::app().shortcut_id.into(),
            install_dir: dir.join("Programs").join("SampleApp"),
            start_menu: dir.join("Start"),
            desktop: dir.join("Desktop"),
            tr: true,
            title: "SampleApp".into(),
        }
    }

    fn text(e: &Option<Entry>, k: &str) -> String {
        match e.as_ref().and_then(|e| e.get(k)) {
            Some(RegVal::Text(t)) => t.clone(),
            Some(RegVal::Dword(d)) => d.to_string(),
            None => String::new(),
        }
    }

    fn version_entry(v: &str) -> Entry {
        Entry::from([("DisplayVersion".to_string(), RegVal::Text(v.into()))])
    }

    #[test]
    fn names_versions_and_paths() {
        for n in [
            "SampleApp-Katılımsız.exe",
            "SampleApp-Katılımsız (1).exe",
            "sampleapp katılımsız.exe",
            "SAMPLEAPP-KATILIMSIZ.EXE",
            "SampleApp-KATİLİMSİZ.exe",
            "SampleApp-Katilimsiz.exe",
            "SampleApp-Kat_l_ms_z.exe",
            "SampleApp-Kat.l.ms.z.exe",
            "SampleApp-TekTik.exe",
            "sampleapp tek tık.exe",
            "SampleApp-Katılımsız (2).exe",
            "SampleApp - KATILIMSIZ.exe",
            "İndirilen SampleApp-Katılımsız.exe",
            "SampleApp-KATİLİMSİZ (1).EXE",
            "SampleApp-Kat_l_ms_z (1).exe",
        ] {
            assert!(is_tektik_name(Path::new(n)), "{n}");
        }
        for n in ["SampleApp.exe", "sampleapp.exe", "Tektonik.exe", "TekTi.exe", "Katılım.exe", "Katalog-msz.exe"] {
            assert!(!is_tektik_name(Path::new(n)), "{n}");
        }
        assert!(version_tuple("1.0.10") > version_tuple("1.0.9"));
        assert_eq!(version_tuple("1.0.10"), version_tuple("1.0.10.0"));
        let d = Path::new(r"C:\Users\x\AppData\Local\Programs\SampleApp");
        assert!(inside(r#""C:\Users\x\AppData\Local\Programs\SampleApp\SampleApp.exe" --minimized"#, d));
        assert!(inside(r"c:\users\x\appdata\local\programs\sampleapp\SampleApp.exe --minimized", d));
        assert!(!inside(r#""C:\Users\x\Downloads\SampleApp.exe" --minimized"#, d));
        assert!(!inside(r#""C:\Users\x\AppData\Local\Programs\SampleApp2\SampleApp.exe""#, d));
        let t = today();
        assert_eq!(t.len(), 8);
        assert!(t.starts_with("20"), "{t}");
        // a Turkish capital İ in the profile must not shift the ".exe" cut (it panicked)
        let tr = Path::new("C:\\Users\\İbrahim\\AppData\\Local\\Programs\\SampleApp");
        assert!(inside("C:\\Users\\İbrahim\\AppData\\Local\\Programs\\SampleApp\\SampleApp.exe", tr));
        assert!(inside("C:\\Users\\İİbrahim\\x.EXE --y", Path::new("C:\\Users\\İİbrahim")));
    }

    #[test]
    fn the_messages_speak_both_languages() {
        let dir = temp("lang");
        let en = Setup { tr: false, ..setup(&dir) };
        assert_eq!(en.text("confirm_remove"), "Remove SampleApp from this computer?\nYour settings are kept.");
        assert!(setup(&dir).text("busy_install").starts_with("SampleApp şu an açık."));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_copies_makes_shortcuts_registers_and_opens_the_installed_copy() {
        let dir = temp("install");
        let s = setup(&dir);
        let (mut sys, mut ui) = (Fake::default(), Answers::default());
        assert!(install(&s, &mut sys, &mut ui, &["--x".into()]));
        let target = s.installed_exe();
        assert_eq!(std::fs::read(&target).unwrap(), std::fs::read(&s.exe).unwrap());
        assert!(!dir.join("Programs").join("SampleApp").join("SampleApp.exe.yeni").exists());
        for lnk in s.shortcuts() {
            assert!(lnk.is_file(), "{}", lnk.display());
            assert!(same(Path::new(&win::shortcut_target(&lnk)), &target));
            // no explicit app id : the release identifier is nowhere in the file
            let raw = std::fs::read(&lnk).unwrap();
            let id: Vec<u8> = crate::app().identifier.encode_utf16().flat_map(u16::to_le_bytes).collect();
            assert!(!raw.windows(id.len()).any(|w| w == id.as_slice()), "an app id in the shortcut");
        }
        let t = target.display().to_string();
        assert_eq!(text(&sys.entry, "DisplayName"), "SampleApp");
        assert_eq!(text(&sys.entry, "DisplayVersion"), "1.0.21");
        assert_eq!(text(&sys.entry, "UninstallString"), format!("\"{t}\" --kaldir"));
        assert_eq!(text(&sys.entry, "QuietUninstallString"), format!("\"{t}\" --kaldir --sessiz"));
        assert_eq!(text(&sys.entry, "DisplayIcon"), format!("{t},0"));
        assert_eq!(text(&sys.entry, "NoModify"), "1");
        assert_eq!(sys.launched, vec![(target, vec!["--x".to_string()])]);
        assert!(ui.asked.is_empty(), "unattended: no question");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn newer_installed_kept_older_replaced_busy_asks_failures_fall_back() {
        let dir = temp("cases");
        let s = setup(&dir);
        // a newer installed version stays and opens
        fake_exe(&s.installed_exe(), b"newer");
        let mut sys = Fake::default();
        sys.write_uninstall(&version_entry("1.0.22")).unwrap();
        install(&s, &mut sys, &mut Answers::default(), &[]);
        assert!(std::fs::read(s.installed_exe()).unwrap().ends_with(b"newer"));
        assert_eq!(sys.launched.len(), 1);
        // an older one is replaced
        let mut sys = Fake::default();
        sys.write_uninstall(&version_entry("1.0.20")).unwrap();
        install(&s, &mut sys, &mut Answers::default(), &[]);
        assert!(std::fs::read(s.installed_exe()).unwrap().ends_with(b"new"));
        assert_eq!(text(&sys.entry, "DisplayVersion"), "1.0.21");
        // a running installed copy: asks until it is closed
        fake_exe(&s.installed_exe(), b"old"); // an older copy in place (the same file would just open)
        let mut sys = Fake { busy_rounds: RefCell::new(2), ..Default::default() };
        let mut ui = Answers { answers: vec![true, true], ..Default::default() };
        install(&s, &mut sys, &mut ui, &[]);
        assert_eq!(ui.asked.len(), 2);
        assert_eq!(ui.asked[0].1, Ask::Retry);
        assert!(ui.asked[0].0.contains("şu an açık"));
        // ... and Cancel changes nothing
        fake_exe(&s.installed_exe(), b"old"); // an older copy in place (the same file would just open)
        let mut sys = Fake { busy_rounds: RefCell::new(9), ..Default::default() };
        let mut ui = Answers { answers: vec![false], ..Default::default() };
        assert!(install(&s, &mut sys, &mut ui, &[]));
        assert!(sys.launched.is_empty() && sys.entry.is_none());
        // shortcuts that fail do not undo the installation
        fake_exe(&s.installed_exe(), b"old"); // an older copy in place (the same file would just open)
        let mut sys = Fake { fail_shortcuts: true, ..Default::default() };
        assert!(install(&s, &mut sys, &mut Answers::default(), &[]));
        assert!(sys.entry.is_some() && sys.launched.len() == 1);
        // a copy that fails tells, and the program opens as the portable app
        let missing = Setup { exe: dir.join("gone.exe"), ..setup(&dir) };
        let mut ui = Answers::default();
        assert!(!install(&missing, &mut Fake::default(), &mut ui, &[]));
        assert!(ui.told[0].contains("kurulamadı"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_exe_just_opens_missing_desktop_skipped_failed_launch_falls_back() {
        let dir = temp("same");
        let s = setup(&dir);
        std::fs::create_dir_all(&s.install_dir).unwrap();
        std::fs::copy(&s.exe, s.installed_exe()).unwrap();
        let mut sys = Fake { busy_rounds: RefCell::new(5), ..Default::default() };
        let mut ui = Answers { answers: vec![false], ..Default::default() };
        assert!(install(&s, &mut sys, &mut ui, &[]));
        assert!(ui.asked.is_empty(), "no 'close it' question for the very same file");
        assert_eq!(sys.launched.len(), 1);
        // a gone desktop folder is not recreated
        std::fs::remove_dir_all(&s.desktop).unwrap();
        std::fs::remove_file(s.installed_exe()).unwrap();
        let mut sys = Fake::default();
        assert!(install(&s, &mut sys, &mut Answers::default(), &[]));
        assert!(s.shortcuts()[0].is_file() && !s.desktop.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn theirs_check(e: &Entry, s: &Setup) -> bool {
        theirs(&Some(e.clone()), s)
    }

    #[test]
    fn a_command_line_gives_its_program() {
        assert_eq!(command_path(r#""C:\a b\un.exe" /S"#), PathBuf::from(r"C:\a b\un.exe"));
        assert_eq!(command_path(r"C:\a\Un.EXE /S"), PathBuf::from(r"C:\a\Un.EXE"));
        assert_eq!(command_path(r"  C:\a\x.exe  "), PathBuf::from(r"C:\a\x.exe"));
        assert_eq!(command_path(r"C:\a\x"), PathBuf::from(r"C:\a\x"));
    }

    #[test]
    fn the_setup_programs_install_is_opened_and_its_entry_never_touched() {
        let dir = temp("nsis");
        let s = setup(&dir);
        let nsis = dir.join("Local").join("SampleApp");
        fake_exe(&nsis.join("sampleapp.exe"), b"nsis");
        let q = |p: &Path| RegVal::Text(format!("\"{}\"", p.display()));
        let theirs = Entry::from([
            ("DisplayVersion".to_string(), RegVal::Text("1.0.19".into())),
            ("InstallLocation".to_string(), q(&nsis)),
            ("DisplayIcon".to_string(), q(&nsis.join("sampleapp.exe"))),
            ("UninstallString".to_string(), q(&nsis.join("uninstall.exe"))),
        ]);
        let mut sys = Fake { entry: Some(theirs.clone()), ..Default::default() };
        let mut ui = Answers::default();
        assert!(install(&s, &mut sys, &mut ui, &["--x".to_string()]));
        assert_eq!(sys.launched, vec![(nsis.join("sampleapp.exe"), vec!["--x".to_string()])]);
        assert!(!s.installed_exe().exists(), "no second copy");
        assert!(s.shortcuts().iter().all(|l| !l.exists()), "its shortcuts are not taken over");
        assert_eq!(sys.entry, Some(theirs.clone()));
        // our copy (installed earlier, then the setup program ran) neither refreshes nor deletes that entry
        std::fs::create_dir_all(&s.install_dir).unwrap();
        std::fs::copy(&s.exe, s.installed_exe()).unwrap();
        let ours = Setup { exe: s.installed_exe(), ..setup(&dir) };
        refresh(&ours, &mut sys);
        assert_eq!(sys.entry, Some(theirs.clone()));
        assert_eq!(uninstall(&ours, &mut sys, &mut Answers { answers: vec![true], ..Default::default() }, false), 0);
        assert_eq!(sys.entry, Some(theirs.clone()), "the setup program's entry stays");
        // ours-then-setup: the setup program kept our quiet uninstall command in its entry; our copy drops it
        let mut mixed = theirs.clone();
        mixed.insert(
            "QuietUninstallString".into(),
            RegVal::Text(format!("\"{}\" --kaldir --sessiz", s.installed_exe().display())),
        );
        let mut sys = Fake { entry: Some(mixed), ..Default::default() };
        refresh(&ours, &mut sys);
        assert_eq!(sys.entry, Some(theirs.clone()), "only our quiet command went");

        // still installed although its exe can't be found (an update in progress) or DisplayIcon is missing: its
        // folder and uninstaller say it is live, so nothing of it is touched and this copy runs as the portable app
        std::fs::write(nsis.join("uninstall.exe"), b"u").unwrap();
        std::fs::remove_file(nsis.join("sampleapp.exe")).unwrap();
        let mut no_icon = theirs.clone();
        no_icon.remove("DisplayIcon");
        for entry in [theirs.clone(), no_icon] {
            assert!(theirs_check(&entry, &s), "{entry:?}");
            let mut sys = Fake { entry: Some(entry.clone()), ..Default::default() };
            assert!(!install(&s, &mut sys, &mut Answers::default(), &[]));
            assert!(sys.launched.is_empty());
            assert_eq!(sys.entry, Some(entry.clone()));
            refresh(&ours, &mut sys);
            assert_eq!(sys.entry, Some(entry.clone()));
            uninstall(&ours, &mut sys, &mut Answers { answers: vec![true], ..Default::default() }, false);
            assert_eq!(sys.entry, Some(entry.clone()), "the live entry stays");
            std::fs::create_dir_all(&s.install_dir).unwrap();
            std::fs::copy(&s.exe, s.installed_exe()).unwrap();
        }
        // only the uninstaller left (the folder named differently): still live
        let mut moved = theirs.clone();
        moved.insert("InstallLocation".into(), q(&dir.join("elsewhere")));
        assert!(theirs_check(&moved, &s));

        // a stale entry (its program is gone), even with a NEWER version: replaced as a whole by a normal install
        std::fs::remove_dir_all(&nsis).unwrap();
        let _ = std::fs::remove_dir_all(&s.install_dir);
        let mut stale = theirs.clone();
        stale.insert("DisplayVersion".into(), RegVal::Text("9.9.9".into()));
        stale.insert("HelpLink".into(), RegVal::Text("https://example.invalid".into()));
        let mut sys = Fake { entry: Some(stale.clone()), ..Default::default() };
        assert!(install(&s, &mut sys, &mut Answers::default(), &[]));
        assert!(s.installed_exe().is_file());
        assert!(!foreign(&sys.entry, &s));
        assert_eq!(text(&sys.entry, "DisplayVersion"), s.version);
        assert!(!sys.entry.as_ref().unwrap().contains_key("HelpLink"), "no leftovers of the stale entry");
        // ... also when our copy is already there (no copy needed)
        let mut sys = Fake { entry: Some(stale.clone()), ..Default::default() };
        assert!(install(&s, &mut sys, &mut Answers::default(), &[]));
        assert!(!foreign(&sys.entry, &s));
        // a stale foreign entry is removed by our uninstall and repaired by our refresh
        let mut sys = Fake { entry: Some(stale.clone()), ..Default::default() };
        uninstall(&ours, &mut sys, &mut Answers { answers: vec![true], ..Default::default() }, false);
        assert!(sys.entry.is_none());
        let mut sys = Fake { entry: Some(stale), ..Default::default() };
        refresh(&ours, &mut sys);
        assert!(!foreign(&sys.entry, &s));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uninstall_tells_before_the_delayed_delete() {
        struct Order(std::rc::Rc<RefCell<Vec<&'static str>>>);
        impl Ui for Order {
            fn ask(&mut self, _t: &str, _k: Ask) -> bool {
                true
            }
            fn tell(&mut self, _t: &str) {
                self.0.borrow_mut().push("tell");
            }
        }
        let dir = temp("order");
        let s = setup(&dir);
        let log = std::rc::Rc::new(RefCell::new(Vec::new()));
        let mut sys = Fake::default();
        uninstall(&s, &mut sys, &mut Order(log.clone()), false);
        assert_eq!(*log.borrow(), vec!["tell"]);
        assert_eq!(sys.deleted.len(), 1, "the delete comes after the message");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_and_uninstall() {
        let dir = temp("remove");
        let s = setup(&dir);
        let mut sys = Fake::default();
        install(&s, &mut sys, &mut Answers::default(), &[]);
        let installed = Setup { exe: s.installed_exe(), version: "1.0.22".into(), ..setup(&dir) };
        refresh(&installed, &mut sys);
        assert_eq!(text(&sys.entry, "DisplayVersion"), "1.0.22");
        assert_eq!(text(&sys.entry, "DisplayName"), "SampleApp", "the other values stay");
        let portable = Setup { exe: dir.join("SampleApp.exe"), version: "9.0".into(), ..setup(&dir) };
        refresh(&portable, &mut sys);
        assert_eq!(text(&sys.entry, "DisplayVersion"), "1.0.22", "a portable copy does not touch it");
        // removed behind its back (the setup program's uninstaller deletes the shared entry): listed again
        let kept = sys.entry.take();
        refresh(&installed, &mut sys);
        assert_eq!(text(&sys.entry, "DisplayName"), "SampleApp");
        assert_eq!(text(&sys.entry, "DisplayVersion"), "1.0.22");
        refresh(&portable, &mut sys);
        sys.entry = kept;

        // "Açılışta Başlat" of the installed copy, exactly as the apps write it
        sys.run = vec![
            ("SampleApp".into(), format!("\"{}\" --minimized", s.installed_exe().display())),
            ("Other".into(), r#""C:\Other\Other.exe""#.into()),
            ("Portable".into(), format!("\"{}\" --minimized", s.exe.display())),
        ];
        let foreign = s.desktop.join("Foreign.lnk");
        win::make_shortcut(&foreign, &s.exe, "").unwrap();
        // Cancel
        let mut ui = Answers { answers: vec![false], ..Default::default() };
        assert_eq!(uninstall(&s, &mut sys, &mut ui, false), 0);
        assert!(sys.entry.is_some() && sys.deleted.is_empty());
        assert_eq!(ui.asked[0].1, Ask::Confirm);
        // quiet while running: fails without a question
        let mut busy = Fake { busy_rounds: RefCell::new(1), ..Default::default() };
        let mut quiet = Answers::default();
        assert_eq!(uninstall(&s, &mut busy, &mut quiet, true), 1);
        assert!(quiet.asked.is_empty());
        // Retry until it is closed, then Cancel: nothing happens either
        let mut busy = Fake { busy_rounds: RefCell::new(9), ..Default::default() };
        let mut ui = Answers { answers: vec![true, true, false], ..Default::default() };
        assert_eq!(uninstall(&s, &mut busy, &mut ui, false), 0);
        assert_eq!(ui.asked.iter().map(|a| a.1).collect::<Vec<_>>(), vec![Ask::Confirm, Ask::Retry, Ask::Retry]);
        assert!(busy.deleted.is_empty());
        // Yes
        let mut ui = Answers::default();
        assert_eq!(uninstall(&s, &mut sys, &mut ui, false), 0);
        let names: Vec<&str> = sys.run.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["Other", "Portable"]);
        for lnk in s.shortcuts() {
            assert!(!lnk.exists());
        }
        assert!(foreign.is_file());
        assert!(sys.entry.is_none());
        assert_eq!(sys.deleted, vec![vec![s.install_dir.clone()]]);
        assert_eq!(ui.told, vec!["SampleApp kaldırıldı.".to_string()]);
        // a same-named shortcut of a portable copy is kept
        win::make_shortcut(&s.shortcuts()[1], &s.exe, "").unwrap();
        uninstall(&s, &mut Fake::default(), &mut Answers::default(), false);
        assert!(s.shortcuts()[1].is_file());
        // quiet: no question, no message
        let mut sys = Fake::default();
        let mut ui = Answers::default();
        assert_eq!(uninstall(&s, &mut sys, &mut ui, true), 0);
        assert!(ui.asked.is_empty() && ui.told.is_empty());
        assert_eq!(sys.deleted.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_processes_and_delete_after_exit() {
        let dir = temp("real");
        let folder = dir.join("Programs").join("SampleApp");
        let exe = folder.join("SampleApp.exe");
        fake_exe(&exe, b"");
        let mut child = std::process::Command::new(&exe)
            .args(["-n", "6", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(win::processes_in(std::slice::from_ref(&folder)).contains(&child.id()));
        assert!(win::processes_in(&[dir.join("Programs").join("DuoScree")]).is_empty(), "not a name prefix");
        let _ = child.kill();
        let _ = child.wait();
        assert!(win::processes_in(std::slice::from_ref(&folder)).is_empty());

        let odd = dir.join("Programs").join("Pulse (x) & y");
        std::fs::create_dir_all(odd.join("sub")).unwrap();
        std::fs::write(odd.join("sub").join("f"), b"x").unwrap();
        win::delete_after_exit(&[folder.clone(), odd.clone()]);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < until && (folder.exists() || odd.exists()) {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        assert!(!folder.exists() && !odd.exists());
        let (programs, desktop) = win::shell_folders();
        assert!(programs.to_string_lossy().ends_with("Start Menu\\Programs"));
        assert!(desktop.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_renamed_app_shows_its_new_name() {
        let dir = temp("renamed");
        let (old, new) = (setup(&dir), Setup { title: "Sample Slim".into(), version: "1.1.0".into(), ..setup(&dir) });
        let mut sys = Fake::default();
        install(&old, &mut sys, &mut Answers::default(), &[]);
        std::fs::remove_file(&old.shortcuts()[1]).unwrap(); // the user does not want one on the desktop
        // the installed copy updated itself and starts under its new name
        let installed = Setup { exe: old.installed_exe(), ..Setup { title: "Sample Slim".into(), version: "1.1.0".into(), ..setup(&dir) } };
        refresh(&installed, &mut sys);
        assert_eq!((text(&sys.entry, "DisplayName").as_str(), text(&sys.entry, "DisplayVersion").as_str()), ("Sample Slim", "1.1.0"));
        assert!(new.shortcuts()[0].is_file() && !old.shortcuts()[0].exists(), "the shortcut is renamed");
        assert!(!new.shortcuts()[1].exists(), "a deleted one does not come back");
        // a shortcut of the old name that starts something else is not ours
        fake_exe(&dir.join("else.exe"), b"else");
        sys.make_shortcut(&old.shortcuts()[1], &dir.join("else.exe"), "").unwrap();
        // the renamed download over an old installation, then away with it: nothing of either name stays
        install(&new, &mut sys, &mut Answers::default(), &[]);
        assert!(new.shortcuts().iter().all(|l| l.is_file()));
        uninstall(&installed, &mut sys, &mut Answers::default(), true);
        assert!(new.shortcuts().iter().all(|l| !l.exists()) && old.shortcuts()[1].is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn handle_end_to_end_under_a_test_root() {
        let dir = temp("handle");
        let root = dir.join("kok");
        let download = dir.join("SampleApp-Katılımsız.exe");
        fake_exe(&download, b"v1");
        // a plain name just carries on and touches nothing
        let plain = dir.join("SampleApp.exe");
        fake_exe(&plain, b"plain");
        assert_eq!(handle_with(&[], &plain, "1.0.21", Some(root.clone())), None);
        assert!(!root.join("Programs").exists());
        // install
        assert_eq!(handle_with(&["a".into()], &download, "1.0.21", Some(root.clone())), Some(0));
        let installed = root.join("Programs").join("SampleApp").join("SampleApp.exe");
        assert!(installed.is_file());
        assert!(root.join("Baslat").join("SampleApp.lnk").is_file());
        assert!(root.join("Masaustu").join("SampleApp.lnk").is_file());
        let ledger = load(&root.join("kayit.json"));
        assert_eq!(text(&ledger.uninstall, "DisplayVersion"), "1.0.21");
        assert_eq!(ledger.log[0][0], "launch");
        // the installed copy, updated, fixes the listed version and starts normally
        assert_eq!(handle_with(&[], &installed, "1.0.22", Some(root.clone())), None);
        assert_eq!(text(&load(&root.join("kayit.json")).uninstall, "DisplayVersion"), "1.0.22");
        // remove
        assert_eq!(handle_with(&["--kaldir".into()], &installed, "1.0.22", Some(root.clone())), Some(0));
        let ledger = load(&root.join("kayit.json"));
        assert!(ledger.uninstall.is_none());
        let kinds: Vec<String> = ledger.log.iter().map(|e| e[0].as_str().unwrap_or("").to_string()).collect();
        assert_eq!(kinds, vec!["launch", "ask", "tell"]);
        assert!(!root.join("Baslat").join("SampleApp.lnk").exists());
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < until && installed.parent().unwrap().exists() {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        assert!(!installed.parent().unwrap().exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
