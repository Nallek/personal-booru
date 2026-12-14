use lb_add_lib::{
    add_batch_mutex_name, add_batch_pipe_name, canonical_lower, default_data_dir,
    disable_error_dialogs, ensure_wer_exclusions, plain_delete_file, read_len_prefixed_frame,
    resolve_container_path, seal_and_store_drop, write_len_prefixed_frame, SealStoreOutcome,
    MAX_PIPE_FRAME,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Copy,
    Move,
    Register,
    Unregister,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BatchHandoff {
    is_move: bool,
    paths: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
struct RunSummary {
    ok: bool,
    added: usize,
    moved: usize,
    duplicates: usize,
    failed: usize,
    summary: String,
}

fn format_summary_text(added: usize, moved: usize, duplicates: usize, failed: usize) -> String {
    let mut parts = Vec::new();
    if moved > 0 && added == 0 {
        parts.push(format!("Moved {moved} to the Booru."));
    } else if added > 0 && moved == 0 {
        parts.push(format!("Added {added} to the Booru."));
    } else if added > 0 && moved > 0 {
        parts.push(format!("Added {added} and moved {moved} to the Booru."));
    }
    if duplicates > 0 {
        parts.push(format!("{duplicates} already inside, kept."));
    }
    if failed > 0 {
        parts.push(format!("{failed} failed, kept."));
    }
    if parts.is_empty() {
        "Nothing to add.".to_string()
    } else {
        parts.join(" ")
    }
}

fn print_summary_json(s: &RunSummary) {
    if let Ok(line) = serde_json::to_string(s) {
        println!("{line}");
    }
}

fn parse_args() -> Result<(Mode, Option<PathBuf>, Vec<PathBuf>, bool, bool), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Err(
            "usage: lb-add (--register | --unregister | (--copy | --move) [--container <path>] [--no-toast] [--no-batch] <paths...>)"
                .into(),
        );
    }

    let mut mode: Option<Mode> = None;
    let mut container: Option<PathBuf> = None;
    let mut no_toast = false;
    let mut no_batch = false;
    let mut paths: Vec<PathBuf> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--register" => mode = Some(Mode::Register),
            "--unregister" => mode = Some(Mode::Unregister),
            "--copy" => mode = Some(Mode::Copy),
            "--move" => mode = Some(Mode::Move),
            "--no-toast" => no_toast = true,
            "--no-batch" => no_batch = true,
            "--container" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err("--container requires a path".into());
                };
                container = Some(PathBuf::from(val));
            }
            other => {
                if other.starts_with("--") {
                    return Err(format!("unknown flag: {other}"));
                }
                paths.push(PathBuf::from(other));
            }
        }
        i += 1;
    }

    let mode = mode.ok_or_else(|| "missing mode (--copy, --move, --register, --unregister)".to_string())?;
    Ok((mode, container, paths, no_toast, no_batch))
}

