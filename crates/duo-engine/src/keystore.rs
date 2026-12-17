//! The identity key on disk: `identity.key` in the app folder, encrypted with Windows DPAPI for the current user
//! (another user of the PC, or a copy of the file on another PC, cannot use it).
use std::path::Path;

use anyhow::{anyhow, Result};
use duo_core::config::write_atomic;
use duo_core::crypto::Identity;
use windows::core::w;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};

const MAGIC: &[u8] = b"DSKEY-DPAPI1\n";

fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as *mut u8 }
}

unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
    let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
    v
}

pub fn protect(plain: &[u8]) -> Result<Vec<u8>> {
    unsafe {
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(&blob(plain), w!("DuoScreen identity"), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            .map_err(|e| anyhow!("anahtar korunamadı: {}", e.message()))?;
        Ok(take(out))
    }
}

pub fn unprotect(sealed: &[u8]) -> Result<Vec<u8>> {
    unsafe {
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(&blob(sealed), None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            .map_err(|e| anyhow!("anahtar açılamadı (başka kullanıcının ya da başka bilgisayarın dosyası?): {}", e.message()))?;
        Ok(take(out))
    }
}

/// Loads this install's identity, or creates one on the first start. A file that cannot be read any more (copied
/// from another PC) is kept as `.bad` and a new identity is made: the other side then needs a new pairing.
pub fn load_or_create(dir: &Path) -> Result<(Identity, bool)> {
    let path = dir.join("identity.key");
    if let Ok(bytes) = std::fs::read(&path) {
        let pk = if let Some(rest) = bytes.strip_prefix(MAGIC) { unprotect(rest) } else { Ok(bytes.clone()) };
        match pk.and_then(|pk| Identity::from_pkcs8(&pk).map_err(|e| anyhow!("{e}"))) {
            Ok(id) => return Ok((id, false)),
            Err(_) => {
                let _ = std::fs::rename(&path, path.with_extension("key.bad"));
            }
        }
    }
    let id = Identity::generate().map_err(|e| anyhow!("{e}"))?;
    let mut file = MAGIC.to_vec();
    file.extend_from_slice(&protect(id.pkcs8())?);
    write_atomic(&path, &file)?;
    Ok((id, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip_and_persistence() {
        let s = protect(b"secret key bytes").unwrap();
        assert_ne!(&s[..], b"secret key bytes");
        assert_eq!(unprotect(&s).unwrap(), b"secret key bytes");
        assert!(unprotect(b"garbage").is_err());

        let dir = std::env::temp_dir().join(format!("duoscreen-ks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, created) = load_or_create(&dir).unwrap();
        assert!(created);
        let (b, created) = load_or_create(&dir).unwrap();
        assert!(!created);
        assert_eq!(a.public(), b.public(), "same identity after a restart");
        let raw = std::fs::read(dir.join("identity.key")).unwrap();
        assert!(raw.starts_with(MAGIC));
        // the private key is not in the file in the clear
        assert!(!raw.windows(16).any(|w| a.pkcs8().windows(16).any(|p| p == w)));
        // a broken file gives a new identity and is kept aside
        std::fs::write(dir.join("identity.key"), [MAGIC, b"broken"].concat()).unwrap();
        let (c, created) = load_or_create(&dir).unwrap();
        assert!(created);
        assert_ne!(c.public(), a.public());
        assert!(dir.join("identity.key.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
