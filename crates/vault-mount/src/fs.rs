use crate::cache::ChunkReadCache;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vault::path::{fold_key, parent_path, validate_path};
use vault::{Vault, VaultError, CHUNK_SIZE};
use widestring::{U16CStr, U16CString, U16String};
use windows_sys::Win32::Foundation::{
    STATUS_ACCESS_DENIED, STATUS_CANNOT_DELETE, STATUS_DIRECTORY_NOT_EMPTY,
    STATUS_END_OF_FILE, STATUS_FILE_IS_A_DIRECTORY, STATUS_NOT_A_DIRECTORY,
    STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_INVALID, STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_OBJECT_PATH_NOT_FOUND, STATUS_UNSUCCESSFUL,
};
use winfsp_wrs::{
    CleanupFlags, CreateFileInfo, CreateOptions, DirInfo, FileAccessRights, FileAttributes,
    FileInfo, FileSystemInterface, PSecurityDescriptor, SecurityDescriptor, VolumeInfo, WriteMode,
};
use winfsp_wrs::NTSTATUS;
use zeroize::Zeroizing;

pub const SECTOR_SIZE: u16 = 512;
pub const SECTORS_PER_ALLOC_UNIT: u16 = 8;
pub const ALLOC_UNIT: u64 = (SECTOR_SIZE as u64) * (SECTORS_PER_ALLOC_UNIT as u64); // 4096
pub const MAX_COMPONENT_LEN: u16 = 255;
const STATUS_DISK_FULL: NTSTATUS = 0xC000007Fu32 as i32;

pub const COMMIT_INTERVAL: Duration = Duration::from_millis(250);
pub const DROP_MERGE_INTERVAL: Duration = Duration::from_secs(2);
pub const COMPACT_CHECK_INTERVAL: Duration = Duration::from_secs(3);
pub const COMPACT_IDLE_DELAY: Duration = Duration::from_secs(5);
pub const COMPACT_OVERDUE_DELAY: Duration = Duration::from_secs(30);
pub const COMPACT_BACKOFF: Duration = Duration::from_secs(30);
pub const COMPACT_MIN_DEAD_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB
pub const SENTINEL_IDLE_BUDGET: u64 = 16 * 1024 * 1024; // 16 MiB per idle tick

/// Ephemeral RAM-only subtrees (WebView2 runtime cache + transient manga/import staging)
/// that live strictly in volatile zeroized RAM inside WinFsp and are NEVER persisted to disk or `.lfb`.
pub fn is_ephemeral_key(key: &str) -> bool {
    key == ".lockedbooru/wv2"
        || key.starts_with(".lockedbooru/wv2/")
        || key == ".lockedbooru/tmp"
        || key.starts_with(".lockedbooru/tmp/")
}

/// Resolves the current Windows user SID string (e.g. `S-1-5-21-...`) to build an owner-only SDDL.
#[cfg(windows)]
fn current_user_sid_string() -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut needed: u32 = 0;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut str_ptr: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(tu.User.Sid, &mut str_ptr) == 0 || str_ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *str_ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(str_ptr, len);
        let sid_str = String::from_utf16_lossy(slice);
        LocalFree(str_ptr as *mut _);
        Some(sid_str)
    }
}

