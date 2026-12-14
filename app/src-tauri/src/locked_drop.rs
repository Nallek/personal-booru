use lb_add_lib::{
    canonical_lower, is_container_mounted, plain_delete_file, sanitize_rel_path,
    seal_and_store_drop, sha256_hex, SealStoreOutcome,
};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use store::Store;
use vault::{DropOutcome, LockedVault, VaultConfig};
use zeroize::Zeroizing;

#[derive(Debug, Clone, Serialize)]
pub struct DropPreviewInfo {
    pub container_name: String,
    pub total_files: usize,
    pub total_bytes: u64,
    pub folder_count: usize,
    pub sample_names: Vec<String>,
    pub is_mounted: bool,
    pub pending_drops: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LockedDropProgress {
    pub current: usize,
    pub total: usize,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub added: usize,
    pub moved: usize,
    pub duplicates: usize,
    pub failed: usize,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LockedDropSummary {
    pub added: usize,
    pub moved: usize,
    pub duplicates: usize,
    pub failed: usize,
    pub cancelled: bool,
    pub pre_tag_count: usize,
    pub pending_drops: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPreTagManifest {
    pub v: u32,
    pub pre_tags: Vec<(String, String)>,
    pub sha256s: Vec<String>,
    #[serde(default)]
    pub rel_paths: Vec<String>,
}

fn collect_dir_recursive(
    base_dir: &Path,
    cur_dir: &Path,
    rel_prefix: &str,
    skip_canonical: &str,
    out: &mut Vec<(PathBuf, String, u64)>,
) {
    let Ok(rd) = std::fs::read_dir(cur_dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for ent in entries {
        let p = ent.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_dir_recursive(base_dir, &p, rel_prefix, skip_canonical, out);
        } else if meta.is_file() {
            if canonical_lower(&p) == skip_canonical {
                continue;
            }
            let rel_from_base = p
                .strip_prefix(base_dir)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let raw_rel = if rel_prefix.is_empty() {
                rel_from_base
            } else {
                format!("{rel_prefix}/{rel_from_base}")
            };
            let clean = sanitize_rel_path(&raw_rel);
            out.push((p, clean, meta.len()));
        }
    }
}

pub fn collect_drop_files(
    raw_paths: &[String],
    container_path: &Path,
    subfolder: Option<&str>,
) -> (Vec<(PathBuf, String, u64)>, usize) {
    let skip_canonical = canonical_lower(container_path);
    let clean_sub = subfolder
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(sanitize_rel_path)
        .filter(|s| s != "file.bin" && !s.starts_with('.'))
        .unwrap_or_default();

    let mut items: Vec<(PathBuf, String, u64)> = Vec::new();
    let mut folder_count = 0usize;

    for raw in raw_paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = PathBuf::from(trimmed);
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            if canonical_lower(&p) == skip_canonical {
                continue;
            }
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file.bin");
            let raw_rel = if clean_sub.is_empty() {
                name.to_string()
            } else {
                format!("{clean_sub}/{name}")
            };
            items.push((p, sanitize_rel_path(&raw_rel), meta.len()));
        } else if meta.is_dir() {
            folder_count += 1;
            let root_name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("dropped")
                .to_string();
            let prefix = if clean_sub.is_empty() {
                root_name
            } else {
                format!("{clean_sub}/{root_name}")
            };
            collect_dir_recursive(&p, &p, &prefix, &skip_canonical, &mut items);
        }
    }

    (items, folder_count)
}

pub fn get_drop_count(container_path: &Path, data_dir: &Path) -> usize {
    let cfg = VaultConfig {
        data_dir: data_dir.to_path_buf(),
    };
    LockedVault::open(container_path, cfg)
        .and_then(|v| v.drop_count())
        .unwrap_or(0)
}

pub fn inspect_drop_paths(
    container_path: &Path,
    raw_paths: &[String],
    data_dir: &Path,
) -> Result<DropPreviewInfo, String> {
    if !container_path.is_file() {
        return Err("Selected vault file does not exist.".into());
    }
    let cfg = VaultConfig {
        data_dir: data_dir.to_path_buf(),
    };
    let locked = LockedVault::open(container_path, cfg)
        .map_err(|e| format!("Could not read vault header: {e}"))?;
    let pending_drops = locked.drop_count().unwrap_or(0);

    let (items, folder_count) = collect_drop_files(raw_paths, container_path, None);
    let total_files = items.len();
    let total_bytes: u64 = items.iter().map(|(_, _, sz)| *sz).sum();
    let sample_names: Vec<String> = items
        .iter()
        .take(4)
        .filter_map(|(p, _, _)| p.file_name().and_then(|s| s.to_str()).map(|s| s.to_string()))
        .collect();
    let container_name = container_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("vault.lfb")
        .trim_end_matches(".lfb")
        .trim_end_matches(".LFB")
        .to_string();

    Ok(DropPreviewInfo {
        container_name,
        total_files,
        total_bytes,
        folder_count,
        sample_names,
        is_mounted: is_container_mounted(container_path),
        pending_drops,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn execute_locked_drop<F>(
    container_path: &Path,
    raw_paths: &[String],
    move_files: bool,
    parsed_pre_tags: Vec<(String, String)>,
    subfolder: Option<&str>,
    bg_tag: bool,
    data_dir: &Path,
    cancel_flag: &AtomicBool,
    mut on_progress: F,
) -> Result<LockedDropSummary, String>
where
    F: FnMut(LockedDropProgress),
{
    if !container_path.is_file() {
        return Err("Selected vault file does not exist.".into());
    }
    if is_container_mounted(container_path) {
        return Err(
            "This vault is currently unlocked — drag files into the Library window instead."
                .into(),
        );
    }

    let cfg = VaultConfig {
        data_dir: data_dir.to_path_buf(),
    };
    let locked = LockedVault::open(container_path, cfg)
        .map_err(|e| format!("Could not open locked vault: {e}"))?;

    let (items, _folder_count) = collect_drop_files(raw_paths, container_path, subfolder);
    if items.is_empty() {
        return Err("No readable files were found in your drop.".into());
    }

    let total = items.len();
    let total_bytes: u64 = items.iter().map(|(_, _, sz)| *sz).sum();
    let mut done_bytes = 0u64;
    let mut added = 0usize;
    let mut moved = 0usize;
    let mut duplicates = 0usize;
    let mut failed = 0usize;
    let mut cancelled = false;
    let mut added_shas: Vec<String> = Vec::new();
    let mut added_rels: Vec<String> = Vec::new();
    let mut last_emit = Instant::now() - Duration::from_secs(1);

    on_progress(LockedDropProgress {
        current: 0,
        total,
        done_bytes: 0,
        total_bytes,
        added: 0,
        moved: 0,
        duplicates: 0,
        failed: 0,
        active: true,
    });

    for (idx, (abs_path, rel_name, file_size)) in items.into_iter().enumerate() {
        if cancel_flag.load(Ordering::SeqCst) {
            cancelled = true;
            break;
        }

        let bytes = match std::fs::read(&abs_path) {
            Ok(b) => Zeroizing::new(b),
            Err(_) => {
                failed += 1;
                done_bytes = done_bytes.saturating_add(file_size);
                continue;
            }
        };

        let outcome = if bg_tag {
            seal_and_store_drop(container_path, &rel_name, &bytes, None, data_dir)
        } else {
            let clean_rel = sanitize_rel_path(&rel_name);
            match locked.add_drop(&clean_rel, bytes.as_slice()) {
                Ok(DropOutcome::Duplicate) => Ok(SealStoreOutcome::Duplicate),
                Ok(DropOutcome::Added { entry_id }) => Ok(SealStoreOutcome::Added {
                    entry_id,
                    sha256: sha256_hex(bytes.as_slice()),
                }),
                Err(e) => Err(e.to_string()),
            }
        };

        match outcome {
            Ok(SealStoreOutcome::Added { sha256, .. }) => {
                added_shas.push(sha256);
                added_rels.push(sanitize_rel_path(&rel_name));
                if move_files {
                    if plain_delete_file(&abs_path).is_ok() {
                        moved += 1;
                    } else {
                        // Sealed safely into vault, original could not be deleted
                        added += 1;
                    }
                } else {
                    added += 1;
                }
            }
            Ok(SealStoreOutcome::Duplicate) => {
                // Never delete duplicates on Move, but still apply requested pre-tags on unlock
                if !parsed_pre_tags.is_empty() {
                    added_shas.push(sha256_hex(bytes.as_slice()));
                }
                duplicates += 1;
            }
            Err(e) => {
                if e.contains("key swapped") || e.contains("KeySwapped") {
                    on_progress(LockedDropProgress {
                        current: idx + 1,
                        total,
                        done_bytes,
                        total_bytes,
                        added,
                        moved,
                        duplicates,
                        failed: failed + 1,
                        active: false,
                    });
                    return Err(format!("Vault security check failed: {e}"));
                }
                failed += 1;
            }
        }

        drop(bytes);
        done_bytes = done_bytes.saturating_add(file_size);

        if last_emit.elapsed() >= Duration::from_millis(100) || idx + 1 == total {
            last_emit = Instant::now();
            on_progress(LockedDropProgress {
                current: idx + 1,
                total,
                done_bytes,
                total_bytes,
                added,
                moved,
                duplicates,
                failed,
                active: true,
            });
        }
    }

    // Seal pre-tags manifest inside the encrypted vault dropbox (zero plaintext on disk!)
    let mut pre_tag_count = 0usize;
    if !parsed_pre_tags.is_empty() && (!added_shas.is_empty() || !added_rels.is_empty()) {
        let manifest = PendingPreTagManifest {
            v: 1,
            pre_tags: parsed_pre_tags,
            sha256s: added_shas,
            rel_paths: added_rels,
        };
        if let Ok(json_bytes) = serde_json::to_vec(&manifest) {
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let mut rnd = [0u8; 4];
            OsRng.fill_bytes(&mut rnd);
            let rel_manifest = format!(
                ".lockedbooru/pending_pretags/{}_{}.json",
                now_ms,
                hex::encode(rnd)
            );
            let mut sealed_ok = locked.add_drop(&rel_manifest, &json_bytes).is_ok();
            if !sealed_ok {
                std::thread::sleep(Duration::from_millis(80));
                sealed_ok = locked.add_drop(&rel_manifest, &json_bytes).is_ok();
            }
            if sealed_ok {
                pre_tag_count = manifest.pre_tags.len();
            }
        }
    }

    let pending_drops = locked.drop_count().unwrap_or(0);

    on_progress(LockedDropProgress {
        current: total,
        total,
        done_bytes,
        total_bytes,
        added,
        moved,
        duplicates,
        failed,
        active: false,
    });

    Ok(LockedDropSummary {
        added,
        moved,
        duplicates,
        failed,
        cancelled,
        pre_tag_count,
        pending_drops,
    })
}

/// Applies any sealed pre-tag manifests dropped while locked (`.lockedbooru/pending_pretags/*.json`)
/// once those files have been merged and indexed into the unlocked vault's SQLite store.
pub fn drain_pending_pretags(mount: &Path, store: &Store) -> usize {
    let dir = mount.join(".lockedbooru").join("pending_pretags");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return 0;
    };

    let mut applied_items = 0usize;
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        let is_json = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.eq_ignore_ascii_case("json"))
            .unwrap_or(false);
        if !is_json {
            continue;
        }
        let Ok(raw) = std::fs::read(&p) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<PendingPreTagManifest>(&raw) else {
            let _ = std::fs::remove_file(&p);
            continue;
        };
        if manifest.pre_tags.is_empty()
            || (manifest.sha256s.is_empty() && manifest.rel_paths.is_empty())
        {
            let _ = std::fs::remove_file(&p);
            continue;
        }

        let mut matched_ids: Vec<i64> = Vec::new();
        let mut matched_set: std::collections::HashSet<i64> = std::collections::HashSet::new();
        let mut remaining_shas: Vec<String> = Vec::new();
        for sha in &manifest.sha256s {
            let found: Option<i64> = store
                .conn()
                .query_row("SELECT id FROM items WHERE sha256 = ?1", [sha], |r| r.get(0))
                .ok();
            if let Some(id) = found {
                if matched_set.insert(id) {
                    matched_ids.push(id);
                }
            } else {
                remaining_shas.push(sha.clone());
            }
        }
        let mut remaining_rels: Vec<String> = Vec::new();
        for rel in &manifest.rel_paths {
            let found: Option<i64> = store
                .conn()
                .query_row(
                    "SELECT id FROM items WHERE lower(path) = lower(?1)",
                    [rel],
                    |r| r.get(0),
                )
                .ok();
            if let Some(id) = found {
                if matched_set.insert(id) {
                    matched_ids.push(id);
                }
            } else {
                remaining_rels.push(rel.clone());
            }
        }

        let mut batch_ok = true;
        if !matched_ids.is_empty() {
            match store.add_manual_tags_batch(&matched_ids, &manifest.pre_tags) {
                Ok(()) => {
                    applied_items += matched_ids.len();
                }
                Err(_) => {
                    // Never delete manifest if SQLite write failed (e.g. SQLITE_BUSY); retry next pass
                    batch_ok = false;
                }
            }
        }

        if !batch_ok {
            continue;
        }
        if remaining_shas.is_empty() && remaining_rels.is_empty() {
            let _ = std::fs::remove_file(&p);
        } else if remaining_shas.len() < manifest.sha256s.len()
            || remaining_rels.len() < manifest.rel_paths.len()
        {
            // Keep only unmatched entries so a later sync pass can finish them cleanly
            let updated = PendingPreTagManifest {
                v: manifest.v,
                pre_tags: manifest.pre_tags,
                sha256s: remaining_shas,
                rel_paths: remaining_rels,
            };
            if let Ok(bytes) = serde_json::to_vec(&updated) {
                let _ = std::fs::write(&p, bytes);
            }
        }
    }
    applied_items
}

#[cfg(test)]
mod tests {
    use super::*;
    use vault::{KdfParams, Vault};

