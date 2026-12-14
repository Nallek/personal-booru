use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MountError {
    #[error("refusing container or mount inside synced folder: {0}")]
    SyncedFolder(String),

    #[error("invalid mount point: {0}")]
    InvalidMountPoint(String),

    #[error("WinFsp initialization failed: {0}")]
    WinFspInit(String),

    #[error("WinFsp error (NTSTATUS 0x{0:08X})")]
    WinFspStatus(i32),

    #[error("vault error: {0}")]
    Vault(#[from] vault::VaultError),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, MountError>;

const SYNCED_MARKERS: &[&str] = &[
    "onedrive",
    "dropbox",
    "google drive",
    "googledrive",
    "icloud",
    "icloud drive",
    "box sync",
    "nextcloud",
    "owncloud",
    "mega",
    "syncthing",
    "pcloud",
];

fn normalize_lower(path: &Path) -> String {
    let s = path.to_string_lossy().to_lowercase().replace('/', "\\");
    s.strip_prefix("\\\\?\\").unwrap_or(&s).to_string()
}

/// Returns true if `path` lies inside a known cloud-synced folder (OneDrive, Dropbox, etc.).
pub fn is_synced_folder(path: &Path) -> bool {
    let norm = normalize_lower(path);

    // Check explicit OneDrive environment variables first
    for var in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Ok(val) = std::env::var(var) {
            if !val.trim().is_empty() {
                let vnorm = normalize_lower(Path::new(&val));
                if norm == vnorm || norm.starts_with(&format!("{vnorm}\\")) {
                    return true;
                }
            }
        }
    }

    // Check path segments against common cloud sync folders
    for seg in norm.split('\\') {
        let trimmed = seg.trim();
        for marker in SYNCED_MARKERS {
            if trimmed == *marker || trimmed.starts_with(&format!("{marker} ")) || trimmed.starts_with(&format!("{marker}-")) {
                return true;
            }
        }
    }
    false
}

/// Refuses containers located inside a cloud-synced folder.
pub fn validate_container_path(path: &Path) -> Result<()> {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if is_synced_folder(&abs) {
        return Err(MountError::SyncedFolder(abs.display().to_string()));
    }
    Ok(())
}

/// Validates that the mount point is a private directory (not a drive letter, not synced,
/// and not an indexed top-level `%USERPROFILE%` folder outside `%LOCALAPPDATA%` / `%TEMP%`).
pub fn validate_mount_point(path: &Path) -> Result<()> {
    let s = path.to_string_lossy();
    // Reject bare drive letters like `X:` or `X:\`
    let trimmed = s.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        return Err(MountError::InvalidMountPoint(
            "drive-letter mounts are forbidden; use a private directory".into(),
        ));
    }
    if is_synced_folder(path) {
        return Err(MountError::SyncedFolder(path.display().to_string()));
    }
    // Keep mount out of indexed %USERPROFILE% folders (Desktop, Documents, Pictures, etc.),
    // allowing %LOCALAPPDATA% and %TEMP% where private app mounts live.
    if let Ok(userprofile) = std::env::var("USERPROFILE") {
        let norm = normalize_lower(path);
        let up = normalize_lower(Path::new(&userprofile));
        if norm.starts_with(&format!("{up}\\")) {
            let allow_local = std::env::var("LOCALAPPDATA")
                .map(|la| {
                    let lan = normalize_lower(Path::new(&la));
                    norm.starts_with(&format!("{lan}\\"))
                })
                .unwrap_or(false);
            let allow_temp = {
                let tn = normalize_lower(&std::env::temp_dir());
                norm.starts_with(&format!("{tn}\\"))
            };
            if !allow_local && !allow_temp {
                return Err(MountError::InvalidMountPoint(
                    "mount point must stay outside indexed %USERPROFILE% folders".into(),
                ));
            }
        }
    }
    Ok(())
}
