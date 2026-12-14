use crate::dpapi;
use crate::error::VaultError;
use crate::format::{
    Superblock, CHUNK_SIZE, HEADER_LEN, HEADER_MAGIC, HEADER_PREFIX_LEN, HEADER_WITH_DECOY_LEN,
    LOG_START, MASTER_BLOB_LEN, SLOT_MAGIC, SLOT_SIZE,
};
use crate::path::{numbered_collision_path, validate_path};
use crate::vault::{DropOutcome, LockedVault, Vault, VaultConfig};
use crate::KdfParams;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use tempfile::TempDir;

fn test_env() -> (TempDir, std::path::PathBuf, VaultConfig) {
    let dir = TempDir::new().unwrap();
    let lfb = dir.path().join("test.lfb");
    let data_dir = dir.path().join("appdata");
    let cfg = VaultConfig { data_dir };
    (dir, lfb, cfg)
}

#[test]
fn format_layout_and_roundtrips() {
    let (_dir, lfb, cfg) = test_env();
    let mut v = Vault::create(&lfb, b"hunter2", KdfParams::TEST, cfg.clone()).unwrap();

    // Check raw file superblock & header layout
    let mut raw = std::fs::read(&lfb).unwrap();
    assert!(raw.len() as u64 > LOG_START);
    assert_eq!(&raw[0..4], SLOT_MAGIC);
    assert_eq!(u32::from_le_bytes(raw[4..8].try_into().unwrap()), 2);
    assert_eq!(
        u32::from_le_bytes(raw[32..36].try_into().unwrap()) as usize,
        HEADER_WITH_DECOY_LEN
    );
    assert_eq!(HEADER_LEN, 296);
    assert_eq!(HEADER_WITH_DECOY_LEN, 384);
    assert_eq!(&raw[36..44], HEADER_MAGIC);

    // Empty file, small file, exact 1 MiB, and 2.5 MiB multi-chunk file
    v.write_file("empty.bin", b"").unwrap();
    v.write_file("DirA/Sub/hello.txt", b"hello world").unwrap();
    let one_mib = vec![0xABu8; CHUNK_SIZE];
    v.write_file("exact1m.bin", &one_mib).unwrap();
    let big: Vec<u8> = (0..(CHUNK_SIZE * 2 + 123_456)).map(|i| (i % 251) as u8).collect();
    v.write_file("big.bin", &big).unwrap();

    // Case-insensitive lookup and case-preserving prefix folding
    let stored = v.write_file("dira/sub/Second.txt", b"second").unwrap();
    assert_eq!(stored, "DirA/Sub/Second.txt");
    assert_eq!(&*v.read_file("DIRA/SUB/HELLO.TXT").unwrap(), b"hello world");
    assert_eq!(&*v.read_file("empty.bin").unwrap(), b"");
    assert_eq!(&*v.read_file("exact1m.bin").unwrap(), &one_mib[..]);
    assert_eq!(&*v.read_file("big.bin").unwrap(), &big[..]);

    // Dirty-chunk partial rewrite (same chunk count)
    let mut big_mod = big.clone();
    big_mod[CHUNK_SIZE + 10] ^= 0xFF;
    let dirty = [false, true, false];
    v.write_file_opts("big.bin", &big_mod, Some(&dirty), true, Some(1_700_000_000_000))
        .unwrap();
    assert_eq!(&*v.read_file("big.bin").unwrap(), &big_mod[..]);
    assert!(v.stat("big.bin").unwrap().unwrap().is_sentinel_tag);
    assert_eq!(v.stat("big.bin").unwrap().unwrap().mtime_ms, 1_700_000_000_000);
    assert_eq!(v.recompute_sentinel_tags(u64::MAX).unwrap(), 1);
    assert!(!v.stat("big.bin").unwrap().unwrap().is_sentinel_tag);

    // Rename & mkdir/rmdir
    v.mkdir("EmptyDir/Nested").unwrap();
    v.rmdir("EmptyDir/Nested").unwrap();
    v.rmdir("EmptyDir").unwrap();
    v.rename("DirA", "RenamedDir", false).unwrap();
    assert_eq!(&*v.read_file("RenamedDir/Sub/hello.txt").unwrap(), b"hello world");

    v.lock().unwrap();

    // Reopen and verify persistence
    let mut v2 = Vault::open(&lfb, b"hunter2", cfg.clone()).unwrap();
    assert_eq!(&*v2.read_file("RenamedDir/Sub/Second.txt").unwrap(), b"second");
    assert_eq!(&*v2.read_file("big.bin").unwrap(), &big_mod[..]);

    // Change password
    v2.change_password(b"new-secret-pw", Some(KdfParams::TEST)).unwrap();
    v2.lock().unwrap();

    assert!(matches!(
        Vault::open(&lfb, b"hunter2", cfg.clone()),
        Err(VaultError::BadPassword)
    ));
    let mut v3 = Vault::open(&lfb, b"new-secret-pw", cfg).unwrap();
    assert_eq!(&*v3.read_file("big.bin").unwrap(), &big_mod[..]);
    raw.clear();
}

