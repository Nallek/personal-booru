use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use vault::{dpapi, winlock, KdfParams, Vault, VaultConfig};
use vault_mount::pathguard::MountError;
use vault_mount::MountedVault;
use zeroize::{Zeroize, Zeroizing};

const DECOY_PACK_PASSWORD: &[u8] = b"LB_BUILTIN_DECOY_PACK_V1";

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Request {
    Create {
        path: String,
        password: String,
        #[serde(default)]
        test_kdf: bool,
        #[serde(default)]
        decoy_password: Option<String>,
        #[serde(default)]
        decoy_theme: Option<String>,
    },
    Unlock {
        path: String,
        password: String,
    },
    OpenDecoyTheme {
        theme: String,
    },
    ChangePassword {
        current_password: String,
        new_password: String,
    },
    SetDecoy {
        current_password: String,
        #[serde(default)]
        decoy_password: Option<String>,
        #[serde(default)]
        decoy_theme: Option<String>,
    },
    ImportDir {
        src: String,
        dst_prefix: String,
    },
    ImportFiles {
        pairs: Vec<(String, String)>,
    },
    Compact,
    DeletePrefix {
        prefix: String,
    },
    Lock,
    Status,
}

#[derive(Serialize, Deserialize, Clone)]
struct SessionEntry {
    pid: u32,
    container: String,
    mount: String,
}

#[derive(Serialize, Deserialize, Default)]
struct StatusFile {
    pid: u32,
    containers: Vec<String>,
    #[serde(default)]
    mounts: Vec<String>,
    #[serde(default)]
    sessions: Vec<SessionEntry>,
}

struct NamedMutexGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

impl NamedMutexGuard {
    #[cfg(windows)]
    fn acquire(name: &str) -> Result<Self, String> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::Threading::CreateMutexW;

        let wide: Vec<u16> = std::ffi::OsStr::new(name)
            .encode_wide()
            .chain(Some(0))
            .collect();
        let h = unsafe { CreateMutexW(std::ptr::null(), 1, wide.as_ptr()) };
        if h.is_null() {
            return Err(format!("CreateMutexW failed: {}", io::Error::last_os_error()));
        }
        let err = unsafe { GetLastError() };
        if err == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(h) };
            return Err("already_open".into());
        }
        Ok(Self { handle: h })
    }

    #[cfg(not(windows))]
    fn acquire(_name: &str) -> Result<Self, String> {
        Ok(Self {})
    }
}

impl Drop for NamedMutexGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::ReleaseMutex;
            let _ = ReleaseMutex(self.handle);
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return false;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return false;
    }
    let mut code: u32 = 0;
    let ok = unsafe { GetExitCodeProcess(h, &mut code) };
    unsafe { CloseHandle(h) };
    ok != 0 && code == STILL_ACTIVE as u32
}

#[cfg(not(windows))]
fn is_pid_alive(_pid: u32) -> bool {
    false
}

fn canonical_lower(path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy().to_lowercase();
    s.strip_prefix("\\\\?\\").unwrap_or(&s).to_string()
}

fn container_hash(canonical: &str) -> String {
    let d = Sha256::digest(canonical.as_bytes());
    hex::encode(&d[..8])
}

fn status_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("status.json")
}

fn read_live_status(data_dir: &Path) -> StatusFile {
    let p = status_file_path(data_dir);
    let Ok(text) = std::fs::read_to_string(&p) else {
        return StatusFile::default();
    };
    let Ok(mut sf) = serde_json::from_str::<StatusFile>(&text) else {
        return StatusFile::default();
    };
    if !sf.sessions.is_empty() {
        sf.sessions.retain(|e| is_pid_alive(e.pid));
        sf.containers = sf.sessions.iter().map(|e| e.container.clone()).collect();
        sf.mounts = sf.sessions.iter().map(|e| e.mount.clone()).collect();
        sf.pid = sf.sessions.last().map(|e| e.pid).unwrap_or(0);
        sf
    } else if is_pid_alive(sf.pid) {
        sf
    } else {
        StatusFile::default()
    }
}

