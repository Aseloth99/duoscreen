//! What this app promises to app-kit: its names and versions agree, and `run()` does things in the right order.
use std::path::Path;

use super::*;

/// The updater compares Cargo's version; the UI and the publishing script read tauri.conf.json / the exe's
/// FileVersion and package.json. If they ever disagree the same build would be "updated" to itself again and again.
#[test]
fn all_three_version_numbers_agree() {
    let conf: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let pkg: Value = serde_json::from_str(include_str!("../../package.json")).unwrap();
    assert_eq!(conf["version"].as_str(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(pkg["version"].as_str(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(conf["identifier"].as_str(), Some(IDENTIFIER));
}

/// The shortcuts carry no id because the app sets none for itself: if it ever does, they need the same one.
#[test]
fn no_explicit_app_id() {
    assert_eq!(app_kit::app().shortcut_id, "");
    let calls = [["SetCurrentProcessExplicit", "AppUserModelID"].concat(), ["set_", "app_id("].concat()];
    for source in [include_str!("lib.rs"), include_str!("shell.rs"), include_str!("tray.rs"), include_str!("main.rs")] {
        assert!(calls.iter().all(|c| !source.contains(c)));
    }
}

/// `run()` starts with the unattended install, before the update probation and the single instance (which
/// would hand a short-lived install process over to a running DuoScreen).
#[test]
fn the_install_is_the_first_thing_run_does() {
    let src = include_str!("lib.rs");
    let body = &src[src.find("pub fn run() {").expect("run()")..];
    let mut statements = body.lines().skip(1).map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("//"));
    assert_eq!(statements.next(), Some("if let Some(code) = tektik::handle() {"));
    assert_eq!(statements.next(), Some("std::process::exit(code);"));
    let at = body.find("tektik::handle()").unwrap();
    for later in [
        "start::begin()",
        "start::wait_for_previous_instance()",
        "updater::startup_guard(",
        "tauri::generate_context!()",
        "tauri_plugin_single_instance::init",
    ] {
        assert!(at < body.find(later).unwrap_or_else(|| panic!("{later} in run()")), "{later} runs first");
    }
}

/// The autostart value ("Açılışta Başlat") of the installed copy is recognised as ours.
#[test]
fn the_autostart_value_of_the_installed_copy_is_inside_the_install_folder() {
    let d = Path::new(r"C:\Users\İbrahim\AppData\Local\Programs\DuoScreen");
    let value = |p: &Path| app_kit::autostart::run_value(p, true);
    assert_eq!(value(&d.join("DuoScreen.exe")), r#""C:\Users\İbrahim\AppData\Local\Programs\DuoScreen\DuoScreen.exe" --minimized"#);
    assert!(tektik::inside(&value(&d.join("DuoScreen.exe")), d));
    assert!(!tektik::inside(&value(Path::new(r"C:\Users\İbrahim\Downloads\DuoScreen.exe")), d));
}

/// A `version.dll` or `dxgi.dll` lying beside the exe (Downloads) is not taken for Windows' own.
#[test]
fn libraries_come_from_windows_only() {
    let main = include_str!("main.rs");
    let first = main[main.find("fn main() {").expect("main()")..].lines().skip(1).map(str::trim).find(|l| !l.starts_with("//"));
    assert_eq!(first, Some("app_kit::libraries::from_windows_only();"));
    assert!(include_str!("../build.rs").contains("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800"));
}