#[test]
fn tamper_cases_password_slots_and_swapped_chunks() {
    let (_dir, lfb, cfg) = test_env();
    let mut v = Vault::create(&lfb, b"pw123", KdfParams::TEST, cfg.clone()).unwrap();
    let two_chunks: Vec<u8> = (0..(CHUNK_SIZE + 4096)).map(|i| (i % 199) as u8).collect();
    v.write_file("two.bin", &two_chunks).unwrap();
    v.write_file("other.bin", b"other data").unwrap();
    let good_seq = v.sequence();
    v.lock().unwrap();

    // 1. Wrong password -> BadPassword
    assert!(matches!(
        Vault::open(&lfb, b"wrong", cfg.clone()),
        Err(VaultError::BadPassword)
    ));

    // 2. Tamper master blob in active slot (while recomputing slot SHA-256) -> BadPassword
    let backup = std::fs::read(&lfb).unwrap();
    {
        let mut tampered = backup.clone();
        // Find active slot
        let s0 = Superblock::parse(0, tampered[0..SLOT_SIZE].try_into().unwrap()).ok();
        let s1 = Superblock::parse(1, tampered[SLOT_SIZE..SLOT_SIZE * 2].try_into().unwrap()).ok();
        let active_idx = match (s0, s1) {
            (Some(a), Some(b)) => if a.sequence > b.sequence { 0 } else { 1 },
            (Some(_), None) => 0,
            (None, Some(_)) => 1,
            _ => panic!("no active slot"),
        };
        let slot_off = active_idx * SLOT_SIZE;
        let other_off = (active_idx ^ 1) * SLOT_SIZE;
        // Zero other slot so only tampered slot exists
        tampered[other_off..other_off + SLOT_SIZE].fill(0);
        // Flip byte in master blob (offset 36 + HEADER_PREFIX_LEN + 5)
        tampered[slot_off + 36 + HEADER_PREFIX_LEN + 5] ^= 0x01;
        // Recompute slot checksum over 0..480
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(&tampered[slot_off..slot_off + 480]);
        tampered[slot_off + 480..slot_off + SLOT_SIZE].copy_from_slice(&digest);
        std::fs::write(&lfb, &tampered).unwrap();

        assert!(matches!(
            Vault::open(&lfb, b"pw123", cfg.clone()),
            Err(VaultError::BadPassword)
        ));
    }
    // Restore
    std::fs::write(&lfb, &backup).unwrap();

    // 3. Corrupt newest slot checksum -> falls back to previous valid slot
    {
        let mut tampered = backup.clone();
        let s0 = Superblock::parse(0, tampered[0..SLOT_SIZE].try_into().unwrap()).unwrap();
        let s1 = Superblock::parse(1, tampered[SLOT_SIZE..SLOT_SIZE * 2].try_into().unwrap()).unwrap();
        let newest_off = if s0.sequence > s1.sequence { 0 } else { SLOT_SIZE };
        tampered[newest_off + 500] ^= 0xFF;
        std::fs::write(&lfb, &tampered).unwrap();

        let v_rec = Vault::open(&lfb, b"pw123", cfg.clone()).unwrap();
        assert_eq!(v_rec.sequence(), good_seq - 1);
    }
    std::fs::write(&lfb, &backup).unwrap();

    // 4. Swap chunk 0 and chunk 1 bytes of `two.bin` in place -> AAD index mismatch catches it!
    {
        let locked = LockedVault::open(&lfb, cfg.clone()).unwrap();
        let cat = locked.debug_catalog().unwrap();
        let mut chunk_locs: Vec<_> = cat
            .iter()
            .filter(|(k, _)| k.starts_with("c/"))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        // Find the 1 MiB chunk and the 4096-byte chunk, or swap two equal-sized chunks
        drop(locked);

        // Create a 2-full-chunk file so both chunks have identical encrypted length and can be swapped in-place!
        let mut v_eq = Vault::open(&lfb, b"pw123", cfg.clone()).unwrap();
        let two_full = vec![0x55u8; CHUNK_SIZE * 2];
        v_eq.write_file("twofull.bin", &two_full).unwrap();
        v_eq.lock().unwrap();

        let locked2 = LockedVault::open(&lfb, cfg.clone()).unwrap();
        let cat2 = locked2.debug_catalog().unwrap();
        let full_chunks: Vec<_> = cat2
            .values()
            .filter(|loc| loc.length as usize == CHUNK_SIZE + 40)
            .copied()
            .collect();
        assert!(full_chunks.len() >= 2);
        let a = full_chunks[0];
        let b = full_chunks[1];

        let mut f = OpenOptions::new().read(true).write(true).open(&lfb).unwrap();
        let mut buf_a = vec![0u8; a.length as usize];
        let mut buf_b = vec![0u8; b.length as usize];
        f.seek(SeekFrom::Start(a.offset)).unwrap();
        f.read_exact(&mut buf_a).unwrap();
        f.seek(SeekFrom::Start(b.offset)).unwrap();
        f.read_exact(&mut buf_b).unwrap();

        f.seek(SeekFrom::Start(a.offset)).unwrap();
        f.write_all(&buf_b).unwrap();
        f.seek(SeekFrom::Start(b.offset)).unwrap();
        f.write_all(&buf_a).unwrap();
        f.sync_data().unwrap();
        drop(f);

        let mut v_check = Vault::open(&lfb, b"pw123", cfg.clone()).unwrap();
        assert!(matches!(
            v_check.read_file("twofull.bin"),
            Err(VaultError::Crypto(_))
        ));
        chunk_locs.clear();
    }

    // 5. Tamper secrets blob -> Corrupt (not BadPassword)
    std::fs::write(&lfb, &backup).unwrap();
    {
        let mut tampered = backup.clone();
        let s0 = Superblock::parse(0, tampered[0..SLOT_SIZE].try_into().unwrap()).unwrap();
        let s1 = Superblock::parse(1, tampered[SLOT_SIZE..SLOT_SIZE * 2].try_into().unwrap()).unwrap();
        let newest_off = if s0.sequence > s1.sequence { 0 } else { SLOT_SIZE };
        let other_off = newest_off ^ SLOT_SIZE;
        tampered[other_off..other_off + SLOT_SIZE].fill(0);
        tampered[newest_off + 36 + HEADER_PREFIX_LEN + MASTER_BLOB_LEN + 5] ^= 0x42;
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(&tampered[newest_off..newest_off + 480]);
        tampered[newest_off + 480..newest_off + SLOT_SIZE].copy_from_slice(&digest);
        std::fs::write(&lfb, &tampered).unwrap();

        assert!(matches!(
            Vault::open(&lfb, b"pw123", cfg),
            Err(VaultError::Corrupt(_))
        ));
    }
}