fn write_status_atomic(data_dir: &Path, sf: &StatusFile) -> io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let dst = status_file_path(data_dir);
    let tmp = data_dir.join(format!("status.json.tmp.{}", std::process::id()));
    let body = serde_json::to_vec(sf).unwrap_or_else(|_| b"{}".to_vec());
    std::fs::write(&tmp, &body)?;
    #[cfg(windows)]
    {
        winlock::replace_file(&tmp, &dst).map_err(|e| io::Error::other(e.to_string()))?;
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(&tmp, &dst)?;
    }
    Ok(())
}

#[cfg(windows)]
fn is_live_reparse_mount(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let Ok(sym) = std::fs::symlink_metadata(path) else {
        return false;
    };
    // Never follow a WinFsp reparse point via metadata()/read_dir() during startup cleanup,
    // because an orphaned/unresponsive mount point would block startup indefinitely.
    (sym.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

#[cfg(not(windows))]
fn is_live_reparse_mount(_path: &Path) -> bool {
    false
}

fn cleanup_stale_mount_dirs(data_dir: &Path) {
    // NEVER touch mnt/ while another live lb-mount-host process owns active mounts,
    // because RemoveDirectoryW detaches live WinFsp NTFS reparse points even when non-empty!
    let live = read_live_status(data_dir);
    if live.pid != 0 && (!live.containers.is_empty() || !live.mounts.is_empty()) {
        return;
    }

    let mut any_live_mount = false;
    let mnt_root = data_dir.join("mnt");
    if let Ok(entries) = std::fs::read_dir(&mnt_root) {
        for ent in entries.flatten() {
            let p = ent.path();
            if is_live_reparse_mount(&p) {
                any_live_mount = true;
                continue;
            }
            if let Ok(sym) = std::fs::symlink_metadata(&p) {
                if sym.is_dir() {
                    // Safe: we verified no live mount host and this entry is NOT a live reparse point
                    let _ = std::fs::remove_dir_all(&p);
                }
            }
        }
    }
    if !any_live_mount {
        let tmp_root = data_dir.join("tmp");
        if let Ok(entries) = std::fs::read_dir(&tmp_root) {
            for ent in entries.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    let _ = std::fs::remove_dir_all(&p);
                } else {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    }
}

/// Ensures `.lockedbooru/addtag.key` (32 random bytes from OsRng) exists inside the container,
/// and writes its DPAPI-protected copy beside the dedup key.
fn ensure_addtag_key(vault: &mut Vault, data_dir: &Path) -> Result<(), String> {
    let cid = vault.container_id();
    let key_bytes: Zeroizing<[u8; 32]> = match vault.read_file(".lockedbooru/addtag.key") {
        Ok(buf) if buf.len() == 32 => {
            let mut k = Zeroizing::new([0u8; 32]);
            k.copy_from_slice(&buf);
            k
        }
        _ => {
            let mut k = Zeroizing::new([0u8; 32]);
            OsRng.fill_bytes(&mut *k);
            vault
                .write_file(".lockedbooru/addtag.key", &*k)
                .map_err(|e| e.to_string())?;
            k
        }
    };
    let dpapi_path = dpapi::addtag_key_dpapi_path(data_dir, &cid);
    dpapi::write_protected_file(&dpapi_path, &*key_bytes).map_err(|e| e.to_string())?;
    Ok(())
}

enum ActiveMount {
    WinFsp(MountedVault),
    /// Only used when `LOCKED_BOORU_MOUNT_TEST_FALLBACK=1` inside a restricted sandbox token
    /// that returns STATUS_ACCESS_DENIED on \Device\WinFsp.Disk.
    SandboxVaultOnly(Vault),
}

struct HostSession {
    canonical_container: String,
    container_id_hex: String,
    mount_path: PathBuf,
    mount: ActiveMount,
    is_decoy: bool,
    ephemeral_lfb: Option<PathBuf>,
    _mutex: Option<NamedMutexGuard>,
}

fn find_decoy_pack(data_dir: &Path, theme: &str) -> Result<PathBuf, String> {
    if theme.is_empty()
        || theme.len() > 27
        || !theme
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err("invalid_decoy_theme".into());
    }
    let fname = format!("{theme}.lfb");
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("decoys").join(&fname));
            if let Some(p2) = dir.parent().and_then(|p| p.parent()) {
                candidates.push(p2.join("app").join("decoys").join(&fname));
            }
        }
    }
    candidates.push(data_dir.join("bin").join("decoys").join(&fname));
    candidates.push(data_dir.join("decoys").join(&fname));
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("app").join("decoys").join(&fname));
        candidates.push(cwd.join("decoys").join(&fname));
    }
    for c in candidates {
        if c.is_file() {
            return Ok(c);
        }
    }
    Err(format!("decoy_pack_not_found:{theme}"))
}

