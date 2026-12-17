//! "Tanı Dosyası Oluştur": one zip with what is needed to understand a problem on the other side of the world: the
//! logs, the settings, the state the UI shows (session, link numbers with their last minute, monitors, codecs,
//! networks). No secrets: never `identity.key` (the private key) and never `trusted.json` (the paired devices' keys).
//! The zip is written by hand (stored, no compression: a few hundred KB of text), so no extra crate is needed.
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The most of one log that goes into the zip (its end: the newest lines).
const MAX_LOG: usize = 2 * 1024 * 1024;

/// Files of the app's folder that are taken (the rest, above all `identity.key` and `trusted.json`, never is).
pub const TAKEN: [&str; 5] = ["settings.json", "duoscreen.log", "crash.log", "update_declined.txt", crate::history::FILE];

/// Writes the zip into `out_dir` and returns its path. `state` is the UI's AppState (already free of secrets).
pub fn export(app_dir: &Path, out_dir: &Path, state: &serde_json::Value, stamp: &str) -> Result<PathBuf> {
    let mut files: Vec<(String, Vec<u8>)> = vec![];
    files.push(("state.json".into(), serde_json::to_vec_pretty(state)?));
    files.push(("info.txt".into(), info_text(state).into_bytes()));
    for name in TAKEN {
        if let Ok(bytes) = std::fs::read(app_dir.join(name)) {
            let start = bytes.len().saturating_sub(MAX_LOG);
            files.push((name.to_string(), bytes[start..].to_vec()));
        }
    }
    std::fs::create_dir_all(out_dir).ok();
    let path = out_dir.join(format!("DuoScreen-tani-{stamp}.zip"));
    let tmp = path.with_extension("zip.part");
    {
        let mut f = std::fs::File::create(&tmp).with_context(|| format!("{}", tmp.display()))?;
        f.write_all(&zip(&files, dos_time_now()))?;
        f.sync_all().ok();
    }
    std::fs::rename(&tmp, &path).with_context(|| format!("{}", path.display()))?;
    Ok(path)
}

/// The state as it goes into the zip: a "Kodla Bağlan" code shown right now is left out (it would let whoever gets
/// the file find this PC while the code lives).
pub fn without_secrets(mut state: serde_json::Value) -> serde_json::Value {
    if let Some(c) = state.pointer_mut("/code/code") {
        *c = serde_json::Value::String(String::new());
    }
    state
}

fn info_text(state: &serde_json::Value) -> String {
    let g = |p: &str| state.pointer(p).map(|v| v.to_string()).unwrap_or_default();
    format!(
        "DuoScreen {}\nrole {}\nphase {}\npath {}\ncode stage {} hint {} {}\nerror {} {}\nsource {} (virtual {})\nvirtual display {}\ngpu {}\nencoders {}\ndecoders {}\nnetworks {}\n",
        g("/version"),
        g("/settings/role"),
        g("/session/phase"),
        g("/session/path"),
        g("/code/stage"),
        g("/code/hint"),
        g("/code/detail"),
        g("/session/error"),
        g("/session/errorDetail"),
        g("/session/sourceName"),
        g("/session/sourceVirtual"),
        g("/virtualDisplay"),
        g("/caps/gpu"),
        g("/caps/encoders"),
        g("/caps/decoders"),
        g("/networks"),
    )
}

/// Where the zip goes: the user's Downloads folder, else the app's folder.
pub fn downloads_dir(fallback: &Path) -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|h| PathBuf::from(h).join("Downloads"))
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| fallback.to_path_buf())
}

/// "20261211-021530" in local time.
pub fn stamp_now() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// MS-DOS date and time of now (local), as the zip format wants them.
fn dos_time_now() -> (u16, u16) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let time = (t.wHour << 11) | (t.wMinute << 5) | (t.wSecond / 2);
    let date = (t.wYear.saturating_sub(1980) << 9) | (t.wMonth << 5) | t.wDay;
    (time, date)
}