#[cfg(not(windows))]
fn current_user_sid_string() -> Option<String> {
    None
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn unix_ms_to_filetime(ms: u64) -> u64 {
    if ms == 0 {
        return unix_ms_to_filetime(now_ms());
    }
    ms.saturating_add(11_644_473_600_000).saturating_mul(10_000)
}

fn filetime_to_unix_ms(ft: u64) -> u64 {
    (ft / 10_000).saturating_sub(11_644_473_600_000)
}

fn align_alloc(size: u64) -> u64 {
    if size == 0 {
        0
    } else {
        size.div_ceil(ALLOC_UNIT) * ALLOC_UNIT
    }
}

fn win_to_vault_path(w: &U16CStr) -> Result<String, NTSTATUS> {
    let s = w.to_string().map_err(|_| STATUS_OBJECT_NAME_INVALID)?;
    let trimmed = s.trim_start_matches('\\').trim_end_matches('\\');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let rel = trimmed.replace('\\', "/");
    if validate_path(&rel).is_err() {
        return Err(STATUS_OBJECT_NAME_INVALID);
    }
    Ok(rel)
}

fn map_vault_err(e: VaultError) -> NTSTATUS {
    match e {
        VaultError::NotFound(_) => STATUS_OBJECT_NAME_NOT_FOUND,
        VaultError::AlreadyExists(_) => STATUS_OBJECT_NAME_COLLISION,
        VaultError::NotEmpty(_) => STATUS_DIRECTORY_NOT_EMPTY,
        VaultError::IsDirectory(_) => STATUS_FILE_IS_A_DIRECTORY,
        VaultError::NotDirectory(_) => STATUS_NOT_A_DIRECTORY,
        VaultError::InvalidPath(_) => STATUS_OBJECT_NAME_INVALID,
        _ => STATUS_UNSUCCESSFUL,
    }
}

fn make_file_info(size: u64, mtime_ms: u64, is_dir: bool, index_num: u64) -> FileInfo {
    let mut fi = FileInfo::default();
    let attrs = if is_dir {
        FileAttributes::DIRECTORY | FileAttributes::NOT_CONTENT_INDEXED
    } else {
        FileAttributes::ARCHIVE | FileAttributes::NOT_CONTENT_INDEXED
    };
    fi.set_file_attributes(attrs);
    fi.set_file_size(if is_dir { 0 } else { size });
    fi.set_allocation_size(if is_dir { 0 } else { align_alloc(size) });
    fi.set_time(unix_ms_to_filetime(mtime_ms));
    fi.set_index_number(index_num);
    fi.set_hard_links(1);
    fi
}

fn path_hash_index(path: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in fold_key(path).as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub struct RamFile {
    pub stored_name: String,
    pub data: Zeroizing<Vec<u8>>,
    pub dirty_chunks: Vec<bool>,
    pub dirty: bool,
    pub mtime_ms: u64,
    pub open_handles: usize,
    pub last_write_at: Instant,
}

impl RamFile {
    fn new(stored_name: String, data: Zeroizing<Vec<u8>>, mtime_ms: u64, dirty: bool) -> Self {
        let chunks = if data.is_empty() {
            0
        } else {
            data.len().div_ceil(CHUNK_SIZE)
        };
        Self {
            stored_name,
            data,
            dirty_chunks: vec![dirty; chunks],
            dirty,
            mtime_ms,
            open_handles: 0,
            last_write_at: Instant::now(),
        }
    }

    fn ensure_dirty_vec(&mut self) {
        let needed = if self.data.is_empty() {
            0
        } else {
            self.data.len().div_ceil(CHUNK_SIZE)
        };
        if self.dirty_chunks.len() < needed {
            self.dirty_chunks.resize(needed, true);
        } else if self.dirty_chunks.len() > needed {
            self.dirty_chunks.truncate(needed);
        }
    }

    fn mark_range_dirty(&mut self, start: usize, end: usize) {
        self.ensure_dirty_vec();
        if start >= end || self.dirty_chunks.is_empty() {
            self.dirty = true;
            return;
        }
        let first = start / CHUNK_SIZE;
        let last = ((end - 1) / CHUNK_SIZE).min(self.dirty_chunks.len() - 1);
        for c in &mut self.dirty_chunks[first..=last] {
            *c = true;
        }
        self.dirty = true;
    }

    fn resize(&mut self, new_size: usize) {
        let old_len = self.data.len();
        if new_size == old_len {
            return;
        }
        self.data.resize(new_size, 0);
        self.ensure_dirty_vec();
        if new_size > old_len {
            self.mark_range_dirty(old_len, new_size);
        } else if !self.dirty_chunks.is_empty() {
            let last = self.dirty_chunks.len() - 1;
            self.dirty_chunks[last] = true;
            self.dirty = true;
        } else {
            self.dirty = true;
        }
        self.mtime_ms = now_ms();
    }
}

pub struct OpenHandle {
    pub path: Mutex<String>,
    pub is_dir: bool,
    pub delete_on_close: AtomicBool,
    pub opened_for_ram: AtomicBool,
    /// Cached sorted directory listing for O(N) WinFsp marker pagination on large folders.
    pub dir_snapshot: Mutex<Option<Vec<(String, String, FileInfo)>>>,
}

pub struct SharedMountState {
    pub vault: Option<Vault>,
    pub cache: ChunkReadCache,
    pub ram_files: HashMap<String, RamFile>, // keyed by fold_key(path)
    pub ephemeral_dirs: HashMap<String, String>, // fold_key(path) -> stored case-preserved path
    pub last_commit_at: Instant,
    pub over_threshold_since: Option<Instant>,
    pub last_compact_attempt: Option<Instant>,
    pub total_commits: u64,
    pub total_compactions: u64,
    pub total_merged_drops: u64,
}

impl SharedMountState {
    pub fn new(vault: Vault) -> Self {
        Self {
            vault: Some(vault),
            cache: ChunkReadCache::new(),
            ram_files: HashMap::new(),
            ephemeral_dirs: HashMap::new(),
            last_commit_at: Instant::now(),
            over_threshold_since: None,
            last_compact_attempt: None,
            total_commits: 0,
            total_compactions: 0,
            total_merged_drops: 0,
        }
    }

    fn vault(&self) -> Result<&Vault, NTSTATUS> {
        self.vault.as_ref().ok_or(STATUS_UNSUCCESSFUL)
    }

    fn vault_mut(&mut self) -> Result<&mut Vault, NTSTATUS> {
        self.vault.as_mut().ok_or(STATUS_UNSUCCESSFUL)
    }

    /// Commits a single dirty RAM file to the vault immediately.
    /// When `open_handles == 0`, takes ownership of the buffer with ZERO `.to_vec()` clone!
    fn commit_ram_key(&mut self, key: &str) -> Result<bool, NTSTATUS> {
        if is_ephemeral_key(key) {
            if let Some(rf) = self.ram_files.get_mut(key) {
                rf.dirty = false;
            }
            return Ok(false);
        }
        let closed_and_dirty = self
            .ram_files
            .get(key)
            .map(|rf| rf.dirty && rf.open_handles == 0)
            .unwrap_or(false);

        let (stored_name, data, dirty_chunks, mtime_ms, was_removed) = if closed_and_dirty {
            let rf = self.ram_files.remove(key).unwrap();
            (rf.stored_name, rf.data, rf.dirty_chunks, rf.mtime_ms, true)
        } else {
            match self.ram_files.get_mut(key) {
                Some(rf) if rf.dirty => {
                    let s = (
                        rf.stored_name.clone(),
                        Zeroizing::new(rf.data.to_vec()),
                        rf.dirty_chunks.clone(),
                        rf.mtime_ms,
                        false,
                    );
                    rf.dirty = false;
                    for c in &mut rf.dirty_chunks {
                        *c = false;
                    }
                    s
                }
                _ => return Ok(false),
            }
        };

        let old_fid = self
            .vault()
            .ok()
            .and_then(|v| v.stat(&stored_name).ok().flatten())
            .map(|m| m.file_id);

        let vault = self.vault_mut()?;
        let write_res = vault
            .write_file_opts(
                &stored_name,
                &data,
                Some(&dirty_chunks),
                true, // sentinel tag; recomputed by committer on idle or before merge
                Some(mtime_ms),
            )
            .map_err(map_vault_err);

        let final_name = match write_res {
            Ok(n) => n,
            Err(status) => {
                // Restore dirty buffer on commit failure so edits are NEVER silently lost!
                if was_removed {
                    self.ram_files.insert(
                        key.to_string(),
                        RamFile {
                            stored_name,
                            data,
                            dirty: true,
                            dirty_chunks,
                            mtime_ms,
                            open_handles: 0,
                            last_write_at: Instant::now(),
                        },
                    );
                } else if let Some(rf) = self.ram_files.get_mut(key) {
                    rf.dirty = true;
                    for (dst, src) in rf.dirty_chunks.iter_mut().zip(dirty_chunks.iter()) {
                        if *src {
                            *dst = true;
                        }
                    }
                }
                return Err(status);
            }
        };

        if let Some(fid) = old_fid {
            self.cache.invalidate_file(&fid);
        }
        if !was_removed {
            if let Some(rf) = self.ram_files.get_mut(key) {
                rf.stored_name = final_name;
            }
        }
        self.last_commit_at = Instant::now();
        self.total_commits += 1;
        Ok(true)
    }

    /// Commits multiple dirty RAM keys in a SINGLE atomic vault transaction (1 catalog write,
    /// 1 superblock flip, dramatically reducing `FlushFileBuffers` overhead on slow/busy drives).
    fn commit_ram_keys_batch(&mut self, keys: &[String]) -> Result<usize, NTSTATUS> {
        struct StagedRam {
            key: String,
            stored_name: String,
            data: Zeroizing<Vec<u8>>,
            dirty_chunks: Vec<bool>,
            mtime_ms: u64,
            was_removed: bool,
            old_fid: Option<[u8; 16]>,
        }
        let mut staged: Vec<StagedRam> = Vec::with_capacity(keys.len());
        for key in keys {
            if is_ephemeral_key(key) {
                if let Some(rf) = self.ram_files.get_mut(key) {
                    rf.dirty = false;
                }
                continue;
            }
            let closed_and_dirty = self
                .ram_files
                .get(key)
                .map(|rf| rf.dirty && rf.open_handles == 0)
                .unwrap_or(false);
            let (stored_name, data, dirty_chunks, mtime_ms, was_removed) = if closed_and_dirty {
                let rf = self.ram_files.remove(key).unwrap();
                (rf.stored_name, rf.data, rf.dirty_chunks, rf.mtime_ms, true)
            } else {
                match self.ram_files.get_mut(key) {
                    Some(rf) if rf.dirty => {
                        let s = (
                            rf.stored_name.clone(),
                            Zeroizing::new(rf.data.to_vec()),
                            rf.dirty_chunks.clone(),
                            rf.mtime_ms,
                            false,
                        );
                        rf.dirty = false;
                        for c in &mut rf.dirty_chunks {
                            *c = false;
                        }
                        s
                    }
                    _ => continue,
                }
            };
            let old_fid = self
                .vault()
                .ok()
                .and_then(|v| v.stat(&stored_name).ok().flatten())
                .map(|m| m.file_id);
            staged.push(StagedRam {
                key: key.clone(),
                stored_name,
                data,
                dirty_chunks,
                mtime_ms,
                was_removed,
                old_fid,
            });
        }
        if staged.is_empty() {
            return Ok(0);
        }

        let batch_res = {
            let args: Vec<(&str, &[u8], Option<&[bool]>, bool, Option<u64>)> = staged
                .iter()
                .map(|s| {
                    (
                        s.stored_name.as_str(),
                        s.data.as_slice(),
                        Some(s.dirty_chunks.as_slice()),
                        true,
                        Some(s.mtime_ms),
                    )
                })
                .collect();
            let vault = self.vault_mut()?;
            vault.write_files_batch_opts(&args).map_err(map_vault_err)
        };

        let final_names = match batch_res {
            Ok(names) => names,
            Err(status) => {
                // Restore all staged dirty entries on batch commit failure!
                for s in staged {
                    if s.was_removed {
                        self.ram_files.insert(
                            s.key,
                            RamFile {
                                stored_name: s.stored_name,
                                data: s.data,
                                dirty: true,
                                dirty_chunks: s.dirty_chunks,
                                mtime_ms: s.mtime_ms,
                                open_handles: 0,
                                last_write_at: Instant::now(),
                            },
                        );
                    } else if let Some(rf) = self.ram_files.get_mut(&s.key) {
                        rf.dirty = true;
                        for (dst, src) in rf.dirty_chunks.iter_mut().zip(s.dirty_chunks.iter()) {
                            if *src {
                                *dst = true;
                            }
                        }
                    }
                }
                return Err(status);
            }
        };

        let n = staged.len();
        for (s, final_name) in staged.into_iter().zip(final_names.into_iter()) {
            if let Some(fid) = s.old_fid {
                self.cache.invalidate_file(&fid);
            }
            if !s.was_removed {
                if let Some(rf) = self.ram_files.get_mut(&s.key) {
                    rf.stored_name = final_name;
                }
            }
        }
        self.last_commit_at = Instant::now();
        self.total_commits += 1;
        Ok(n)
    }

    /// Periodic background commit: skips files currently being streamed (`open_handles > 0`
    /// and written within the last 2s, except SQLite `.db*` files) so large copies never
    /// suffer mid-stream write amplification or RAM clones.
    pub fn flush_all_dirty_periodic(&mut self) -> Result<usize, NTSTATUS> {
        let now = Instant::now();
        let dirty_keys: Vec<String> = self
            .ram_files
            .iter()
            .filter(|(k, rf)| {
                if !rf.dirty || is_ephemeral_key(k) {
                    return false;
                }
                if rf.open_handles > 0 {
                    let is_db = k.ends_with(".db") || k.ends_with(".db-wal") || k.ends_with(".db-shm") || k.ends_with(".db-journal");
                    let min_age = if is_db {
                        Duration::from_millis(2500)
                    } else {
                        Duration::from_secs(2)
                    };
                    if now.duration_since(rf.last_write_at) < min_age {
                        return false;
                    }
                }
                true
            })
            .map(|(k, _)| k.clone())
            .collect();
        let count = self.commit_ram_keys_batch(&dirty_keys)?;
        self.ram_files
            .retain(|k, rf| is_ephemeral_key(k) || rf.open_handles > 0 || rf.dirty);
        Ok(count)
    }

    /// Commits all dirty RAM files unconditionally and frees clean closed RAM buffers.
    pub fn flush_all_dirty(&mut self) -> Result<usize, NTSTATUS> {
        let dirty_keys: Vec<String> = self
            .ram_files
            .iter()
            .filter(|(k, rf)| rf.dirty && !is_ephemeral_key(k))
            .map(|(k, _)| k.clone())
            .collect();
        let count = self.commit_ram_keys_batch(&dirty_keys)?;
        // Evict and zeroize closed, clean non-ephemeral RAM files (keep ephemeral wv2 files in RAM until unmount)
        self.ram_files
            .retain(|k, rf| is_ephemeral_key(k) || rf.open_handles > 0 || rf.dirty);
        Ok(count)
    }

    fn file_info_for_path(&self, rel: &str) -> Result<FileInfo, NTSTATUS> {
        if rel.is_empty() {
            return Ok(make_file_info(0, now_ms(), true, 1));
        }
        let key = fold_key(rel);
        if let Some(rf) = self.ram_files.get(&key) {
            return Ok(make_file_info(
                rf.data.len() as u64,
                rf.mtime_ms,
                false,
                path_hash_index(&rf.stored_name),
            ));
        }
        if self.ephemeral_dirs.contains_key(&key) {
            return Ok(make_file_info(0, now_ms(), true, path_hash_index(rel)));
        }
        if is_ephemeral_key(&key) {
            return Err(STATUS_OBJECT_NAME_NOT_FOUND);
        }
        let vault = self.vault()?;
        if let Some(meta) = vault.stat(rel).map_err(map_vault_err)? {
            return Ok(make_file_info(
                meta.size,
                meta.mtime_ms,
                false,
                path_hash_index(&meta.name),
            ));
        }
        if vault.dir_exists(rel).map_err(map_vault_err)? {
            return Ok(make_file_info(0, now_ms(), true, path_hash_index(rel)));
        }
        Err(STATUS_OBJECT_NAME_NOT_FOUND)
    }

    fn ensure_ram_loaded(&mut self, rel: &str) -> Result<String, NTSTATUS> {
        let key = fold_key(rel);
        if !self.ram_files.contains_key(&key) {
            let vault = self.vault_mut()?;
            let meta = vault
                .stat(rel)
                .map_err(map_vault_err)?
                .ok_or(STATUS_OBJECT_NAME_NOT_FOUND)?;
            let data = vault.read_file(&meta.name).map_err(map_vault_err)?;
            self.ram_files
                .insert(key.clone(), RamFile::new(meta.name, data, meta.mtime_ms, false));
        }
        Ok(key)
    }

    fn dir_has_children(&self, dir_rel: &str) -> bool {
        let prefix = if dir_rel.is_empty() {
            String::new()
        } else {
            format!("{}/", fold_key(dir_rel))
        };
        if self.ram_files.keys().any(|k| k.starts_with(&prefix))
            || self.ephemeral_dirs.keys().any(|k| k.starts_with(&prefix))
        {
            return true;
        }
        if let Ok(v) = self.vault() {
            if v.dir_has_children(dir_rel) {
                return true;
            }
        }
        false
    }
}

pub struct VaultFs {
    pub state: Arc<Mutex<SharedMountState>>,
    sd: SecurityDescriptor,
}

impl VaultFs {
    pub fn new(state: Arc<Mutex<SharedMountState>>) -> Result<Self, String> {
        // Owner-only DACL (SYSTEM + current user SID; never Everyone/WD!)
        let sddl = match current_user_sid_string() {
            Some(sid) => format!("O:{sid}G:{sid}D:P(A;;FA;;;SY)(A;;FA;;;{sid})"),
            None => "O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)".to_string(),
        };
        let wide = U16CString::from_str(&sddl).map_err(|e| e.to_string())?;
        let sd = SecurityDescriptor::from_wstr(&wide)?;
        Ok(Self { state, sd })
    }
}

impl FileSystemInterface for VaultFs {
    type FileContext = Arc<OpenHandle>;

    const GET_VOLUME_INFO_DEFINED: bool = true;
    const GET_SECURITY_BY_NAME_DEFINED: bool = true;
    const CREATE_DEFINED: bool = true;
    const OPEN_DEFINED: bool = true;
    const OVERWRITE_DEFINED: bool = true;
    const CLEANUP_DEFINED: bool = true;
    const CLOSE_DEFINED: bool = true;
    const READ_DEFINED: bool = true;
    const WRITE_DEFINED: bool = true;
    const FLUSH_DEFINED: bool = true;
    const GET_FILE_INFO_DEFINED: bool = true;
    const SET_BASIC_INFO_DEFINED: bool = true;
    const SET_FILE_SIZE_DEFINED: bool = true;
    const CAN_DELETE_DEFINED: bool = true;
    const SET_DELETE_DEFINED: bool = true;
    const RENAME_DEFINED: bool = true;
    const GET_SECURITY_DEFINED: bool = true;
    const SET_SECURITY_DEFINED: bool = true;
    const READ_DIRECTORY_DEFINED: bool = true;
    const GET_DIR_INFO_BY_NAME_DEFINED: bool = true;

    fn get_volume_info(&self) -> Result<VolumeInfo, NTSTATUS> {
        let label = U16String::from_str("LockedBooru");
        // Report generous virtual capacity (1 TiB total, 512 GiB free)
        let total = 1024u64 * 1024 * 1024 * 1024;
        let free = 512u64 * 1024 * 1024 * 1024;
        VolumeInfo::new(total, free, &label).map_err(|_| STATUS_UNSUCCESSFUL)
    }

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        _find_reparse_point: impl Fn() -> Option<FileAttributes>,
    ) -> Result<(FileAttributes, PSecurityDescriptor, bool), NTSTATUS> {
        let rel = win_to_vault_path(file_name)?;
        let st = self.state.lock();
        let fi = st.file_info_for_path(&rel)?;
        Ok((fi.file_attributes(), self.sd.as_ptr(), false))
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_file_info: CreateFileInfo,
        _security_descriptor: SecurityDescriptor,
    ) -> Result<(Self::FileContext, FileInfo), NTSTATUS> {
        let rel = win_to_vault_path(file_name)?;
        if rel.is_empty() {
            return Err(STATUS_OBJECT_NAME_COLLISION);
        }
        let is_dir = create_file_info
            .create_options
            .is(CreateOptions::FILE_DIRECTORY_FILE);

        let mut st = self.state.lock();
        // Verify parent directory exists (unless creating at root)
        if let Some(parent) = parent_path(&rel) {
            let pkey = fold_key(parent);
            let parent_is_dir = st.ephemeral_dirs.contains_key(&pkey)
                || st.vault()?.dir_exists(parent).map_err(map_vault_err)?;
            if !parent_is_dir {
                return Err(STATUS_OBJECT_PATH_NOT_FOUND);
            }
        }
        if st.file_info_for_path(&rel).is_ok() {
            return Err(STATUS_OBJECT_NAME_COLLISION);
        }

        let key = fold_key(&rel);
        let eph = is_ephemeral_key(&key);
        if is_dir {
            let created = if eph {
                st.ephemeral_dirs.insert(key, rel.clone());
                rel
            } else {
                st.vault_mut()?.mkdir(&rel).map_err(map_vault_err)?
            };
            let fi = make_file_info(0, now_ms(), true, path_hash_index(&created));
            let handle = Arc::new(OpenHandle {
                path: Mutex::new(created),
                is_dir: true,
                delete_on_close: AtomicBool::new(false),
                opened_for_ram: AtomicBool::new(false),
                dir_snapshot: Mutex::new(None),
            });
            Ok((handle, fi))
        } else {
            let ts = now_ms();
            let mut rf = RamFile::new(rel.clone(), Zeroizing::new(Vec::new()), ts, !eph);
            rf.open_handles = 1;
            st.ram_files.insert(key, rf);
            let fi = make_file_info(0, ts, false, path_hash_index(&rel));
            let handle = Arc::new(OpenHandle {
                path: Mutex::new(rel),
                is_dir: false,
                delete_on_close: AtomicBool::new(false),
                opened_for_ram: AtomicBool::new(true),
                dir_snapshot: Mutex::new(None),
            });
            Ok((handle, fi))
        }
    }

    fn open(
        &self,
        file_name: &U16CStr,
        create_options: CreateOptions,
        granted_access: FileAccessRights,
    ) -> Result<(Self::FileContext, FileInfo), NTSTATUS> {
        let rel = win_to_vault_path(file_name)?;
        let mut st = self.state.lock();
        let fi = st.file_info_for_path(&rel)?;
        let is_dir = fi.file_attributes().is(FileAttributes::DIRECTORY);

        if is_dir && create_options.is(CreateOptions::FILE_NON_DIRECTORY_FILE) {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        if !is_dir && create_options.is(CreateOptions::FILE_DIRECTORY_FILE) {
            return Err(STATUS_NOT_A_DIRECTORY);
        }

        let mut opened_for_ram = false;
        let canonical_rel = if rel.is_empty() {
            String::new()
        } else if !is_dir {
            let key = fold_key(&rel);
            let wants_write = granted_access.is(FileAccessRights::FILE_WRITE_DATA)
                || granted_access.is(FileAccessRights::FILE_APPEND_DATA);
            if let Some(rf) = st.ram_files.get_mut(&key) {
                rf.open_handles += 1;
                opened_for_ram = true;
                rf.stored_name.clone()
            } else if wants_write {
                let k = st.ensure_ram_loaded(&rel)?;
                let rf = st.ram_files.get_mut(&k).unwrap();
                rf.open_handles += 1;
                opened_for_ram = true;
                rf.stored_name.clone()
            } else {
                st.vault()?
                    .stat(&rel)
                    .map_err(map_vault_err)?
                    .map(|m| m.name)
                    .unwrap_or(rel)
            }
        } else {
            rel
        };

        let handle = Arc::new(OpenHandle {
            path: Mutex::new(canonical_rel),
            is_dir,
            delete_on_close: AtomicBool::new(false),
            opened_for_ram: AtomicBool::new(opened_for_ram),
            dir_snapshot: Mutex::new(None),
        });
        Ok((handle, fi))
    }

    fn overwrite(
        &self,
        file_context: Self::FileContext,
        _file_attributes: FileAttributes,
        _replace_file_attributes: bool,
        _allocation_size: u64,
    ) -> Result<FileInfo, NTSTATUS> {
        if file_context.is_dir {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        let rel = file_context.path.lock().clone();
        let mut st = self.state.lock();
        let key = fold_key(&rel);
        let ts = now_ms();
        if let Some(rf) = st.ram_files.get_mut(&key) {
            rf.data.clear();
            rf.dirty_chunks.clear();
            rf.dirty = true;
            rf.mtime_ms = ts;
        } else {
            let mut rf = RamFile::new(rel.clone(), Zeroizing::new(Vec::new()), ts, true);
            rf.open_handles = 1;
            file_context.opened_for_ram.store(true, Ordering::SeqCst);
            st.ram_files.insert(key, rf);
        }
        Ok(make_file_info(0, ts, false, path_hash_index(&rel)))
    }

    fn cleanup(
        &self,
        file_context: Self::FileContext,
        _file_name: Option<&U16CStr>,
        flags: CleanupFlags,
    ) {
        let should_delete =
            flags.is(CleanupFlags::DELETE) || file_context.delete_on_close.load(Ordering::SeqCst);
        if !should_delete {
            return;
        }
        let rel = file_context.path.lock().clone();
        if rel.is_empty() {
            return;
        }
        let mut st = self.state.lock();
        let key = fold_key(&rel);
        if file_context.is_dir {
            if !st.dir_has_children(&rel) {
                if is_ephemeral_key(&key) {
                    st.ephemeral_dirs.remove(&key);
                } else if let Ok(v) = st.vault_mut() {
                    let _ = v.rmdir(&rel);
                }
            }
        } else {
            st.ram_files.remove(&key);
            if !is_ephemeral_key(&key) {
                if let Ok(v) = st.vault_mut() {
                    if let Ok(Some(meta)) = v.stat(&rel) {
                        let fid = meta.file_id;
                        let _ = v.delete_file(&rel);
                        st.cache.invalidate_file(&fid);
                    }
                }
            }
        }
    }

    fn close(&self, file_context: Self::FileContext) {
        *file_context.dir_snapshot.lock() = None;
        if file_context.opened_for_ram.swap(false, Ordering::SeqCst) {
            let rel = file_context.path.lock().clone();
            let key = fold_key(&rel);
            let mut st = self.state.lock();
            if let Some(rf) = st.ram_files.get_mut(&key) {
                rf.open_handles = rf.open_handles.saturating_sub(1);
                if !is_ephemeral_key(&key) && rf.open_handles == 0 && !rf.dirty {
                    st.ram_files.remove(&key);
                }
            }
        }
    }

    fn read(
        &self,
        file_context: Self::FileContext,
        buffer: &mut [u8],
        offset: u64,
    ) -> Result<usize, NTSTATUS> {
        if file_context.is_dir {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        let rel = file_context.path.lock().clone();
        let key = fold_key(&rel);
        let mut st = self.state.lock();

        // 1. Check live RAM buffer first
        if let Some(rf) = st.ram_files.get(&key) {
            let len = rf.data.len() as u64;
            if offset >= len {
                return Err(STATUS_END_OF_FILE);
            }
            let start = offset as usize;
            let avail = (len - offset) as usize;
            let to_copy = avail.min(buffer.len());
            buffer[..to_copy].copy_from_slice(&rf.data[start..start + to_copy]);
            return Ok(to_copy);
        }

        // 2. Serve from Vault + Zeroizing LRU chunk cache
        let meta = st
            .vault()?
            .stat(&rel)
            .map_err(map_vault_err)?
            .ok_or(STATUS_OBJECT_NAME_NOT_FOUND)?;
        if offset >= meta.size {
            return Err(STATUS_END_OF_FILE);
        }

        let to_read = ((meta.size - offset) as usize).min(buffer.len());
        if to_read == 0 {
            return Ok(0);
        }

        // Whole-file reads can use cache hits, but never insert into the cache
        let is_whole_file_read = offset == 0 && (buffer.len() as u64) >= meta.size;

        let mut copied = 0usize;
        let mut cur_off = offset as usize;
        while copied < to_read {
            let chunk_idx = cur_off / CHUNK_SIZE;
            let in_chunk_off = cur_off % CHUNK_SIZE;

            let (fid, cid) = st
                .vault()?
                .chunk_key(&meta.name, chunk_idx)
                .map_err(map_vault_err)?;

            if let Some(cached) = st.cache.get(&(fid, cid)) {
                let take = (cached.len() - in_chunk_off).min(to_read - copied);
                buffer[copied..copied + take]
                    .copy_from_slice(&cached[in_chunk_off..in_chunk_off + take]);
                copied += take;
                cur_off += take;
                continue;
            }

            let (_fid, _cid, plain) = st
                .vault_mut()?
                .read_chunk(&meta.name, chunk_idx)
                .map_err(map_vault_err)?;
            let take = (plain.len() - in_chunk_off).min(to_read - copied);
            buffer[copied..copied + take]
                .copy_from_slice(&plain[in_chunk_off..in_chunk_off + take]);
            copied += take;
            cur_off += take;
            if !is_whole_file_read {
                st.cache.insert((fid, cid), plain);
            }
        }
        Ok(copied)
    }

    fn write(
        &self,
        file_context: Self::FileContext,
        buffer: &[u8],
        mode: WriteMode,
    ) -> Result<(usize, FileInfo), NTSTATUS> {
        if file_context.is_dir {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        let rel = file_context.path.lock().clone();
        let mut st = self.state.lock();
        let key = if st.ram_files.contains_key(&fold_key(&rel)) {
            fold_key(&rel)
        } else {
            let k = st.ensure_ram_loaded(&rel)?;
            if !file_context.opened_for_ram.swap(true, Ordering::SeqCst) {
                st.ram_files.get_mut(&k).unwrap().open_handles += 1;
            }
            k
        };

        const MAX_RAM_FILE_BYTES: u64 = 16 * 1024 * 1024 * 1024; // 16 GiB guard against OOM abort
        let rf = st.ram_files.get_mut(&key).unwrap();
        let written = match mode {
            WriteMode::Normal { offset } => {
                let end_u64 = offset
                    .checked_add(buffer.len() as u64)
                    .ok_or(STATUS_DISK_FULL)?;
                if end_u64 > MAX_RAM_FILE_BYTES {
                    return Err(STATUS_DISK_FULL);
                }
                let start = offset as usize;
                let end = end_u64 as usize;
                if end > rf.data.len() {
                    let extra = end - rf.data.len();
                    rf.data.try_reserve(extra).map_err(|_| STATUS_DISK_FULL)?;
                    rf.data.resize(end, 0);
                }
                rf.data[start..end].copy_from_slice(buffer);
                rf.mark_range_dirty(start, end);
                buffer.len()
            }
            WriteMode::ConstrainedIO { offset } => {
                let start = offset as usize;
                if start >= rf.data.len() {
                    0
                } else {
                    let avail = rf.data.len() - start;
                    let n = avail.min(buffer.len());
                    rf.data[start..start + n].copy_from_slice(&buffer[..n]);
                    rf.mark_range_dirty(start, start + n);
                    n
                }
            }
            WriteMode::WriteToEOF => {
                let start = rf.data.len();
                rf.data.extend_from_slice(buffer);
                rf.mark_range_dirty(start, start + buffer.len());
                buffer.len()
            }
        };
        rf.mtime_ms = now_ms();
        rf.last_write_at = Instant::now();
        let fi = make_file_info(
            rf.data.len() as u64,
            rf.mtime_ms,
            false,
            path_hash_index(&rf.stored_name),
        );
        Ok((written, fi))
    }

    fn flush(&self, file_context: Self::FileContext) -> Result<FileInfo, NTSTATUS> {
        let mut st = self.state.lock();
        if file_context.is_dir {
            let rel = file_context.path.lock().clone();
            if rel.is_empty() {
                // Volume flush: commit all dirty files now
                st.flush_all_dirty()?;
            }
            return st.file_info_for_path(&rel);
        }
        let rel = file_context.path.lock().clone();
        let key = fold_key(&rel);
        st.commit_ram_key(&key)?;
        st.file_info_for_path(&rel)
    }

    fn get_file_info(&self, file_context: Self::FileContext) -> Result<FileInfo, NTSTATUS> {
        let rel = file_context.path.lock().clone();
        let st = self.state.lock();
        st.file_info_for_path(&rel)
    }

    fn set_basic_info(
        &self,
        file_context: Self::FileContext,
        _file_attributes: FileAttributes,
        _creation_time: u64,
        _last_access_time: u64,
        last_write_time: u64,
        _change_time: u64,
    ) -> Result<FileInfo, NTSTATUS> {
        let rel = file_context.path.lock().clone();
        let mut st = self.state.lock();
        if !file_context.is_dir && last_write_time != 0 && last_write_time != u64::MAX {
            let ms = filetime_to_unix_ms(last_write_time);
            let key = fold_key(&rel);
            if let Some(rf) = st.ram_files.get_mut(&key) {
                rf.mtime_ms = ms;
                rf.dirty = true;
            } else {
                let _ = st.vault_mut()?.set_mtime(&rel, ms);
            }
        }
        st.file_info_for_path(&rel)
    }

    fn set_file_size(
        &self,
        file_context: Self::FileContext,
        new_size: u64,
        set_allocation_size: bool,
    ) -> Result<FileInfo, NTSTATUS> {
        if file_context.is_dir {
            return Err(STATUS_FILE_IS_A_DIRECTORY);
        }
        let rel = file_context.path.lock().clone();
        let mut st = self.state.lock();
        let key = if st.ram_files.contains_key(&fold_key(&rel)) {
            fold_key(&rel)
        } else {
            let k = st.ensure_ram_loaded(&rel)?;
            if !file_context.opened_for_ram.swap(true, Ordering::SeqCst) {
                st.ram_files.get_mut(&k).unwrap().open_handles += 1;
            }
            k
        };
        const MAX_RAM_FILE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
        if new_size > MAX_RAM_FILE_BYTES {
            return Err(STATUS_DISK_FULL);
        }
        let rf = st.ram_files.get_mut(&key).unwrap();
        if set_allocation_size {
            if new_size < rf.data.len() as u64 {
                rf.resize(new_size as usize);
            }
        } else {
            let ns = new_size as usize;
            if ns > rf.data.len() {
                let extra = ns - rf.data.len();
                rf.data.try_reserve(extra).map_err(|_| STATUS_DISK_FULL)?;
            }
            rf.resize(ns);
        }
        let fi = make_file_info(
            rf.data.len() as u64,
            rf.mtime_ms,
            false,
            path_hash_index(&rf.stored_name),
        );
        Ok(fi)
    }

    fn can_delete(
        &self,
        file_context: Self::FileContext,
        _file_name: &U16CStr,
    ) -> Result<(), NTSTATUS> {
        let rel = file_context.path.lock().clone();
        if rel.is_empty() {
            return Err(STATUS_CANNOT_DELETE);
        }
        if file_context.is_dir {
            let st = self.state.lock();
            if st.dir_has_children(&rel) {
                return Err(STATUS_DIRECTORY_NOT_EMPTY);
            }
        }
        Ok(())
    }

    fn set_delete(
        &self,
        file_context: Self::FileContext,
        _file_name: &U16CStr,
        delete_file: bool,
    ) -> Result<(), NTSTATUS> {
        let rel = file_context.path.lock().clone();
        if delete_file {
            if rel.is_empty() {
                return Err(STATUS_CANNOT_DELETE);
            }
            if file_context.is_dir {
                let st = self.state.lock();
                if st.dir_has_children(&rel) {
                    return Err(STATUS_DIRECTORY_NOT_EMPTY);
                }
            }
        }
        file_context.delete_on_close.store(delete_file, Ordering::SeqCst);
        Ok(())
    }

    fn rename(
        &self,
        file_context: Self::FileContext,
        file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> Result<(), NTSTATUS> {
        let from = win_to_vault_path(file_name)?;
        let to = win_to_vault_path(new_file_name)?;
        if from.is_empty() || to.is_empty() {
            return Err(STATUS_ACCESS_DENIED);
        }

        let mut st = self.state.lock();
        let from_key = fold_key(&from);
        let to_key = fold_key(&to);

        // Pure in-RAM rename for ephemeral `.lockedbooru/wv2` files and directories
        if is_ephemeral_key(&from_key) && is_ephemeral_key(&to_key) {
            if from_key != to_key && !replace_if_exists && st.file_info_for_path(&to).is_ok() {
                return Err(STATUS_OBJECT_NAME_COLLISION);
            }
            if let Some(mut rf) = st.ram_files.remove(&from_key) {
                rf.stored_name = to.clone();
                st.ram_files.insert(to_key, rf);
                *file_context.path.lock() = to;
                return Ok(());
            }
            if st.ephemeral_dirs.remove(&from_key).is_some() {
                st.ephemeral_dirs.insert(to_key.clone(), to.clone());
                let from_prefix = format!("{from_key}/");
                let child_dirs: Vec<(String, String)> = st
                    .ephemeral_dirs
                    .iter()
                    .filter(|(k, _)| k.starts_with(&from_prefix))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                for (ck, cv) in child_dirs {
                    st.ephemeral_dirs.remove(&ck);
                    let suffix = &cv[from.len()..];
                    let new_path = format!("{to}{suffix}");
                    st.ephemeral_dirs.insert(fold_key(&new_path), new_path);
                }
                let child_files: Vec<String> = st
                    .ram_files
                    .keys()
                    .filter(|k| k.starts_with(&from_prefix))
                    .cloned()
                    .collect();
                for ck in child_files {
                    if let Some(mut rf) = st.ram_files.remove(&ck) {
                        let suffix = &rf.stored_name[from.len()..];
                        let new_path = format!("{to}{suffix}");
                        rf.stored_name = new_path.clone();
                        st.ram_files.insert(fold_key(&new_path), rf);
                    }
                }
                *file_context.path.lock() = to;
                return Ok(());
            }
            return Err(STATUS_OBJECT_NAME_NOT_FOUND);
        }

        // Pure in-RAM fast-path for renaming an uncommitted temp file (e.g., `.sha.tmp` -> `sha.jpg`)
        // that exists ONLY in `ram_files` and not yet in the committed vault index.
        // Avoids synchronous `flush_all_dirty()` + `FlushFileBuffers` + full read-cache wipe on every thumbnail!
        if !file_context.is_dir && st.ram_files.contains_key(&from_key) {
            let from_in_vault = st
                .vault()
                .ok()
                .and_then(|v| v.stat(&from).ok().flatten())
                .is_some();
            if !from_in_vault {
                let to_is_dir = st.ephemeral_dirs.contains_key(&to_key)
                    || st
                        .vault()
                        .ok()
                        .and_then(|v| v.dir_exists(&to).ok())
                        .unwrap_or(false);
                if to_is_dir {
                    return Err(STATUS_ACCESS_DENIED);
                }
                if from_key != to_key && !replace_if_exists && st.file_info_for_path(&to).is_ok() {
                    return Err(STATUS_OBJECT_NAME_COLLISION);
                }
                let old_to_fid = if from_key != to_key {
                    st.vault()
                        .ok()
                        .and_then(|v| v.stat(&to).ok().flatten())
                        .map(|m| m.file_id)
                } else {
                    None
                };
                if let Some(mut rf) = st.ram_files.remove(&from_key) {
                    rf.stored_name = to.clone();
                    rf.mark_range_dirty(0, rf.data.len());
                    rf.last_write_at = Instant::now();
                    st.ram_files.insert(to_key, rf);
                    if let Some(fid) = old_to_fid {
                        st.cache.invalidate_file(&fid);
                    }
                    *file_context.path.lock() = to;
                    return Ok(());
                }
            }
        }

        // Commit all dirty RAM files before rename so vault state is completely consistent
        st.flush_all_dirty()?;

        // Remove any RAM entries for destination if replacing
        if from_key != to_key && replace_if_exists {
            st.ram_files.remove(&to_key);
        }

        st.vault_mut()?
            .rename(&from, &to, replace_if_exists)
            .map_err(map_vault_err)?;

        // Update RAM entry key if open
        if let Some(mut rf) = st.ram_files.remove(&from_key) {
            rf.stored_name = to.clone();
            st.ram_files.insert(to_key, rf);
        }
        // Spec requirement: a rename clears the whole read cache
        st.cache.clear();
        *file_context.path.lock() = to;
        Ok(())
    }

    fn get_security(&self, _file_context: Self::FileContext) -> Result<PSecurityDescriptor, NTSTATUS> {
        Ok(self.sd.as_ptr())
    }

    fn set_security(
        &self,
        _file_context: Self::FileContext,
        _security_information: u32,
        _modification_descriptor: PSecurityDescriptor,
    ) -> Result<(), NTSTATUS> {
        // PersistentAcls = false; accept silently
        Ok(())
    }

    fn get_dir_info_by_name(
        &self,
        file_context: Self::FileContext,
        file_name: &U16CStr,
    ) -> Result<FileInfo, NTSTATUS> {
        let child = file_name.to_string().map_err(|_| STATUS_OBJECT_NAME_INVALID)?;
        let parent = file_context.path.lock().clone();
        let rel = if parent.is_empty() {
            child
        } else {
            format!("{parent}/{child}")
        };
        let st = self.state.lock();
        st.file_info_for_path(&rel)
    }

    fn read_directory(
        &self,
        file_context: Self::FileContext,
        marker: Option<&U16CStr>,
        mut add_dir_info: impl FnMut(DirInfo) -> bool,
    ) -> Result<(), NTSTATUS> {
        if !file_context.is_dir {
            return Err(STATUS_NOT_A_DIRECTORY);
        }

        let marker_str = marker.and_then(|m| m.to_string().ok());
        let mut snap_guard = file_context.dir_snapshot.lock();
        if marker_str.is_none() || snap_guard.is_none() {
            let dir_rel = file_context.path.lock().clone();
            let dir_key = fold_key(&dir_rel);
            let prefix = if dir_key.is_empty() {
                String::new()
            } else {
                format!("{dir_key}/")
            };

            let mut children: BTreeMap<String, (String, FileInfo)> = BTreeMap::new();
            {
                let st = self.state.lock();
                let vault = st.vault()?;
                let (subdirs, files) = vault.list_dir_children(&dir_rel);

                for seg in subdirs {
                    let seg_key = fold_key(&seg);
                    let child_path = if dir_rel.is_empty() {
                        seg.clone()
                    } else {
                        format!("{dir_rel}/{seg}")
                    };
                    children.entry(seg_key).or_insert_with(|| {
                        (
                            seg,
                            make_file_info(0, now_ms(), true, path_hash_index(&child_path)),
                        )
                    });
                }

                for f in files {
                    let seg = match f.name.rsplit_once('/') {
                        Some((_, name)) => name,
                        None => f.name.as_str(),
                    };
                    let seg_key = fold_key(seg);
                    children.insert(
                        seg_key,
                        (
                            seg.to_string(),
                            make_file_info(f.size, f.mtime_ms, false, path_hash_index(&f.name)),
                        ),
                    );
                }

                let prefix_depth = if dir_rel.is_empty() {
                    0
                } else {
                    dir_rel.split('/').count()
                };
                for (dk, orig) in &st.ephemeral_dirs {
                    if let Some(rest) = dk.strip_prefix(&prefix) {
                        if !rest.is_empty() {
                            // Never slice `orig` at `fold_key` byte offsets (Unicode case-fold length can differ!)
                            let seg = match orig.split('/').nth(prefix_depth) {
                                Some(s) if !s.is_empty() => s,
                                _ => continue,
                            };
                            let seg_key = fold_key(seg);
                            children.entry(seg_key).or_insert_with(|| {
                                let child_path = if dir_rel.is_empty() {
                                    seg.to_string()
                                } else {
                                    format!("{dir_rel}/{seg}")
                                };
                                (
                                    seg.to_string(),
                                    make_file_info(0, now_ms(), true, path_hash_index(&child_path)),
                                )
                            });
                        }
                    }
                }

                for (rk, rf) in &st.ram_files {
                    if let Some(rest) = rk.strip_prefix(&prefix) {
                        if !rest.is_empty() && !rest.contains('/') {
                            let orig_name = rf
                                .stored_name
                                .rsplit('/')
                                .next()
                                .unwrap_or(rf.stored_name.as_str());
                            children.insert(
                                rest.to_string(),
                                (
                                    orig_name.to_string(),
                                    make_file_info(
                                        rf.data.len() as u64,
                                        rf.mtime_ms,
                                        false,
                                        path_hash_index(&rf.stored_name),
                                    ),
                                ),
                            );
                        }
                    }
                }
            }

            let mut list: Vec<(String, String, FileInfo)> = Vec::with_capacity(children.len() + 2);
            if !dir_rel.is_empty() {
                let ts = now_ms();
                list.push((".".into(), ".".into(), make_file_info(0, ts, true, path_hash_index(&dir_rel))));
                list.push(("..".into(), "..".into(), make_file_info(0, ts, true, 1)));
            }
            for (k, (name, fi)) in children {
                list.push((k, name, fi));
            }
            *snap_guard = Some(list);
        }

        let list = snap_guard.as_ref().unwrap();
        let start_idx = match marker_str.as_deref() {
            None => 0,
            Some(".") => list.iter().position(|(k, _, _)| k == ".").map(|i| i + 1).unwrap_or(0),
            Some("..") => list.iter().position(|(k, _, _)| k == "..").map(|i| i + 1).unwrap_or(0),
            Some(m) => {
                let mk = fold_key(m);
                let dot_offset = if list.first().map(|(k, _, _)| k == ".").unwrap_or(false) { 2 } else { 0 };
                let tail = &list[dot_offset..];
                match tail.binary_search_by(|(k, _, _)| k.as_str().cmp(mk.as_str())) {
                    Ok(pos) => dot_offset + pos + 1,
                    Err(pos) => dot_offset + pos,
                }
            }
        };

        for (_, name, fi) in &list[start_idx..] {
            if !add_dir_info(DirInfo::from_str(*fi, name)) {
                break;
            }
        }
        Ok(())
    }
}
