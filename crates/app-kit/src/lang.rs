//! The language of the few texts Rust writes itself (tray tooltip, the unattended installer's boxes, autostart
//! errors). The UI translates everything else from keys (src/lib/i18n.ts). "auto" = the Windows display language:
//! Turkish when it is Turkish, English for every other language.
use std::sync::atomic::{AtomicBool, Ordering};

static TURKISH: AtomicBool = AtomicBool::new(true);

pub fn set_turkish(on: bool) {
    TURKISH.store(on, Ordering::Relaxed);
}

pub fn turkish() -> bool {
    TURKISH.load(Ordering::Relaxed)
}

/// The Windows display language is Turkish.
pub fn windows_turkish() -> bool {
    // SAFETY: plain query.
    let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    id & 0x3FF == 0x1F
}

/// The `language` setting ("auto", "tr", "en"; anything else counts as "auto") → Turkish?
pub fn ui_turkish(setting: &str) -> bool {
    match setting.trim().to_lowercase().as_str() {
        "tr" => true,
        "en" => false,
        _ => windows_turkish(),
    }
}

/// The language setting in an app's JSON settings file (`keys` = the way to it), read only: a bad file is left for the
/// app to deal with. "" = none.
pub fn setting_in(file: &std::path::Path, keys: &[&str]) -> String {
    let read = || {
        let b = std::fs::read(file).ok()?;
        let v: serde_json::Value = serde_json::from_slice(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b)).ok()?;
        keys.iter().try_fold(&v, |v, k| v.get(k))?.as_str().map(str::to_string)
    };
    read().unwrap_or_default()
}

/// The Turkish or the English text, by the language shown now.
pub fn t(tr: &'static str, en: &'static str) -> &'static str {
    if turkish() { tr } else { en }
}

/// `format!` in the language shown now: `tf!("{} yok", "no {}", what)`. Both texts take the same arguments.
#[macro_export]
macro_rules! tf {
    ($tr:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        if $crate::lang::turkish() {
            format!($tr $(, $arg)*)
        } else {
            format!($en $(, $arg)*)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_language_setting_is_read_and_a_bad_file_stays_as_it_is() {
        let f = std::env::temp_dir().join(format!("kit_lang_{}.json", std::process::id()));
        std::fs::write(&f, br#"{"language":"en"}"#).unwrap();
        assert_eq!(setting_in(&f, &["language"]), "en");
        std::fs::write(&f, "\u{feff}{\"ui\": {\"language\": \"tr\", \"theme\": \"dark\"}}").unwrap();
        assert_eq!(setting_in(&f, &["ui", "language"]), "tr", "a BOM is fine");
        assert_eq!(setting_in(&f, &["language"]), "");
        std::fs::write(&f, b"{not json").unwrap();
        assert_eq!(setting_in(&f, &["language"]), "");
        assert_eq!(std::fs::read(&f).unwrap(), b"{not json");
        std::fs::remove_file(&f).unwrap();
        assert_eq!(setting_in(&f, &["language"]), "");
        // auto, none, anything else: the Windows display language
        assert!(ui_turkish("tr") && !ui_turkish("en"));
        assert!(ui_turkish("auto") == windows_turkish() && ui_turkish("") == windows_turkish());
    }
}