#[test]
fn crash_before_slot_write_truncates_abandoned_tail() {
    let (_dir, lfb, cfg) = test_env();
    let mut v = Vault::create(&lfb, b"crashpw", KdfParams::TEST, cfg.clone()).unwrap();
    v.write_file("ok.txt", b"good data").unwrap();
    let clean_len = std::fs::metadata(&lfb).unwrap().len();

    // Simulate crash mid-transaction: 128 KiB of abandoned bytes past catalog
    v.simulate_uncommitted_tail(&vec![0xDEu8; 131_072]).unwrap();
    assert_eq!(std::fs::metadata(&lfb).unwrap().len(), clean_len + 131_072);
    drop(v);

    // Reload succeeds and next commit truncates the abandoned tail
    let mut v2 = Vault::open(&lfb, b"crashpw", cfg).unwrap();
    assert_eq!(&*v2.read_file("ok.txt").unwrap(), b"good data");
    v2.write_file("next.txt", b"after crash").unwrap();
    let after_len = std::fs::metadata(&lfb).unwrap().len();
    assert!(after_len < clean_len + 16_384, "abandoned tail was not truncated");
}

#[test]
fn sealed_drops_dedup_pin_collisions_and_rejection() {
    let (_dir, lfb, cfg) = test_env();
    let mut v = Vault::create(&lfb, b"droppw", KdfParams::TEST, cfg.clone()).unwrap();
    let cid = v.container_id();
    v.write_file("pics/cat.jpg", b"existing-cat-bytes").unwrap();
    v.write_file(".hidden", b"dotfile-1").unwrap();
    v.lock().unwrap();

    // Add drops while locked (DPAPI dedup key & pin exist from unlock)
    let locked = LockedVault::open(&lfb, cfg.clone()).unwrap();
    assert_eq!(locked.drop_count().unwrap(), 0);

    // 1. Duplicate detected while locked (different name, same bytes) -> writes nothing!
    let size_before = std::fs::metadata(&lfb).unwrap().len();
    let dup_res = locked.add_drop("other/name.jpg", b"existing-cat-bytes").unwrap();
    assert_eq!(dup_res, DropOutcome::Duplicate);
    assert_eq!(std::fs::metadata(&lfb).unwrap().len(), size_before);

    // 2. New drop with colliding name -> succeeds, metadata hides name & content
    let r1 = locked.add_drop("pics/cat.jpg", b"new-cat-bytes-2").unwrap();
    assert!(matches!(r1, DropOutcome::Added { .. }));
    // 2b. Immediate back-to-back duplicate of the just-added locked drop -> Duplicate!
    let size_after_r1 = std::fs::metadata(&lfb).unwrap().len();
    let r1_dup = locked.add_drop("pics/cat_copy.jpg", b"new-cat-bytes-2").unwrap();
    assert_eq!(r1_dup, DropOutcome::Duplicate);
    assert_eq!(std::fs::metadata(&lfb).unwrap().len(), size_after_r1);
    let r2 = locked.add_drop(".hidden", b"dotfile-2").unwrap();
    assert!(matches!(r2, DropOutcome::Added { .. }));

    // 3. Add without DPAPI dedup key (simulating another PC): duplicate is accepted as drop, then dropped at merge
    let key_path = dpapi::dedup_key_path(&cfg.data_dir, &cid);
    std::fs::remove_file(&key_path).unwrap();
    let r3 = locked.add_drop("another/dup.jpg", b"existing-cat-bytes").unwrap();
    assert!(matches!(r3, DropOutcome::Added { .. }));

    assert_eq!(locked.drop_count().unwrap(), 3);
    let metas = locked.list_drops().unwrap();
    assert_eq!(metas.len(), 3);

    // 4. Tampered drop injected directly -> rejected and left in place on merge
    let bad_id = [0x99u8; 16];
    locked
        .inject_raw_blob(&format!("d/{}", hex::encode(bad_id)), b"LFDROP01corrupt-garbage-bytes")
        .unwrap();

    // 5. KeySwapped when DPAPI pin differs from header pubkey
    let pin_path = dpapi::pubkey_pin_path(&cfg.data_dir, &cid);
    dpapi::write_protected_file(&pin_path, &[0x77u8; 32]).unwrap();
    assert!(matches!(
        locked.add_drop("blocked.txt", b"nope"),
        Err(VaultError::KeySwapped)
    ));

    // Unlock restores correct pin & merges drops
    let mut v2 = Vault::open(&lfb, b"droppw", cfg.clone()).unwrap();
    assert!(v2.has_pending_drops().unwrap());
    let report = v2.merge_drops().unwrap();
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.rejected, vec![bad_id]);
    assert!(report.added.contains(&"pics/cat (2).jpg".to_string()));
    assert!(report.added.contains(&".hidden (2)".to_string()));
    assert_eq!(&*v2.read_file("pics/cat (2).jpg").unwrap(), b"new-cat-bytes-2");
    assert_eq!(&*v2.read_file(".hidden (2)").unwrap(), b"dotfile-2");

    // Rejected drop was left in place in catalog
    assert!(v2.has_pending_drops().unwrap());
}

