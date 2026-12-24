//! The app's log, `<app>.log` in its folder: one line for each rare event (an update, a save that failed, a panic).
//! Never what the user typed, sent or opened.
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

use crate::updater::now_secs;

/// Largest log before it starts again (the old one is kept as `<app>.log.old`).
const MAX: u64 = 512 * 1024;
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn file(dir: &Path) -> std::path::PathBuf {
    dir.join(format!("{}.log", crate::app().name.to_lowercase()))
}

/// `<time> [<tag>] <text>`
pub fn tagged(dir: &Path, tag: &str, text: &str) {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let file = file(dir);
    if std::fs::metadata(&file).is_ok_and(|m| m.len() > MAX) {
        let _ = std::fs::rename(&file, file.with_extension("log.old"));
    }
    append(&file, tag, text);
}

fn append(file: &Path, tag: &str, text: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = writeln!(f, "{} [{tag}] {}", now_secs(), text.replace(['\r', '\n'], " "));
    }
}

/// Panics are written too; the hook that was there still runs. (Without the lock: whoever panics may hold it.)
pub fn panics_go_to(dir: &Path) {
    let file = file(dir);
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        append(&file, "panic", &format!("in {thread}: {info}"));
        before(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_each_and_a_full_log_starts_again() {
        let dir = std::env::temp_dir().join(format!("kit_log_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        tagged(&dir, "updater", "first\nstill first");
        tagged(&dir, "tray", "second");
        let text = std::fs::read_to_string(dir.join("sampleapp.log")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with("[updater] first still first") && lines[1].ends_with("[tray] second"));
        std::fs::write(dir.join("sampleapp.log"), vec![b'x'; MAX as usize + 1]).unwrap();
        tagged(&dir, "tray", "third");
        assert!(std::fs::read_to_string(dir.join("sampleapp.log")).unwrap().ends_with("[tray] third\n"));
        assert_eq!(std::fs::metadata(dir.join("sampleapp.log.old")).unwrap().len(), MAX + 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
