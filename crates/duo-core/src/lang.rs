//! The language of the texts the engine itself writes for the user: error details ("Ayrıntı" under an error), the
//! decoder's name, the graphics card label. The UI translates everything else from keys (src/lib/i18n.ts); these few
//! texts are made here, so they follow the same choice: the app sets it from the "Dil / Language" setting
//! (`service.rs`, "auto" = the Windows display language). Turkish until the app says otherwise (the command-line
//! tool is Turkish).
use std::sync::atomic::{AtomicBool, Ordering};

static TURKISH: AtomicBool = AtomicBool::new(true);

pub fn set_turkish(on: bool) {
    TURKISH.store(on, Ordering::Relaxed);
}

pub fn turkish() -> bool {
    TURKISH.load(Ordering::Relaxed)
}

/// The Turkish or the English text, by the language shown now.
pub fn t(tr: &'static str, en: &'static str) -> &'static str {
    pick(turkish(), tr, en)
}

fn pick<'a>(turkish: bool, tr: &'a str, en: &'a str) -> &'a str {
    if turkish {
        tr
    } else {
        en
    }
}

/// `format!` in the language shown now: `tf!("{n} kare", "{n} frames")`, `tf!("{} yok", "no {}", what)`.
/// Both texts take the same arguments.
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

    // The flag is never flipped here: tests run in parallel and others read it.
    #[test]
    fn picks_the_language_and_formats() {
        assert_eq!(pick(true, "Kapat", "Close"), "Kapat");
        assert_eq!(pick(false, "Kapat", "Close"), "Close");
        assert_eq!(t("Kapat", "Close"), pick(turkish(), "Kapat", "Close"));
        let n = 3;
        let s = crate::tf!("{n} kare, {}", "{n} frames, {}", "x");
        assert_eq!(s, if turkish() { "3 kare, x" } else { "3 frames, x" });
    }
}