#[test]
fn compaction_at_lock_and_second_handle_swap_detection() {
    let (_dir, lfb, cfg) = test_env();
    let mut v1 = Vault::create(&lfb, b"comppw", KdfParams::TEST, cfg.clone()).unwrap();
    let mut v2 = Vault::open(&lfb, b"comppw", cfg.clone()).unwrap();

    // Write large data then overwrite/delete to generate >25% dead space
    let big = vec![0x33u8; 512 * 1024];
    v1.write_file("temp.bin", &big).unwrap();
    v1.write_file("keep.txt", b"still here").unwrap();
    v1.delete_file("temp.bin").unwrap();

    let before_stats = v1.compaction_stats();
    assert!(before_stats.should_compact_at_lock());
    let before_len = std::fs::metadata(&lfb).unwrap().len();

    let compacted = v1.lock().unwrap();
    assert!(compacted);
    let after_len = std::fs::metadata(&lfb).unwrap().len();
    assert!(after_len < before_len / 4);

    // Second handle v2 detects the compacted file swap via volume+file_index and commits cleanly!
    v2.write_file("from_v2.txt", b"after compaction").unwrap();
    assert_eq!(&*v2.read_file("keep.txt").unwrap(), b"still here");
    assert_eq!(&*v2.read_file("from_v2.txt").unwrap(), b"after compaction");
    v2.lock().unwrap();
}

