use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use lb_add_lib::{
    default_data_dir, disable_error_dialogs, ensure_wer_exclusions, is_container_mounted,
    load_addtag_key, load_config, read_len_prefixed_frame, seal_lbt, sha256_hex, tagd_mutex_name,
    tagd_pipe_name, verify_lbt, write_len_prefixed_frame, GivenBlock, MAX_PIPE_FRAME,
};
use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use vault::{LockedVault, VaultConfig};
use zeroize::Zeroizing;

struct QueuedItem {
    rel: String,
    bytes: Zeroizing<Vec<u8>>,
    #[allow(dead_code)]
    given: Option<GivenBlock>,
    container_path: PathBuf,
    sha256: String,
    #[allow(dead_code)]
    queued_at: Instant,
}

#[derive(Default)]
struct QueueState {
    items: Vec<QueuedItem>,
    total_bytes: usize,
    last_enqueue: Option<Instant>,
    flushes_done: u64,
    items_tagged: u64,
}

impl QueueState {
    fn clear_and_zeroize(&mut self) {
        self.items.clear();
        self.total_bytes = 0;
        self.last_enqueue = None;
    }
}

struct DaemonConfig {
    data_dir: PathBuf,
    quiet_duration: Duration,
    idle_duration: Duration,
    cap_bytes: usize,
    python_exe: String,
    worker_dir: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum TagdRequest {
    Enqueue {
        container: String,
        rel: String,
        data: String,
        #[serde(default)]
        sha256: Option<String>,
        #[serde(default)]
        given: Option<GivenBlock>,
    },
    FlushNow,
    Status,
    Stop,
}

#[derive(Default)]
struct FlushStats {
    processed: usize,
    skipped_mounted: usize,
    failed: usize,
}

fn find_worker_dir(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        if p.exists() {
            return Some(p.to_path_buf());
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        // Walk up from runtime/<stamp>/bin or target/{debug,release}/lb-tagd.exe looking for `worker/lbtagger`
        let mut cur = exe.parent();
        for _ in 0..5 {
            if let Some(dir) = cur {
                let cand = dir.join("worker");
                if cand.join("lbtagger").exists() {
                    return Some(cand);
                }
                cur = dir.parent();
            }
        }
    }
    None
}

fn find_python_exe(worker_dir: Option<&Path>) -> String {
    if let Ok(p) = std::env::var("LOCKED_BOORU_PYTHON") {
        let trimmed = p.trim();
        if !trimmed.is_empty() && Path::new(trimmed).exists() {
            return trimmed.to_string();
        }
    }
    let managed = default_data_dir()
        .join("ai-venv")
        .join("Scripts")
        .join("python.exe");
    if managed.is_file() {
        return managed.to_string_lossy().to_string();
    }
    if let Some(wdir) = find_worker_dir(worker_dir) {
        if let Some(repo_root) = wdir.parent() {
            let venv_py = repo_root.join(".venv").join("Scripts").join("python.exe");
            if venv_py.exists() {
                return venv_py.to_string_lossy().to_string();
            }
        }
    }
    "python".into()
}

fn ext_only(rel: &str) -> String {
    Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| format!(".{}", s.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn flush_queue(queue: &Arc<Mutex<QueueState>>, cfg: &DaemonConfig) -> FlushStats {
    let drained: Vec<QueuedItem> = {
        let mut q = queue.lock();
        if q.items.is_empty() {
            return FlushStats::default();
        }
        q.total_bytes = 0;
        q.last_enqueue = None;
        std::mem::take(&mut q.items)
    };

    let mut by_container: BTreeMap<PathBuf, Vec<QueuedItem>> = BTreeMap::new();
    for item in drained {
        by_container
            .entry(item.container_path.clone())
            .or_default()
            .push(item);
    }

    let mut stats = FlushStats::default();

    for (container_path, items) in by_container {
        // Never touch a mounted container (app handles tagging on unlock and stops tagd)
        if is_container_mounted(&container_path) {
            stats.skipped_mounted += items.len();
            drop(items); // Zeroizes all bytes
            continue;
        }

        let locked = match LockedVault::open(
            &container_path,
            VaultConfig {
                data_dir: cfg.data_dir.clone(),
            },
        ) {
            Ok(l) => l,
            Err(_) => {
                stats.failed += items.len();
                drop(items);
                continue;
            }
        };

        let container_id = match locked.container_id() {
            Ok(cid) => cid,
            Err(_) => {
                stats.failed += items.len();
                drop(items);
                continue;
            }
        };

        let tag_key = match load_addtag_key(&cfg.data_dir, &container_id) {
            Ok(Some(k)) => k,
            _ => {
                stats.failed += items.len();
                drop(items);
                continue;
            }
        };

        let Some(wdir) = find_worker_dir(cfg.worker_dir.as_deref()) else {
            stats.failed += items.len();
            drop(items);
            continue;
        };

        // Spawn `python -P -u -m lbtagger worker` with trusted CWD (`-P` omits CWD from sys.path)
        let mut cmd = Command::new(&cfg.python_exe);
        cmd.args(["-P", "-u", "-m", "lbtagger", "worker"])
            .current_dir(&wdir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env("PYTHONPATH", &wdir)
            .env("LB_WORKER_MODE", "add_mem")
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .env("PYTHONDONTWRITEBYTECODE", "1");

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::{
                BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW,
            };
            cmd.creation_flags(BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW);
        }

        let Ok(mut child) = cmd.spawn() else {
            stats.failed += items.len();
            drop(items);
            continue;
        };

        let Some(mut child_in) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            stats.failed += items.len();
            drop(items);
            continue;
        };
        let Some(child_out) = child.stdout.take() else {
            drop(child_in);
            let _ = child.kill();
            let _ = child.wait();
            stats.failed += items.len();
            drop(items);
            continue;
        };
        let mut reader = BufReader::new(child_out);
        let tag_key_hex = Zeroizing::new(hex::encode(&*tag_key));

        for item in items {
            // Re-check mount state before writing each drop
            if is_container_mounted(&container_path) {
                stats.skipped_mounted += 1;
                drop(item);
                continue;
            }

            let data_b64 = Zeroizing::new(BASE64.encode(item.bytes.as_slice()));
            let req = serde_json::json!({
                "cmd": "add_mem",
                "rel": item.rel,
                "sha256": item.sha256,
                "ext": ext_only(&item.rel),
                "data": &*data_b64,
                "given": item.given,
                "tag_key_hex": &*tag_key_hex,
            });
            let mut req_line = Zeroizing::new(req.to_string());
            drop(data_b64);

            let write_ok = writeln!(child_in, "{}", &*req_line).is_ok() && child_in.flush().is_ok();
            req_line.clear();
            if !write_ok {
                stats.failed += 1;
                drop(item);
                continue;
            }

            // Read worker event lines (`hello`, `wait`, `sealed`, `finished`) until `finished`
            let mut sealed_lbt: Option<Zeroizing<Vec<u8>>> = None;
            loop {
                let mut resp_line = Zeroizing::new(String::new());
                if reader.read_line(&mut resp_line).is_err() || resp_line.trim().is_empty() {
                    break;
                }
                let Ok(resp_val) = serde_json::from_str::<serde_json::Value>(&resp_line) else {
                    continue;
                };
                let ev = resp_val
                    .get("event")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if let Some(lbt_b64) = resp_val.get("lbt_b64").and_then(|v| v.as_str()) {
                    if let Ok(raw) = BASE64.decode(lbt_b64.as_bytes()) {
                        if verify_lbt(&tag_key, &raw).is_ok() {
                            sealed_lbt = Some(Zeroizing::new(raw));
                        }
                    }
                } else if let Some(result_obj) = resp_val.get("result") {
                    if let Ok(raw) = seal_lbt(&tag_key, result_obj) {
                        sealed_lbt = Some(raw);
                    }
                }
                if ev == "finished" || ev.is_empty() {
                    break;
                }
            }

            if let Some(lbt_bytes) = sealed_lbt {
                let drop_name = format!(".lockedbooru/addtag/{}.lbt", item.sha256);
                if locked.add_drop(&drop_name, lbt_bytes.as_slice()).is_ok() {
                    stats.processed += 1;
                } else {
                    stats.failed += 1;
                }
            } else {
                stats.failed += 1;
            }

            drop(item); // Immediately zeroizes item bytes after tagging
        }

        drop(tag_key_hex);
        let _ = writeln!(child_in, r#"{{"cmd":"quit"}}"#);
        let _ = child_in.flush();
        drop(child_in);
        let _ = child.wait();
    }

    {
        let mut q = queue.lock();
        q.flushes_done += 1;
        q.items_tagged += stats.processed as u64;
    }

    stats
}

fn parse_cli(default_dir: &Path) -> Result<(DaemonConfig, bool), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Pre-scan --data-dir so config.json is loaded from the right directory
    let mut data_dir = default_dir.to_path_buf();
    let mut j = 0;
    while j < args.len() {
        if args[j] == "--data-dir" {
            let v = args.get(j + 1).ok_or("--data-dir requires a value")?;
            data_dir = PathBuf::from(v);
            j += 2;
            continue;
        }
        j += 1;
    }

    let file_cfg = load_config(&data_dir);
    let mut quiet_sec = file_cfg.tag_quiet_sec.unwrap_or(120);
    let mut idle_sec: u64 = 300; // Default 5-minute idle auto-exit when queue is empty
    let mut cap_mb = file_cfg.tag_cap_mb.unwrap_or(128);
    let mut python_override: Option<String> = None;
    let mut worker_dir: Option<PathBuf> = None;
    let mut send_stop = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--data-dir" => {
                i += 1;
                let v = args.get(i).ok_or("--data-dir requires a value")?;
                data_dir = PathBuf::from(v);
            }
            "--quiet-sec" => {
                i += 1;
                let v = args.get(i).ok_or("--quiet-sec requires a value")?;
                quiet_sec = v.parse::<u64>().map_err(|_| "invalid --quiet-sec")?;
            }
            "--idle-sec" => {
                i += 1;
                let v = args.get(i).ok_or("--idle-sec requires a value")?;
                idle_sec = v.parse::<u64>().map_err(|_| "invalid --idle-sec")?;
            }
            "--cap-mb" => {
                i += 1;
                let v = args.get(i).ok_or("--cap-mb requires a value")?;
                cap_mb = v.parse::<u64>().map_err(|_| "invalid --cap-mb")?;
            }
            "--python" => {
                i += 1;
                let v = args.get(i).ok_or("--python requires a value")?;
                python_override = Some(v.clone());
            }
            "--worker-dir" | "--worker-cwd" => {
                i += 1;
                let v = args.get(i).ok_or("--worker-dir requires a value")?;
                worker_dir = Some(PathBuf::from(v));
            }
            "--send-stop" => {
                send_stop = true;
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
        i += 1;
    }

    let python_exe = python_override.unwrap_or_else(|| find_python_exe(worker_dir.as_deref()));
    let cap_bytes = (cap_mb.clamp(1, 1024) as usize) * 1024 * 1024;
    Ok((
        DaemonConfig {
            data_dir,
            quiet_duration: Duration::from_secs(quiet_sec.clamp(1, 3600)),
            idle_duration: Duration::from_secs(idle_sec.clamp(2, 86400)),
            cap_bytes,
            python_exe,
            worker_dir,
        },
        send_stop,
    ))
}

#[cfg(windows)]
fn run_daemon(cfg: Arc<DaemonConfig>) {
    use lb_add_lib::winpipe::{self, NamedMutexGuard, PipeServerHandle};

    let mutex_name = tagd_mutex_name(&cfg.data_dir);
    let pipe_name = tagd_pipe_name(&cfg.data_dir);

    let _guard = match NamedMutexGuard::try_acquire(&mutex_name) {
        Ok(Some(g)) => g,
        Ok(None) => {
            // Another lb-tagd is already running for this home
            return;
        }
        Err(_) => {
            std::process::exit(1);
        }
    };

    let queue = Arc::new(Mutex::new(QueueState::default()));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let flush_trigger = Arc::new(AtomicBool::new(false));
    let last_activity = Arc::new(Mutex::new(Instant::now()));

    // Background timer thread checking quiet window, early size-cap flush, and idle auto-exit
    let q_timer = Arc::clone(&queue);
    let s_timer = Arc::clone(&stop_flag);
    let f_timer = Arc::clone(&flush_trigger);
    let a_timer = Arc::clone(&last_activity);
    let cfg_timer = Arc::clone(&cfg);
    let pipe_timer = pipe_name.clone();

    let timer_handle = std::thread::spawn(move || {
        while !s_timer.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(250));
            if s_timer.load(Ordering::SeqCst) {
                break;
            }
            let (should_flush, is_empty) = {
                let q = q_timer.lock();
                if q.items.is_empty() {
                    (false, true)
                } else if f_timer.swap(false, Ordering::SeqCst) {
                    (true, false)
                } else if q.total_bytes >= cfg_timer.cap_bytes {
                    (true, false)
                } else if let Some(last) = q.last_enqueue {
                    (last.elapsed() >= cfg_timer.quiet_duration, false)
                } else {
                    (false, false)
                }
            };
            if should_flush {
                let _ = flush_queue(&q_timer, &cfg_timer);
                *a_timer.lock() = Instant::now();
            } else if is_empty && a_timer.lock().elapsed() >= cfg_timer.idle_duration {
                s_timer.store(true, Ordering::SeqCst);
                winpipe::wake_server(&pipe_timer);
                break;
            }
        }
    });

    while !stop_flag.load(Ordering::SeqCst) {
        let Ok(pipe) = PipeServerHandle::create(&pipe_name) else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        if pipe.accept_client().is_err() {
            continue;
        }
        if stop_flag.load(Ordering::SeqCst) {
            pipe.disconnect_and_close();
            break;
        }

        let mut f = pipe.into_file();
        let frame = match read_len_prefixed_frame(&mut f, MAX_PIPE_FRAME) {
            Ok(Some(buf)) => buf,
            _ => continue,
        };

        let parsed: Result<TagdRequest, _> = serde_json::from_slice(&frame);
        drop(frame);
        *last_activity.lock() = Instant::now();

        let reply = match parsed {
            Ok(TagdRequest::Enqueue {
                container,
                rel,
                data,
                sha256,
                given,
            }) => {
                let b64 = Zeroizing::new(data);
                match BASE64.decode(b64.as_bytes()) {
                    Ok(raw) => {
                        drop(b64);
                        let bytes = Zeroizing::new(raw);
                        let digest = sha256
                            .filter(|s| s.len() == 64)
                            .unwrap_or_else(|| sha256_hex(&bytes));
                        let len = bytes.len();
                        let (queued, hit_cap) = {
                            let mut q = queue.lock();
                            q.items.push(QueuedItem {
                                rel,
                                bytes,
                                given,
                                container_path: PathBuf::from(container),
                                sha256: digest,
                                queued_at: Instant::now(),
                            });
                            q.total_bytes = q.total_bytes.saturating_add(len);
                            q.last_enqueue = Some(Instant::now());
                            (q.items.len(), q.total_bytes >= cfg.cap_bytes)
                        };
                        if hit_cap {
                            flush_trigger.store(true, Ordering::SeqCst);
                        }
                        serde_json::json!({"ok": true, "queued": queued})
                    }
                    Err(_) => {
                        drop(b64);
                        serde_json::json!({"ok": false, "error": "invalid_base64"})
                    }
                }
            }
            Ok(TagdRequest::FlushNow) => {
                let st = flush_queue(&queue, &cfg);
                serde_json::json!({
                    "ok": true,
                    "processed": st.processed,
                    "skipped_mounted": st.skipped_mounted,
                    "failed": st.failed,
                })
            }
            Ok(TagdRequest::Status) => {
                let q = queue.lock();
                serde_json::json!({
                    "ok": true,
                    "queued": q.items.len(),
                    "queued_bytes": q.total_bytes,
                    "flushes": q.flushes_done,
                    "tagged": q.items_tagged,
                })
            }
            Ok(TagdRequest::Stop) => {
                queue.lock().clear_and_zeroize();
                stop_flag.store(true, Ordering::SeqCst);
                serde_json::json!({"ok": true})
            }
            Err(_) => serde_json::json!({"ok": false, "error": "invalid_request"}),
        };

        if let Ok(bytes) = serde_json::to_vec(&reply) {
            let _ = write_len_prefixed_frame(&mut f, &bytes);
        }
        drop(f);
    }

    queue.lock().clear_and_zeroize();
    winpipe::wake_server(&pipe_name);
    let _ = timer_handle.join();
}

#[cfg(not(windows))]
fn run_daemon(_cfg: Arc<DaemonConfig>) {}

fn main() {
    disable_error_dialogs();
    // Immediately move CWD to executable directory so untrusted folders (e.g. Downloads) are never inherited
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let _ = std::env::set_current_dir(dir);
        }
    }
    let _ = ensure_wer_exclusions();

    let data_dir = default_data_dir();
    let (cfg, send_stop) = match parse_cli(&data_dir) {
        Ok(v) => v,
        Err(e) => {
            println!("{}", serde_json::json!({"ok": false, "error": e}));
            std::process::exit(2);
        }
    };

    if send_stop {
        #[cfg(windows)]
        {
            let pipe_name = tagd_pipe_name(&cfg.data_dir);
            let _ = lb_add_lib::winpipe::rpc_call(&pipe_name, br#"{"cmd":"stop"}"#, 300);
        }
        println!(r#"{{"ok":true,"stopped":true}}"#);
        return;
    }

    run_daemon(Arc::new(cfg));
}