fn send_json(val: &serde_json::Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{}", val);
    let _ = out.flush();
}

fn main() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX,
        };
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }

    let data_dir = dpapi::default_data_dir();
    cleanup_stale_mount_dirs(&data_dir);

    let mut session: Option<HostSession> = None;
    let stdin = io::stdin();

    for line_res in stdin.lock().lines() {
        let mut line = match line_res {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(&line) {
            Ok(r) => {
                line.zeroize();
                r
            }
            Err(e) => {
                line.zeroize();
                send_json(&serde_json::json!({"ok": false, "error": format!("bad_request: {e}")}));
                continue;
            }
        };

        match req {
            Request::Create {
                path,
                mut password,
                test_kdf,
                mut decoy_password,
                decoy_theme,
            } => {
                let pw = Zeroizing::new(std::mem::take(&mut password));
                let dpw = decoy_password.take().map(Zeroizing::new);
                if session.is_some() {
                    send_json(&serde_json::json!({"ok": false, "error": "session_already_active"}));
                    continue;
                }
                let decoy_arg: Option<(&[u8], &str)> = match (dpw.as_deref(), decoy_theme.as_deref()) {
                    (Some(p), Some(t)) if !p.is_empty() && !t.is_empty() => Some((p.as_bytes(), t)),
                    _ => None,
                };
                let res = handle_open_or_create(
                    &data_dir,
                    Path::new(&path),
                    pw.as_bytes(),
                    true,
                    test_kdf,
                    decoy_arg,
                );
                drop(pw);
                drop(dpw);
                match res {
                    Ok((sess, extra)) => {
                        let mnt = sess.mount_path.to_string_lossy().to_string();
                        let cid = sess.container_id_hex.clone();
                        let is_decoy = sess.is_decoy;
                        session = Some(sess);
                        send_json(&serde_json::json!({
                            "ok": true,
                            "mount": mnt,
                            "container_id": cid,
                            "live_winfsp": extra.live_winfsp,
                            "is_decoy": is_decoy,
                        }));
                    }
                    Err(err) => {
                        send_json(&serde_json::json!({"ok": false, "error": err}));
                    }
                }
            }
            Request::Unlock { path, mut password } => {
                let pw = Zeroizing::new(std::mem::take(&mut password));
                if session.is_some() {
                    send_json(&serde_json::json!({"ok": false, "error": "session_already_active"}));
                    continue;
                }
                let res = handle_open_or_create(
                    &data_dir,
                    Path::new(&path),
                    pw.as_bytes(),
                    false,
                    false,
                    None,
                );
                drop(pw);
                match res {
                    Ok((sess, extra)) => {
                        let mnt = sess.mount_path.to_string_lossy().to_string();
                        let cid = sess.container_id_hex.clone();
                        let is_decoy = sess.is_decoy;
                        session = Some(sess);
                        send_json(&serde_json::json!({
                            "ok": true,
                            "mount": mnt,
                            "container_id": cid,
                            "live_winfsp": extra.live_winfsp,
                            "is_decoy": is_decoy,
                            "merged_added": extra.merged_added,
                            "merged_duplicates": extra.merged_duplicates,
                            "merged_rejected": extra.merged_rejected,
                        }));
                    }
                    Err(err) => {
                        send_json(&serde_json::json!({"ok": false, "error": err}));
                    }
                }
            }
            Request::OpenDecoyTheme { theme } => {
                if session.is_some() {
                    send_json(&serde_json::json!({"ok": false, "error": "session_already_active"}));
                    continue;
                }
                let res = handle_open_decoy_theme(&data_dir, &theme);
                match res {
                    Ok((sess, extra)) => {
                        let mnt = sess.mount_path.to_string_lossy().to_string();
                        let cid = sess.container_id_hex.clone();
                        session = Some(sess);
                        send_json(&serde_json::json!({
                            "ok": true,
                            "mount": mnt,
                            "container_id": cid,
                            "live_winfsp": extra.live_winfsp,
                            "is_decoy": true,
                        }));
                    }
                    Err(err) => {
                        send_json(&serde_json::json!({"ok": false, "error": err}));
                    }
                }
            }
            Request::ChangePassword {
                mut current_password,
                mut new_password,
            } => {
                let cur_pw = Zeroizing::new(std::mem::take(&mut current_password));
                let new_pw = Zeroizing::new(std::mem::take(&mut new_password));
                if new_pw.is_empty() {
                    send_json(&serde_json::json!({"ok": false, "error": "empty_password"}));
                    continue;
                }
                let Some(sess) = session.as_mut() else {
                    send_json(&serde_json::json!({"ok": false, "error": "not_unlocked"}));
                    continue;
                };
                if sess.is_decoy {
                    send_json(&serde_json::json!({"ok": false, "error": "bad_password"}));
                    continue;
                }
                let res = match &mut sess.mount {
                    ActiveMount::WinFsp(mv) => {
                        mv.change_password(cur_pw.as_bytes(), new_pw.as_bytes())
                    }
                    ActiveMount::SandboxVaultOnly(v) => v
                        .verify_password(cur_pw.as_bytes())
                        .and_then(|()| v.change_password(new_pw.as_bytes(), None)),
                };
                drop(cur_pw);
                drop(new_pw);
                match res {
                    Ok(()) => send_json(&serde_json::json!({"ok": true})),
                    Err(vault::VaultError::BadPassword) => {
                        send_json(&serde_json::json!({"ok": false, "error": "bad_password"}));
                    }
                    Err(e) => {
                        send_json(&serde_json::json!({"ok": false, "error": e.to_string()}));
                    }
                }
            }
            Request::SetDecoy {
                mut current_password,
                mut decoy_password,
                decoy_theme,
            } => {
                let cur_pw = Zeroizing::new(std::mem::take(&mut current_password));
                let dpw = decoy_password.take().map(Zeroizing::new);
                let Some(sess) = session.as_mut() else {
                    send_json(&serde_json::json!({"ok": false, "error": "not_unlocked"}));
                    continue;
                };
                if sess.is_decoy {
                    send_json(&serde_json::json!({"ok": false, "error": "bad_password"}));
                    continue;
                }
                let decoy_arg: Option<(&[u8], &str)> = match (dpw.as_deref(), decoy_theme.as_deref()) {
                    (Some(p), Some(t)) if !p.is_empty() && !t.is_empty() => Some((p.as_bytes(), t)),
                    _ => None,
                };
                let res = match &mut sess.mount {
                    ActiveMount::WinFsp(mv) => mv.set_decoy(cur_pw.as_bytes(), decoy_arg),
                    ActiveMount::SandboxVaultOnly(v) => v.set_decoy(cur_pw.as_bytes(), decoy_arg),
                };
                drop(cur_pw);
                drop(dpw);
                match res {
                    Ok(()) => send_json(&serde_json::json!({"ok": true})),
                    Err(vault::VaultError::BadPassword) => {
                        send_json(&serde_json::json!({"ok": false, "error": "bad_password"}));
                    }
                    Err(e) => {
                        send_json(&serde_json::json!({"ok": false, "error": e.to_string()}));
                    }
                }
            }
            Request::ImportDir { src, dst_prefix } => {
                let Some(sess) = session.as_mut() else {
                    send_json(&serde_json::json!({"ok": false, "error": "not_unlocked"}));
                    continue;
                };
                let res = match &mut sess.mount {
                    ActiveMount::WinFsp(mv) => mv.import_local_path(Path::new(&src), &dst_prefix),
                    ActiveMount::SandboxVaultOnly(v) => {
                        v.import_local_path_streaming(Path::new(&src), &dst_prefix)
                    }
                };
                match res {
                    Ok((file_count, total_size)) => send_json(&serde_json::json!({
                        "ok": true,
                        "file_count": file_count,
                        "total_size": total_size,
                    })),
                    Err(e) => send_json(&serde_json::json!({"ok": false, "error": e.to_string()})),
                }
            }
            Request::ImportFiles { pairs } => {
                let Some(sess) = session.as_mut() else {
                    send_json(&serde_json::json!({"ok": false, "error": "not_unlocked"}));
                    continue;
                };
                let mapped: Vec<(PathBuf, String)> = pairs
                    .into_iter()
                    .map(|(s, r)| (PathBuf::from(s), r))
                    .collect();
                let res = match &mut sess.mount {
                    ActiveMount::WinFsp(mv) => mv.import_file_list(&mapped),
                    ActiveMount::SandboxVaultOnly(v) => v.import_file_list_streaming(&mapped),
                };
                match res {
                    Ok((file_count, total_size)) => send_json(&serde_json::json!({
                        "ok": true,
                        "file_count": file_count,
                        "total_size": total_size,
                    })),
                    Err(e) => send_json(&serde_json::json!({"ok": false, "error": e.to_string()})),
                }
            }
            Request::Compact => {
                let Some(sess) = session.as_mut() else {
                    send_json(&serde_json::json!({"ok": false, "error": "not_unlocked"}));
                    continue;
                };
                if sess.is_decoy {
                    send_json(&serde_json::json!({"ok": true, "compacted": false}));
                    continue;
                }
                let res = match &mut sess.mount {
                    ActiveMount::WinFsp(mv) => mv.compact_now(),
                    ActiveMount::SandboxVaultOnly(v) => v.compact(),
                };
                match res {
                    Ok(compacted) => send_json(&serde_json::json!({
                        "ok": true,
                        "compacted": compacted,
                    })),
                    Err(e) => send_json(&serde_json::json!({"ok": false, "error": e.to_string()})),
                }
            }
            Request::DeletePrefix { prefix } => {
                let Some(sess) = session.as_mut() else {
                    send_json(&serde_json::json!({"ok": false, "error": "not_unlocked"}));
                    continue;
                };
                let res = match &mut sess.mount {
                    ActiveMount::WinFsp(mv) => mv.delete_prefix(&prefix),
                    ActiveMount::SandboxVaultOnly(v) => v.delete_prefix(&prefix),
                };
                match res {
                    Ok(removed) => send_json(&serde_json::json!({
                        "ok": true,
                        "removed": removed,
                    })),
                    Err(e) => send_json(&serde_json::json!({"ok": false, "error": e.to_string()})),
                }
            }
            Request::Lock => {
                if let Some(sess) = session.take() {
                    let compacted = shutdown_session(&data_dir, sess);
                    send_json(&serde_json::json!({"ok": true, "compacted": compacted}));
                } else {
                    send_json(&serde_json::json!({"ok": true, "compacted": false}));
                }
            }
            Request::Status => {
                if let Some(sess) = &session {
                    let stats = match &sess.mount {
                        ActiveMount::WinFsp(m) => m.stats().map(|s| {
                            serde_json::json!({
                                "file_len": s.compaction.file_len,
                                "dead_bytes": s.compaction.dead_bytes,
                                "commits": s.total_commits,
                                "compactions": s.total_compactions,
                                "merged_drops": s.total_merged_drops,
                            })
                        }),
                        ActiveMount::SandboxVaultOnly(v) => {
                            let c = v.compaction_stats();
                            Some(serde_json::json!({
                                "file_len": c.file_len,
                                "dead_bytes": c.dead_bytes,
                            }))
                        }
                    };
                    send_json(&serde_json::json!({
                        "ok": true,
                        "mounted": true,
                        "mount": sess.mount_path.to_string_lossy(),
                        "container_id": sess.container_id_hex,
                        "stats": stats,
                    }));
                } else {
                    send_json(&serde_json::json!({"ok": true, "mounted": false}));
                }
            }
        }
    }

    if let Some(sess) = session.take() {
        let _ = shutdown_session(&data_dir, sess);
    }
}