#[test]
fn compaction_keeps_original_when_rename_refused() {
    let (_dir, lfb, cfg) = test_env();
    let mut v = Vault::create(&lfb, b"lockpw", KdfParams::TEST, cfg.clone()).unwrap();
    v.write_file("a.bin", &vec![0x11u8; 256 * 1024]).unwrap();
    v.delete_file("a.bin").unwrap();
    v.write_file("stay.txt", b"ok").unwrap();

    // Hold file open WITHOUT FILE_SHARE_DELETE so MoveFileExW(REPLACE_EXISTING) is refused on Windows
    #[cfg(windows)]
    let _blocker = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&lfb)
            .unwrap()
    };

    let compacted = v.compact().unwrap();
    #[cfg(windows)]
    assert!(!compacted, "expected rename to be refused while blocker holds handle");
    assert_eq!(&*v.read_file("stay.txt").unwrap(), b"ok");
    assert!(!lfb.with_extension("lfb.tmp").exists());
}

#[test]
fn kdf_bounds_and_path_validation() {
    assert!(KdfParams { m_kib: 4 * 1024 * 1024 + 1, t: 1, p: 1 }.validate().is_err());
    assert!(KdfParams { m_kib: 8192, t: 0, p: 1 }.validate().is_err());
    assert!(KdfParams { m_kib: 8192, t: 1001, p: 1 }.validate().is_err());
    assert!(KdfParams { m_kib: 8192, t: 1, p: 0 }.validate().is_err());
    assert!(KdfParams { m_kib: 8192, t: 1, p: 65 }.validate().is_err());
    assert!(KdfParams::default().validate().is_ok());

    for bad in ["", "/", "/a", "a/", "a//b", ".", "..", "a/./b", "a/../b", "a\\b", "c:a", "a\0b"] {
        assert!(validate_path(bad).is_err(), "expected invalid path: {bad:?}");
    }
    assert_eq!(numbered_collision_path("dir/pic.png", 2), "dir/pic (2).png");
    assert_eq!(numbered_collision_path(".env", 2), ".env (2)");
    assert_eq!(numbered_collision_path("dir/.hidden.txt", 3), "dir/.hidden (3).txt");
}