// ---------------------------------------------------------------------------
// Per-user HKCU registration (--register / --unregister)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod registration {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn set_hkcu_sz(subkey: &str, value_name: Option<&str>, data: &str) -> Result<(), String> {
        let wsub = to_wide(subkey);
        let mut hkey: HKEY = std::ptr::null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wsub.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            return Err(format!("RegCreateKeyExW({subkey}) failed: {status}"));
        }

        let wval_opt = value_name.map(to_wide);
        let wval_ptr = wval_opt
            .as_ref()
            .map(|v| v.as_ptr())
            .unwrap_or(std::ptr::null());
        let wdata = to_wide(data);
        let byte_len = (wdata.len() * 2) as u32;
        let set_status = unsafe {
            RegSetValueExW(
                hkey,
                wval_ptr,
                0,
                REG_SZ,
                wdata.as_ptr() as *const u8,
                byte_len,
            )
        };
        unsafe { RegCloseKey(hkey) };
        if set_status != 0 {
            return Err(format!("RegSetValueExW({subkey}) failed: {set_status}"));
        }
        Ok(())
    }

    fn delete_hkcu_tree(subkey: &str) {
        let wsub = to_wide(subkey);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, wsub.as_ptr());
        }
    }

    fn send_to_dir() -> Option<PathBuf> {
        std::env::var("APPDATA")
            .ok()
            .map(|a| PathBuf::from(a).join("Microsoft").join("Windows").join("SendTo"))
    }

    pub fn register_all(data_dir: &Path) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let bin_dir = exe
            .parent()
            .ok_or_else(|| "cannot resolve executable directory".to_string())?;
        let add_exe = exe.to_string_lossy().to_string();
        let nmhost_exe = bin_dir.join("lb-add-nmhost.exe");
        let app_exe = bin_dir.join("locked-booru.exe");

        // 1. Explorer context menu verbs for files (*) & folders (Directory)
        let copy_cmd = format!("\"{add_exe}\" --copy \"%1\"");
        let move_cmd = format!("\"{add_exe}\" --move \"%1\"");

        for scope in ["*", "Directory"] {
            let add_key = format!(r"Software\Classes\{scope}\shell\LockedBooruAdd");
            set_hkcu_sz(&add_key, None, "Add to Booru")?;
            set_hkcu_sz(&format!(r"{add_key}\command"), None, &copy_cmd)?;

            let move_key = format!(r"Software\Classes\{scope}\shell\LockedBooruMove");
            set_hkcu_sz(&move_key, None, "Move to Booru")?;
            set_hkcu_sz(&format!(r"{move_key}\command"), None, &move_cmd)?;
        }

        // 2. Send To shortcuts (.cmd wrappers supporting multi-file selection via %*)
        if let Some(sendto) = send_to_dir() {
            if std::fs::create_dir_all(&sendto).is_ok() {
                let copy_bat = format!("@echo off\r\n\"{add_exe}\" --copy %*\r\n");
                let move_bat = format!("@echo off\r\n\"{add_exe}\" --move %*\r\n");
                let _ = std::fs::write(sendto.join("Add to Booru.cmd"), copy_bat);
                let _ = std::fs::write(sendto.join("Move to Booru.cmd"), move_bat);
            }
        }

        // 3. `.lfb` per-user file association -> LockedBooru.Container -> locked-booru.exe "%1"
        set_hkcu_sz(r"Software\Classes\.lfb", None, "LockedBooru.Container")?;
        set_hkcu_sz(
            r"Software\Classes\LockedBooru.Container",
            None,
            "Locked Booru Container",
        )?;
        let open_cmd = format!("\"{}\" \"%1\"", app_exe.to_string_lossy());
        set_hkcu_sz(
            r"Software\Classes\LockedBooru.Container\shell\open\command",
            None,
            &open_cmd,
        )?;

        // 4. Native messaging host manifest for Firefox / Zen
        std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
        let manifest_path = data_dir.join("lb-add-nmhost.json");
        let manifest = serde_json::json!({
            "name": "add_to_lockedbooru",
            "description": "Personal Booru native messaging host",
            "path": nmhost_exe.to_string_lossy(),
            "type": "stdio",
            "allowed_extensions": ["add@lockedbooru.local"]
        });
        let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
        std::fs::write(&manifest_path, manifest_bytes).map_err(|e| e.to_string())?;
        set_hkcu_sz(
            r"Software\Mozilla\NativeMessagingHosts\add_to_lockedbooru",
            None,
            &manifest_path.to_string_lossy(),
        )?;

        // 5. HKCU WER exclusions for all 8 executables
        ensure_wer_exclusions()?;

        Ok(())
    }

    pub fn unregister_all(data_dir: &Path) -> Result<(), String> {
        for scope in ["*", "Directory"] {
            delete_hkcu_tree(&format!(r"Software\Classes\{scope}\shell\LockedBooruAdd"));
            delete_hkcu_tree(&format!(r"Software\Classes\{scope}\shell\LockedBooruMove"));
        }
        delete_hkcu_tree(r"Software\Classes\.lfb");
        delete_hkcu_tree(r"Software\Classes\LockedBooru.Container");
        delete_hkcu_tree(r"Software\Mozilla\NativeMessagingHosts\add_to_lockedbooru");

        let manifest_path = data_dir.join("lb-add-nmhost.json");
        let _ = std::fs::remove_file(manifest_path);

        if let Some(sendto) = send_to_dir() {
            for name in [
                "Add to Booru.cmd",
                "Move to Booru.cmd",
                "Add to Booru.lnk",
                "Move to Booru.lnk",
            ] {
                let _ = std::fs::remove_file(sendto.join(name));
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod registration {
    use super::*;
    pub fn register_all(_data_dir: &Path) -> Result<(), String> {
        Ok(())
    }
    pub fn unregister_all(_data_dir: &Path) -> Result<(), String> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Recursive folder walker & drop sealing
// ---------------------------------------------------------------------------

fn collect_files_recursive(
    base_dir: &Path,
    cur_dir: &Path,
    root_name: &str,
    skip_canonical: &str,
    is_move: bool,
    out: &mut Vec<(PathBuf, String, bool)>,
) {
    let Ok(rd) = std::fs::read_dir(cur_dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for entry in entries {
        let Ok(meta) = std::fs::symlink_metadata(&entry) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_files_recursive(base_dir, &entry, root_name, skip_canonical, is_move, out);
        } else if meta.is_file() {
            if canonical_lower(&entry) == skip_canonical {
                continue;
            }
            if let Ok(rel_sub) = entry.strip_prefix(base_dir) {
                let sub_str = rel_sub.to_string_lossy().replace('\\', "/");
                let rel = if root_name.is_empty() {
                    sub_str
                } else {
                    format!("{root_name}/{sub_str}")
                };
                out.push((entry, rel, is_move));
            }
        }
    }
}

fn expand_inputs(
    batches: &[BatchHandoff],
    container_path: &Path,
) -> Vec<(PathBuf, String, bool)> {
    let skip_canonical = canonical_lower(container_path);
    let mut items = Vec::new();
    for batch in batches {
        for raw_p in &batch.paths {
            let p = PathBuf::from(raw_p);
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                items.push((p, String::new(), batch.is_move));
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
                    .unwrap_or("file.bin")
                    .to_string();
                items.push((p, name, batch.is_move));
            } else if meta.is_dir() {
                let root_name = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                collect_files_recursive(&p, &p, &root_name, &skip_canonical, batch.is_move, &mut items);
            }
        }
    }
    items
}

fn process_batches(
    batches: &[BatchHandoff],
    container_path: &Path,
    data_dir: &Path,
) -> RunSummary {
    let items = expand_inputs(batches, container_path);
    let mut added = 0usize;
    let mut moved = 0usize;
    let mut duplicates = 0usize;
    let mut failed = 0usize;

    for (abs_path, rel_name, is_move) in items {
        if rel_name.is_empty() {
            failed += 1;
            continue;
        }
        let bytes = match std::fs::read(&abs_path) {
            Ok(b) => Zeroizing::new(b),
            Err(_) => {
                failed += 1;
                continue;
            }
        };

        match seal_and_store_drop(container_path, &rel_name, &bytes, None, data_dir) {
            Ok(SealStoreOutcome::Added { .. }) => {
                if is_move {
                    if plain_delete_file(&abs_path).is_ok() {
                        moved += 1;
                    } else {
                        // Sealed safely, but original could not be removed; count as added
                        added += 1;
                    }
                } else {
                    added += 1;
                }
            }
            Ok(SealStoreOutcome::Duplicate) => {
                // Duplicate: NEVER delete original on --move!
                duplicates += 1;
            }
            Err(_) => {
                // Failure: NEVER delete original on --move!
                failed += 1;
            }
        }
        drop(bytes);
    }

    let summary = format_summary_text(added, moved, duplicates, failed);
    RunSummary {
        ok: failed == 0 || (added + moved + duplicates) > 0,
        added,
        moved,
        duplicates,
        failed,
        summary,
    }
}

// ---------------------------------------------------------------------------
// Leader election & 400 ms batching over named pipe
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn elect_and_collect_batch(
    data_dir: &Path,
    container_path: &Path,
    own: BatchHandoff,
) -> Option<Vec<BatchHandoff>> {
    use lb_add_lib::winpipe::{self, NamedMutexGuard, PipeServerHandle};

    let mutex_name = add_batch_mutex_name(data_dir, container_path);
    let pipe_name = add_batch_pipe_name(data_dir, container_path);

    for _attempt in 0..8 {
        match NamedMutexGuard::try_acquire(&mutex_name) {
            Ok(Some(leader_guard)) => {
                // We are the leader!
                let collected = Arc::new(Mutex::new(vec![own]));
                let last_arrival = Arc::new(Mutex::new(Instant::now()));
                let accepting = Arc::new(AtomicBool::new(true));

                let c_thread = Arc::clone(&collected);
                let l_thread = Arc::clone(&last_arrival);
                let a_thread = Arc::clone(&accepting);
                let p_thread = pipe_name.clone();

                let server_handle = std::thread::spawn(move || {
                    while a_thread.load(Ordering::SeqCst) {
                        let Ok(pipe) = PipeServerHandle::create(&p_thread) else {
                            std::thread::sleep(Duration::from_millis(10));
                            continue;
                        };
                        if pipe.accept_client().is_err() {
                            continue;
                        }
                        if !a_thread.load(Ordering::SeqCst) {
                            pipe.disconnect_and_close();
                            break;
                        }
                        let mut f = pipe.into_file();
                        if let Ok(Some(frame)) = read_len_prefixed_frame(&mut f, MAX_PIPE_FRAME) {
                            if let Ok(handoff) = serde_json::from_slice::<BatchHandoff>(&frame) {
                                c_thread.lock().push(handoff);
                                *l_thread.lock() = Instant::now();
                                let _ = write_len_prefixed_frame(&mut f, br#"{"ok":true}"#);
                            } else {
                                let _ = write_len_prefixed_frame(&mut f, br#"{"ok":false}"#);
                            }
                        }
                        drop(f);
                    }
                });

                // 400 ms sliding quiet window, capped at 2500 ms total burst wait
                let window_start = Instant::now();
                let quiet = Duration::from_millis(400);
                let max_wait = Duration::from_millis(2500);
                loop {
                    std::thread::sleep(Duration::from_millis(25));
                    let since_last = last_arrival.lock().elapsed();
                    if since_last >= quiet || window_start.elapsed() >= max_wait {
                        break;
                    }
                }

                // Close intake cleanly: flip flag, release mutex first so new arrivals elect a fresh leader,
                // then wake and join our pipe accept thread.
                accepting.store(false, Ordering::SeqCst);
                drop(leader_guard);
                winpipe::wake_server(&pipe_name);
                let _ = server_handle.join();

                let result = std::mem::take(&mut *collected.lock());
                return Some(result);
            }
            Ok(None) => {
                // Follower: connect to leader pipe, send handoff, wait for explicit ack before exiting!
                let req = serde_json::to_vec(&own).unwrap_or_default();
                let start = Instant::now();
                let mut handed_off = false;
                while start.elapsed() < Duration::from_millis(1500) {
                    match winpipe::rpc_call(&pipe_name, &req, 150) {
                        Ok(Some(reply)) => {
                            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&reply) {
                                if v.get("ok").and_then(|b| b.as_bool()) == Some(true) {
                                    handed_off = true;
                                    break;
                                }
                            }
                            break;
                        }
                        Ok(None) => {
                            // Pipe not created yet or leader already closed it; brief backoff then recheck
                            std::thread::sleep(Duration::from_millis(20));
                            // Re-check if mutex is now free
                            if let Ok(Some(g)) = NamedMutexGuard::try_acquire(&mutex_name) {
                                drop(g);
                                break;
                            }
                        }
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                    }
                }
                if handed_off {
                    return None; // Follower done after explicit leader ack!
                }
                // Otherwise loop back and try becoming leader
            }
            Err(_) => {
                return Some(vec![own]);
            }
        }
    }

    // Fallback: process locally so nothing is ever lost
    Some(vec![own])
}

#[cfg(not(windows))]
fn elect_and_collect_batch(
    _data_dir: &Path,
    _container_path: &Path,
    own: BatchHandoff,
) -> Option<Vec<BatchHandoff>> {
    Some(vec![own])
}

fn main() {
    disable_error_dialogs();

    let (mode, container_arg, paths, _no_toast, no_batch) = match parse_args() {
        Ok(parsed) => parsed,
        Err(msg) => {
            let s = RunSummary {
                ok: false,
                summary: msg,
                ..Default::default()
            };
            print_summary_json(&s);
            std::process::exit(2);
        }
    };

    let data_dir = default_data_dir();

    match mode {
        Mode::Register => match registration::register_all(&data_dir) {
            Ok(()) => {
                println!(r#"{{"ok":true,"action":"register"}}"#);
            }
            Err(e) => {
                println!(
                    "{}",
                    serde_json::json!({"ok": false, "action": "register", "error": e})
                );
                std::process::exit(1);
            }
        },
        Mode::Unregister => match registration::unregister_all(&data_dir) {
            Ok(()) => {
                println!(r#"{{"ok":true,"action":"unregister"}}"#);
            }
            Err(e) => {
                println!(
                    "{}",
                    serde_json::json!({"ok": false, "action": "unregister", "error": e})
                );
                std::process::exit(1);
            }
        },
        Mode::Copy | Mode::Move => {
            if paths.is_empty() {
                let s = RunSummary {
                    ok: false,
                    summary: "No input paths provided.".into(),
                    ..Default::default()
                };
                print_summary_json(&s);
                std::process::exit(2);
            }

            let container_path = match resolve_container_path(container_arg.as_deref(), &data_dir) {
                Ok(p) => p,
                Err(e) => {
                    let s = RunSummary {
                        ok: false,
                        summary: format!("Container not available ({e})."),
                        ..Default::default()
                    };
                    print_summary_json(&s);
                    std::process::exit(1);
                }
            };

            let own = BatchHandoff {
                is_move: mode == Mode::Move,
                paths: paths
                    .into_iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect(),
            };

            let batches = if no_batch {
                Some(vec![own])
            } else {
                elect_and_collect_batch(&data_dir, &container_path, own)
            };

            let Some(batches) = batches else {
                // Follower handed off and received explicit ack from leader
                println!(r#"{{"ok":true,"follower":true}}"#);
                return;
            };

            let summary = process_batches(&batches, &container_path, &data_dir);
            print_summary_json(&summary);
            if !summary.ok {
                std::process::exit(1);
            }
        }
    }
}
