pub mod cache;
pub mod fs;
pub mod pathguard;

use crate::fs::{
    SharedMountState, VaultFs, COMMIT_INTERVAL, COMPACT_BACKOFF, COMPACT_CHECK_INTERVAL,
    COMPACT_IDLE_DELAY, COMPACT_MIN_DEAD_BYTES, COMPACT_OVERDUE_DELAY, DROP_MERGE_INTERVAL,
    MAX_COMPONENT_LEN, SECTORS_PER_ALLOC_UNIT, SECTOR_SIZE, SENTINEL_IDLE_BUDGET,
};
use crate::pathguard::{validate_container_path, validate_mount_point, MountError, Result};
use parking_lot::{Condvar, Mutex};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use vault::{CompactionStats, Vault};
use widestring::{u16cstr, U16CString};
use winfsp_wrs::{FileSystem, OperationGuardStrategy, Params, VolumeParams};

static WINFSP_INIT: OnceLock<std::result::Result<(), String>> = OnceLock::new();

pub fn init_winfsp() -> Result<()> {
    let res = WINFSP_INIT.get_or_init(|| winfsp_wrs::init().map_err(|e| format!("{e:?}")));
    match res {
        Ok(()) => Ok(()),
        Err(msg) => Err(MountError::WinFspInit(msg.clone())),
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MountStats {
    pub compaction: CompactionStats,
    pub total_commits: u64,
    pub total_compactions: u64,
    pub total_merged_drops: u64,
    pub cache_entries: usize,
    pub cache_bytes: usize,
    pub ram_files: usize,
}

pub struct MountedVault {
    mount_path: PathBuf,
    fs: Option<FileSystem>,
    state: Arc<Mutex<SharedMountState>>,
    stop_flag: Arc<AtomicBool>,
    stop_signal: Arc<(Mutex<bool>, Condvar)>,
    committer: Option<JoinHandle<()>>,
}

impl MountedVault {
    /// Mounts an already-unlocked `Vault` at the private directory `mount_path`.
    /// The parent directory of `mount_path` is created if needed; `mount_path` itself
    /// is removed if stale/empty because WinFsp creates the mount junction.
    pub fn mount(vault: Vault, mount_path: impl AsRef<Path>) -> Result<Self> {
        validate_container_path(vault.path())?;
        let mount_path = mount_path.as_ref().to_path_buf();
        validate_mount_point(&mount_path)?;
        init_winfsp()?;

        if let Some(parent) = mount_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Remove stale empty mount folder if left over from an earlier crash
        // (never remove an active WinFsp reparse point!)
        if let Ok(sym) = std::fs::symlink_metadata(&mount_path) {
            #[cfg(windows)]
            let is_live_reparse = {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
                (sym.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                    && std::fs::metadata(&mount_path).is_ok()
            };
            #[cfg(not(windows))]
            let is_live_reparse = false;
            if is_live_reparse {
                return Err(MountError::InvalidMountPoint(
                    "mount point is already an active mount".into(),
                ));
            }
            let _ = std::fs::remove_dir(&mount_path);
        }

        // Prune any legacy persisted `.lockedbooru/wv2` Chromium cache from older builds
        let mut vault = vault;
        let legacy_files: Vec<String> = vault
            .list_files()
            .into_iter()
            .map(|m| m.name)
            .filter(|n| fs::is_ephemeral_key(&vault::path::fold_key(n)))
            .collect();
        let mut legacy_dirs: Vec<String> = vault
            .list_dirs()
            .into_iter()
            .filter(|d| fs::is_ephemeral_key(&vault::path::fold_key(d)))
            .collect();
        if !legacy_files.is_empty() || !legacy_dirs.is_empty() {
            for f in &legacy_files {
                let _ = vault.delete_file(f);
            }
            // Remove deepest directories first
            legacy_dirs.sort_by_key(|d| std::cmp::Reverse(d.matches('/').count()));
            for d in &legacy_dirs {
                let _ = vault.rmdir(d);
            }
            let _ = vault.compact();
        }

        let state = Arc::new(Mutex::new(SharedMountState::new(vault)));
        let vfs = VaultFs::new(Arc::clone(&state)).map_err(MountError::WinFspInit)?;

        let mut vp = VolumeParams::default();
        vp.set_sector_size(SECTOR_SIZE)
            .set_sectors_per_allocation_unit(SECTORS_PER_ALLOC_UNIT)
            .set_max_component_length(MAX_COMPONENT_LEN)
            .set_volume_creation_time(winfsp_wrs::filetime_now())
            .set_volume_serial_number(0x4C42_0001)
            .set_case_sensitive_search(false)
            .set_case_preserved_names(true)
            .set_unicode_on_disk(true)
            .set_persistent_acls(false)
            .set_post_cleanup_when_modified_only(true)
            .set_flush_and_purge_on_cleanup(true)
            .set_file_info_timeout(0);
        let _ = vp.set_file_system_name(u16cstr!("LockedBooru"));

        let params = Params {
            volume_params: vp,
            guard_strategy: OperationGuardStrategy::Fine,
        };

        let mp_wide = U16CString::from_os_str(mount_path.as_os_str())
            .map_err(|_| MountError::InvalidMountPoint("NUL in mount path".into()))?;
        let fs = FileSystem::start(params, Some(&mp_wide), vfs).map_err(MountError::WinFspStatus)?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_signal = Arc::new((Mutex::new(false), Condvar::new()));
        let bg_state = Arc::clone(&state);
        let bg_stop = Arc::clone(&stop_flag);
        let bg_sig = Arc::clone(&stop_signal);
        let committer = thread::Builder::new()
            .name("lb-vault-committer".into())
            .spawn(move || committer_loop(bg_state, bg_stop, bg_sig))?;

        Ok(Self {
            mount_path,
            fs: Some(fs),
            state,
            stop_flag,
            stop_signal,
            committer: Some(committer),
        })
    }

    pub fn mount_path(&self) -> &Path {
        &self.mount_path
    }

    pub fn stats(&self) -> Option<MountStats> {
        let st = self.state.lock();
        let v = st.vault.as_ref()?;
        Some(MountStats {
            compaction: v.compaction_stats(),
            total_commits: st.total_commits,
            total_compactions: st.total_compactions,
            total_merged_drops: st.total_merged_drops,
            cache_entries: st.cache.len(),
            cache_bytes: st.cache.total_bytes(),
            ram_files: st.ram_files.len(),
        })
    }

    /// Triggers an immediate flush of dirty RAM buffers to the container.
    pub fn flush(&self) -> Result<()> {
        let mut st = self.state.lock();
        st.flush_all_dirty().map_err(MountError::WinFspStatus)?;
        Ok(())
    }

    /// Verifies `current_password` and atomically re-seals the container header with `new_password`
    /// while remaining mounted.
    pub fn change_password(
        &self,
        current_password: &[u8],
        new_password: &[u8],
    ) -> std::result::Result<(), vault::VaultError> {
        let mut st = self.state.lock();
        let _ = st.flush_all_dirty();
        let Some(v) = st.vault.as_mut() else {
            return Err(vault::VaultError::Corrupt("vault unavailable".into()));
        };
        v.verify_password(current_password)?;
        v.change_password(new_password, None)?;
        Ok(())
    }

    /// Configures or clears the decoy password & theme on the mounted real vault.
    pub fn set_decoy(
        &self,
        current_password: &[u8],
        decoy: Option<(&[u8], &str)>,
    ) -> std::result::Result<(), vault::VaultError> {
        let mut st = self.state.lock();
        let _ = st.flush_all_dirty();
        let Some(v) = st.vault.as_mut() else {
            return Err(vault::VaultError::Corrupt("vault unavailable".into()));
        };
        v.set_decoy(current_password, decoy)?;
        Ok(())
    }

    /// Streams a local file or directory directly into the mounted vault under `vault_prefix`
    /// in a single atomic transaction (constant ~2 MiB RAM, 1.00x write amplification).
    pub fn import_local_path(
        &self,
        src_path: &Path,
        vault_prefix: &str,
    ) -> std::result::Result<(usize, u64), vault::VaultError> {
        let mut st = self.state.lock();
        let _ = st.flush_all_dirty();
        let Some(v) = st.vault.as_mut() else {
            return Err(vault::VaultError::Corrupt("vault unavailable".into()));
        };
        let res = v.import_local_path_streaming(src_path, vault_prefix)?;
        st.cache.clear();
        Ok(res)
    }

    /// Streams an arbitrary batch of `(local_src, vault_rel)` pairs directly into the mounted vault
    /// in a single atomic transaction (constant ~2 MiB RAM, ~1.00x write amplification).
    /// Any source path that lives inside this WinFsp mount (e.g. `.lockedbooru/tmp/...`) is read
    /// directly from in-memory `ram_files` / `vault` so it NEVER re-enters WinFsp and deadlocks!
    pub fn import_file_list(
        &self,
        pairs: &[(PathBuf, String)],
    ) -> std::result::Result<(usize, u64), vault::VaultError> {
        let norm_mount = self
            .mount_path
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        let mount_prefix = format!("{norm_mount}/");

        // Phase 1 (microseconds under lock): copy immutable dedup_key and snapshot any in-mount RAM sources,
        // then IMMEDIATELY release `SharedMountState.lock()` so WinFsp UI reads never stall!
        enum ResolvedSrc {
            External(PathBuf),
            Owned(zeroize::Zeroizing<Vec<u8>>),
        }
        let (dedup_key, resolved) = {
            let mut st = self.state.lock();
            let Some(v) = st.vault.as_mut() else {
                return Err(vault::VaultError::Corrupt("vault unavailable".into()));
            };
            let dk = v.dedup_key_copy();
            let mut resolved: Vec<(ResolvedSrc, String)> = Vec::with_capacity(pairs.len());
            for (sp, vrel) in pairs {
                let norm_sp = sp.to_string_lossy().replace('\\', "/");
                let norm_low = norm_sp.to_ascii_lowercase();
                if norm_low.starts_with(&mount_prefix) {
                    let in_vault_rel = &norm_sp[mount_prefix.len()..];
                    let key = vault::path::fold_key(in_vault_rel);
                    if let Some(rf) = st.ram_files.get(&key) {
                        resolved.push((ResolvedSrc::Owned(rf.data.clone()), vrel.clone()));
                    } else if let Some(v_ref) = st.vault.as_mut() {
                        if let Ok(bytes) = v_ref.read_file(in_vault_rel) {
                            resolved.push((ResolvedSrc::Owned(bytes), vrel.clone()));
                        }
                    }
                } else {
                    resolved.push((ResolvedSrc::External(sp.clone()), vrel.clone()));
                }
            }
            (dk, resolved)
        };

        // Phase 2 (100% LOCK-FREE!): read external files from disk & ChaCha20-Poly1305 encrypt chunks
        // while WinFsp serves Library queries, thumbnails, and tab switches at full speed!
        let items: Vec<(vault::ImportItemSource<'_>, String)> = resolved
            .iter()
            .map(|(src, rel)| match src {
                ResolvedSrc::External(p) => (vault::ImportItemSource::Path(p.as_path()), rel.clone()),
                ResolvedSrc::Owned(b) => (vault::ImportItemSource::Bytes(b.as_slice()), rel.clone()),
            })
            .collect();
        let pre_encrypted = vault::Vault::pre_encrypt_items(&dedup_key, &items)?;
        drop(resolved);

        // Phase 3 (brief sequential write under lock): append already-encrypted chunks + flip superblock,
        // and only invalidate replaced file IDs (never wipe the whole read cache on brand-new imports!).
        let mut st = self.state.lock();
        let Some(v) = st.vault.as_mut() else {
            return Err(vault::VaultError::Corrupt("vault unavailable".into()));
        };
        let (fc, sz, replaced_fids) = v.commit_pre_encrypted_items(pre_encrypted)?;
        for fid in replaced_fids {
            st.cache.invalidate_file(&fid);
        }
        Ok((fc, sz))
    }

    /// Manually compacts the mounted vault to reclaim dead space (checks free disk space first).
    pub fn compact_now(&self) -> std::result::Result<bool, vault::VaultError> {
        let mut st = self.state.lock();
        let _ = st.flush_all_dirty();
        let Some(v) = st.vault.as_mut() else {
            return Err(vault::VaultError::Corrupt("vault unavailable".into()));
        };
        let compacted = v.compact()?;
        if compacted {
            st.total_compactions += 1;
            st.cache.clear();
        }
        Ok(compacted)
    }

    /// Atomically deletes a file or directory subtree (`prefix` and all descendants)
    /// in a single vault transaction.
    pub fn delete_prefix(&self, prefix: &str) -> std::result::Result<usize, vault::VaultError> {
        let mut st = self.state.lock();
        let _ = st.flush_all_dirty();
        let key = vault::path::fold_key(prefix.trim_matches('/'));
        let sub = format!("{key}/");
        st.ram_files.retain(|k, _| k != &key && !k.starts_with(&sub));
        let Some(v) = st.vault.as_mut() else {
            return Err(vault::VaultError::Corrupt("vault unavailable".into()));
        };
        let n = v.delete_prefix(prefix)?;
        st.cache.clear();
        Ok(n)
    }

    /// Cleanly unmounts: stops committer, stops WinFsp dispatcher, flushes dirty buffers,
    /// clears & zeroizes cache/RAM, recomputes remaining sentinel tags, and compacts if worthwhile.
    pub fn unmount(mut self) -> Result<bool> {
        self.stop_flag.store(true, Ordering::SeqCst);
        {
            let mut g = self.stop_signal.0.lock();
            *g = true;
            self.stop_signal.1.notify_all();
        }
        if let Some(handle) = self.committer.take() {
            let _ = handle.join();
        }
        if let Some(fs) = self.fs.take() {
            fs.stop();
        }
        let compacted = {
            let mut st = self.state.lock();
            let _ = st.flush_all_dirty();
            st.cache.clear();
            st.ram_files.clear();
            st.ephemeral_dirs.clear();
            if let Some(vault) = st.vault.take() {
                // Cap sentinel scan (64 MiB) & auto-compact (256 MiB) at unmount so 1–100 GB+ vaults
                // ALWAYS lock cleanly in < 1 s (manual Compact Vault is available in Settings).
                vault.lock_with_auto_compact_limit(64 * 1024 * 1024, 256 * 1024 * 1024)?
            } else {
                false
            }
        };
        let _ = std::fs::remove_dir(&self.mount_path);
        for _ in 0..8 {
            if !self.mount_path.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(30));
            let _ = std::fs::remove_dir(&self.mount_path);
        }
        Ok(compacted)
    }
}

impl Drop for MountedVault {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        {
            let mut g = self.stop_signal.0.lock();
            *g = true;
            self.stop_signal.1.notify_all();
        }
        if let Some(handle) = self.committer.take() {
            let _ = handle.join();
        }
        if let Some(fs) = self.fs.take() {
            fs.stop();
        }
        let mut st = self.state.lock();
        let _ = st.flush_all_dirty();
        st.cache.clear();
        st.ram_files.clear();
        st.ephemeral_dirs.clear();
        if let Some(vault) = st.vault.take() {
            // Never trigger unbounded multi-minute compaction inside Drop!
            let _ = vault.lock_with_auto_compact_limit(0, 0);
        }
        let _ = std::fs::remove_dir(&self.mount_path);
    }
}

/// Maximum vault size eligible for automatic background online compaction (128 MiB).
/// Larger vaults (1–100 GB+) compact only on explicit user click in Settings so WinFsp never freezes!
const MAX_ONLINE_AUTO_COMPACT_BYTES: u64 = 128 * 1024 * 1024;

fn committer_loop(
    state: Arc<Mutex<SharedMountState>>,
    stop: Arc<AtomicBool>,
    stop_signal: Arc<(Mutex<bool>, Condvar)>,
) {
    let mut last_drop_check = Instant::now();
    let mut last_compact_check = Instant::now();

    while !stop.load(Ordering::SeqCst) {
        {
            let mut g = stop_signal.0.lock();
            if !*g {
                stop_signal.1.wait_for(&mut g, COMMIT_INTERVAL);
            }
        }
        if stop.load(Ordering::SeqCst) {
            break;
        }

        let mut st = state.lock();
        let committed = st.flush_all_dirty_periodic().unwrap_or(0);

        // On idle ticks (no writes committed), recompute sentinel tags (~16 MiB/tick)
        if committed == 0 {
            if let Some(v) = st.vault.as_mut() {
                let _ = v.recompute_sentinel_tags(SENTINEL_IDLE_BUDGET);
            }
        }

        let now = Instant::now();

        // Check for pending sealed drops every ~2 s (lock-free peek)
        if now.duration_since(last_drop_check) >= DROP_MERGE_INTERVAL {
            last_drop_check = now;
            let has_drops = st
                .vault
                .as_ref()
                .and_then(|v| v.has_pending_drops().ok())
                .unwrap_or(false);
            if has_drops {
                if let Some(v) = st.vault.as_mut() {
                    if let Ok(rep) = v.merge_drops() {
                        if !rep.added.is_empty() {
                            st.total_merged_drops =
                                st.total_merged_drops.saturating_add(rep.added.len() as u64);
                        }
                    }
                }
            }
        }

        // Check online compaction every 3 s (only for vaults <= 2 GiB so 100 GB vaults never freeze!)
        if now.duration_since(last_compact_check) >= COMPACT_CHECK_INTERVAL {
            last_compact_check = now;
            if let Some(stats) = st.vault.as_ref().map(|v| v.compaction_stats()) {
                let over = stats.file_len <= MAX_ONLINE_AUTO_COMPACT_BYTES
                    && stats.dead_bytes > COMPACT_MIN_DEAD_BYTES
                    && stats.dead_bytes.saturating_mul(4) > stats.file_len;
                if over {
                    let over_since = *st.over_threshold_since.get_or_insert(now);
                    let idle_ok = now.duration_since(st.last_commit_at) >= COMPACT_IDLE_DELAY;
                    let overdue = now.duration_since(over_since) >= COMPACT_OVERDUE_DELAY;
                    let backoff_ok = st
                        .last_compact_attempt
                        .map(|t| now.duration_since(t) >= COMPACT_BACKOFF)
                        .unwrap_or(true);
                    if (idle_ok || overdue) && backoff_ok {
                        st.last_compact_attempt = Some(now);
                        if let Some(v) = st.vault.as_mut() {
                            if let Ok(true) = v.compact() {
                                st.total_compactions += 1;
                                st.over_threshold_since = None;
                            }
                        }
                    }
                } else {
                    st.over_threshold_since = None;
                }
            }
        }
        drop(st);
    }
    let _ = Duration::from_secs(0);
}

#[cfg(test)]
mod tests {
    use super::cache::ChunkReadCache;
    use super::fs::{SharedMountState, VaultFs};
    use super::pathguard::{is_synced_folder, validate_mount_point};
    use parking_lot::Mutex;
    use std::path::Path;
    use std::sync::Arc;
    use tempfile::TempDir;
    use vault::{KdfParams, Vault, VaultConfig, CHUNK_SIZE};
    use widestring::U16CString;
    use winfsp_wrs::{
        CleanupFlags, CreateFileInfo, CreateOptions, FileAccessRights, FileAttributes,
        FileSystemInterface, SecurityDescriptor, WriteMode,
    };
    use zeroize::Zeroizing;

    #[test]
    fn read_cache_bounds_and_eviction() {
        let mut cache = ChunkReadCache::new();
        for i in 0u8..80 {
            let key = ([i; 16], [i; 16]);
            cache.insert(key, Zeroizing::new(vec![i; 1024]));
        }
        assert!(cache.len() <= 64);
        assert!(cache.total_bytes() <= 64 * 1024 * 1024);

        let target_fid = [75u8; 16];
        cache.invalidate_file(&target_fid);
        assert!(cache.get(&(target_fid, target_fid)).is_none());

        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.total_bytes(), 0);
    }

    #[test]
    fn path_guards_reject_synced_and_drive_letters() {
        assert!(is_synced_folder(Path::new(r"C:\Users\alice\OneDrive\vault.lfb")));
        assert!(is_synced_folder(Path::new(r"C:\Users\alice\Dropbox\vault.lfb")));
        assert!(is_synced_folder(Path::new(r"D:\Google Drive\vault.lfb")));
        assert!(!is_synced_folder(Path::new(r"C:\Data\vault.lfb")));

        assert!(validate_mount_point(Path::new("Z:")).is_err());
        assert!(validate_mount_point(Path::new("Z:\\")).is_err());
        assert!(validate_mount_point(Path::new(r"C:\Users\alice\OneDrive\mnt\abc")).is_err());
    }

    #[test]
    fn vault_fs_callbacks_cache_ram_rename_and_delete() {
        let tmp = TempDir::new().unwrap();
        let lfb = tmp.path().join("fs_cb.lfb");
        let cfg = VaultConfig {
            data_dir: tmp.path().join("appdata"),
        };
        let v = Vault::create(&lfb, b"fspw", KdfParams::TEST, cfg.clone()).unwrap();
        let state = Arc::new(Mutex::new(SharedMountState::new(v)));
        let fs = VaultFs::new(Arc::clone(&state)).unwrap();

        let sd = SecurityDescriptor::from_wstr(widestring::u16cstr!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)")).unwrap();
        let mk_dir = |name: &str| {
            let w = U16CString::from_str(name).unwrap();
            let cfi = CreateFileInfo {
                create_options: CreateOptions::FILE_DIRECTORY_FILE,
                granted_access: FileAccessRights::FILE_ALL_ACCESS,
                file_attributes: FileAttributes::DIRECTORY,
                allocation_size: 0,
            };
            fs.create(&w, cfi, sd.clone()).unwrap()
        };

        // 1. Create directory & file in RAM buffer, write >1 MiB, flush to vault
        let (_dh, _) = mk_dir(r"\docs");
        let fpath = U16CString::from_str(r"\docs\sample.bin").unwrap();
        let (fh, _) = fs
            .create(
                &fpath,
                CreateFileInfo {
                    create_options: CreateOptions::FILE_NON_DIRECTORY_FILE,
                    granted_access: FileAccessRights::FILE_ALL_ACCESS,
                    file_attributes: FileAttributes::ARCHIVE,
                    allocation_size: 0,
                },
                sd.clone(),
            )
            .unwrap();
        let payload: Vec<u8> = (0..(CHUNK_SIZE + 8192)).map(|i| (i % 239) as u8).collect();
        let (written, fi) = fs
            .write(Arc::clone(&fh), &payload, WriteMode::Normal { offset: 0 })
            .unwrap();
        assert_eq!(written, payload.len());
        assert_eq!(fi.file_size(), payload.len() as u64);
        fs.flush(Arc::clone(&fh)).unwrap();
        fs.close(fh);
        // Clean closed RAM buffer should be released on next flush_all_dirty
        state.lock().flush_all_dirty().unwrap();
        assert_eq!(state.lock().ram_files.len(), 0);

        // 2. Partial read populates LRU cache; whole-file read does NOT populate cache
        let (rh, _) = fs
            .open(
                &fpath,
                CreateOptions::FILE_NON_DIRECTORY_FILE,
                FileAccessRights::FILE_GENERIC_READ,
            )
            .unwrap();
        let mut whole = vec![0u8; payload.len()];
        let n_whole = fs.read(Arc::clone(&rh), &mut whole, 0).unwrap();
        assert_eq!(n_whole, payload.len());
        assert_eq!(whole, payload);
        assert_eq!(state.lock().cache.len(), 0, "whole-file read must not fill cache");

        let mut slice = vec![0u8; 4096];
        let n_part = fs.read(Arc::clone(&rh), &mut slice, 4096).unwrap();
        assert_eq!(n_part, 4096);
        assert_eq!(&slice[..], &payload[4096..8192]);
        assert_eq!(state.lock().cache.len(), 1, "partial read should populate cache");

        // 3. Rename clears the entire read cache
        let new_path = U16CString::from_str(r"\docs\renamed.bin").unwrap();
        fs.rename(Arc::clone(&rh), &fpath, &new_path, false).unwrap();
        assert_eq!(state.lock().cache.len(), 0, "rename must clear whole cache");
        fs.close(rh);

        // 4. Directory listing returns renamed.bin
        let dir_w = U16CString::from_str(r"\docs").unwrap();
        let (dir_h, _) = fs
            .open(
                &dir_w,
                CreateOptions::FILE_DIRECTORY_FILE,
                FileAccessRights::FILE_LIST_DIRECTORY,
            )
            .unwrap();
        let mut names = Vec::new();
        fs.read_directory(Arc::clone(&dir_h), None, |di| {
            let end = di.file_name.iter().position(|&c| c == 0).unwrap_or(255);
            names.push(String::from_utf16_lossy(&di.file_name[..end]));
            true
        })
        .unwrap();
        assert!(names.contains(&"renamed.bin".to_string()));
        fs.close(dir_h);

        // 5. Delete via set_delete + cleanup
        let (del_h, _) = fs
            .open(
                &new_path,
                CreateOptions::FILE_NON_DIRECTORY_FILE,
                FileAccessRights::DELETE,
            )
            .unwrap();
        fs.set_delete(Arc::clone(&del_h), &new_path, true).unwrap();
        fs.cleanup(Arc::clone(&del_h), Some(&new_path), CleanupFlags::DELETE);
        fs.close(del_h);
        assert!(state.lock().vault.as_ref().unwrap().stat("docs/renamed.bin").unwrap().is_none());
    }

    #[test]
    fn ephemeral_wv2_stays_ram_only_and_never_bloats_vault() {
        let tmp = TempDir::new().unwrap();
        let lfb = tmp.path().join("eph.lfb");
        let cfg = VaultConfig {
            data_dir: tmp.path().join("appdata"),
        };
        let v = Vault::create(&lfb, b"ephpw", KdfParams::TEST, cfg).unwrap();
        let state = Arc::new(Mutex::new(SharedMountState::new(v)));
        let fs = VaultFs::new(Arc::clone(&state)).unwrap();
        let sd = SecurityDescriptor::from_wstr(widestring::u16cstr!(
            "O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)"
        ))
        .unwrap();

        let mk_dir = |name: &str| {
            let w = U16CString::from_str(name).unwrap();
            let cfi = CreateFileInfo {
                create_options: CreateOptions::FILE_DIRECTORY_FILE,
                granted_access: FileAccessRights::FILE_ALL_ACCESS,
                file_attributes: FileAttributes::DIRECTORY,
                allocation_size: 0,
            };
            fs.create(&w, cfi, sd.clone()).unwrap()
        };

        let _ = mk_dir(r"\.lockedbooru");
        let _ = mk_dir(r"\.lockedbooru\wv2");
        let _ = mk_dir(r"\.lockedbooru\wv2\EBWebView");

        let fpath = U16CString::from_str(r"\.lockedbooru\wv2\EBWebView\Local State.tmp").unwrap();
        let (fh, _) = fs
            .create(
                &fpath,
                CreateFileInfo {
                    create_options: CreateOptions::FILE_NON_DIRECTORY_FILE,
                    granted_access: FileAccessRights::FILE_ALL_ACCESS,
                    file_attributes: FileAttributes::ARCHIVE,
                    allocation_size: 0,
                },
                sd.clone(),
            )
            .unwrap();
        let data = b"{\"webview\":true}";
        fs.write(Arc::clone(&fh), data, WriteMode::Normal { offset: 0 })
            .unwrap();
        fs.flush(Arc::clone(&fh)).unwrap();
        let dst = U16CString::from_str(r"\.lockedbooru\wv2\EBWebView\Local State").unwrap();
        fs.rename(Arc::clone(&fh), &fpath, &dst, true).unwrap();
        fs.close(fh);

        // Flush dirty buffers: ephemeral files must NOT be committed to vault, yet remain readable!
        let committed = state.lock().flush_all_dirty().unwrap();
        assert_eq!(committed, 0);
        assert!(state
            .lock()
            .vault
            .as_ref()
            .unwrap()
            .stat(".lockedbooru/wv2/EBWebView/Local State")
            .unwrap()
            .is_none());

        let (rh, _) = fs
            .open(
                &dst,
                CreateOptions::FILE_NON_DIRECTORY_FILE,
                FileAccessRights::FILE_GENERIC_READ,
            )
            .unwrap();
        let mut buf = vec![0u8; data.len()];
        let n = fs.read(Arc::clone(&rh), &mut buf, 0).unwrap();
        assert_eq!(n, data.len());
        assert_eq!(&buf[..], data);
        fs.close(rh);
    }
}