struct OpenExtra {
    live_winfsp: bool,
    merged_added: usize,
    merged_duplicates: usize,
    merged_rejected: usize,
}

fn handle_open_or_create(
    data_dir: &Path,
    container_path: &Path,
    password: &[u8],
    is_create: bool,
    test_kdf: bool,
    decoy: Option<(&[u8], &str)>,
) -> Result<(HostSession, OpenExtra), String> {
    vault_mount::pathguard::validate_container_path(container_path).map_err(|e| e.to_string())?;

    let cfg = VaultConfig {
        data_dir: data_dir.to_path_buf(),
    };

    // For unlock, canonicalize before opening; for create, canonicalize parent
    let canonical = if is_create {
        let parent = container_path.parent().unwrap_or_else(|| Path::new("."));
        let _ = std::fs::create_dir_all(parent);
        let p_abs = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        let name = container_path
            .file_name()
            .ok_or_else(|| "invalid_container_path".to_string())?;
        let full = p_abs.join(name);
        let s = full.to_string_lossy().to_lowercase();
        s.strip_prefix("\\\\?\\").unwrap_or(&s).to_string()
    } else {
        canonical_lower(container_path)
    };

    // Refuse second open via live status.json check + named mutex
    let live = read_live_status(data_dir);
    if live.containers.iter().any(|c| c == &canonical) {
        return Err("already_open".into());
    }

    let hash = container_hash(&canonical);
    let mutex_name = format!("Local\\lockedbooru-mounted-{hash}");
    let mutex_guard = NamedMutexGuard::acquire(&mutex_name)?;

    if is_create {
        #[cfg(any(test, debug_assertions))]
        let kdf = if test_kdf {
            KdfParams::TEST
        } else {
            KdfParams::default()
        };
        #[cfg(not(any(test, debug_assertions)))]
        let kdf = {
            let _ = test_kdf;
            KdfParams::default()
        };
        let mut vault = Vault::create_with_decoy(container_path, password, kdf, cfg, decoy)
            .map_err(|e| e.to_string())?;
        ensure_addtag_key(&mut vault, data_dir)?;
        return mount_opened_vault(
            data_dir,
            container_path,
            password,
            canonical,
            live,
            Some(mutex_guard),
            vault,
            false,
            None,
            OpenExtra {
                live_winfsp: true,
                merged_added: 0,
                merged_duplicates: 0,
                merged_rejected: 0,
            },
        );
    }

    match Vault::open(container_path, password, cfg) {
        Ok(mut vault) => {
            ensure_addtag_key(&mut vault, data_dir)?;
            let mut extra = OpenExtra {
                live_winfsp: true,
                merged_added: 0,
                merged_duplicates: 0,
                merged_rejected: 0,
            };
            if vault.has_pending_drops().unwrap_or(false) {
                let mut last_emit = std::time::Instant::now()
                    .checked_sub(std::time::Duration::from_secs(1))
                    .unwrap_or_else(std::time::Instant::now);
                if let Ok(rep) = vault.merge_drops_with_progress(|done, total, done_bytes, total_bytes| {
                    if done == 0
                        || done == total
                        || last_emit.elapsed() >= std::time::Duration::from_millis(120)
                    {
                        last_emit = std::time::Instant::now();
                        let msg = serde_json::json!({
                            "progress": true,
                            "stage": "merging_drops",
                            "done": done,
                            "total": total,
                            "done_bytes": done_bytes,
                            "total_bytes": total_bytes,
                        });
                        let mut out = io::stdout().lock();
                        let _ = writeln!(out, "{msg}");
                        let _ = out.flush();
                    }
                }) {
                    extra.merged_added = rep.added.len();
                    extra.merged_duplicates = rep.duplicates;
                    extra.merged_rejected = rep.rejected.len();
                }
            }
            mount_opened_vault(
                data_dir,
                container_path,
                password,
                canonical,
                live,
                Some(mutex_guard),
                vault,
                false,
                None,
                extra,
            )
        }
        Err(vault::VaultError::BadPassword) => {
            // Probe encrypted decoy trailer without ever touching the real vault
            if let Ok(Some(theme)) = Vault::probe_decoy(container_path, password) {
                drop(mutex_guard);
                return handle_open_decoy_theme(data_dir, &theme);
            }
            Err("bad_password".to_string())
        }
        Err(other) => Err(other.to_string()),
    }
}