#[test]
fn decoy_password_probe_change_password_and_clear() {
    let (_dir, lfb, cfg) = test_env();
    let mut v = Vault::create_with_decoy(
        &lfb,
        b"real-pw",
        KdfParams::TEST,
        cfg.clone(),
        Some((b"decoy-pw", "cats")),
    )
    .unwrap();
    v.write_file("secret.txt", b"top secret").unwrap();
    v.lock().unwrap();

    // Real password opens real vault
    let mut v2 = Vault::open(&lfb, b"real-pw", cfg.clone()).unwrap();
    assert_eq!(&*v2.read_file("secret.txt").unwrap(), b"top secret");
    v2.lock().unwrap();

    // Decoy password fails Vault::open with BadPassword, and probe_decoy returns "cats"
    assert!(matches!(
        Vault::open(&lfb, b"decoy-pw", cfg.clone()),
        Err(VaultError::BadPassword)
    ));
    assert_eq!(Vault::probe_decoy(&lfb, b"decoy-pw").unwrap().as_deref(), Some("cats"));

    // Arbitrary wrong password fails both open and probe_decoy
    assert!(matches!(
        Vault::open(&lfb, b"wrong-pw", cfg.clone()),
        Err(VaultError::BadPassword)
    ));
    assert_eq!(Vault::probe_decoy(&lfb, b"wrong-pw").unwrap(), None);

    // Changing the real password preserves the decoy password!
    let mut v3 = Vault::open(&lfb, b"real-pw", cfg.clone()).unwrap();
    v3.change_password(b"real-pw-2", None).unwrap();
    v3.lock().unwrap();
    assert_eq!(Vault::probe_decoy(&lfb, b"decoy-pw").unwrap().as_deref(), Some("cats"));

    // Updating decoy theme & clearing decoy
    let mut v4 = Vault::open(&lfb, b"real-pw-2", cfg.clone()).unwrap();
    v4.set_decoy(b"real-pw-2", Some((b"decoy-nature", "nature"))).unwrap();
    v4.lock().unwrap();
    assert_eq!(Vault::probe_decoy(&lfb, b"decoy-pw").unwrap(), None);
    assert_eq!(Vault::probe_decoy(&lfb, b"decoy-nature").unwrap().as_deref(), Some("nature"));

    let mut v5 = Vault::open(&lfb, b"real-pw-2", cfg.clone()).unwrap();
    v5.set_decoy(b"real-pw-2", None).unwrap();
    v5.lock().unwrap();
    assert_eq!(Vault::probe_decoy(&lfb, b"decoy-nature").unwrap(), None);
    let mut v6 = Vault::open(&lfb, b"real-pw-2", cfg).unwrap();
    assert_eq!(&*v6.read_file("secret.txt").unwrap(), b"top secret");
}
