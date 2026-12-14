use crate::error::{Result, VaultError};
use std::fs::{File, OpenOptions};
use std::path::Path;

/// Byte offset for the exclusive transaction lock (2^62), so normal reads are never blocked.
pub const TX_LOCK_OFFSET: u64 = 1u64 << 62;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    pub volume_serial: u32,
    pub index_high: u32,
    pub index_low: u32,
}

#[cfg(windows)]
pub fn open_shared(path: &Path, write: bool, create_new: bool) -> Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let mut opts = OpenOptions::new();
    opts.read(true)
        .write(write)
        .create_new(create_new)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    Ok(opts.open(path)?)
}

#[cfg(not(windows))]
pub fn open_shared(path: &Path, write: bool, create_new: bool) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(write).create_new(create_new);
    Ok(opts.open(path)?)
}

#[cfg(windows)]
pub fn file_identity(file: &File) -> Result<FileIdentity> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) };
    if ok == 0 {
        return Err(VaultError::Io(std::io::Error::last_os_error()));
    }
    Ok(FileIdentity {
        volume_serial: info.dwVolumeSerialNumber,
        index_high: info.nFileIndexHigh,
        index_low: info.nFileIndexLow,
    })
}

#[cfg(not(windows))]
pub fn file_identity(_file: &File) -> Result<FileIdentity> {
    Ok(FileIdentity {
        volume_serial: 0,
        index_high: 0,
        index_low: 0,
    })
}

pub struct TxLockGuard {
    file: File,
}

#[cfg(windows)]
pub fn lock_tx_exclusive(file: &File) -> Result<TxLockGuard> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{LockFileEx, LOCKFILE_EXCLUSIVE_LOCK};
    use windows_sys::Win32::System::IO::OVERLAPPED;

    let dup = file.try_clone()?;
    let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
    ov.Anonymous.Anonymous.Offset = (TX_LOCK_OFFSET & 0xFFFF_FFFF) as u32;
    ov.Anonymous.Anonymous.OffsetHigh = (TX_LOCK_OFFSET >> 32) as u32;

    let ok = unsafe {
        LockFileEx(
            dup.as_raw_handle() as _,
            LOCKFILE_EXCLUSIVE_LOCK,
            0,
            1,
            0,
            &mut ov,
        )
    };
    if ok == 0 {
        return Err(VaultError::Io(std::io::Error::last_os_error()));
    }
    Ok(TxLockGuard { file: dup })
}

#[cfg(windows)]
impl Drop for TxLockGuard {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
        use windows_sys::Win32::System::IO::OVERLAPPED;

        let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
        ov.Anonymous.Anonymous.Offset = (TX_LOCK_OFFSET & 0xFFFF_FFFF) as u32;
        ov.Anonymous.Anonymous.OffsetHigh = (TX_LOCK_OFFSET >> 32) as u32;
        unsafe {
            let _ = UnlockFileEx(self.file.as_raw_handle() as _, 0, 1, 0, &mut ov);
        }
    }
}

#[cfg(not(windows))]
pub fn lock_tx_exclusive(file: &File) -> Result<TxLockGuard> {
    Ok(TxLockGuard {
        file: file.try_clone()?,
    })
}

#[cfg(windows)]
pub fn replace_file(src: &Path, dst: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, SetFileInformationByHandle, DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    // First try NTFS POSIX rename via SetFileInformationByHandle(FileRenameInfoEx = 22)
    // with FILE_RENAME_FLAG_REPLACE_IF_EXISTS (0x1) | FILE_RENAME_FLAG_POSIX_SEMANTICS (0x2).
    // This atomically replaces `dst` even while other handles hold it open with FILE_SHARE_DELETE,
    // while still failing cleanly if an external handle lacks FILE_SHARE_DELETE.
    if let Ok(src_file) = OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(src)
    {
        let dst_abs = std::fs::canonicalize(dst).unwrap_or_else(|_| dst.to_path_buf());
        let dst_w: Vec<u16> = dst_abs.as_os_str().encode_wide().collect();
        let name_byte_len = (dst_w.len() * 2) as u32;
        // Layout on x64: Flags(4) + pad(4) + RootDirectory(8) + FileNameLength(4) + FileName(name_byte_len) + NUL(2)
        // Layout on x86: Flags(4) + RootDirectory(4) + FileNameLength(4) + FileName(name_byte_len) + NUL(2)
        let header_size = std::mem::size_of::<u32>()
            + (std::mem::align_of::<usize>() - std::mem::size_of::<u32>())
            + std::mem::size_of::<usize>()
            + std::mem::size_of::<u32>();
        let total_size = header_size + (dst_w.len() + 1) * 2;
        let mut buf = vec![0u8; total_size];
        let flags: u32 = 0x0000_0001 | 0x0000_0002; // REPLACE_IF_EXISTS | POSIX_SEMANTICS
        buf[0..4].copy_from_slice(&flags.to_le_bytes());
        let len_off = header_size - 4;
        buf[len_off..len_off + 4].copy_from_slice(&name_byte_len.to_le_bytes());
        for (i, ch) in dst_w.iter().enumerate() {
            let off = header_size + i * 2;
            buf[off..off + 2].copy_from_slice(&ch.to_le_bytes());
        }
        const FILE_RENAME_INFO_EX: i32 = 22;
        let ok = unsafe {
            SetFileInformationByHandle(
                src_file.as_raw_handle() as _,
                FILE_RENAME_INFO_EX,
                buf.as_ptr() as _,
                buf.len() as u32,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        // If sharing/access violation (e.g. external handle without FILE_SHARE_DELETE), refuse cleanly
        if matches!(err.raw_os_error(), Some(5) | Some(32) | Some(33)) {
            return Err(VaultError::Io(err));
        }
    }

    let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
    let ok = unsafe {
        MoveFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        return Err(VaultError::Io(std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn replace_file(src: &Path, dst: &Path) -> Result<()> {
    std::fs::rename(src, dst)?;
    Ok(())
}
