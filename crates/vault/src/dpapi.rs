use crate::error::{Result, VaultError};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// Resolves the LockedBooru local app-data directory.
/// Tests can set `LOCKED_BOORU_DATA_DIR` or pass an explicit directory via `VaultConfig`.
pub fn default_data_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("LOCKED_BOORU_DATA_DIR") {
        if !override_dir.trim().is_empty() {
            return PathBuf::from(override_dir);
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("LockedBooru");
    }
    std::env::temp_dir().join("LockedBooru")
}

pub fn dedup_key_path(data_dir: &Path, container_id: &[u8; 16]) -> PathBuf {
    data_dir
        .join("dedup")
        .join(format!("{}.key", hex::encode(container_id)))
}

pub fn pubkey_pin_path(data_dir: &Path, container_id: &[u8; 16]) -> PathBuf {
    data_dir
        .join("dedup")
        .join(format!("{}.pin", hex::encode(container_id)))
}

pub fn addtag_key_dpapi_path(data_dir: &Path, container_id: &[u8; 16]) -> PathBuf {
    data_dir
        .join("dedup")
        .join(format!("{}.tagkey", hex::encode(container_id)))
}

#[cfg(windows)]
pub fn protect_bytes(plain: &[u8]) -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 {
        return Err(VaultError::Dpapi(format!(
            "CryptProtectData failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let out = slice.to_vec();
    unsafe {
        LocalFree(out_blob.pbData as _);
    }
    Ok(out)
}

#[cfg(windows)]
pub fn unprotect_bytes(cipher: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cipher.len() as u32,
        pbData: cipher.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 {
        return Err(VaultError::Dpapi(format!(
            "CryptUnprotectData failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let out = Zeroizing::new(slice.to_vec());
    unsafe {
        // Zeroize DPAPI buffer before LocalFree
        std::ptr::write_bytes(out_blob.pbData, 0, out_blob.cbData as usize);
        LocalFree(out_blob.pbData as _);
    }
    Ok(out)
}

#[cfg(not(windows))]
pub fn protect_bytes(_plain: &[u8]) -> Result<Vec<u8>> {
    Err(VaultError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "DPAPI key protection requires Windows",
    )))
}

#[cfg(not(windows))]
pub fn unprotect_bytes(_cipher: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    Err(VaultError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "DPAPI key protection requires Windows",
    )))
}

pub fn write_protected_file(path: &Path, plain: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let protected = protect_bytes(plain)?;
    let tmp = path.with_extension(format!(
        "{}.tmp.{}",
        path.extension().and_then(|e| e.to_str()).unwrap_or("bin"),
        std::process::id()
    ));
    std::fs::write(&tmp, &protected)?;
    #[cfg(windows)]
    {
        crate::winlock::replace_file(&tmp, path)?;
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(&tmp, path)?;
    }
    Ok(())
}

pub fn read_protected_32(path: &Path) -> Result<Option<Zeroizing<[u8; 32]>>> {
    if !path.exists() {
        return Ok(None);
    }
    let cipher = std::fs::read(path)?;
    let plain = unprotect_bytes(&cipher)?;
    if plain.len() != 32 {
        return Err(VaultError::Dpapi("expected 32-byte protected secret".into()));
    }
    let mut arr = Zeroizing::new([0u8; 32]);
    arr.copy_from_slice(&plain);
    Ok(Some(arr))
}
