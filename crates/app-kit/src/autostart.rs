//! "Açılışta Başlat": a value with the app's name under HKCU\Software\Microsoft\Windows\CurrentVersion\Run (the same
//! as 1.x: quoted exe path, `--minimized` when "Simge Durumunda Başlat" is on). A copy started with
//! `<APP>_NO_REGISTRY` set never writes it (live checks of a build on a developer PC).
use crate::lang::t;
use crate::tf;
use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    KEY_SET_VALUE, REG_SAM_FLAGS, REG_SZ,
};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

/// `"C:\path with spaces\App.exe" --minimized` (without the flag when the window should open at sign-in)
pub fn run_value(exe: &std::path::Path, minimized: bool) -> String {
    if minimized { format!("\"{}\" --minimized", exe.display()) } else { format!("\"{}\"", exe.display()) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn open(access: REG_SAM_FLAGS) -> Option<HKEY> {
    let sub = wide(RUN_KEY);
    let mut key = HKEY::default();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()), None, access, &mut key) };
    (rc == ERROR_SUCCESS).then_some(key)
}

fn read(name: &str) -> Option<String> {
    let key = open(KEY_QUERY_VALUE)?;
    let name_w = wide(name);
    let mut size = 0u32;
    let mut out = None;
    unsafe {
        if RegQueryValueExW(key, PCWSTR(name_w.as_ptr()), None, None, None, Some(&mut size)) == ERROR_SUCCESS && size >= 2 {
            let mut buf = vec![0u16; (size as usize).div_ceil(2)];
            if RegQueryValueExW(key, PCWSTR(name_w.as_ptr()), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut size)) == ERROR_SUCCESS {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                out = Some(String::from_utf16_lossy(&buf[..len]));
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}

fn write(name: &str, value: &str) -> Result<(), String> {
    let key = open(KEY_SET_VALUE).ok_or(t("kayıt defteri anahtarı açılamadı", "the registry key could not be opened"))?;
    let name_w = wide(name);
    let data = wide(value);
    let bytes = unsafe { std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2) };
    let rc = unsafe { RegSetValueExW(key, PCWSTR(name_w.as_ptr()), None, REG_SZ, Some(bytes)) };
    unsafe {
        let _ = RegCloseKey(key);
    }
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(tf!("kayıt defterine yazılamadı ({})", "could not write to the registry ({})", rc.0))
    }
}

fn delete(name: &str) -> Result<(), String> {
    let Some(key) = open(KEY_SET_VALUE) else { return Ok(()) };
    let name_w = wide(name);
    let rc = unsafe { RegDeleteValueW(key, PCWSTR(name_w.as_ptr())) };
    unsafe {
        let _ = RegCloseKey(key);
    }
    // already gone is what we wanted
    if rc == ERROR_SUCCESS || rc.0 == 2 {
        Ok(())
    } else {
        Err(tf!("kayıt defterinden silinemedi ({})", "could not delete from the registry ({})", rc.0))
    }
}

/// This copy may write to the registry (a test copy may not).
pub fn writes_allowed() -> bool {
    crate::app().env("NO_REGISTRY").is_none()
}

pub fn is_enabled() -> bool {
    current().is_some()
}

/// The value as it is now (None: off).
pub fn current() -> Option<String> {
    read(crate::app().name)
}

/// Returns what is true afterwards.
pub fn set_enabled(on: bool, minimized: bool) -> Result<bool, String> {
    if !writes_allowed() {
        return Ok(is_enabled());
    }
    if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        write(crate::app().name, &run_value(&exe, minimized))?;
    } else {
        delete(crate::app().name)?;
    }
    Ok(is_enabled())
}

/// At start: a value that points at another exe (the exe was moved, or the unattended installer put a copy in
/// Programs) is pointed at this one, keeping its `--minimized` (1.x did the same). Nothing happens while it is off.
pub fn repair() {
    let Some(value) = current() else { return };
    let Ok(exe) = std::env::current_exe() else { return };
    let wanted = run_value(&exe, value.contains("--minimized"));
    if value.trim() != wanted && writes_allowed() {
        let _ = write(crate::app().name, &wanted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // only the pure parts: tests never touch the registry
    #[test]
    fn the_value_quotes_the_exe() {
        let v = run_value(std::path::Path::new(r"C:\Program Files\SampleApp\SampleApp.exe"), true);
        assert_eq!(v, r#""C:\Program Files\SampleApp\SampleApp.exe" --minimized"#);
        let v = run_value(std::path::Path::new(r"C:\Apps\SampleApp.exe"), false);
        assert_eq!(v, r#""C:\Apps\SampleApp.exe""#);
    }
}
