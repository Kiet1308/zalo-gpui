//! Session file encrypted at rest by the OS account. The cookies inside are equivalent to a password.

use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize)]
pub struct Session {
    pub imei: String,
    pub cookies: serde_json::Value,
}

pub fn load(path: &Path) -> Result<Option<Session>> {
    let blob = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    Ok(Some(serde_json::from_slice(&dpapi(&blob, false)?)?))
}

pub fn save(path: &Path, session: &Session) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, dpapi(&serde_json::to_vec(session)?, true)?)?;
    Ok(std::fs::rename(tmp, path)?)
}

#[cfg(windows)]
fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    let flags = CRYPTPROTECT_UI_FORBIDDEN;
    // SAFETY: `input` outlives the call; on success `out` is a LocalAlloc buffer copied then freed once.
    unsafe {
        let ok = if protect {
            CryptProtectData(&input, null(), null(), null(), null(), flags, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), flags, &mut out)
        };
        if ok == 0 {
            return Err(Error::Crypto("dpapi"));
        }
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Ok(bytes)
    }
}

/// Each mobile port plugs its own keystore in here; until then nothing is written in clear.
#[cfg(not(windows))]
fn dpapi(_: &[u8], _: bool) -> Result<Vec<u8>> {
    Err(Error::Crypto("no secure storage on this platform yet"))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_is_not_plaintext() {
        let dir = std::env::temp_dir().join(format!("zalo-vault-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.bin");
        assert!(load(&path).unwrap().is_none());
        let s = Session { imei: "secret-imei".into(), cookies: serde_json::json!([1]) };
        save(&path, &s).unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.windows(11).any(|w| w == b"secret-imei"));
        assert_eq!(load(&path).unwrap().unwrap().imei, "secret-imei");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