    #[test]
    fn locked_drop_with_pretags_roundtrips_through_unlock() {
        let tmp = std::env::temp_dir().join(format!(
            "lb_locked_drop_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let data_dir = tmp.join("data");
        let lfb = tmp.join("vault.lfb");

        // Create and lock vault
        let v = Vault::create(
            &lfb,
            b"secret-pw",
            KdfParams::TEST,
            VaultConfig {
                data_dir: data_dir.clone(),
            },
        )
        .unwrap();
        v.lock().unwrap();

        // Prepare two local files to drop in Move mode
        let src_dir = tmp.join("incoming");
        std::fs::create_dir_all(&src_dir).unwrap();
        let f1 = src_dir.join("pic1.jpg");
        let f2 = src_dir.join("pic2.png");
        let b1 = b"fake-jpeg-payload-one";
        let b2 = b"fake-png-payload-two";
        std::fs::write(&f1, b1).unwrap();
        std::fs::write(&f2, b2).unwrap();

        let cancel = AtomicBool::new(false);
        let pre_tags = vec![
            ("from_phone".to_string(), "general".to_string()),
            ("wlop".to_string(), "artist".to_string()),
        ];

        let summary = execute_locked_drop(
            &lfb,
            &[src_dir.to_string_lossy().to_string()],
            true,
            pre_tags.clone(),
            Some("phone_batch"),
            false,
            &data_dir,
            &cancel,
            |_| {},
        )
        .expect("locked drop should succeed");

        assert_eq!(summary.moved, 2);
        assert_eq!(summary.added, 0);
        assert_eq!(summary.duplicates, 0);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.pre_tag_count, 2);
        assert!(!f1.exists());
        assert!(!f2.exists());

        // Duplicate drop in Move mode must keep original intact
        let dup_file = tmp.join("dup_pic1.jpg");
        std::fs::write(&dup_file, b1).unwrap();
        let dup_sum = execute_locked_drop(
            &lfb,
            &[dup_file.to_string_lossy().to_string()],
            true,
            vec![],
            None,
            false,
            &data_dir,
            &cancel,
            |_| {},
        )
        .expect("dup drop should succeed");
        assert_eq!(dup_sum.duplicates, 1);
        assert_eq!(dup_sum.moved, 0);
        assert!(dup_file.exists(), "duplicate original must never be deleted");

        // Unlock vault and merge drops
        let mut unlocked = Vault::open(
            &lfb,
            b"secret-pw",
            VaultConfig {
                data_dir: data_dir.clone(),
            },
        )
        .unwrap();
        let rep = unlocked.merge_drops().unwrap();
        // 2 media files + 1 pending_pretags manifest
        assert_eq!(rep.added.len(), 3);

        // Simulate mounted view & SQLite index + drain_pending_pretags
        let mount_sim = tmp.join("mount_sim");
        let pt_dir = mount_sim.join(".lockedbooru").join("pending_pretags");
        std::fs::create_dir_all(&pt_dir).unwrap();
        for fm in unlocked.list_files() {
            if fm.name.starts_with(".lockedbooru/pending_pretags/") {
                let bytes = unlocked.read_file(&fm.name).unwrap();
                let dst = mount_sim.join(fm.name.replace('/', "\\"));
                std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
                std::fs::write(&dst, bytes).unwrap();
            }
        }
        unlocked.lock().unwrap();

        let store = Store::open(mount_sim.join(".lockedbooru").join("index.db")).unwrap();
        let s1 = sha256_hex(b1);
        let s2 = sha256_hex(b2);
        let id1 = store
            .insert_imported_item(&s1, "phone_batch/incoming/pic1.jpg", "image", 100, 100, b1.len() as i64, 1.0)
            .unwrap();
        let id2 = store
            .insert_imported_item(&s2, "phone_batch/incoming/pic2.png", "image", 100, 100, b2.len() as i64, 2.0)
            .unwrap();

        let applied = drain_pending_pretags(&mount_sim, &store);
        assert_eq!(applied, 2);

        let d1 = store.get_item_detail(id1).unwrap();
        let d2 = store.get_item_detail(id2).unwrap();
        assert!(d1.tags.iter().any(|t| t.name == "from_phone" && t.source == "manual"));
        assert!(d1.tags.iter().any(|t| t.name == "wlop" && t.category == "artist" && t.source == "manual"));
        assert!(d2.tags.iter().any(|t| t.name == "from_phone" && t.source == "manual"));

        // Manifest file must be consumed and deleted
        let remaining: Vec<_> = std::fs::read_dir(&pt_dir).unwrap().flatten().collect();
        assert!(remaining.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
