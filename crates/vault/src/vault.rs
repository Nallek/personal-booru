use crate::dpapi;
use crate::error::{Result, VaultError};
use crate::format::{
    aead_decrypt, aead_encrypt, chunk_aad, chunk_blob_name, compute_dedup_tag, create_header,
    drop_blob_name, index_aad, inspect_drop_blob_header, parse_tags_blob, probe_decoy_header,
    random_decoy_block, seal_decoy_block, seal_drop_blob, seal_header, unlock_header,
    unseal_drop_blob, BlobLoc, Catalog, HeaderPrefix, IndexFileEntry, KdfParams, StreamingDedupTag,
    Superblock, VaultIndex, VaultSecrets, CHUNK_SIZE, HEADER_LEN, HEADER_WITH_DECOY_LEN, LOG_START,
    SLOT_SIZE, TAGS_MAGIC,
};
use crate::path::{
    ancestor_dirs, fold_key, fold_prefix_case, numbered_collision_path, parent_path, validate_path,
};
use crate::winlock::{self, FileIdentity};
use rand_core::{OsRng, RngCore};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

pub const SENTINEL_TAG: [u8; 32] = [0u8; 32];

#[derive(Debug, Clone)]
pub struct VaultConfig {
    pub data_dir: PathBuf,
}