/// CRC-32 (IEEE, as zip uses it).
pub fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, e) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *e = c;
    }
    let mut c = 0xFFFF_FFFFu32;
    for b in data {
        c = table[((c ^ *b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

/// A zip of `files` (stored, UTF-8 names).
pub fn zip(files: &[(String, Vec<u8>)], (time, date): (u16, u16)) -> Vec<u8> {
    let mut out = vec![];
    let mut central = vec![];
    for (name, data) in files {
        let crc = crc32(data);
        let offset = out.len() as u32;
        let n = name.as_bytes();
        let size = data.len() as u32;
        // local file header
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend(20u16.to_le_bytes()); // version needed
        out.extend(0x0800u16.to_le_bytes()); // flags: UTF-8 names
        out.extend(0u16.to_le_bytes()); // stored
        out.extend(time.to_le_bytes());
        out.extend(date.to_le_bytes());
        out.extend(crc.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.extend(size.to_le_bytes());
        out.extend((n.len() as u16).to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend(n);
        out.extend(data);
        // central directory entry
        central.extend(0x0201_4b50u32.to_le_bytes());
        central.extend(20u16.to_le_bytes()); // made by
        central.extend(20u16.to_le_bytes()); // needed
        central.extend(0x0800u16.to_le_bytes());
        central.extend(0u16.to_le_bytes());
        central.extend(time.to_le_bytes());
        central.extend(date.to_le_bytes());
        central.extend(crc.to_le_bytes());
        central.extend(size.to_le_bytes());
        central.extend(size.to_le_bytes());
        central.extend((n.len() as u16).to_le_bytes());
        central.extend([0u8; 12]); // extra, comment, disk, internal attrs, external attrs (4)
        central.extend(offset.to_le_bytes());
        central.extend(n);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0u8; 4]); // disk numbers
    out.extend((files.len() as u16).to_le_bytes());
    out.extend((files.len() as u16).to_le_bytes());
    out.extend(cd_size.to_le_bytes());
    out.extend(cd_offset.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads a stored zip back through its central directory (names and contents, checked against the CRC).
    fn unzip(z: &[u8]) -> Vec<(String, Vec<u8>)> {
        let u16_at = |o: usize| u16::from_le_bytes([z[o], z[o + 1]]) as usize;
        let u32_at = |o: usize| u32::from_le_bytes([z[o], z[o + 1], z[o + 2], z[o + 3]]) as usize;
        let eocd = z.len() - 22;
        assert_eq!(u32_at(eocd), 0x0605_4b50);
        let (count, cd) = (u16_at(eocd + 10), u32_at(eocd + 16));
        let mut out = vec![];
        let mut o = cd;
        for _ in 0..count {
            assert_eq!(u32_at(o), 0x0201_4b50);
            let (crc, size, nlen, local) = (u32_at(o + 16), u32_at(o + 20), u16_at(o + 28), u32_at(o + 42));
            let name = String::from_utf8(z[o + 46..o + 46 + nlen].to_vec()).unwrap();
            assert_eq!(u32_at(local), 0x0403_4b50);
            let start = local + 30 + u16_at(local + 26) + u16_at(local + 28);
            let data = z[start..start + size].to_vec();
            assert_eq!(crc32(&data) as usize, crc, "{name}");
            out.push((name, data));
            o += 46 + nlen;
        }
        out
    }

    #[test]
    fn crc_of_the_check_string() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn the_zip_reads_back() {
        let files = vec![("a.txt".to_string(), b"hello".to_vec()), ("şğü.json".to_string(), vec![]), ("big.log".to_string(), vec![7u8; 70_000])];
        let back = unzip(&zip(&files, (0, 0x5A8B)));
        assert_eq!(back, files);
    }

    #[test]
    fn the_export_takes_logs_and_settings_but_never_keys() {
        let dir = std::env::temp_dir().join(format!("duoscreen-diag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), br#"{"role":"sender"}"#).unwrap();
        std::fs::write(dir.join("duoscreen.log"), "x".repeat(MAX_LOG + 10)).unwrap();
        std::fs::write(dir.join("identity.key"), b"SECRET").unwrap();
        std::fs::write(dir.join("trusted.json"), b"KEYS").unwrap();
        let state = serde_json::json!({"version": "1.1.0", "settings": {"role": "sender"}, "session": {"phase": "idle"}});
        let out = dir.join("out");
        let path = export(&dir, &out, &state, "20261211-021530").unwrap();
        assert!(path.ends_with("DuoScreen-tani-20261211-021530.zip"));
        let back = unzip(&std::fs::read(&path).unwrap());
        let names: Vec<&str> = back.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(names, ["state.json", "info.txt", "settings.json", "duoscreen.log"]);
        assert_eq!(back[3].1.len(), MAX_LOG, "only the end of a big log");
        assert!(back.iter().all(|(_, d)| !d.windows(6).any(|w| w == b"SECRET") && !d.windows(4).any(|w| w == b"KEYS")));
        assert!(String::from_utf8_lossy(&back[1].1).contains("DuoScreen \"1.1.0\""));
        assert!(!out.join("DuoScreen-tani-20261211-021530.zip.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_code_shown_now_never_goes_into_the_file() {
        let state = serde_json::json!({"session": {"path": "codeDirect"}, "code": {"active": true, "code": "482-913-275", "stage": "connected", "hint": ""}});
        let clean = without_secrets(state);
        assert_eq!(clean["code"]["code"], "");
        assert_eq!(clean["code"]["stage"], "connected", "the rest stays");
        let info = info_text(&clean);
        assert!(info.contains("path \"codeDirect\"") && !info.contains("482"), "{info}");
        // a state without a code is left alone
        assert_eq!(without_secrets(serde_json::json!({"a": 1})), serde_json::json!({"a": 1}));
    }
}