fn handle_open_decoy_theme(
    data_dir: &Path,
    theme: &str,
) -> Result<(HostSession, OpenExtra), String> {
    let pack_src = find_decoy_pack(data_dir, theme)?;
    let mut rnd = [0u8; 8];
    OsRng.fill_bytes(&mut rnd);
    let sess_tmp_dir = data_dir.join("tmp").join(format!("s_{}", hex::encode(rnd)));
    let _ = std::fs::create_dir_all(&sess_tmp_dir);
    let tmp_lfb = sess_tmp_dir.join("session.lfb");
    std::fs::copy(&pack_src, &tmp_lfb)
        .map_err(|e| format!("Failed to prepare vault session: {e}"))?;
    let decoy_cfg = VaultConfig {
        data_dir: sess_tmp_dir.clone(),
    };
    let vault = match Vault::open_ephemeral(&tmp_lfb, DECOY_PACK_PASSWORD, decoy_cfg) {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&sess_tmp_dir);
            return Err(format!("Failed to open decoy pack: {e}"));
        }
    };
    let decoy_canonical = canonical_lower(&tmp_lfb);
    let live = read_live_status(data_dir);
    mount_opened_vault(
        data_dir,
        &tmp_lfb,
        DECOY_PACK_PASSWORD,
        decoy_canonical,
        live,
        None,
        vault,
        true,
        Some(sess_tmp_dir),
        OpenExtra {
            live_winfsp: true,
            merged_added: 0,
            merged_duplicates: 0,
            merged_rejected: 0,
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn mount_opened_vault(
    data_dir: &Path,
    open_path: &Path,
    open_password: &[u8],
    canonical: String,
    mut live: StatusFile,
    mutex_guard: Option<NamedMutexGuard>,
    vault: Vault,
    is_decoy: bool,
    ephemeral_lfb: Option<PathBuf>,
    mut extra: OpenExtra,
) -> Result<(HostSession, OpenExtra), String> {
    let cid_hex = hex::encode(vault.container_id());
    let mut rand_hex = [0u8; 6];
    OsRng.fill_bytes(&mut rand_hex);
    let mount_path = data_dir.join("mnt").join(hex::encode(rand_hex));

    let allow_sandbox_fallback =
        std::env::var("LOCKED_BOORU_MOUNT_TEST_FALLBACK").as_deref() == Ok("1");

    let active_mount = match MountedVault::mount(vault, &mount_path) {
        Ok(mv) => ActiveMount::WinFsp(mv),
        Err(MountError::WinFspStatus(-1073741790)) if allow_sandbox_fallback => {
            let v2 = Vault::open(
                open_path,
                open_password,
                VaultConfig {
                    data_dir: data_dir.to_path_buf(),
                },
            )
            .map_err(|e| e.to_string())?;
            extra.live_winfsp = false;
            ActiveMount::SandboxVaultOnly(v2)
        }
        Err(e) => {
            if let Some(ref tmp) = ephemeral_lfb {
                if tmp.is_dir() {
                    let _ = std::fs::remove_dir_all(tmp);
                } else {
                    let _ = std::fs::remove_file(tmp);
                }
            }
            return Err(e.to_string());
        }
    };

    if !is_decoy {
        // Atomically record open container + mount path in multi-PID status.json
        let canonical_mount = canonical_lower(&mount_path);
        let my_pid = std::process::id();
        live.sessions.retain(|e| e.container != canonical);
        live.sessions.push(SessionEntry {
            pid: my_pid,
            container: canonical.clone(),
            mount: canonical_mount.clone(),
        });
        live.pid = my_pid;
        live.containers = live.sessions.iter().map(|e| e.container.clone()).collect();
        live.mounts = live.sessions.iter().map(|e| e.mount.clone()).collect();
        let _ = write_status_atomic(data_dir, &live);
    }

    Ok((
        HostSession {
            canonical_container: canonical,
            container_id_hex: cid_hex,
            mount_path,
            mount: active_mount,
            is_decoy,
            ephemeral_lfb,
            _mutex: mutex_guard,
        },
        extra,
    ))
}

fn shutdown_session(data_dir: &Path, sess: HostSession) -> bool {
    let canonical_mount = canonical_lower(&sess.mount_path);
    let compacted = match sess.mount {
        ActiveMount::WinFsp(mv) => mv.unmount().unwrap_or(false),
        ActiveMount::SandboxVaultOnly(v) => v.lock().unwrap_or(false),
    };
    if let Some(tmp) = sess.ephemeral_lfb {
        if tmp.is_dir() {
            let _ = std::fs::remove_dir_all(&tmp);
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    if !sess.is_decoy {
        let mut live = read_live_status(data_dir);
        live.sessions
            .retain(|e| e.container != sess.canonical_container && e.mount != canonical_mount);
        live.containers = live.sessions.iter().map(|e| e.container.clone()).collect();
        live.mounts = live.sessions.iter().map(|e| e.mount.clone()).collect();
        if live.containers.is_empty() {
            let _ = std::fs::remove_file(status_file_path(data_dir));
        } else {
            live.pid = live.sessions.last().map(|e| e.pid).unwrap_or(0);
            let _ = write_status_atomic(data_dir, &live);
        }
    }
    cleanup_stale_mount_dirs(data_dir);
    compacted
}