impl Default for VaultConfig {
    fn default() -> Self {
        Self {
            data_dir: dpapi::default_data_dir(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileMeta {
    pub file_id: [u8; 16],
    pub name: String,
    pub size: u64,
    pub mtime_ms: u64,
    pub chunk_count: usize,
    pub is_sentinel_tag: bool,
}

#[derive(Debug, Clone)]
pub struct DropMeta {
    pub entry_id: [u8; 16],
    pub plaintext_len: u64,
    pub blob_len: u64,
    pub commit_time_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropOutcome {
    Added { entry_id: [u8; 16] },
    Duplicate,
}

#[derive(Debug, Clone, Default)]
pub struct MergeReport {
    pub added: Vec<String>,
    pub duplicates: usize,
    pub rejected: Vec<[u8; 16]>,
}

#[derive(Debug, Clone, Copy)]
pub struct CompactionStats {
    pub file_len: u64,
    pub live_bytes: u64,
    pub dead_bytes: u64,
}

impl CompactionStats {
    pub fn should_compact_at_lock(&self) -> bool {
        self.dead_bytes.saturating_mul(4) > self.file_len
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn file_mtime_ms(file: &File) -> u64 {
    file.metadata()
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_exact_at(file: &mut File, offset: u64, len: usize) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn write_all_at(file: &mut File, offset: u64, data: &[u8]) -> Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(data)?;
    Ok(())
}

/// Source payload for `Vault::import_items_streaming`: either a real-disk file path or in-memory bytes.
pub enum ImportItemSource<'a> {
    Path(&'a Path),
    Bytes(&'a [u8]),
}

pub struct PreEncryptedImport {
    pub stored_name: String,
    pub file_id: [u8; 16],
    pub file_key: Zeroizing<[u8; 32]>,
    pub size: u64,
    pub mtime_ms: u64,
    pub tag: [u8; 32],
    pub chunks: Vec<([u8; 16], Vec<u8>)>,
}

/// Reads and parses valid superblocks from the 1024-byte header area, sorted newest-first.
fn load_superblocks_sorted(file: &mut File) -> Result<(Vec<Superblock>, u64)> {
    let file_len = file.metadata()?.len();
    if file_len < LOG_START {
        return Err(VaultError::Corrupt(
            "container shorter than 1024-byte superblock area".into(),
        ));
    }
    let mut slots_buf = [0u8; SLOT_SIZE * 2];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut slots_buf)?;

    let mut sbs = Vec::with_capacity(2);
    for slot_idx in 0..2 {
        let slice: &[u8; SLOT_SIZE] = slots_buf[slot_idx * SLOT_SIZE..(slot_idx + 1) * SLOT_SIZE]
            .try_into()
            .unwrap();
        if let Ok(sb) = Superblock::parse(slot_idx, slice) {
            if let Some(cat_end) = sb.catalog_offset.checked_add(sb.catalog_length) {
                if sb.catalog_offset >= LOG_START && cat_end <= file_len {
                    sbs.push(sb);
                }
            }
        }
    }
    sbs.sort_by(|a, b| b.sequence.cmp(&a.sequence));
    Ok((sbs, file_len))
}

/// Loads the newest valid (Superblock, Catalog, file_len) from the container file.
/// Parses only the newest valid slot's catalog (falling back to the older slot only on corruption).
fn load_latest_state(file: &mut File) -> Result<(Superblock, Catalog, u64)> {
    let (sbs, file_len) = load_superblocks_sorted(file)?;
    for sb in sbs {
        let cat_len_usize: usize = match sb.catalog_length.try_into() {
            Ok(v) => v,
            Err(_) => continue,
        };
        let cat_bytes = match read_exact_at(file, sb.catalog_offset, cat_len_usize) {
            Ok(b) => b,
            Err(_) => continue,
        };
        if let Ok(catalog) = Catalog::parse(&cat_bytes, file_len) {
            return Ok((sb, catalog, file_len));
        }
    }
    Err(VaultError::Corrupt(
        "no valid superblock+catalog slot found".into(),
    ))
}

fn valid_log_end(sb: &Superblock, catalog: &Catalog) -> u64 {
    let cat_end = sb.catalog_offset.saturating_add(sb.catalog_length);
    LOG_START.max(cat_end).max(catalog.max_blob_end())
}

fn read_blob(file: &mut File, catalog: &Catalog, name: &str) -> Result<Vec<u8>> {
    let loc = catalog
        .entries
        .get(name)
        .ok_or_else(|| VaultError::Corrupt(format!("missing blob '{name}'")))?;
    let len: usize = loc
        .length
        .try_into()
        .map_err(|_| VaultError::Corrupt("blob length overflow".into()))?;
    read_exact_at(file, loc.offset, len)
}

fn decrypt_index_from_file(
    file: &mut File,
    catalog: &Catalog,
    container_id: &[u8; 16],
    index_key: &[u8; 32],
) -> Result<VaultIndex> {
    let enc = read_blob(file, catalog, "i")?;
    let aad = index_aad(container_id);
    let plain = aead_decrypt(index_key, &enc, &aad)?;
    VaultIndex::parse_plaintext(&plain)
}

/// An unlocked `.lfb` container. All key material is zeroized on drop.
pub struct Vault {
    path: PathBuf,
    config: VaultConfig,
    file: File,
    identity: FileIdentity,
    slot: Superblock,
    catalog: Catalog,
    prefix: HeaderPrefix,
    secrets: VaultSecrets,
    index: VaultIndex,
    file_len: u64,
    // O(1) in-memory path lookups (kept in sync on open/refresh/commit)
    file_map: std::collections::HashMap<String, usize>,
    dir_set: HashSet<String>,
    dir_files: std::collections::HashMap<String, Vec<usize>>,
    dir_subdirs: std::collections::HashMap<String, Vec<String>>,
}

fn build_vault_lookups(
    index: &VaultIndex,
) -> (
    std::collections::HashMap<String, usize>,
    HashSet<String>,
    std::collections::HashMap<String, Vec<usize>>,
    std::collections::HashMap<String, Vec<String>>,
) {
    let mut file_map = std::collections::HashMap::with_capacity(index.files.len());
    let mut dir_set: HashSet<String> = HashSet::with_capacity(index.dirs.len() + 64);
    let mut dir_files: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    let mut dir_subdirs_seen: std::collections::HashMap<String, HashSet<String>> =
        std::collections::HashMap::new();
    let mut dir_subdirs: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();

    let mut register_dir = |full_dir: &str| {
        let mut cur = full_dir;
        while !cur.is_empty() {
            let ck = fold_key(cur);
            if !dir_set.insert(ck) {
                break;
            }
            let (parent, seg) = match cur.rsplit_once('/') {
                Some((p, s)) => (fold_key(p), s),
                None => (String::new(), cur),
            };
            let sk = fold_key(seg);
            if dir_subdirs_seen
                .entry(parent.clone())
                .or_default()
                .insert(sk)
            {
                dir_subdirs.entry(parent).or_default().push(seg.to_string());
            }
            cur = match cur.rsplit_once('/') {
                Some((p, _)) => p,
                None => "",
            };
        }
    };

    for d in &index.dirs {
        register_dir(d);
    }
    for (idx, f) in index.files.iter().enumerate() {
        let fk = fold_key(&f.name);
        file_map.insert(fk, idx);
        let parent_key = match f.name.rsplit_once('/') {
            Some((p, _)) => {
                register_dir(p);
                fold_key(p)
            }
            None => String::new(),
        };
        dir_files.entry(parent_key).or_default().push(idx);
    }

    (file_map, dir_set, dir_files, dir_subdirs)
}

impl Vault {
    /// Creates a brand new `.lfb` container at `path` with the given password and KDF parameters.
    pub fn create(
        path: impl AsRef<Path>,
        password: &[u8],
        kdf: KdfParams,
        config: VaultConfig,
    ) -> Result<Self> {
        Self::create_with_decoy(path, password, kdf, config, None)
    }

    pub fn create_with_decoy(
        path: impl AsRef<Path>,
        password: &[u8],
        kdf: KdfParams,
        config: VaultConfig,
        decoy: Option<(&[u8], &str)>,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some((dpw, _)) = decoy {
            if dpw == password {
                return Err(VaultError::InvalidParams(
                    "decoy password must differ from vault password".into(),
                ));
            }
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let (mut header_bytes, prefix, secrets) = create_header(password, kdf)?;
        let decoy_block = match decoy {
            Some((dpw, theme)) => seal_decoy_block(prefix.container_id, kdf, dpw, theme)?,
            None => random_decoy_block(),
        };
        header_bytes.extend_from_slice(&decoy_block);
        let mut file = winlock::open_shared(&path, true, true)?;
        let identity = winlock::file_identity(&file)?;

        let index = VaultIndex::default();
        let index_plain = index.serialize_plaintext()?;
        let index_blob = aead_encrypt(&secrets.index_key, &index_plain, &index_aad(&prefix.container_id))?;
        let tags_blob = index.serialize_tags_blob();

        // Reserve 1024 bytes for slots 0 & 1
        write_all_at(&mut file, 0, &[0u8; SLOT_SIZE * 2])?;

        let mut offset = LOG_START;
        let mut catalog = Catalog::default();

        write_all_at(&mut file, offset, &index_blob)?;
        catalog.entries.insert(
            "i".into(),
            BlobLoc {
                offset,
                length: index_blob.len() as u64,
            },
        );
        offset += index_blob.len() as u64;

        write_all_at(&mut file, offset, &tags_blob)?;
        catalog.entries.insert(
            "t".into(),
            BlobLoc {
                offset,
                length: tags_blob.len() as u64,
            },
        );
        offset += tags_blob.len() as u64;

        let cat_bytes = catalog.serialize()?;
        let cat_offset = offset;
        write_all_at(&mut file, cat_offset, &cat_bytes)?;
        file.sync_data()?;

        let slot = Superblock {
            slot_index: 0,
            sequence: 1,
            catalog_offset: cat_offset,
            catalog_length: cat_bytes.len() as u64,
            header_bytes,
        };
        let slot_bytes = slot.serialize()?;
        write_all_at(&mut file, 0, &slot_bytes)?;
        file.sync_data()?;

        let file_len = cat_offset + cat_bytes.len() as u64;

        let (file_map, dir_set, dir_files, dir_subdirs) = build_vault_lookups(&index);
        let mut vault = Self {
            path,
            config,
            file,
            identity,
            slot,
            catalog,
            prefix,
            secrets,
            index,
            file_len,
            file_map,
            dir_set,
            dir_files,
            dir_subdirs,
        };
        vault.write_dpapi_material()?;
        Ok(vault)
    }

    /// Opens and unlocks an existing `.lfb` container.
    /// Writes the DPAPI dedup key and public-key pin on unlock.
    pub fn open(
        path: impl AsRef<Path>,
        password: &[u8],
        config: VaultConfig,
    ) -> Result<Self> {
        Self::open_internal(path, password, config, true)
    }

    /// Opens an ephemeral `.lfb` container (e.g. a temporary decoy session) without writing any
    /// DPAPI key or public-key pin files to disk.
    pub fn open_ephemeral(
        path: impl AsRef<Path>,
        password: &[u8],
        config: VaultConfig,
    ) -> Result<Self> {
        Self::open_internal(path, password, config, false)
    }

    fn open_internal(
        path: impl AsRef<Path>,
        password: &[u8],
        config: VaultConfig,
        write_dpapi: bool,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut file = winlock::open_shared(&path, true, false)?;
        let identity = winlock::file_identity(&file)?;
        let (slot, catalog, file_len) = load_latest_state(&mut file)?;
        let (prefix, secrets) = unlock_header(&slot.header_bytes, password)?;
        let index = decrypt_index_from_file(&mut file, &catalog, &prefix.container_id, &secrets.index_key)?;

        let (file_map, dir_set, dir_files, dir_subdirs) = build_vault_lookups(&index);
        let mut vault = Self {
            path,
            config,
            file,
            identity,
            slot,
            catalog,
            prefix,
            secrets,
            index,
            file_len,
            file_map,
            dir_set,
            dir_files,
            dir_subdirs,
        };
        if write_dpapi {
            vault.write_dpapi_material()?;
        }
        Ok(vault)
    }

    /// Probes whether `password` matches a configured decoy password on `path` without unlocking
    /// or modifying the real container.
    pub fn probe_decoy(path: impl AsRef<Path>, password: &[u8]) -> Result<Option<String>> {
        let mut file = winlock::open_shared(path.as_ref(), false, false)?;
        let (slot, _catalog, _file_len) = load_latest_state(&mut file)?;
        probe_decoy_header(&slot.header_bytes, password)
    }

    fn rebuild_lookups(&mut self) {
        let (fm, ds, df, dsub) = build_vault_lookups(&self.index);
        self.file_map = fm;
        self.dir_set = ds;
        self.dir_files = df;
        self.dir_subdirs = dsub;
    }

    fn write_dpapi_material(&mut self) -> Result<()> {
        let key_path = dpapi::dedup_key_path(&self.config.data_dir, &self.prefix.container_id);
        dpapi::write_protected_file(&key_path, &*self.secrets.dedup_key)?;
        let pin_path = dpapi::pubkey_pin_path(&self.config.data_dir, &self.prefix.container_id);
        dpapi::write_protected_file(&pin_path, &self.prefix.public_key)?;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn config(&self) -> &VaultConfig {
        &self.config
    }

    pub fn container_id(&self) -> [u8; 16] {
        self.prefix.container_id
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.prefix.public_key
    }

    pub fn sequence(&self) -> u64 {
        self.slot.sequence
    }

    pub fn compaction_stats(&self) -> CompactionStats {
        let live_bytes = self
            .catalog
            .live_blob_bytes()
            .saturating_add(self.slot.catalog_length)
            .saturating_add(LOG_START);
        let dead_bytes = self.file_len.saturating_sub(live_bytes);
        CompactionStats {
            file_len: self.file_len,
            live_bytes,
            dead_bytes,
        }
    }

    /// Re-acquires the exclusive write lock, checking if another handle compacted and swapped the file.
    /// Refreshes slot, catalog, and index if sequence changed.
    fn with_tx_lock<F, T>(&mut self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Self) -> Result<T>,
    {
        loop {
            let guard = winlock::lock_tx_exclusive(&self.file)?;
            // Check whether the path on disk now points to a different file (post-compaction swap)
            let disk_file = winlock::open_shared(&self.path, false, false)?;
            let disk_id = winlock::file_identity(&disk_file)?;
            drop(disk_file);
            if disk_id != self.identity {
                drop(guard);
                self.file = winlock::open_shared(&self.path, true, false)?;
                self.identity = winlock::file_identity(&self.file)?;
                continue;
            }

            // Fast-path: read only the 1 KiB superblocks; skip parsing the full Catalog when unchanged.
            let (sbs, latest_len) = load_superblocks_sorted(&mut self.file)?;
            let top_seq = sbs.first().map(|s| s.sequence);
            if top_seq == Some(self.slot.sequence) {
                self.file_len = latest_len;
            } else {
                let (latest_slot, latest_cat, latest_len) = load_latest_state(&mut self.file)?;
                let seq_changed = latest_slot.sequence != self.slot.sequence;
                self.slot = latest_slot;
                self.catalog = latest_cat;
                self.file_len = latest_len;
                if seq_changed {
                    self.index = decrypt_index_from_file(
                        &mut self.file,
                        &self.catalog,
                        &self.prefix.container_id,
                        &self.secrets.index_key,
                    )?;
                    self.rebuild_lookups();
                }
            }

            // Truncate any abandoned bytes left by a crashed transaction before appending
            let valid_end = valid_log_end(&self.slot, &self.catalog);
            if self.file_len > valid_end {
                self.file.set_len(valid_end)?;
                self.file_len = valid_end;
            }

            let res = f(self);
            drop(guard);
            return res;
        }
    }

    /// Commits staged blobs + updated catalog + optional index/tags update in one atomic slot flip.
    fn commit_changes(
        &mut self,
        new_blobs: Vec<(String, Vec<u8>)>,
        remove_blobs: &[String],
        index_changed: bool,
        new_header: Option<Vec<u8>>,
    ) -> Result<()> {
        let mut offset = valid_log_end(&self.slot, &self.catalog);
        let mut next_catalog = self.catalog.clone();

        for name in remove_blobs {
            next_catalog.entries.remove(name);
        }

        // Write new chunks / drop blobs first
        for (name, bytes) in new_blobs {
            write_all_at(&mut self.file, offset, &bytes)?;
            next_catalog.entries.insert(
                name,
                BlobLoc {
                    offset,
                    length: bytes.len() as u64,
                },
            );
            offset += bytes.len() as u64;
        }

        // Write i and t after chunks if index changed
        if index_changed {
            let index_plain = self.index.serialize_plaintext()?;
            let index_blob = aead_encrypt(
                &self.secrets.index_key,
                &index_plain,
                &index_aad(&self.prefix.container_id),
            )?;
            write_all_at(&mut self.file, offset, &index_blob)?;
            next_catalog.entries.insert(
                "i".into(),
                BlobLoc {
                    offset,
                    length: index_blob.len() as u64,
                },
            );
            offset += index_blob.len() as u64;

            let tags_blob = self.index.serialize_tags_blob();
            write_all_at(&mut self.file, offset, &tags_blob)?;
            next_catalog.entries.insert(
                "t".into(),
                BlobLoc {
                    offset,
                    length: tags_blob.len() as u64,
                },
            );
            offset += tags_blob.len() as u64;
        }

        let (cat_offset, cat_len) = if index_changed || !remove_blobs.is_empty() || offset != valid_log_end(&self.slot, &self.catalog) {
            let cat_bytes = next_catalog.serialize()?;
            let c_off = offset;
            write_all_at(&mut self.file, c_off, &cat_bytes)?;
            offset += cat_bytes.len() as u64;
            self.file.sync_data()?;
            (c_off, cat_bytes.len() as u64)
        } else {
            (self.slot.catalog_offset, self.slot.catalog_length)
        };

        let next_slot_idx = self.slot.slot_index ^ 1;
        let next_sb = Superblock {
            slot_index: next_slot_idx,
            sequence: self.slot.sequence + 1,
            catalog_offset: cat_offset,
            catalog_length: cat_len,
            header_bytes: new_header.unwrap_or_else(|| self.slot.header_bytes.clone()),
        };
        let sb_bytes = next_sb.serialize()?;
        write_all_at(&mut self.file, (next_slot_idx * SLOT_SIZE) as u64, &sb_bytes)?;
        self.file.sync_data()?;

        self.slot = next_sb;
        self.catalog = next_catalog;
        self.file_len = offset.max(self.file_len);
        if index_changed {
            self.rebuild_lookups();
        }
        Ok(())
    }

    /// Verifies `password` against the active header slot without modifying the container.
    pub fn verify_password(&self, password: &[u8]) -> Result<()> {
        let (_prefix, _secrets) = unlock_header(&self.slot.header_bytes, password)?;
        Ok(())
    }

    /// Changes the container password, generating a fresh salt and master key while preserving
    /// all inner secrets and any existing decoy trailer, rewriting only the header slot.
    pub fn change_password(&mut self, new_password: &[u8], new_kdf: Option<KdfParams>) -> Result<()> {
        let kdf = new_kdf.unwrap_or(self.prefix.kdf);
        kdf.validate()?;
        self.with_tx_lock(|v| {
            let (mut new_header, new_prefix) = seal_header(
                v.prefix.container_id,
                v.prefix.public_key,
                &v.secrets,
                new_password,
                kdf,
            )?;
            if v.slot.header_bytes.len() == HEADER_WITH_DECOY_LEN {
                new_header.extend_from_slice(&v.slot.header_bytes[HEADER_LEN..HEADER_WITH_DECOY_LEN]);
            }
            v.commit_changes(Vec::new(), &[], false, Some(new_header))?;
            // Immediately wipe the inactive superblock slot so the revoked password cannot unlock it!
            let old_slot_idx = v.slot.slot_index ^ 1;
            write_all_at(&mut v.file, (old_slot_idx * SLOT_SIZE) as u64, &[0u8; SLOT_SIZE])?;
            v.file.sync_data()?;
            v.prefix = new_prefix;
            Ok(())
        })
    }

    /// Configures or clears the decoy password & theme inside the header slot (requires verifying
    /// the real vault password first). Clearing replaces the decoy trailer with indistinguishable random bytes.
    pub fn set_decoy(
        &mut self,
        current_password: &[u8],
        decoy: Option<(&[u8], &str)>,
    ) -> Result<()> {
        self.verify_password(current_password)?;
        if let Some((dpw, _)) = decoy {
            if dpw == current_password {
                return Err(VaultError::InvalidParams(
                    "decoy password must differ from vault password".into(),
                ));
            }
        }
        self.with_tx_lock(|v| {
            let decoy_block = match decoy {
                Some((dpw, theme)) => {
                    seal_decoy_block(v.prefix.container_id, v.prefix.kdf, dpw, theme)?
                }
                None => random_decoy_block(),
            };
            let mut new_header = v.slot.header_bytes[0..HEADER_LEN].to_vec();
            new_header.extend_from_slice(&decoy_block);
            v.commit_changes(Vec::new(), &[], false, Some(new_header))?;
            // Immediately wipe the inactive superblock slot so the old/removed decoy trailer is erased!
            let old_slot_idx = v.slot.slot_index ^ 1;
            write_all_at(&mut v.file, (old_slot_idx * SLOT_SIZE) as u64, &[0u8; SLOT_SIZE])?;
            v.file.sync_data()?;
            Ok(())
        })
    }

    /// Commits already-written blob locations + updated catalog + optional index/tags in one atomic slot flip.
    fn commit_prewritten_blobs(
        &mut self,
        prewritten: Vec<(String, BlobLoc)>,
        end_offset: u64,
        remove_blobs: &[String],
        index_changed: bool,
        new_header: Option<Vec<u8>>,
    ) -> Result<()> {
        let mut offset = end_offset;
        let mut next_catalog = self.catalog.clone();

        for name in remove_blobs {
            next_catalog.entries.remove(name);
        }
        for (name, loc) in prewritten {
            next_catalog.entries.insert(name, loc);
        }

        if index_changed {
            let index_plain = self.index.serialize_plaintext()?;
            let index_blob = aead_encrypt(
                &self.secrets.index_key,
                &index_plain,
                &index_aad(&self.prefix.container_id),
            )?;
            write_all_at(&mut self.file, offset, &index_blob)?;
            next_catalog.entries.insert(
                "i".into(),
                BlobLoc {
                    offset,
                    length: index_blob.len() as u64,
                },
            );
            offset += index_blob.len() as u64;

            let tags_blob = self.index.serialize_tags_blob();
            write_all_at(&mut self.file, offset, &tags_blob)?;
            next_catalog.entries.insert(
                "t".into(),
                BlobLoc {
                    offset,
                    length: tags_blob.len() as u64,
                },
            );
            offset += tags_blob.len() as u64;
        }

        let (cat_offset, cat_len) =
            if index_changed || !remove_blobs.is_empty() || offset != valid_log_end(&self.slot, &self.catalog) {
                let cat_bytes = next_catalog.serialize()?;
                let c_off = offset;
                write_all_at(&mut self.file, c_off, &cat_bytes)?;
                offset += cat_bytes.len() as u64;
                self.file.sync_data()?;
                (c_off, cat_bytes.len() as u64)
            } else {
                (self.slot.catalog_offset, self.slot.catalog_length)
            };

        let next_slot_idx = self.slot.slot_index ^ 1;
        let next_sb = Superblock {
            slot_index: next_slot_idx,
            sequence: self.slot.sequence + 1,
            catalog_offset: cat_offset,
            catalog_length: cat_len,
            header_bytes: new_header.unwrap_or_else(|| self.slot.header_bytes.clone()),
        };
        let sb_bytes = next_sb.serialize()?;
        write_all_at(&mut self.file, (next_slot_idx * SLOT_SIZE) as u64, &sb_bytes)?;
        self.file.sync_data()?;

        self.slot = next_sb;
        self.catalog = next_catalog;
        self.file_len = offset.max(self.file_len);
        if index_changed {
            self.rebuild_lookups();
        }
        Ok(())
    }

    /// Recomputes any sentinel all-zero tags up to `max_bytes_budget` bytes of file data read,
    /// streaming 1 MiB at a time (constant ~1 MiB RAM even on multi-GB files) and skipping
    /// bundle assets (`bundles/...`) which are never deduplicated against sealed drops.
    pub fn recompute_sentinel_tags(&mut self, max_bytes_budget: u64) -> Result<usize> {
        let targets: Vec<(usize, u64)> = self
            .index
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.tag == SENTINEL_TAG && !fold_key(&f.name).starts_with("bundles/")
            })
            .map(|(i, f)| (i, f.size))
            .collect();
        if targets.is_empty() {
            return Ok(0);
        }

        let mut updated = 0usize;
        let mut budget_used = 0u64;
        let mut computed: Vec<([u8; 16], [u8; 32])> = Vec::new();
        for (idx, size) in targets {
            if updated > 0 && budget_used.saturating_add(size) > max_bytes_budget {
                break;
            }
            let file_id = self.index.files[idx].file_id;
            let file_key = self.index.files[idx].file_key.clone();
            let chunk_ids = self.index.files[idx].chunks.clone();
            let total = chunk_ids.len() as u32;
            let mut hasher = StreamingDedupTag::new(&self.secrets.dedup_key);
            for (cidx, cid) in chunk_ids.iter().enumerate() {
                let blob_name = chunk_blob_name(cid);
                let enc = read_blob(&mut self.file, &self.catalog, &blob_name)?;
                let aad = chunk_aad(&file_id, cid, cidx as u32, total);
                let plain = aead_decrypt(&file_key, &enc, &aad)?;
                hasher.update(&plain);
            }
            let tag = hasher.finalize();
            computed.push((file_id, tag));
            budget_used = budget_used.saturating_add(size.max(1));
            updated += 1;
        }

        if computed.is_empty() {
            return Ok(0);
        }

        self.with_tx_lock(|v| {
            let mut changed = false;
            for (fid, tag) in computed {
                if let Some(entry) = v.index.files.iter_mut().find(|f| f.file_id == fid) {
                    if entry.tag == SENTINEL_TAG {
                        entry.tag = tag;
                        changed = true;
                    }
                }
            }
            if changed {
                v.commit_changes(Vec::new(), &[], true, None)?;
            }
            Ok(updated)
        })
    }

    pub fn list_files(&self) -> Vec<FileMeta> {
        self.index
            .files
            .iter()
            .map(|f| FileMeta {
                file_id: f.file_id,
                name: f.name.clone(),
                size: f.size,
                mtime_ms: f.mtime_ms,
                chunk_count: f.chunks.len(),
                is_sentinel_tag: f.tag == SENTINEL_TAG,
            })
            .collect()
    }

    pub fn list_dirs(&self) -> Vec<String> {
        self.index.dirs.clone()
    }

    /// Returns direct child subdirectory names and file metadata for `dir_rel` in O(children).
    pub fn list_dir_children(&self, dir_rel: &str) -> (Vec<String>, Vec<FileMeta>) {
        let key = fold_key(dir_rel.trim_matches('/'));
        let subdirs = self.dir_subdirs.get(&key).cloned().unwrap_or_default();
        let files = self
            .dir_files
            .get(&key)
            .map(|idxs| {
                idxs.iter()
                    .map(|&i| {
                        let f = &self.index.files[i];
                        FileMeta {
                            file_id: f.file_id,
                            name: f.name.clone(),
                            size: f.size,
                            mtime_ms: f.mtime_ms,
                            chunk_count: f.chunks.len(),
                            is_sentinel_tag: f.tag == SENTINEL_TAG,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        (subdirs, files)
    }

    pub fn stat(&self, path: &str) -> Result<Option<FileMeta>> {
        validate_path(path)?;
        let key = fold_key(path);
        Ok(self.file_map.get(&key).map(|&idx| {
            let f = &self.index.files[idx];
            FileMeta {
                file_id: f.file_id,
                name: f.name.clone(),
                size: f.size,
                mtime_ms: f.mtime_ms,
                chunk_count: f.chunks.len(),
                is_sentinel_tag: f.tag == SENTINEL_TAG,
            }
        }))
    }

    pub fn dir_exists(&self, path: &str) -> Result<bool> {
        validate_path(path)?;
        let key = fold_key(path);
        Ok(self.dir_set.contains(&key))
    }

    /// Returns `(file_id, chunk_id)` for a file's chunk without reading or decrypting it.
    pub fn chunk_key(&self, path: &str, chunk_index: usize) -> Result<([u8; 16], [u8; 16])> {
        validate_path(path)?;
        let key = fold_key(path);
        let &idx = self
            .file_map
            .get(&key)
            .ok_or_else(|| VaultError::NotFound(path.into()))?;
        let entry = &self.index.files[idx];
        let cid = *entry
            .chunks
            .get(chunk_index)
            .ok_or_else(|| VaultError::NotFound(format!("chunk {chunk_index} out of range")))?;
        Ok((entry.file_id, cid))
    }

    /// Reads a single decrypted chunk by file path and chunk index (used by `vault-mount` LRU cache).
    /// Zero-clones `entry.chunks` so multi-GB files with thousands of chunks read at peak speed.
    pub fn read_chunk(&mut self, path: &str, chunk_index: usize) -> Result<([u8; 16], [u8; 16], Zeroizing<Vec<u8>>)> {
        validate_path(path)?;
        let key = fold_key(path);
        let &idx = self
            .file_map
            .get(&key)
            .ok_or_else(|| VaultError::NotFound(path.into()))?;
        let entry = &self.index.files[idx];
        let total_chunks = entry.chunks.len();
        if chunk_index >= total_chunks {
            return Err(VaultError::NotFound(format!(
                "chunk {chunk_index} out of range for '{path}'"
            )));
        }
        let file_id = entry.file_id;
        let chunk_id = entry.chunks[chunk_index];
        let file_key = entry.file_key.clone();
        let blob_name = chunk_blob_name(&chunk_id);
        let enc = read_blob(&mut self.file, &self.catalog, &blob_name)?;
        let aad = chunk_aad(&file_id, &chunk_id, chunk_index as u32, total_chunks as u32);
        let plain = aead_decrypt(&file_key, &enc, &aad)?;
        Ok((file_id, chunk_id, plain))
    }

    /// Reads an entire file into a `Zeroizing<Vec<u8>>`.
    pub fn read_file(&mut self, path: &str) -> Result<Zeroizing<Vec<u8>>> {
        validate_path(path)?;
        let key = fold_key(path);
        let &idx = self
            .file_map
            .get(&key)
            .ok_or_else(|| VaultError::NotFound(path.into()))?;
        let entry = self.index.files[idx].clone();
        let mut out = Zeroizing::new(Vec::with_capacity(entry.size as usize));
        let total = entry.chunks.len() as u32;
        for (idx, chunk_id) in entry.chunks.iter().enumerate() {
            let blob_name = chunk_blob_name(chunk_id);
            let enc = read_blob(&mut self.file, &self.catalog, &blob_name)?;
            let aad = chunk_aad(&entry.file_id, chunk_id, idx as u32, total);
            let plain = aead_decrypt(&entry.file_key, &enc, &aad)?;
            out.extend_from_slice(&plain);
        }
        if out.len() as u64 != entry.size {
            return Err(VaultError::Corrupt(format!(
                "decrypted size {} != index size {}",
                out.len(),
                entry.size
            )));
        }
        Ok(out)
    }

    fn all_existing_paths(&self) -> Vec<String> {
        let mut paths = Vec::with_capacity(self.index.dirs.len() + self.index.files.len());
        paths.extend(self.index.dirs.iter().cloned());
        for f in &self.index.files {
            if let Some(p) = parent_path(&f.name) {
                paths.push(p.to_string());
            }
        }
        paths
    }

    fn ensure_ancestors_in_index(&mut self, path: &str) {
        let existing_dirs: HashSet<String> = self.index.dirs.iter().map(|d| fold_key(d)).collect();
        let mut to_add = Vec::new();
        for anc in ancestor_dirs(path) {
            if !existing_dirs.contains(&fold_key(&anc)) {
                to_add.push(anc);
            }
        }
        for d in to_add {
            self.index.dirs.push(d);
        }
    }

    /// Writes (creates or replaces) a file with full re-encryption and fresh random chunk IDs.
    pub fn write_file(&mut self, path: &str, data: &[u8]) -> Result<String> {
        self.write_file_opts(path, data, None, false, None)
    }

    /// Writes a file with optional dirty-chunk hints (for `vault-mount` RAM buffers) and
    /// optional sentinel all-zero tag for deferred tag recomputation.
    pub fn write_file_opts(
        &mut self,
        path: &str,
        data: &[u8],
        dirty_chunks: Option<&[bool]>,
        use_sentinel_tag: bool,
        mtime_override: Option<u64>,
    ) -> Result<String> {
        validate_path(path)?;
        self.with_tx_lock(|v| {
            let folded = fold_prefix_case(path, v.all_existing_paths())?;
            let key = fold_key(&folded);

            // Refuse writing a file where a directory already exists
            if v.dir_exists(&folded)? {
                return Err(VaultError::IsDirectory(folded));
            }
            // Refuse writing beneath an existing file
            for anc in ancestor_dirs(&folded) {
                let ak = fold_key(&anc);
                if v.index.files.iter().any(|f| fold_key(&f.name) == ak) {
                    return Err(VaultError::NotDirectory(anc));
                }
            }

            let tag = if use_sentinel_tag {
                SENTINEL_TAG
            } else {
                compute_dedup_tag(&v.secrets.dedup_key, data)
            };
            let mtime_ms = mtime_override.unwrap_or_else(now_ms);
            let new_total = if data.is_empty() {
                0usize
            } else {
                data.len().div_ceil(CHUNK_SIZE)
            };

            let existing_pos = v.index.files.iter().position(|f| fold_key(&f.name) == key);
            let mut offset = valid_log_end(&v.slot, &v.catalog);
            let mut prewritten: Vec<(String, BlobLoc)> = Vec::with_capacity(new_total);
            let mut remove_blobs = Vec::new();

            let (file_id, file_key, chunk_ids, stored_name) = if let Some(pos) = existing_pos {
                let old = v.index.files[pos].clone();
                let same_count = old.chunks.len() == new_total;
                let can_partial = same_count && dirty_chunks.is_some();

                let mut next_chunks = Vec::with_capacity(new_total);
                if can_partial {
                    let dirty = dirty_chunks.unwrap();
                    let size_changed = old.size != data.len() as u64;
                    for idx in 0..new_total {
                        let is_last = idx + 1 == new_total;
                        let must_write = dirty.get(idx).copied().unwrap_or(true)
                            || (size_changed && is_last);
                        if must_write {
                            let mut cid = [0u8; 16];
                            OsRng.fill_bytes(&mut cid);
                            let start = idx * CHUNK_SIZE;
                            let end = (start + CHUNK_SIZE).min(data.len());
                            let aad = chunk_aad(&old.file_id, &cid, idx as u32, new_total as u32);
                            let enc = aead_encrypt(&old.file_key, &data[start..end], &aad)?;
                            write_all_at(&mut v.file, offset, &enc)?;
                            prewritten.push((
                                chunk_blob_name(&cid),
                                BlobLoc {
                                    offset,
                                    length: enc.len() as u64,
                                },
                            ));
                            offset += enc.len() as u64;
                            remove_blobs.push(chunk_blob_name(&old.chunks[idx]));
                            next_chunks.push(cid);
                        } else {
                            next_chunks.push(old.chunks[idx]);
                        }
                    }
                } else {
                    for old_cid in &old.chunks {
                        remove_blobs.push(chunk_blob_name(old_cid));
                    }
                    for (idx, chunk) in data.chunks(CHUNK_SIZE).enumerate() {
                        let mut cid = [0u8; 16];
                        OsRng.fill_bytes(&mut cid);
                        let aad = chunk_aad(&old.file_id, &cid, idx as u32, new_total as u32);
                        let enc = aead_encrypt(&old.file_key, chunk, &aad)?;
                        write_all_at(&mut v.file, offset, &enc)?;
                        prewritten.push((
                            chunk_blob_name(&cid),
                            BlobLoc {
                                offset,
                                length: enc.len() as u64,
                            },
                        ));
                        offset += enc.len() as u64;
                        next_chunks.push(cid);
                    }
                }
                (old.file_id, old.file_key, next_chunks, old.name)
            } else {
                let mut fid = [0u8; 16];
                OsRng.fill_bytes(&mut fid);
                let mut fkey = Zeroizing::new([0u8; 32]);
                OsRng.fill_bytes(&mut *fkey);
                let mut next_chunks = Vec::with_capacity(new_total);
                for (idx, chunk) in data.chunks(CHUNK_SIZE).enumerate() {
                    let mut cid = [0u8; 16];
                    OsRng.fill_bytes(&mut cid);
                    let aad = chunk_aad(&fid, &cid, idx as u32, new_total as u32);
                    let enc = aead_encrypt(&fkey, chunk, &aad)?;
                    write_all_at(&mut v.file, offset, &enc)?;
                    prewritten.push((
                        chunk_blob_name(&cid),
                        BlobLoc {
                            offset,
                            length: enc.len() as u64,
                        },
                    ));
                    offset += enc.len() as u64;
                    next_chunks.push(cid);
                }
                (fid, fkey, next_chunks, folded)
            };

            let new_entry = IndexFileEntry {
                file_id,
                name: stored_name.clone(),
                size: data.len() as u64,
                tag,
                file_key,
                chunks: chunk_ids,
                mtime_ms,
            };

            if let Some(pos) = existing_pos {
                v.index.files[pos] = new_entry;
            } else {
                v.ensure_ancestors_in_index(&stored_name);
                v.index.files.push(new_entry);
            }

            v.commit_prewritten_blobs(prewritten, offset, &remove_blobs, true, None)?;
            Ok(stored_name)
        })
    }

    /// Commits multiple dirty RAM files in a SINGLE atomic vault transaction (1 catalog write,
    /// 1 superblock flip, 10–50x fewer `FlushFileBuffers` calls during tagging or bulk writes!).
    pub fn write_files_batch_opts(
        &mut self,
        batch: &[(&str, &[u8], Option<&[bool]>, bool, Option<u64>)],
    ) -> Result<Vec<String>> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        if batch.len() == 1 {
            let (p, d, dc, sent, mt) = batch[0];
            let name = self.write_file_opts(p, d, dc, sent, mt)?;
            return Ok(vec![name]);
        }
        for (p, _, _, _, _) in batch {
            validate_path(p)?;
        }
        self.with_tx_lock(|v| {
            let mut offset = valid_log_end(&v.slot, &v.catalog);
            let mut prewritten: Vec<(String, BlobLoc)> = Vec::new();
            let mut remove_blobs: Vec<String> = Vec::new();
            let mut out_names: Vec<String> = Vec::with_capacity(batch.len());

            for &(path, data, dirty_chunks, use_sentinel_tag, mtime_override) in batch {
                let folded = fold_prefix_case(path, v.all_existing_paths())?;
                let key = fold_key(&folded);
                if v.dir_exists(&folded)? {
                    return Err(VaultError::IsDirectory(folded));
                }
                for anc in ancestor_dirs(&folded) {
                    let ak = fold_key(&anc);
                    if v.index.files.iter().any(|f| fold_key(&f.name) == ak) {
                        return Err(VaultError::NotDirectory(anc));
                    }
                }

                let tag = if use_sentinel_tag {
                    SENTINEL_TAG
                } else {
                    compute_dedup_tag(&v.secrets.dedup_key, data)
                };
                let mtime_ms = mtime_override.unwrap_or_else(now_ms);
                let new_total = if data.is_empty() {
                    0usize
                } else {
                    data.len().div_ceil(CHUNK_SIZE)
                };
                let existing_pos = v.index.files.iter().position(|f| fold_key(&f.name) == key);

                let (file_id, file_key, chunk_ids, stored_name) = if let Some(pos) = existing_pos {
                    let old = v.index.files[pos].clone();
                    let same_count = old.chunks.len() == new_total;
                    let can_partial = same_count && dirty_chunks.is_some();
                    let mut next_chunks = Vec::with_capacity(new_total);
                    if can_partial {
                        let dirty = dirty_chunks.unwrap();
                        let size_changed = old.size != data.len() as u64;
                        for idx in 0..new_total {
                            let is_last = idx + 1 == new_total;
                            let must_write = dirty.get(idx).copied().unwrap_or(true)
                                || (size_changed && is_last);
                            if must_write {
                                let mut cid = [0u8; 16];
                                OsRng.fill_bytes(&mut cid);
                                let start = idx * CHUNK_SIZE;
                                let end = (start + CHUNK_SIZE).min(data.len());
                                let aad = chunk_aad(&old.file_id, &cid, idx as u32, new_total as u32);
                                let enc = aead_encrypt(&old.file_key, &data[start..end], &aad)?;
                                write_all_at(&mut v.file, offset, &enc)?;
                                prewritten.push((
                                    chunk_blob_name(&cid),
                                    BlobLoc {
                                        offset,
                                        length: enc.len() as u64,
                                    },
                                ));
                                offset += enc.len() as u64;
                                remove_blobs.push(chunk_blob_name(&old.chunks[idx]));
                                next_chunks.push(cid);
                            } else {
                                next_chunks.push(old.chunks[idx]);
                            }
                        }
                    } else {
                        for old_cid in &old.chunks {
                            remove_blobs.push(chunk_blob_name(old_cid));
                        }
                        for (idx, chunk) in data.chunks(CHUNK_SIZE).enumerate() {
                            let mut cid = [0u8; 16];
                            OsRng.fill_bytes(&mut cid);
                            let aad = chunk_aad(&old.file_id, &cid, idx as u32, new_total as u32);
                            let enc = aead_encrypt(&old.file_key, chunk, &aad)?;
                            write_all_at(&mut v.file, offset, &enc)?;
                            prewritten.push((
                                chunk_blob_name(&cid),
                                BlobLoc {
                                    offset,
                                    length: enc.len() as u64,
                                },
                            ));
                            offset += enc.len() as u64;
                            next_chunks.push(cid);
                        }
                    }
                    (old.file_id, old.file_key, next_chunks, old.name)
                } else {
                    let mut fid = [0u8; 16];
                    OsRng.fill_bytes(&mut fid);
                    let mut fkey = Zeroizing::new([0u8; 32]);
                    OsRng.fill_bytes(&mut *fkey);
                    let mut next_chunks = Vec::with_capacity(new_total);
                    for (idx, chunk) in data.chunks(CHUNK_SIZE).enumerate() {
                        let mut cid = [0u8; 16];
                        OsRng.fill_bytes(&mut cid);
                        let aad = chunk_aad(&fid, &cid, idx as u32, new_total as u32);
                        let enc = aead_encrypt(&fkey, chunk, &aad)?;
                        write_all_at(&mut v.file, offset, &enc)?;
                        prewritten.push((
                            chunk_blob_name(&cid),
                            BlobLoc {
                                offset,
                                length: enc.len() as u64,
                            },
                        ));
                        offset += enc.len() as u64;
                        next_chunks.push(cid);
                    }
                    (fid, fkey, next_chunks, folded)
                };

                let new_entry = IndexFileEntry {
                    file_id,
                    name: stored_name.clone(),
                    size: data.len() as u64,
                    tag,
                    file_key,
                    chunks: chunk_ids,
                    mtime_ms,
                };
                if let Some(pos) = existing_pos {
                    v.index.files[pos] = new_entry;
                } else {
                    v.ensure_ancestors_in_index(&stored_name);
                    v.index.files.push(new_entry);
                }
                out_names.push(stored_name);
            }

            v.commit_prewritten_blobs(prewritten, offset, &remove_blobs, true, None)?;
            Ok(out_names)
        })
    }

    /// Streams a local file or directory tree directly into the vault under `vault_prefix`
    /// in 1 MiB chunks (`~2 MiB` peak RAM regardless of whether the bundle is 10 MiB or 5 GiB!),
    /// committing everything in ONE single atomic transaction with 1.00x write amplification.
    pub fn import_local_path_streaming(
        &mut self,
        src_path: &Path,
        vault_prefix: &str,
    ) -> Result<(usize, u64)> {
        let prefix = vault_prefix.trim_matches('/').to_string();
        validate_path(&prefix)?;

        // Collect all (local_path, vault_rel_path, size) pairs up front
        let mut to_copy: Vec<(PathBuf, String, u64)> = Vec::new();
        let mut explicit_dirs: Vec<String> = vec![prefix.clone()];
        if src_path.is_file() {
            let fname = src_path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| VaultError::InvalidPath("invalid file name".into()))?;
            let sz = std::fs::metadata(src_path)?.len();
            to_copy.push((src_path.to_path_buf(), format!("{prefix}/{fname}"), sz));
        } else if src_path.is_dir() {
            let mut stack = vec![(src_path.to_path_buf(), prefix.clone())];
            while let Some((sdir, vdir)) = stack.pop() {
                for ent in std::fs::read_dir(&sdir)?.flatten() {
                    let sp = ent.path();
                    let Ok(meta) = std::fs::symlink_metadata(&sp) else {
                        continue;
                    };
                    if meta.file_type().is_symlink() {
                        continue;
                    }
                    let name = ent.file_name().to_string_lossy().to_string();
                    let vrel = format!("{vdir}/{name}");
                    if validate_path(&vrel).is_err() {
                        continue;
                    }
                    if meta.is_dir() {
                        explicit_dirs.push(vrel.clone());
                        stack.push((sp, vrel));
                    } else if meta.is_file() {
                        to_copy.push((sp, vrel, meta.len()));
                    }
                }
            }
        } else {
            return Err(VaultError::NotFound(src_path.display().to_string()));
        }

        let is_bundle_tree = fold_key(&prefix).starts_with("bundles/");
        let mut total_files = 0usize;
        let mut total_bytes = 0u64;

        self.with_tx_lock(|v| {
            let mut offset = valid_log_end(&v.slot, &v.catalog);
            let mut prewritten: Vec<(String, BlobLoc)> = Vec::new();
            let mut remove_blobs: Vec<String> = Vec::new();
            let mut existing_map: std::collections::HashMap<String, usize> =
                std::collections::HashMap::with_capacity(v.index.files.len() + to_copy.len());
            for (idx, f) in v.index.files.iter().enumerate() {
                existing_map.insert(fold_key(&f.name), idx);
            }
            let mut dir_set: HashSet<String> = v.index.dirs.iter().map(|d| fold_key(d)).collect();
            for d in &explicit_dirs {
                if dir_set.insert(fold_key(d)) {
                    v.index.dirs.push(d.clone());
                }
                for anc in ancestor_dirs(d) {
                    if dir_set.insert(fold_key(&anc)) {
                        v.index.dirs.push(anc);
                    }
                }
            }

            let mut read_buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
            let now = now_ms();

            for (sp, vrel, expected_sz) in &to_copy {
                let mut src_f = File::open(sp)?;
                let actual_sz = src_f.metadata().map(|m| m.len()).unwrap_or(*expected_sz);
                let mtime_ms = file_mtime_ms(&src_f);
                let total_chunks = if actual_sz == 0 {
                    0u32
                } else {
                    actual_sz.div_ceil(CHUNK_SIZE as u64) as u32
                };

                let key = fold_key(vrel);
                let (file_id, file_key, stored_name, replace_pos) =
                    if let Some(&pos) = existing_map.get(&key) {
                        let old = &v.index.files[pos];
                        for old_cid in &old.chunks {
                            remove_blobs.push(chunk_blob_name(old_cid));
                        }
                        (old.file_id, old.file_key.clone(), old.name.clone(), Some(pos))
                    } else {
                        let mut fid = [0u8; 16];
                        OsRng.fill_bytes(&mut fid);
                        let mut fkey = Zeroizing::new([0u8; 32]);
                        OsRng.fill_bytes(&mut *fkey);
                        (fid, fkey, vrel.clone(), None)
                    };

                let mut chunk_ids = Vec::with_capacity(total_chunks as usize);
                let mut hasher = if is_bundle_tree {
                    None
                } else {
                    Some(StreamingDedupTag::new(&v.secrets.dedup_key))
                };
                let mut written_sz = 0u64;
                let mut cidx = 0u32;

                loop {
                    let mut filled = 0usize;
                    while filled < CHUNK_SIZE {
                        let n = src_f.read(&mut read_buf[filled..])?;
                        if n == 0 {
                            break;
                        }
                        filled += n;
                    }
                    if filled == 0 {
                        break;
                    }
                    let slice = &read_buf[..filled];
                    if let Some(ref mut h) = hasher {
                        h.update(slice);
                    }
                    let mut cid = [0u8; 16];
                    OsRng.fill_bytes(&mut cid);
                    let aad = chunk_aad(&file_id, &cid, cidx, total_chunks);
                    let enc = aead_encrypt(&file_key, slice, &aad)?;
                    write_all_at(&mut v.file, offset, &enc)?;
                    prewritten.push((
                        chunk_blob_name(&cid),
                        BlobLoc {
                            offset,
                            length: enc.len() as u64,
                        },
                    ));
                    offset += enc.len() as u64;
                    chunk_ids.push(cid);
                    written_sz += filled as u64;
                    cidx += 1;
                }

                let tag = match hasher {
                    Some(h) => h.finalize(),
                    None => SENTINEL_TAG,
                };
                let entry = IndexFileEntry {
                    file_id,
                    name: stored_name.clone(),
                    size: written_sz,
                    tag,
                    file_key,
                    chunks: chunk_ids,
                    mtime_ms: if mtime_ms > 0 { mtime_ms } else { now },
                };
                if let Some(pos) = replace_pos {
                    v.index.files[pos] = entry;
                } else {
                    for anc in ancestor_dirs(&stored_name) {
                        if dir_set.insert(fold_key(&anc)) {
                            v.index.dirs.push(anc);
                        }
                    }
                    let pos = v.index.files.len();
                    v.index.files.push(entry);
                    existing_map.insert(key, pos);
                }
                total_files += 1;
                total_bytes += written_sz;
            }

            v.commit_prewritten_blobs(prewritten, offset, &remove_blobs, true, None)?;
            Ok((total_files, total_bytes))
        })
    }

    /// Streams an arbitrary batch of `(local_src_path, vault_rel_path)` pairs directly into the
    /// encrypted container 1 MiB at a time in a SINGLE atomic transaction (constant ~2 MiB RAM,
    /// ~1.00x write amplification, exact streaming HMAC dedup tags computed on write -> 0s lock).
    pub fn import_file_list_streaming(
        &mut self,
        pairs: &[(PathBuf, String)],
    ) -> Result<(usize, u64)> {
        let items: Vec<(ImportItemSource<'_>, String)> = pairs
            .iter()
            .map(|(sp, rel)| (ImportItemSource::Path(sp.as_path()), rel.clone()))
            .collect();
        self.import_items_streaming(&items)
    }

    /// Streams an arbitrary batch of `(ImportItemSource, vault_rel_path)` items directly into the
    /// encrypted container in a SINGLE atomic transaction.
    pub fn import_items_streaming(
        &mut self,
        items: &[(ImportItemSource<'_>, String)],
    ) -> Result<(usize, u64)> {
        if items.is_empty() {
            return Ok((0, 0));
        }
        let mut validated: Vec<(usize, String)> = Vec::with_capacity(items.len());
        for (idx, (_, rel)) in items.iter().enumerate() {
            let clean = rel.trim_matches('/').replace('\\', "/");
            validate_path(&clean)?;
            validated.push((idx, clean));
        }

        self.with_tx_lock(|v| {
            let mut existing_map: std::collections::HashMap<String, usize> =
                std::collections::HashMap::with_capacity(v.index.files.len() + validated.len());
            for (idx, f) in v.index.files.iter().enumerate() {
                existing_map.insert(fold_key(&f.name), idx);
            }
            let mut dir_set: std::collections::HashSet<String> =
                v.index.dirs.iter().map(|d| fold_key(d)).collect();

            let mut offset = valid_log_end(&v.slot, &v.catalog);
            let mut prewritten: Vec<(String, BlobLoc)> = Vec::new();
            let mut remove_blobs: Vec<String> = Vec::new();
            let mut total_files = 0usize;
            let mut total_bytes = 0u64;
            let mut read_buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
            let now = now_ms();

            for (item_idx, vrel) in &validated {
                let (mut src_file_opt, mem_slice_opt, actual_sz, mtime_ms) = match &items[*item_idx].0 {
                    ImportItemSource::Path(sp) => {
                        let f = match File::open(sp) {
                            Ok(f) => f,
                            Err(_) => continue,
                        };
                        let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
                        let mt = file_mtime_ms(&f);
                        (Some(f), None, sz, mt)
                    }
                    ImportItemSource::Bytes(buf) => (None, Some(*buf), buf.len() as u64, now),
                };
                let total_chunks = if actual_sz == 0 {
                    0u32
                } else {
                    actual_sz.div_ceil(CHUNK_SIZE as u64) as u32
                };

                let key = fold_key(vrel);
                let is_bundle = key.starts_with("bundles/");
                let (file_id, file_key, stored_name, replace_pos) =
                    if let Some(&pos) = existing_map.get(&key) {
                        let old = &v.index.files[pos];
                        for old_cid in &old.chunks {
                            remove_blobs.push(chunk_blob_name(old_cid));
                        }
                        (old.file_id, old.file_key.clone(), old.name.clone(), Some(pos))
                    } else {
                        let mut fid = [0u8; 16];
                        OsRng.fill_bytes(&mut fid);
                        let mut fkey = Zeroizing::new([0u8; 32]);
                        OsRng.fill_bytes(&mut *fkey);
                        (fid, fkey, vrel.clone(), None)
                    };

                let mut chunk_ids = Vec::with_capacity(total_chunks as usize);
                let mut file_blobs: Vec<(String, BlobLoc)> = Vec::with_capacity(total_chunks as usize);
                let mut hasher = if is_bundle {
                    None
                } else {
                    Some(StreamingDedupTag::new(&v.secrets.dedup_key))
                };
                let mut written_sz = 0u64;
                let mut cidx = 0u32;
                let mut file_offset = offset;
                let mut read_failed = false;

                if let Some(buf) = mem_slice_opt {
                    for slice in buf.chunks(CHUNK_SIZE) {
                        if let Some(ref mut h) = hasher {
                            h.update(slice);
                        }
                        let mut cid = [0u8; 16];
                        OsRng.fill_bytes(&mut cid);
                        let aad = chunk_aad(&file_id, &cid, cidx, total_chunks);
                        let enc = aead_encrypt(&file_key, slice, &aad)?;
                        write_all_at(&mut v.file, file_offset, &enc)?;
                        file_blobs.push((
                            chunk_blob_name(&cid),
                            BlobLoc {
                                offset: file_offset,
                                length: enc.len() as u64,
                            },
                        ));
                        file_offset += enc.len() as u64;
                        chunk_ids.push(cid);
                        written_sz += slice.len() as u64;
                        cidx += 1;
                    }
                } else if let Some(ref mut src_f) = src_file_opt {
                    loop {
                        let mut filled = 0usize;
                        while filled < CHUNK_SIZE {
                            match src_f.read(&mut read_buf[filled..]) {
                                Ok(0) => break,
                                Ok(n) => filled += n,
                                Err(_) => {
                                    read_failed = true;
                                    break;
                                }
                            }
                        }
                        if read_failed || filled == 0 {
                            break;
                        }
                        let slice = &read_buf[..filled];
                        if let Some(ref mut h) = hasher {
                            h.update(slice);
                        }
                        let mut cid = [0u8; 16];
                        OsRng.fill_bytes(&mut cid);
                        let aad = chunk_aad(&file_id, &cid, cidx, total_chunks);
                        let enc = aead_encrypt(&file_key, slice, &aad)?;
                        write_all_at(&mut v.file, file_offset, &enc)?;
                        file_blobs.push((
                            chunk_blob_name(&cid),
                            BlobLoc {
                                offset: file_offset,
                                length: enc.len() as u64,
                            },
                        ));
                        file_offset += enc.len() as u64;
                        chunk_ids.push(cid);
                        written_sz += filled as u64;
                        cidx += 1;
                    }
                }
                if read_failed {
                    // Skip only this unreadable file without aborting the rest of the batch
                    continue;
                }
                offset = file_offset;
                prewritten.extend(file_blobs);

                let tag = match hasher {
                    Some(h) => h.finalize(),
                    None => SENTINEL_TAG,
                };
                let entry = IndexFileEntry {
                    file_id,
                    name: stored_name.clone(),
                    size: written_sz,
                    tag,
                    file_key,
                    chunks: chunk_ids,
                    mtime_ms: if mtime_ms > 0 { mtime_ms } else { now },
                };
                if let Some(pos) = replace_pos {
                    v.index.files[pos] = entry;
                } else {
                    for anc in ancestor_dirs(&stored_name) {
                        if dir_set.insert(fold_key(&anc)) {
                            v.index.dirs.push(anc);
                        }
                    }
                    let pos = v.index.files.len();
                    v.index.files.push(entry);
                    existing_map.insert(key, pos);
                }
                total_files += 1;
                total_bytes += written_sz;
            }

            if total_files > 0 {
                v.commit_prewritten_blobs(prewritten, offset, &remove_blobs, true, None)?;
            }
            Ok((total_files, total_bytes))
        })
    }

    pub fn dedup_key_copy(&self) -> Zeroizing<[u8; 32]> {
        self.secrets.dedup_key.clone()
    }

    /// Reads and AEAD-encrypts a batch of source items completely OFF the vault/mount lock.
    /// Pair with `commit_pre_encrypted_items` so WinFsp UI reads never stall behind disk reads
    /// or ChaCha20-Poly1305 encryption during multi-GB imports.
    pub fn pre_encrypt_items(
        dedup_key: &[u8; 32],
        items: &[(ImportItemSource<'_>, String)],
    ) -> Result<Vec<PreEncryptedImport>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let mut validated: Vec<(usize, String)> = Vec::with_capacity(items.len());
        for (i, (_, vrel)) in items.iter().enumerate() {
            let clean = vrel.trim_matches('/');
            validate_path(clean)?;
            validated.push((i, clean.to_string()));
        }
        let mut read_buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
        let now = now_ms();
        let mut out = Vec::with_capacity(validated.len());

        for (item_idx, vrel) in validated {
            let (mut src_file_opt, mem_slice_opt, actual_sz, mtime_ms) = match &items[item_idx].0 {
                ImportItemSource::Path(sp) => {
                    let f = match File::open(sp) {
                        Ok(f) => f,
                        Err(_) => continue,
                    };
                    let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
                    let mt = file_mtime_ms(&f);
                    (Some(f), None, sz, mt)
                }
                ImportItemSource::Bytes(buf) => (None, Some(*buf), buf.len() as u64, now),
            };
            let total_chunks = if actual_sz == 0 {
                0u32
            } else {
                actual_sz.div_ceil(CHUNK_SIZE as u64) as u32
            };
            let key = fold_key(&vrel);
            let is_bundle = key.starts_with("bundles/");
            let mut file_id = [0u8; 16];
            OsRng.fill_bytes(&mut file_id);
            let mut file_key = Zeroizing::new([0u8; 32]);
            OsRng.fill_bytes(&mut *file_key);

            let mut chunks: Vec<([u8; 16], Vec<u8>)> = Vec::with_capacity(total_chunks as usize);
            let mut hasher = if is_bundle {
                None
            } else {
                Some(StreamingDedupTag::new(dedup_key))
            };
            let mut written_sz = 0u64;
            let mut cidx = 0u32;
            let mut read_failed = false;

            if let Some(buf) = mem_slice_opt {
                for slice in buf.chunks(CHUNK_SIZE) {
                    if let Some(ref mut h) = hasher {
                        h.update(slice);
                    }
                    let mut cid = [0u8; 16];
                    OsRng.fill_bytes(&mut cid);
                    let aad = chunk_aad(&file_id, &cid, cidx, total_chunks);
                    let enc = aead_encrypt(&file_key, slice, &aad)?;
                    chunks.push((cid, enc));
                    written_sz += slice.len() as u64;
                    cidx += 1;
                }
            } else if let Some(ref mut src_f) = src_file_opt {
                loop {
                    let mut filled = 0usize;
                    while filled < CHUNK_SIZE {
                        match src_f.read(&mut read_buf[filled..]) {
                            Ok(0) => break,
                            Ok(n) => filled += n,
                            Err(_) => {
                                read_failed = true;
                                break;
                            }
                        }
                    }
                    if read_failed || filled == 0 {
                        break;
                    }
                    let slice = &read_buf[..filled];
                    if let Some(ref mut h) = hasher {
                        h.update(slice);
                    }
                    let mut cid = [0u8; 16];
                    OsRng.fill_bytes(&mut cid);
                    let aad = chunk_aad(&file_id, &cid, cidx, total_chunks);
                    let enc = aead_encrypt(&file_key, slice, &aad)?;
                    chunks.push((cid, enc));
                    written_sz += filled as u64;
                    cidx += 1;
                }
            }
            if read_failed {
                continue;
            }
            let tag = match hasher {
                Some(h) => h.finalize(),
                None => SENTINEL_TAG,
            };
            out.push(PreEncryptedImport {
                stored_name: vrel,
                file_id,
                file_key,
                size: written_sz,
                mtime_ms: if mtime_ms > 0 { mtime_ms } else { now },
                tag,
                chunks,
            });
        }
        Ok(out)
    }

    /// Commits already-encrypted items in a single fast atomic transaction (returns
    /// `(file_count, total_bytes, replaced_file_ids)` so callers only invalidate replaced cache entries).
    pub fn commit_pre_encrypted_items(
        &mut self,
        pre: Vec<PreEncryptedImport>,
    ) -> Result<(usize, u64, Vec<[u8; 16]>)> {
        if pre.is_empty() {
            return Ok((0, 0, Vec::new()));
        }
        self.with_tx_lock(|v| {
            let mut existing_map: std::collections::HashMap<String, usize> =
                std::collections::HashMap::with_capacity(v.index.files.len() + pre.len());
            for (idx, f) in v.index.files.iter().enumerate() {
                existing_map.insert(fold_key(&f.name), idx);
            }
            let mut dir_set: std::collections::HashSet<String> =
                v.index.dirs.iter().map(|d| fold_key(d)).collect();

            let mut offset = valid_log_end(&v.slot, &v.catalog);
            let file_len = v.file.metadata()?.len();
            if file_len > offset {
                v.file.set_len(offset)?;
            }

            let mut prewritten: Vec<(String, BlobLoc)> = Vec::new();
            let mut remove_blobs: Vec<String> = Vec::new();
            let mut replaced_fids: Vec<[u8; 16]> = Vec::new();
            let mut total_files = 0usize;
            let mut total_bytes = 0u64;

            for item in pre {
                let key = fold_key(&item.stored_name);
                let replace_pos = existing_map.get(&key).copied();
                if let Some(pos) = replace_pos {
                    let old = &v.index.files[pos];
                    replaced_fids.push(old.file_id);
                    for old_cid in &old.chunks {
                        remove_blobs.push(chunk_blob_name(old_cid));
                    }
                }
                let mut chunk_ids = Vec::with_capacity(item.chunks.len());
                for (cid, enc) in item.chunks {
                    write_all_at(&mut v.file, offset, &enc)?;
                    prewritten.push((
                        chunk_blob_name(&cid),
                        BlobLoc {
                            offset,
                            length: enc.len() as u64,
                        },
                    ));
                    offset += enc.len() as u64;
                    chunk_ids.push(cid);
                }
                let entry = IndexFileEntry {
                    file_id: item.file_id,
                    name: item.stored_name.clone(),
                    size: item.size,
                    tag: item.tag,
                    file_key: item.file_key,
                    chunks: chunk_ids,
                    mtime_ms: item.mtime_ms,
                };
                if let Some(pos) = replace_pos {
                    v.index.files[pos] = entry;
                } else {
                    for anc in ancestor_dirs(&item.stored_name) {
                        if dir_set.insert(fold_key(&anc)) {
                            v.index.dirs.push(anc);
                        }
                    }
                    let pos = v.index.files.len();
                    v.index.files.push(entry);
                    existing_map.insert(key, pos);
                }
                total_files += 1;
                total_bytes += item.size;
            }

            if total_files > 0 {
                v.commit_prewritten_blobs(prewritten, offset, &remove_blobs, true, None)?;
            }
            Ok((total_files, total_bytes, replaced_fids))
        })
    }

    /// Atomically removes a file or an entire directory subtree (`prefix` and all descendants)
    /// in a SINGLE vault transaction (instant even for 1,000-file multi-GB bundles!).
    pub fn delete_prefix(&mut self, prefix: &str) -> Result<usize> {
        let clean = prefix.trim_matches('/');
        validate_path(clean)?;
        let key = fold_key(clean);
        let sub_prefix = format!("{key}/");
        self.with_tx_lock(|v| {
            let mut remove_blobs: Vec<String> = Vec::new();
            let mut removed_count = 0usize;
            let mut kept_files = Vec::with_capacity(v.index.files.len());
            for f in v.index.files.drain(..) {
                let fk = fold_key(&f.name);
                if fk == key || fk.starts_with(&sub_prefix) {
                    for cid in &f.chunks {
                        remove_blobs.push(chunk_blob_name(cid));
                    }
                    removed_count += 1;
                } else {
                    kept_files.push(f);
                }
            }
            v.index.files = kept_files;

            let old_dirs_len = v.index.dirs.len();
            v.index.dirs.retain(|d| {
                let dk = fold_key(d);
                dk != key && !dk.starts_with(&sub_prefix)
            });
            let dirs_removed = old_dirs_len - v.index.dirs.len();

            if removed_count > 0 || dirs_removed > 0 {
                v.commit_changes(Vec::new(), &remove_blobs, true, None)?;
            }
            Ok(removed_count)
        })
    }

    /// Writes multiple files in a single atomic vault transaction (1 catalog write + 1 fsync).
    /// Much faster than calling `write_file` in a loop for bulk imports and multi-file flushes.
    pub fn write_files_batch(
        &mut self,
        items: &[(&str, &[u8], Option<u64>)],
        use_sentinel_tag: bool,
    ) -> Result<usize> {
        if items.is_empty() {
            return Ok(0);
        }
        for (path, _, _) in items {
            validate_path(path)?;
        }
        self.with_tx_lock(|v| {
            let mut existing_map: std::collections::HashMap<String, usize> =
                std::collections::HashMap::with_capacity(v.index.files.len() + items.len());
            for (idx, f) in v.index.files.iter().enumerate() {
                existing_map.insert(fold_key(&f.name), idx);
            }
            let mut dir_set: std::collections::HashSet<String> =
                v.index.dirs.iter().map(|d| fold_key(d)).collect();

            let mut new_blobs: Vec<(String, Vec<u8>)> = Vec::with_capacity(items.len());
            let mut remove_blobs: Vec<String> = Vec::new();
            let now = now_ms();

            for &(path, data, mtime_override) in items {
                let norm = path.trim_matches('/');
                let key = fold_key(norm);
                let tag = if use_sentinel_tag {
                    SENTINEL_TAG
                } else {
                    compute_dedup_tag(&v.secrets.dedup_key, data)
                };
                let mtime_ms = mtime_override.unwrap_or(now);
                let new_total = if data.is_empty() {
                    0usize
                } else {
                    data.len().div_ceil(CHUNK_SIZE)
                };

                let (file_id, file_key, chunk_ids, stored_name, replace_pos) =
                    if let Some(&pos) = existing_map.get(&key) {
                        let old = &v.index.files[pos];
                        for old_cid in &old.chunks {
                            remove_blobs.push(chunk_blob_name(old_cid));
                        }
                        let mut next_chunks = Vec::with_capacity(new_total);
                        for (idx, chunk) in data.chunks(CHUNK_SIZE).enumerate() {
                            let mut cid = [0u8; 16];
                            OsRng.fill_bytes(&mut cid);
                            let aad = chunk_aad(&old.file_id, &cid, idx as u32, new_total as u32);
                            let enc = aead_encrypt(&old.file_key, chunk, &aad)?;
                            new_blobs.push((chunk_blob_name(&cid), enc));
                            next_chunks.push(cid);
                        }
                        (
                            old.file_id,
                            old.file_key.clone(),
                            next_chunks,
                            old.name.clone(),
                            Some(pos),
                        )
                    } else {
                        let mut fid = [0u8; 16];
                        OsRng.fill_bytes(&mut fid);
                        let mut fkey = Zeroizing::new([0u8; 32]);
                        OsRng.fill_bytes(&mut *fkey);
                        let mut next_chunks = Vec::with_capacity(new_total);
                        for (idx, chunk) in data.chunks(CHUNK_SIZE).enumerate() {
                            let mut cid = [0u8; 16];
                            OsRng.fill_bytes(&mut cid);
                            let aad = chunk_aad(&fid, &cid, idx as u32, new_total as u32);
                            let enc = aead_encrypt(&fkey, chunk, &aad)?;
                            new_blobs.push((chunk_blob_name(&cid), enc));
                            next_chunks.push(cid);
                        }
                        (fid, fkey, next_chunks, norm.to_string(), None)
                    };

                let new_entry = IndexFileEntry {
                    file_id,
                    name: stored_name.clone(),
                    size: data.len() as u64,
                    tag,
                    file_key,
                    chunks: chunk_ids,
                    mtime_ms,
                };

                if let Some(pos) = replace_pos {
                    v.index.files[pos] = new_entry;
                } else {
                    for anc in ancestor_dirs(&stored_name) {
                        let ak = fold_key(&anc);
                        if dir_set.insert(ak) {
                            v.index.dirs.push(anc);
                        }
                    }
                    let pos = v.index.files.len();
                    v.index.files.push(new_entry);
                    existing_map.insert(key, pos);
                }
            }

            v.commit_changes(new_blobs, &remove_blobs, true, None)?;
            Ok(items.len())
        })
    }

    pub fn delete_file(&mut self, path: &str) -> Result<()> {
        validate_path(path)?;
        let key = fold_key(path);
        self.with_tx_lock(|v| {
            let pos = v
                .index
                .files
                .iter()
                .position(|f| fold_key(&f.name) == key)
                .ok_or_else(|| VaultError::NotFound(path.into()))?;
            let removed = v.index.files.remove(pos);
            let remove_blobs: Vec<String> = removed.chunks.iter().map(chunk_blob_name).collect();
            v.commit_changes(Vec::new(), &remove_blobs, true, None)
        })
    }

    pub fn mkdir(&mut self, path: &str) -> Result<String> {
        validate_path(path)?;
        self.with_tx_lock(|v| {
            let folded = fold_prefix_case(path, v.all_existing_paths())?;
            let key = fold_key(&folded);
            if v.index.files.iter().any(|f| fold_key(&f.name) == key) {
                return Err(VaultError::AlreadyExists(folded));
            }
            for anc in ancestor_dirs(&folded) {
                let ak = fold_key(&anc);
                if v.index.files.iter().any(|f| fold_key(&f.name) == ak) {
                    return Err(VaultError::NotDirectory(anc));
                }
            }
            if v.index.dirs.iter().any(|d| fold_key(d) == key) {
                return Ok(folded);
            }
            v.ensure_ancestors_in_index(&folded);
            v.index.dirs.push(folded.clone());
            v.commit_changes(Vec::new(), &[], true, None)?;
            Ok(folded)
        })
    }

    pub fn rmdir(&mut self, path: &str) -> Result<()> {
        validate_path(path)?;
        let key = fold_key(path);
        let prefix = format!("{key}/");
        self.with_tx_lock(|v| {
            if v.index.files.iter().any(|f| fold_key(&f.name).starts_with(&prefix))
                || v.index.dirs.iter().any(|d| fold_key(d).starts_with(&prefix))
            {
                return Err(VaultError::NotEmpty(path.into()));
            }
            let pos = v
                .index
                .dirs
                .iter()
                .position(|d| fold_key(d) == key)
                .ok_or_else(|| VaultError::NotFound(path.into()))?;
            v.index.dirs.remove(pos);
            v.commit_changes(Vec::new(), &[], true, None)
        })
    }

    pub fn set_mtime(&mut self, path: &str, mtime_ms: u64) -> Result<()> {
        validate_path(path)?;
        let key = fold_key(path);
        self.with_tx_lock(|v| {
            let entry = v
                .index
                .files
                .iter_mut()
                .find(|f| fold_key(&f.name) == key)
                .ok_or_else(|| VaultError::NotFound(path.into()))?;
            entry.mtime_ms = mtime_ms;
            v.commit_changes(Vec::new(), &[], true, None)
        })
    }

    /// Renames a file or directory (optionally replacing an existing destination file if `replace` is true).
    pub fn rename(&mut self, from: &str, to: &str, replace: bool) -> Result<()> {
        validate_path(from)?;
        validate_path(to)?;
        self.with_tx_lock(|v| {
            let from_key = fold_key(from);
            let to_folded = fold_prefix_case(to, v.all_existing_paths())?;
            let to_key = fold_key(&to_folded);

            // Case-only rename on the same entry
            let same_entry = from_key == to_key;

            // File rename
            if let Some(fpos) = v.index.files.iter().position(|f| fold_key(&f.name) == from_key) {
                if !same_entry {
                    if v.dir_exists(&to_folded)? {
                        return Err(VaultError::IsDirectory(to_folded));
                    }
                    for anc in ancestor_dirs(&to_folded) {
                        let ak = fold_key(&anc);
                        if v.index.files.iter().any(|f| fold_key(&f.name) == ak) {
                            return Err(VaultError::NotDirectory(anc));
                        }
                    }
                }

                let mut remove_blobs = Vec::new();
                if !same_entry {
                    if let Some(dpos) = v.index.files.iter().position(|f| fold_key(&f.name) == to_key) {
                        if !replace {
                            return Err(VaultError::AlreadyExists(to_folded));
                        }
                        let dst = v.index.files.remove(dpos);
                        remove_blobs.extend(dst.chunks.iter().map(chunk_blob_name));
                    }
                }

                let src_pos = v
                    .index
                    .files
                    .iter()
                    .position(|f| fold_key(&f.name) == from_key)
                    .unwrap_or(fpos);
                v.index.files[src_pos].name = to_folded.clone();
                v.ensure_ancestors_in_index(&to_folded);
                return v.commit_changes(Vec::new(), &remove_blobs, true, None);
            }

            // Directory rename
            if v.dir_exists(from)? {
                let from_prefix = format!("{from_key}/");
                if !same_entry {
                    if to_key.starts_with(&from_prefix) {
                        return Err(VaultError::InvalidPath(
                            "cannot move directory into itself".into(),
                        ));
                    }
                    if v.index.files.iter().any(|f| fold_key(&f.name) == to_key)
                        || v.dir_exists(&to_folded)?
                    {
                        return Err(VaultError::AlreadyExists(to_folded));
                    }
                }

                for d in &mut v.index.dirs {
                    let dk = fold_key(d);
                    if dk == from_key {
                        *d = to_folded.clone();
                    } else if dk.starts_with(&from_prefix) {
                        let suffix = &d[from.len()..];
                        *d = format!("{to_folded}{suffix}");
                    }
                }
                for f in &mut v.index.files {
                    let fk = fold_key(&f.name);
                    if fk.starts_with(&from_prefix) {
                        let suffix = &f.name[from.len()..];
                        f.name = format!("{to_folded}{suffix}");
                    }
                }
                v.ensure_ancestors_in_index(&to_folded);
                return v.commit_changes(Vec::new(), &[], true, None);
            }

            Err(VaultError::NotFound(from.into()))
        })
    }

    /// O(1) check whether a directory currently has any files or subdirectories inside it.
    pub fn dir_has_children(&self, dir_rel: &str) -> bool {
        let key = fold_key(dir_rel.trim_matches('/'));
        if self.dir_files.get(&key).map(|v| !v.is_empty()).unwrap_or(false) {
            return true;
        }
        if self.dir_subdirs.get(&key).map(|v| !v.is_empty()).unwrap_or(false) {
            return true;
        }
        false
    }

    /// Lock-free check for whether any `d/` sealed drop blobs exist in the latest catalog.
    /// Reads only the 1 KiB superblock area when no external writer has bumped `sequence`.
    pub fn has_pending_drops(&self) -> Result<bool> {
        let mut ro = winlock::open_shared(&self.path, false, false)?;
        let (sbs, _) = load_superblocks_sorted(&mut ro)?;
        if sbs.first().map(|s| s.sequence) == Some(self.slot.sequence) {
            return Ok(self.catalog.entries.keys().any(|k| k.starts_with("d/")));
        }
        let (_sb, catalog, _len) = load_latest_state(&mut ro)?;
        Ok(catalog.entries.keys().any(|k| k.starts_with("d/")))
    }

    /// Merges all pending sealed drops (`d/<hex>`) into the main index.
    /// Recomputes any sentinel tags first so deduplication is exact.
    pub fn merge_drops(&mut self) -> Result<MergeReport> {
        self.merge_drops_with_progress(|_, _, _, _| {})
    }

    /// Merges all pending sealed drops (`d/<hex>`) in memory-bounded batches (committing every
    /// 32 MiB of encrypted chunks so RAM stays flat even on multi-GB drops) and reports live
    /// progress via `on_progress(done_count, total_count, done_bytes, total_bytes)`.
    pub fn merge_drops_with_progress<F>(&mut self, mut on_progress: F) -> Result<MergeReport>
    where
        F: FnMut(usize, usize, u64, u64),
    {
        const MERGE_BATCH_BYTES: usize = 32 * 1024 * 1024;
        const MERGE_BATCH_FILES: usize = 64;

        // Ensure all sentinel tags are recomputed before merge
        self.recompute_sentinel_tags(u64::MAX)?;

        self.with_tx_lock(|v| {
            let mut drop_keys: Vec<(String, u64)> = v
                .catalog
                .entries
                .iter()
                .filter(|(k, _)| k.starts_with("d/"))
                .map(|(k, loc)| (k.clone(), loc.length))
                .collect();
            if drop_keys.is_empty() {
                return Ok(MergeReport::default());
            }
            drop_keys.sort_by(|a, b| a.0.cmp(&b.0));

            let total_count = drop_keys.len();
            let total_bytes: u64 = drop_keys.iter().map(|(_, len)| *len).sum();
            let mut done_count = 0usize;
            let mut done_bytes = 0u64;

            on_progress(0, total_count, 0, total_bytes);

            let mut report = MergeReport::default();
            let mut known_tags: HashSet<[u8; 32]> = v.index.files.iter().map(|f| f.tag).collect();
            let mut new_blobs: Vec<(String, Vec<u8>)> = Vec::new();
            let mut batch_bytes = 0usize;
            let mut batch_files = 0usize;
            let mut remove_blobs: Vec<String> = Vec::new();
            let mut index_changed = false;

            for (key, blob_len) in drop_keys {
                let hex_id = &key[2..];
                let entry_id_vec = match hex::decode(hex_id) {
                    Ok(b) if b.len() == 16 => b,
                    _ => {
                        done_count += 1;
                        done_bytes = done_bytes.saturating_add(blob_len);
                        on_progress(done_count, total_count, done_bytes, total_bytes);
                        continue;
                    }
                };
                let mut entry_id = [0u8; 16];
                entry_id.copy_from_slice(&entry_id_vec);

                let blob = match read_blob(&mut v.file, &v.catalog, &key) {
                    Ok(b) => b,
                    Err(_) => {
                        report.rejected.push(entry_id);
                        done_count += 1;
                        done_bytes = done_bytes.saturating_add(blob_len);
                        on_progress(done_count, total_count, done_bytes, total_bytes);
                        continue;
                    }
                };

                let (raw_name, content) =
                    match unseal_drop_blob(&v.secrets.x25519_priv, &entry_id, &blob) {
                        Ok(pair) => pair,
                        Err(_) => {
                            // Leave rejected drop in place, never use as data
                            report.rejected.push(entry_id);
                            done_count += 1;
                            done_bytes = done_bytes.saturating_add(blob_len);
                            on_progress(done_count, total_count, done_bytes, total_bytes);
                            continue;
                        }
                    };
                drop(blob);

                if validate_path(&raw_name).is_err() {
                    report.rejected.push(entry_id);
                    done_count += 1;
                    done_bytes = done_bytes.saturating_add(blob_len);
                    on_progress(done_count, total_count, done_bytes, total_bytes);
                    continue;
                }

                let tag = compute_dedup_tag(&v.secrets.dedup_key, &content);
                if known_tags.contains(&tag) {
                    remove_blobs.push(key);
                    report.duplicates += 1;
                    batch_files += 1;
                    done_count += 1;
                    done_bytes = done_bytes.saturating_add(blob_len);
                    on_progress(done_count, total_count, done_bytes, total_bytes);
                    continue;
                }

                // Resolve prefix case and name collisions (stem (2).ext, (3), ...)
                let mut candidate = fold_prefix_case(&raw_name, v.all_existing_paths())?;
                if v.path_occupied(&candidate) {
                    let mut n = 2u32;
                    loop {
                        let next_cand = numbered_collision_path(&candidate, n);
                        if !v.path_occupied(&next_cand) {
                            candidate = next_cand;
                            break;
                        }
                        n += 1;
                    }
                }

                let mut file_id = [0u8; 16];
                OsRng.fill_bytes(&mut file_id);
                let mut file_key = Zeroizing::new([0u8; 32]);
                OsRng.fill_bytes(&mut *file_key);

                let total_chunks = if content.is_empty() {
                    0u32
                } else {
                    content.len().div_ceil(CHUNK_SIZE) as u32
                };
                let mut chunk_ids = Vec::with_capacity(total_chunks as usize);
                for (idx, chunk) in content.chunks(CHUNK_SIZE).enumerate() {
                    let mut cid = [0u8; 16];
                    OsRng.fill_bytes(&mut cid);
                    let aad = chunk_aad(&file_id, &cid, idx as u32, total_chunks);
                    let enc = aead_encrypt(&file_key, chunk, &aad)?;
                    batch_bytes = batch_bytes.saturating_add(enc.len());
                    new_blobs.push((chunk_blob_name(&cid), enc));
                    chunk_ids.push(cid);
                }
                let content_len = content.len() as u64;
                drop(content);

                v.ensure_ancestors_in_index(&candidate);
                v.index.files.push(IndexFileEntry {
                    file_id,
                    name: candidate.clone(),
                    size: content_len,
                    tag,
                    file_key,
                    chunks: chunk_ids,
                    mtime_ms: now_ms(),
                });
                known_tags.insert(tag);
                remove_blobs.push(key);
                report.added.push(candidate);
                index_changed = true;
                batch_files += 1;
                done_count += 1;
                done_bytes = done_bytes.saturating_add(blob_len);

                // Flush periodically so peak RAM stays flat (~32-64 MiB) even for multi-GB drop batches
                if batch_bytes >= MERGE_BATCH_BYTES || batch_files >= MERGE_BATCH_FILES {
                    v.commit_changes(
                        std::mem::take(&mut new_blobs),
                        &remove_blobs,
                        index_changed,
                        None,
                    )?;
                    remove_blobs.clear();
                    index_changed = false;
                    batch_bytes = 0;
                    batch_files = 0;
                }

                on_progress(done_count, total_count, done_bytes, total_bytes);
            }

            if !remove_blobs.is_empty() || index_changed {
                v.commit_changes(new_blobs, &remove_blobs, index_changed, None)?;
            }
            Ok(report)
        })
    }

    fn path_occupied(&self, path: &str) -> bool {
        let key = fold_key(path);
        if self.index.files.iter().any(|f| fold_key(&f.name) == key) {
            return true;
        }
        if self.index.dirs.iter().any(|d| fold_key(d) == key) {
            return true;
        }
        let prefix = format!("{key}/");
        self.index.files.iter().any(|f| fold_key(&f.name).starts_with(&prefix))
    }

    /// Compacts the container by copying only live blobs + a fresh catalog to `<file>.tmp`
    /// with `sequence + 1`, syncing, and atomically renaming over the original.
    /// Verifies free disk space before writing `.tmp` so huge (100 GB+) vaults never fill the drive.
    /// If rename is refused, removes `.tmp`, keeps the original, and returns `Ok(false)`.
    pub fn compact(&mut self) -> Result<bool> {
        self.with_tx_lock(|v| {
            let live_bytes = v.catalog.live_blob_bytes();
            let required = live_bytes.saturating_add(64 * 1024 * 1024);
            if let Some(free) = free_disk_bytes_for(&v.path) {
                if free < required {
                    return Err(VaultError::InvalidParams(format!(
                        "Not enough free disk space to compact vault (need {:.1} GB free, have {:.1} GB).",
                        (required as f64) / (1024.0 * 1024.0 * 1024.0),
                        (free as f64) / (1024.0 * 1024.0 * 1024.0),
                    )));
                }
            }

            let tmp_path = PathBuf::from(format!("{}.tmp", v.path.display()));
            let _ = std::fs::remove_file(&tmp_path);

            let mut tmp = winlock::open_shared(&tmp_path, true, true)?;
            write_all_at(&mut tmp, 0, &[0u8; SLOT_SIZE * 2])?;

            let mut offset = LOG_START;
            let mut new_catalog = Catalog::default();
            let mut copy_buf = vec![0u8; CHUNK_SIZE + 64];

            // Sort live blobs by ascending source file offset so disk reads are 100% sequential!
            let mut ordered: Vec<(&String, &BlobLoc)> = v.catalog.entries.iter().collect();
            ordered.sort_by_key(|(_, loc)| loc.offset);

            for (name, loc) in ordered {
                let len: usize = loc
                    .length
                    .try_into()
                    .map_err(|_| VaultError::Corrupt("blob length overflow".into()))?;
                if copy_buf.len() < len {
                    copy_buf.resize(len, 0);
                }
                v.file.seek(SeekFrom::Start(loc.offset))?;
                v.file.read_exact(&mut copy_buf[..len])?;
                write_all_at(&mut tmp, offset, &copy_buf[..len])?;
                new_catalog.entries.insert(
                    name.clone(),
                    BlobLoc {
                        offset,
                        length: loc.length,
                    },
                );
                offset += loc.length;
            }

            let cat_bytes = new_catalog.serialize()?;
            let cat_offset = offset;
            write_all_at(&mut tmp, cat_offset, &cat_bytes)?;
            offset += cat_bytes.len() as u64;
            tmp.sync_data()?;

            let next_slot_idx = v.slot.slot_index ^ 1;
            let next_sb = Superblock {
                slot_index: next_slot_idx,
                sequence: v.slot.sequence + 1,
                catalog_offset: cat_offset,
                catalog_length: cat_bytes.len() as u64,
                header_bytes: v.slot.header_bytes.clone(),
            };
            let sb_bytes = next_sb.serialize()?;
            write_all_at(&mut tmp, (next_slot_idx * SLOT_SIZE) as u64, &sb_bytes)?;
            tmp.sync_data()?;
            drop(tmp);

            match winlock::replace_file(&tmp_path, &v.path) {
                Ok(()) => {
                    v.file = winlock::open_shared(&v.path, true, false)?;
                    v.identity = winlock::file_identity(&v.file)?;
                    v.slot = next_sb;
                    v.catalog = new_catalog;
                    v.file_len = offset;
                    Ok(true)
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    Ok(false)
                }
            }
        })
    }

    /// Locks the container: recomputes sentinel tags, compacts if `dead * 4 > file_len`,
    /// and drops all secrets (which zeroize on drop).
    pub fn lock(self) -> Result<bool> {
        self.lock_with_auto_compact_limit(u64::MAX, u64::MAX)
    }

    /// Locks the container with bounded sentinel recomputation and a file-size cap on automatic
    /// compaction so huge vaults (multi-GB / 100 GB+) always lock in < 1 s.
    pub fn lock_with_auto_compact_limit(
        mut self,
        sentinel_budget_bytes: u64,
        max_auto_compact_bytes: u64,
    ) -> Result<bool> {
        if sentinel_budget_bytes > 0 {
            let _ = self.recompute_sentinel_tags(sentinel_budget_bytes);
        }
        let stats = self.compaction_stats();
        let compacted = if stats.should_compact_at_lock()
            && stats.file_len <= max_auto_compact_bytes
        {
            match self.compact() {
                Ok(c) => c,
                Err(_) => false,
            }
        } else {
            false
        };
        drop(self);
        Ok(compacted)
    }

    /// Helper for tests: appends raw garbage bytes to simulate a crash before slot write.
    #[doc(hidden)]
    pub fn simulate_uncommitted_tail(&mut self, garbage: &[u8]) -> Result<()> {
        let end = self.file.metadata()?.len();
        write_all_at(&mut self.file, end, garbage)?;
        self.file.sync_data()?;
        self.file_len = end + garbage.len() as u64;
        Ok(())
    }
}

/// Handle to a locked `.lfb` container for public metadata inspection and sealed drops.
pub struct LockedVault {
    path: PathBuf,
    config: VaultConfig,
}

impl LockedVault {
    pub fn open(path: impl AsRef<Path>, config: VaultConfig) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut f = winlock::open_shared(&path, false, false)?;
        let (sb, _cat, _len) = load_latest_state(&mut f)?;
        let _ = HeaderPrefix::parse(&sb.header_bytes)?;
        Ok(Self { path, config })
    }

    pub fn header_prefix(&self) -> Result<HeaderPrefix> {
        let mut f = winlock::open_shared(&self.path, false, false)?;
        let (sb, _cat, _len) = load_latest_state(&mut f)?;
        HeaderPrefix::parse(&sb.header_bytes)
    }

    pub fn container_id(&self) -> Result<[u8; 16]> {
        Ok(self.header_prefix()?.container_id)
    }

    pub fn public_key(&self) -> Result<[u8; 32]> {
        Ok(self.header_prefix()?.public_key)
    }

    pub fn drop_count(&self) -> Result<usize> {
        let mut f = winlock::open_shared(&self.path, false, false)?;
        let (_sb, cat, _len) = load_latest_state(&mut f)?;
        Ok(cat.entries.keys().filter(|k| k.starts_with("d/")).count())
    }

    /// Lists non-secret drop metadata (entry_id, sizes, commit_time_ms) while locked.
    /// Names and content are never readable while locked.
    pub fn list_drops(&self) -> Result<Vec<DropMeta>> {
        let mut f = winlock::open_shared(&self.path, false, false)?;
        let (_sb, cat, _len) = load_latest_state(&mut f)?;
        let mtime = file_mtime_ms(&f);
        let mut out = Vec::new();
        for (name, loc) in &cat.entries {
            if !name.starts_with("d/") {
                continue;
            }
            let head_len = (loc.length as usize).min(114);
            let head = read_exact_at(&mut f, loc.offset, head_len)?;
            if let Ok((entry_id, plaintext_len)) = inspect_drop_blob_header(&head) {
                out.push(DropMeta {
                    entry_id,
                    plaintext_len,
                    blob_len: loc.length,
                    commit_time_ms: mtime,
                });
            }
        }
        Ok(out)
    }

    /// Adds a file as a sealed drop while locked (no password required).
    /// Checks DPAPI pubkey pin (refuses with `KeySwapped` on mismatch) and DPAPI dedup key
    /// against blob `t` (returns `DropOutcome::Duplicate` without writing if already known).
    pub fn add_drop(&self, rel_name: &str, content: &[u8]) -> Result<DropOutcome> {
        validate_path(rel_name)?;

        loop {
            let mut file = winlock::open_shared(&self.path, true, false)?;
            let my_id = winlock::file_identity(&file)?;
            let guard = winlock::lock_tx_exclusive(&file)?;

            let disk_f = winlock::open_shared(&self.path, false, false)?;
            let disk_id = winlock::file_identity(&disk_f)?;
            drop(disk_f);
            if disk_id != my_id {
                drop(guard);
                continue;
            }

            let (slot, mut catalog, file_len) = load_latest_state(&mut file)?;
            let prefix = HeaderPrefix::parse(&slot.header_bytes)?;

            // Verify DPAPI public key pin if present
            let pin_path = dpapi::pubkey_pin_path(&self.config.data_dir, &prefix.container_id);
            if let Some(pinned) = dpapi::read_protected_32(&pin_path)? {
                if *pinned != prefix.public_key {
                    return Err(VaultError::KeySwapped);
                }
            }

            // Dedup check against blob `t` if DPAPI dedup key exists
            let mut next_tags_blob: Option<Vec<u8>> = None;
            let key_path = dpapi::dedup_key_path(&self.config.data_dir, &prefix.container_id);
            if let Some(dedup_key) = dpapi::read_protected_32(&key_path)? {
                let candidate_tag = compute_dedup_tag(&dedup_key, content);
                let mut existing_tags = if let Ok(tags_bytes) = read_blob(&mut file, &catalog, "t") {
                    parse_tags_blob(&tags_bytes)?
                } else {
                    Vec::new()
                };
                if existing_tags.iter().any(|t| t == &candidate_tag) {
                    return Ok(DropOutcome::Duplicate);
                }
                // Record candidate_tag in blob `t` so back-to-back identical locked drops
                // are immediately detected as duplicates (rebuilt authoritatively on merge_drops).
                existing_tags.push(candidate_tag);
                let mut buf = Vec::with_capacity(TAGS_MAGIC.len() + existing_tags.len() * 32);
                buf.extend_from_slice(TAGS_MAGIC);
                for t in &existing_tags {
                    buf.extend_from_slice(t);
                }
                next_tags_blob = Some(buf);
            }

            // Truncate any abandoned tail bytes before appending
            let mut offset = valid_log_end(&slot, &catalog);
            if file_len > offset {
                file.set_len(offset)?;
            }

            let mut entry_id = [0u8; 16];
            OsRng.fill_bytes(&mut entry_id);
            let drop_blob = seal_drop_blob(&prefix.public_key, entry_id, rel_name, content)?;

            write_all_at(&mut file, offset, &drop_blob)?;
            catalog.entries.insert(
                drop_blob_name(&entry_id),
                BlobLoc {
                    offset,
                    length: drop_blob.len() as u64,
                },
            );
            offset += drop_blob.len() as u64;

            if let Some(tags_bytes) = next_tags_blob {
                write_all_at(&mut file, offset, &tags_bytes)?;
                catalog.entries.insert(
                    "t".into(),
                    BlobLoc {
                        offset,
                        length: tags_bytes.len() as u64,
                    },
                );
                offset += tags_bytes.len() as u64;
            }

            let cat_bytes = catalog.serialize()?;
            let cat_offset = offset;
            write_all_at(&mut file, cat_offset, &cat_bytes)?;
            file.sync_data()?;

            let next_slot_idx = slot.slot_index ^ 1;
            let next_sb = Superblock {
                slot_index: next_slot_idx,
                sequence: slot.sequence + 1,
                catalog_offset: cat_offset,
                catalog_length: cat_bytes.len() as u64,
                header_bytes: slot.header_bytes.clone(),
            };
            let sb_bytes = next_sb.serialize()?;
            write_all_at(&mut file, (next_slot_idx * SLOT_SIZE) as u64, &sb_bytes)?;
            file.sync_data()?;

            drop(guard);
            return Ok(DropOutcome::Added { entry_id });
        }
    }

    /// Raw helper for tests to inject a tampered drop blob directly.
    #[doc(hidden)]
    pub fn inject_raw_blob(&self, blob_name: &str, bytes: &[u8]) -> Result<()> {
        let mut file = winlock::open_shared(&self.path, true, false)?;
        let _guard = winlock::lock_tx_exclusive(&file)?;
        let (slot, mut catalog, _) = load_latest_state(&mut file)?;
        let mut offset = valid_log_end(&slot, &catalog);
        write_all_at(&mut file, offset, bytes)?;
        catalog.entries.insert(
            blob_name.to_string(),
            BlobLoc {
                offset,
                length: bytes.len() as u64,
            },
        );
        offset += bytes.len() as u64;
        let cat_bytes = catalog.serialize()?;
        let cat_offset = offset;
        write_all_at(&mut file, cat_offset, &cat_bytes)?;
        file.sync_data()?;
        let next_slot_idx = slot.slot_index ^ 1;
        let next_sb = Superblock {
            slot_index: next_slot_idx,
            sequence: slot.sequence + 1,
            catalog_offset: cat_offset,
            catalog_length: cat_bytes.len() as u64,
            header_bytes: slot.header_bytes.clone(),
        };
        write_all_at(&mut file, (next_slot_idx * SLOT_SIZE) as u64, &next_sb.serialize()?)?;
        file.sync_data()?;
        Ok(())
    }

    /// Reads the catalog map (for format/tamper tests).
    #[doc(hidden)]
    pub fn debug_catalog(&self) -> Result<BTreeMap<String, BlobLoc>> {
        let mut f = winlock::open_shared(&self.path, false, false)?;
        let (_sb, cat, _len) = load_latest_state(&mut f)?;
        Ok(cat.entries)
    }
}

#[cfg(windows)]
fn free_disk_bytes_for(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(path);
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free_avail: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        Some(free_avail)
    } else {
        None
    }
}

#[cfg(not(windows))]
fn free_disk_bytes_for(_path: &Path) -> Option<u64> {
    None
}
