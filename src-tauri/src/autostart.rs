//! "Açılışta Başlat": one value under HKCU\Software\Microsoft\Windows\CurrentVersion\Run, written by hand (quoted
//! exe path + `--minimized`), like PulseTray. A copy started with `DUOSCREEN_NO_REGISTRY` set never writes it
//! (live checks of a build on a developer PC).
use duo_core::lang::t;
use duo_core::tf;
use duo_engine::service::Autostart;
use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    KEY_SET_VALUE, REG_SAM_FLAGS, REG_SZ,
};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RELEASE_ID: &str = "com.duoscreen.app";

/// "DuoScreen" for the released app; a build with another identifier gets its own value.
pub fn value_name(identifier: &str) -> String {
    if identifier == RELEASE_ID {
        "DuoScreen".into()
    } else {
        format!("DuoScreen ({identifier})")
    }
}

/// `"C:\path with spaces\DuoScreen.exe" --minimized`
pub fn run_value(exe: &std::path::Path) -> String {
    format!("\"{}\" --minimized", exe.display())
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

pub struct RegistryAutostart {
    pub identifier: String,
}

impl Autostart for RegistryAutostart {
    fn is_enabled(&self) -> bool {
        read(&value_name(&self.identifier)).is_some()
    }

    fn set_enabled(&self, on: bool) -> Result<bool, String> {
        if std::env::var_os("DUOSCREEN_NO_REGISTRY").is_some() {
            return Ok(self.is_enabled());
        }
        let name = value_name(&self.identifier);
        if on {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            write(&name, &run_value(&exe))?;
        } else {
            delete(&name)?;
        }
        Ok(self.is_enabled())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // only the pure parts: tests never touch the registry
    #[test]
    fn names_and_value() {
        assert_eq!(value_name("com.duoscreen.app"), "DuoScreen");
        assert_eq!(value_name("com.duoscreen.test"), "DuoScreen (com.duoscreen.test)");
        let v = run_value(std::path::Path::new(r"C:\Program Files\DuoScreen\DuoScreen.exe"));
        assert_eq!(v, r#""C:\Program Files\DuoScreen\DuoScreen.exe" --minimized"#);
    }
}
