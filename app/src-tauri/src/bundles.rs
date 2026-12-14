use parking_lot::Mutex;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleManifest {
    pub title: String,
    pub runtime: String, // "exe" | "html" | "swf"
    pub entry: String,   // relative path inside bundle dir (using '/')
    #[serde(default)]
    pub entries: Vec<String>,
    #[serde(default)]
    pub file_count: usize,
    #[serde(default)]
    pub total_size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BundleScreenshotInfo {
    pub filename: String,
    pub url_path: String, // "<sha256>/<filename>" for http://media.localhost/bundle-shot/...
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BundleInfo {
    pub item_id: i64,
    pub title: String,
    pub runtime: String,
    pub entry: String,
    pub entries: Vec<String>,
    pub file_count: usize,
    pub total_size: u64,
    pub running: bool,
    pub has_cover: bool,
    pub entry_rel_url: String, // relative path from mount root for http://media.localhost/file/...
    pub screenshots: Vec<BundleScreenshotInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SwfAutoCoverJob {
    pub item_id: i64,
    pub sha256: String,
    pub title: String,
    pub entry_rel_url: String,
}

#[derive(Debug, Clone)]
pub enum BundleHotkeyEvent {
    ExeCaptured {
        item_id: i64,
        title: String,
        filename: String,
        count: usize,
    },
    CaptureEmbedded {
        item_id: i64,
    },
    Error {
        message: String,
    },
}

pub struct ImportedBundle {
    pub sha256: String,
    pub rel_path: String, // e.g. "bundles/cute-reapers-in-my-room"
    pub manifest: BundleManifest,
}

struct RunningBundle {
    item_id: i64,
    title: String,
    sha256: String,
    mount_root: PathBuf,
    launched_at: Instant,
    child: Child,
    #[cfg(windows)]
    job_handle: windows_sys::Win32::Foundation::HANDLE,
}

unsafe impl Send for RunningBundle {}

impl RunningBundle {
    fn terminate(mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;
            if !self.job_handle.is_null() {
                let _ = TerminateJobObject(self.job_handle, 0);
                let _ = CloseHandle(self.job_handle);
                self.job_handle = std::ptr::null_mut();
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
pub struct BundleRunner {
    running: Mutex<HashMap<i64, RunningBundle>>,
    embed_active_item: Mutex<Option<i64>>,
    hotkey_tid: Mutex<Option<u32>>,
    hotkey_cb: Mutex<Option<Arc<dyn Fn(BundleHotkeyEvent) + Send + Sync>>>,
}

impl BundleRunner {
    pub fn set_hotkey_callback(&self, cb: Arc<dyn Fn(BundleHotkeyEvent) + Send + Sync>) {
        *self.hotkey_cb.lock() = Some(cb);
    }

    pub fn set_embedded_active(self: &Arc<Self>, item_id: Option<i64>) {
        *self.embed_active_item.lock() = item_id;
        self.sync_hotkey_thread();
    }

    pub fn is_running(&self, item_id: i64) -> bool {
        let mut map = self.running.lock();
        if let Some(rb) = map.get_mut(&item_id) {
            match rb.child.try_wait() {
                Ok(None) => return true,
                _ => {
                    if let Some(dead) = map.remove(&item_id) {
                        dead.terminate();
                    }
                    return false;
                }
            }
        }
        false
    }

    pub fn launch(
        self: &Arc<Self>,
        item_id: i64,
        mount_root: &Path,
        bundle_rel: &str,
        sha256: &str,
    ) -> Result<(), String> {
        if self.is_running(item_id) {
            return Err("This app/game is already running.".into());
        }
        let manifest = read_manifest(mount_root, bundle_rel)?;
        if manifest.runtime != "exe" {
            return Err("Only native Windows .exe bundles launch externally; HTML5/SWF play inside Personal Booru.".into());
        }
        let bundle_dir = safe_join(mount_root, bundle_rel).ok_or("invalid bundle path")?;
        let exe_path = safe_join(&bundle_dir, &manifest.entry).ok_or("invalid entry path")?;
        if !exe_path.is_file() {
            return Err(format!("Entry executable not found: {}", manifest.entry));
        }

        let work_dir = exe_path.parent().unwrap_or(&bundle_dir);
        let save_slug = &sha256[..sha256.len().min(12)];
        let save_root = mount_root
            .join(".lockedbooru")
            .join("saves")
            .join(save_slug);
        let roaming = save_root.join("roaming");
        let local = save_root.join("local");
        let tmp = save_root.join("tmp");
        let _ = std::fs::create_dir_all(&roaming);
        let _ = std::fs::create_dir_all(&local);
        let _ = std::fs::create_dir_all(&tmp);

        let mut cmd = Command::new(&exe_path);
        cmd.current_dir(work_dir)
            .env("APPDATA", &roaming)
            .env("LOCALAPPDATA", &local)
            .env("TEMP", &tmp)
            .env("TMP", &tmp);

        let child = cmd
            .spawn()
            .map_err(|e| format!("Failed to launch {}: {e}", manifest.entry))?;

        #[cfg(windows)]
        let job_handle = unsafe { attach_kill_on_close_job(&child) };

        let rb = RunningBundle {
            item_id,
            title: manifest.title.clone(),
            sha256: sha256.to_string(),
            mount_root: mount_root.to_path_buf(),
            launched_at: Instant::now(),
            child,
            #[cfg(windows)]
            job_handle,
        };
        self.running.lock().insert(item_id, rb);
        self.sync_hotkey_thread();
        Ok(())
    }

    pub fn stop(self: &Arc<Self>, item_id: i64) -> bool {
        let removed = if let Some(rb) = self.running.lock().remove(&item_id) {
            rb.terminate();
            true
        } else {
            false
        };
        self.sync_hotkey_thread();
        removed
    }

    pub fn stop_all(self: &Arc<Self>) {
        *self.embed_active_item.lock() = None;
        let all: Vec<RunningBundle> = {
            let mut map = self.running.lock();
            map.drain().map(|(_, v)| v).collect()
        };
        for rb in all {
            rb.terminate();
        }
        self.sync_hotkey_thread();
    }

    #[cfg(windows)]
    pub fn capture_running_exe(&self, item_id: i64) -> Result<BundleScreenshotInfo, String> {
        let (mount_root, sha256, pids) = {
            let mut map = self.running.lock();
            let rb = map
                .get_mut(&item_id)
                .ok_or_else(|| "App is not currently running. Launch it first to capture its window.".to_string())?;
            if let Ok(Some(_)) = rb.child.try_wait() {
                if let Some(dead) = map.remove(&item_id) {
                    dead.terminate();
                }
                return Err("App has already exited.".into());
            }
            let pids = collect_bundle_pids(rb.child.id(), rb.job_handle);
            (rb.mount_root.clone(), rb.sha256.clone(), pids)
        };

        let hwnd = find_best_window_for_pids(&pids)
            .ok_or_else(|| "Could not find an open window for the running game yet.".to_string())?;
        let (w, h, rgba) = capture_hwnd_rgba(hwnd, None)?;
        let (dw, dh, scaled) = downscale_if_large(w, h, rgba, 1600);
        let png = encode_rgba_png(dw, dh, &scaled);
        save_bundle_screenshot_png(&mount_root, &sha256, &png)
    }

    #[cfg(not(windows))]
    pub fn capture_running_exe(&self, _item_id: i64) -> Result<BundleScreenshotInfo, String> {
        Err("Window capture is only supported on Windows.".into())
    }

    #[cfg(windows)]
    fn handle_global_hotkey(&self) {
        let cb = self.hotkey_cb.lock().clone();
        // 1. Check if the foreground window belongs to a running .exe bundle
        let fg_pid = unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetForegroundWindow, GetWindowThreadProcessId,
            };
            let fg = GetForegroundWindow();
            let mut pid = 0u32;
            if !fg.is_null() {
                GetWindowThreadProcessId(fg, &mut pid);
            }
            pid
        };

        // Pick foreground running bundle if any, else embedded player if active & no exe foreground, else most recently launched exe bundle
        let target_exe: Option<(i64, String, PathBuf, String, Vec<u32>)> = {
            let mut map = self.running.lock();
            // Prune exited children
            let dead_ids: Vec<i64> = map
                .iter_mut()
                .filter_map(|(&id, rb)| match rb.child.try_wait() {
                    Ok(None) => None,
                    _ => Some(id),
                })
                .collect();
            for id in dead_ids {
                if let Some(dead) = map.remove(&id) {
                    dead.terminate();
                }
            }
            let mut fg_match = None;
            let mut latest: Option<(Instant, i64, String, PathBuf, String, Vec<u32>)> = None;
            for rb in map.values() {
                let pids = collect_bundle_pids(rb.child.id(), rb.job_handle);
                if fg_pid != 0 && pids.contains(&fg_pid) {
                    fg_match = Some((
                        rb.item_id,
                        rb.title.clone(),
                        rb.mount_root.clone(),
                        rb.sha256.clone(),
                        pids,
                    ));
                    break;
                }
                if latest.as_ref().map(|l| rb.launched_at > l.0).unwrap_or(true) {
                    latest = Some((
                        rb.launched_at,
                        rb.item_id,
                        rb.title.clone(),
                        rb.mount_root.clone(),
                        rb.sha256.clone(),
                        pids,
                    ));
                }
            }
            fg_match.or_else(|| {
                if self.embed_active_item.lock().is_some() {
                    None
                } else {
                    latest.map(|(_, id, title, mount, sha, pids)| (id, title, mount, sha, pids))
                }
            })
        };

        if let Some((item_id, title, mount_root, sha256, pids)) = target_exe {
            let res = find_best_window_for_pids(&pids)
                .ok_or_else(|| "Could not find the running game window.".to_string())
                .and_then(|hwnd| capture_hwnd_rgba(hwnd, None))
                .and_then(|(w, h, rgba)| {
                    let (dw, dh, scaled) = downscale_if_large(w, h, rgba, 1600);
                    let png = encode_rgba_png(dw, dh, &scaled);
                    save_bundle_screenshot_png(&mount_root, &sha256, &png)
                });
            if let Some(cb) = cb {
                match res {
                    Ok(info) => {
                        let count = list_bundle_screenshots(&mount_root, &sha256).len();
                        cb(BundleHotkeyEvent::ExeCaptured {
                            item_id,
                            title,
                            filename: info.filename,
                            count,
                        });
                    }
                    Err(message) => cb(BundleHotkeyEvent::Error { message }),
                }
            }
            return;
        }

        if let Some(embed_id) = *self.embed_active_item.lock() {
            if let Some(cb) = cb {
                cb(BundleHotkeyEvent::CaptureEmbedded { item_id: embed_id });
            }
        }
    }

    fn sync_hotkey_thread(self: &Arc<Self>) {
        #[cfg(windows)]
        {
            let needed = !self.running.lock().is_empty() || self.embed_active_item.lock().is_some();
            let mut tid_guard = self.hotkey_tid.lock();
            if needed && tid_guard.is_none() {
                let runner = Arc::clone(self);
                let (tx, rx) = std::sync::mpsc::channel::<Option<u32>>();
                std::thread::spawn(move || {
                    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
                    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
                        RegisterHotKey, UnregisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
                        VK_F12,
                    };
                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                        GetMessageW, MSG, WM_HOTKEY,
                    };
                    const HOTKEY_ID: i32 = 0x4C42;
                    unsafe {
                        let ok = RegisterHotKey(
                            std::ptr::null_mut(),
                            HOTKEY_ID,
                            MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT,
                            VK_F12 as u32,
                        );
                        if ok == 0 {
                            let _ = tx.send(None);
                            return;
                        }
                        let tid = GetCurrentThreadId();
                        let _ = tx.send(Some(tid));
                        let mut msg: MSG = std::mem::zeroed();
                        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                            if msg.message == WM_HOTKEY && msg.wParam as i32 == HOTKEY_ID {
                                runner.handle_global_hotkey();
                            }
                        }
                        let _ = UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID);
                    }
                });
                if let Ok(Some(tid)) = rx.recv() {
                    *tid_guard = Some(tid);
                }
            } else if !needed {
                if let Some(tid) = tid_guard.take() {
                    unsafe {
                        use windows_sys::Win32::UI::WindowsAndMessaging::{
                            PostThreadMessageW, WM_QUIT,
                        };
                        let _ = PostThreadMessageW(tid, WM_QUIT, 0, 0);
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
unsafe fn attach_kill_on_close_job(child: &Child) -> windows_sys::Win32::Foundation::HANDLE {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
    if job.is_null() {
        return std::ptr::null_mut();
    }
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let ok = SetInformationJobObject(
        job,
        JobObjectExtendedLimitInformation,
        &info as *const _ as *const _,
        std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
    );
    if ok == 0 {
        CloseHandle(job);
        return std::ptr::null_mut();
    }
    let proc_h = child.as_raw_handle();
    if AssignProcessToJobObject(job, proc_h) == 0 {
        // Process may already be in an incompatible job; keep job handle null and rely on child.kill()
        CloseHandle(job);
        return std::ptr::null_mut();
    }
    job
}

pub fn safe_join(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut cur = root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => cur.push(seg),
            _ => return None,
        }
    }
    Some(cur)
}

pub fn read_manifest(mount_root: &Path, bundle_rel: &str) -> Result<BundleManifest, String> {
    let dir = safe_join(mount_root, bundle_rel).ok_or("invalid bundle path")?;
    let mf_path = dir.join(".lb-bundle.json");
    let raw = std::fs::read_to_string(&mf_path)
        .map_err(|e| format!("Failed to read bundle manifest: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("Invalid bundle manifest: {e}"))
}

pub fn write_manifest(
    mount_root: &Path,
    bundle_rel: &str,
    manifest: &BundleManifest,
) -> Result<(), String> {
    let dir = safe_join(mount_root, bundle_rel).ok_or("invalid bundle path")?;
    let mf_path = dir.join(".lb-bundle.json");
    let raw = serde_json::to_string_pretty(manifest).map_err(|e| e.to_string())?;
    std::fs::write(&mf_path, raw).map_err(|e| format!("Failed to write bundle manifest: {e}"))
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if (ch == ' ' || ch == '-' || ch == '_' || ch == '.') && !prev_sep && !out.is_empty()
        {
            out.push('-');
            prev_sep = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "bundle".into()
    } else {
        trimmed
    }
}

fn is_ignored_exe_name(name_low: &str) -> bool {
    name_low.contains("crashhandler")
        || name_low.contains("crashpad")
        || name_low.starts_with("unins")
        || name_low.contains("uninstall")
        || name_low.contains("vc_redist")
        || name_low.contains("vcredist")
        || name_low.contains("dxsetup")
        || name_low.contains("notification_helper")
        || name_low.contains("elevate")
        || name_low.contains("updater")
        || name_low.contains("cleanup")
}

fn unwrap_single_dir(src: &Path) -> PathBuf {
    let mut cur = src.to_path_buf();
    for _ in 0..3 {
        let Ok(rd) = std::fs::read_dir(&cur) else {
            break;
        };
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.is_file() {
                files.push(p);
            }
        }
        if dirs.len() == 1 && files.is_empty() {
            cur = dirs.remove(0);
        } else {
            break;
        }
    }
    cur
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(usize, u64), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("create_dir_all failed: {e}"))?;
    let mut count = 0usize;
    let mut total = 0u64;
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((sdir, ddir)) = stack.pop() {
        let rd = std::fs::read_dir(&sdir).map_err(|e| format!("read_dir failed: {e}"))?;
        for ent in rd.flatten() {
            let sp = ent.path();
            let Ok(meta) = std::fs::symlink_metadata(&sp) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let dp = ddir.join(ent.file_name());
            if meta.is_dir() {
                std::fs::create_dir_all(&dp).map_err(|e| format!("mkdir failed: {e}"))?;
                stack.push((sp, dp));
            } else if meta.is_file() {
                std::fs::copy(&sp, &dp).map_err(|e| format!("copy {} failed: {e}", sp.display()))?;
                count += 1;
                total += meta.len();
            }
        }
    }
    Ok((count, total))
}

fn scan_bundle_entries(bundle_dir: &Path) -> (Vec<String>, Vec<String>, Vec<String>, Option<PathBuf>) {
    let mut exes: Vec<(usize, String)> = Vec::new();
    let mut htmls: Vec<(usize, String)> = Vec::new();
    let mut swfs: Vec<(usize, String)> = Vec::new();
    let mut cover_cand: Option<(usize, PathBuf)> = None;

    let mut stack = vec![(bundle_dir.to_path_buf(), String::new(), 0usize)];
    while let Some((dir, prefix, depth)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            let name = ent.file_name().to_string_lossy().to_string();
            if name == ".lb-bundle.json" {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if p.is_dir() {
                if depth < 4 {
                    stack.push((p, rel, depth + 1));
                }
            } else if p.is_file() {
                let low = name.to_ascii_lowercase();
                if low.ends_with(".exe") {
                    exes.push((depth, rel));
                } else if low.ends_with(".html") || low.ends_with(".htm") {
                    htmls.push((depth, rel));
                } else if low.ends_with(".swf") {
                    swfs.push((depth, rel));
                }
                if depth <= 1
                    && (low.ends_with(".png") || low.ends_with(".jpg") || low.ends_with(".jpeg") || low.ends_with(".webp"))
                {
                    let stem = p
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let prio = match stem.as_str() {
                        "cover" | "boxart" | "poster" => 0,
                        "banner" | "header" | "thumbnail" | "thumb" => 1,
                        "icon" | "logo" => 2,
                        _ => 99,
                    };
                    if prio < 99 {
                        let better = cover_cand.as_ref().map(|(cp, _)| prio < *cp).unwrap_or(true);
                        if better {
                            cover_cand = Some((prio, p));
                        }
                    }
                }
            }
        }
    }

    // Sort exes: non-ignored shallowest first
    exes.sort_by(|a, b| {
        let a_ign = is_ignored_exe_name(&a.1.to_ascii_lowercase());
        let b_ign = is_ignored_exe_name(&b.1.to_ascii_lowercase());
        a_ign.cmp(&b_ign).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1))
    });
    // Sort htmls: index.html shallowest first
    htmls.sort_by(|a, b| {
        let a_idx = !a.1.to_ascii_lowercase().ends_with("index.html");
        let b_idx = !b.1.to_ascii_lowercase().ends_with("index.html");
        a_idx.cmp(&b_idx).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1))
    });
    swfs.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

    (
        exes.into_iter().map(|(_, s)| s).collect(),
        htmls.into_iter().map(|(_, s)| s).collect(),
        swfs.into_iter().map(|(_, s)| s).collect(),
        cover_cand.map(|(_, p)| p),
    )
}

pub fn import_bundle(
    mount_root: &Path,
    src_path: &Path,
    move_files: bool,
) -> Result<ImportedBundle, String> {
    import_bundle_with_copier(mount_root, src_path, move_files, None)
}

pub fn import_bundle_with_copier(
    mount_root: &Path,
    src_path: &Path,
    _move_files: bool,
    streaming_copier: Option<&dyn Fn(&Path, &str) -> Result<(usize, u64), String>>,
) -> Result<ImportedBundle, String> {
    if !src_path.exists() {
        return Err(format!("Path does not exist: {}", src_path.display()));
    }

    let is_dir = src_path.is_dir();
    let effective_src = if is_dir {
        unwrap_single_dir(src_path)
    } else {
        src_path.to_path_buf()
    };

    // Validate launchable entry BEFORE copying any bytes into the vault!
    let (exes, htmls, swfs, cover_file) = if is_dir {
        scan_bundle_entries(&effective_src)
    } else {
        (Vec::new(), Vec::new(), Vec::new(), None)
    };
    let (runtime, entry, entries) = if !is_dir {
        let low = effective_src
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let fname = effective_src
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("index.html")
            .to_string();
        match low.as_str() {
            "swf" => ("swf".to_string(), fname.clone(), vec![fname]),
            "html" | "htm" => ("html".to_string(), fname.clone(), vec![fname]),
            "exe" => ("exe".to_string(), fname.clone(), vec![fname]),
            _ => {
                return Err(format!(
                    "Unsupported standalone bundle file type: .{low} (use a folder, .swf, .html, or .exe)"
                ));
            }
        }
    } else if !exes.is_empty() {
        let primary = exes[0].clone();
        ("exe".to_string(), primary, exes)
    } else if !htmls.is_empty() {
        let primary = htmls[0].clone();
        ("html".to_string(), primary, htmls)
    } else if !swfs.is_empty() {
        let primary = swfs[0].clone();
        ("swf".to_string(), primary, swfs)
    } else {
        return Err("No launchable .exe, .html, or .swf found in that folder.".into());
    };

    let bundles_root = mount_root.join("bundles");
    std::fs::create_dir_all(&bundles_root).map_err(|e| e.to_string())?;

    let raw_title = effective_src
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Untitled App")
        .replace('_', " ");
    let base_slug = sanitize_slug(&raw_title);
    let mut slug = base_slug.clone();
    let mut n = 2usize;
    while bundles_root.join(&slug).exists() {
        slug = format!("{base_slug}-{n}");
        n += 1;
    }

    let rel_path = format!("bundles/{slug}");
    let dst_dir = bundles_root.join(&slug);
    let (file_count, total_size) = if let Some(copier) = streaming_copier {
        copier(&effective_src, &rel_path)?
    } else if is_dir {
        copy_dir_recursive(&effective_src, &dst_dir)?
    } else {
        std::fs::create_dir_all(&dst_dir).map_err(|e| e.to_string())?;
        let fname = effective_src
            .file_name()
            .ok_or("Invalid file name")?;
        let dst_file = dst_dir.join(fname);
        std::fs::copy(&effective_src, &dst_file).map_err(|e| format!("Copy failed: {e}"))?;
        let sz = std::fs::metadata(&dst_file).map(|m| m.len()).unwrap_or(0);
        (1, sz)
    };

    let manifest = BundleManifest {
        title: raw_title,
        runtime: runtime.clone(),
        entry: entry.clone(),
        entries,
        file_count,
        total_size,
    };
    write_manifest(mount_root, &rel_path, &manifest)?;

    // Unique stable bundle SHA-256 identifier
    let mut rnd = [0u8; 16];
    OsRng.fill_bytes(&mut rnd);
    let seed = format!(
        "bundle:{}:{}:{}:{}:{}",
        rel_path,
        manifest.entry,
        file_count,
        total_size,
        hex::encode(rnd)
    );
    let sha256 = lb_add_lib::sha256_hex(seed.as_bytes());

    // Generate thumbnail (.jpg / .png / .svg) inside .imagetagger/thumbs/
    let thumbs_dir = mount_root.join(".imagetagger").join("thumbs");
    let _ = std::fs::create_dir_all(&thumbs_dir);
    let mut thumb_written = false;
    if let Some(cf) = cover_file {
        if set_bundle_cover_from_file(mount_root, &sha256, &cf).is_ok() {
            thumb_written = true;
        }
    }
    #[cfg(windows)]
    if !thumb_written && runtime == "exe" {
        let icon_src = if is_dir {
            safe_join(&effective_src, &entry)
        } else {
            Some(effective_src.clone())
        };
        if let Some(exe_full) = icon_src {
            if let Some(png_bytes) = extract_exe_icon_card_png(&exe_full) {
                let dst_thumb = thumbs_dir.join(format!("{sha256}.png"));
                if std::fs::write(&dst_thumb, png_bytes).is_ok() {
                    thumb_written = true;
                }
            }
        }
    }
    if !thumb_written {
        let svg = build_bundle_svg_cover(&manifest.title, &manifest.runtime);
        let _ = std::fs::write(thumbs_dir.join(format!("{sha256}.svg")), svg.as_bytes());
    }

    Ok(ImportedBundle {
        sha256,
        rel_path,
        manifest,
    })
}

pub fn has_raster_cover(mount_root: &Path, sha256: &str) -> bool {
    let thumbs_dir = mount_root.join(".imagetagger").join("thumbs");
    for ext in ["png", "jpg", "webp"] {
        if thumbs_dir.join(format!("{sha256}.{ext}")).is_file() {
            return true;
        }
    }
    false
}

pub fn set_bundle_cover_png(
    mount_root: &Path,
    sha256: &str,
    png_bytes: &[u8],
) -> Result<(), String> {
    let thumbs_dir = mount_root.join(".imagetagger").join("thumbs");
    std::fs::create_dir_all(&thumbs_dir).map_err(|e| e.to_string())?;
    for old_ext in ["jpg", "png", "webp", "svg"] {
        let old_p = thumbs_dir.join(format!("{sha256}.{old_ext}"));
        if old_p.is_file() {
            let _ = std::fs::remove_file(&old_p);
        }
    }
    std::fs::write(thumbs_dir.join(format!("{sha256}.png")), png_bytes)
        .map_err(|e| format!("Failed to save cover image: {e}"))?;
    Ok(())
}

pub fn set_bundle_cover_from_file(
    mount_root: &Path,
    sha256: &str,
    src_img: &Path,
) -> Result<(), String> {
    let ext = src_img
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let dst_ext = match ext.as_str() {
        "jpg" | "jpeg" => "jpg",
        "png" => "png",
        "webp" => "webp",
        "svg" => "svg",
        _ => return Err("Cover image must be PNG, JPG, WebP, or SVG.".into()),
    };
    let bytes = std::fs::read(src_img).map_err(|e| format!("Failed to read cover image: {e}"))?;
    let thumbs_dir = mount_root.join(".imagetagger").join("thumbs");
    std::fs::create_dir_all(&thumbs_dir).map_err(|e| e.to_string())?;
    for old_ext in ["jpg", "png", "webp", "svg"] {
        let old_p = thumbs_dir.join(format!("{sha256}.{old_ext}"));
        if old_p.is_file() {
            let _ = std::fs::remove_file(&old_p);
        }
    }
    std::fs::write(thumbs_dir.join(format!("{sha256}.{dst_ext}")), bytes)
        .map_err(|e| format!("Failed to save cover image: {e}"))?;
    Ok(())
}

pub fn open_bundle_in_explorer(mount_root: &Path, bundle_rel: &str) -> Result<(), String> {
    let dir = safe_join(mount_root, bundle_rel).ok_or("invalid bundle path")?;
    if !dir.is_dir() {
        return Err("Bundle folder not found.".into());
    }
    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(&dir)
            .spawn()
            .map_err(|e| format!("Failed to open Explorer: {e}"))?;
    }
    Ok(())
}

fn esc_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn build_bundle_svg_cover(title: &str, runtime: &str) -> String {
    let (badge, accent, bg2) = match runtime {
        "html" => ("HTML5", "#f97316", "#231810"),
        "swf" => ("FLASH · SWF", "#ef4444", "#241216"),
        _ => ("WINDOWS APP", "#4c82f7", "#131c31"),
    };
    let short_title: String = title.chars().take(28).collect();
    let initial: String = title
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_else(|| "G".into());
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="384" height="384" viewBox="0 0 384 384">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0%" stop-color="#111622"/>
      <stop offset="100%" stop-color="{bg2}"/>
    </linearGradient>
  </defs>
  <rect width="384" height="384" fill="url(#bg)"/>
  <circle cx="192" cy="158" r="64" fill="rgba(255,255,255,0.05)" stroke="{accent}" stroke-width="2.5"/>
  <text x="192" y="178" text-anchor="middle" font-family="Segoe UI, sans-serif" font-size="56" font-weight="700" fill="{accent}">{initial}</text>
  <rect x="112" y="246" width="160" height="28" rx="14" fill="rgba(0,0,0,0.45)" stroke="{accent}" stroke-width="1.2"/>
  <text x="192" y="265" text-anchor="middle" font-family="Segoe UI, sans-serif" font-size="12" font-weight="700" letter-spacing="1" fill="#eaf0fa">{badge}</text>
  <text x="192" y="316" text-anchor="middle" font-family="Segoe UI, sans-serif" font-size="16" font-weight="600" fill="#c5d0e4">{title}</text>
</svg>"##,
        bg2 = bg2,
        accent = accent,
        initial = esc_xml(&initial),
        badge = badge,
        title = esc_xml(&short_title)
    )
}

#[cfg(windows)]
fn extract_exe_icon_card_png(exe_path: &Path) -> Option<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    };
    use windows_sys::Win32::UI::Shell::SHDefExtractIconW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

    let wide: Vec<u16> = exe_path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut hicon: HICON = std::ptr::null_mut();
    let hr = unsafe { SHDefExtractIconW(wide.as_ptr(), 0, 0, &mut hicon, std::ptr::null_mut(), 128) };
    if hr != 0 || hicon.is_null() {
        return None;
    }

    let rgba_res = unsafe {
        let mut ii: ICONINFO = std::mem::zeroed();
        let out = if GetIconInfo(hicon, &mut ii) != 0 && !ii.hbmColor.is_null() {
            let mut bm: BITMAP = std::mem::zeroed();
            if GetObjectW(
                ii.hbmColor as _,
                std::mem::size_of::<BITMAP>() as i32,
                &mut bm as *mut _ as *mut _,
            ) != 0
                && bm.bmWidth > 0
                && bm.bmHeight > 0
            {
                let w = bm.bmWidth as usize;
                let h = bm.bmHeight as usize;
                let mut bi: BITMAPINFO = std::mem::zeroed();
                bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bi.bmiHeader.biWidth = w as i32;
                bi.bmiHeader.biHeight = -(h as i32); // top-down
                bi.bmiHeader.biPlanes = 1;
                bi.bmiHeader.biBitCount = 32;
                bi.bmiHeader.biCompression = BI_RGB;
                let mut bgra = vec![0u8; w * h * 4];
                let hdc = CreateCompatibleDC(std::ptr::null_mut());
                let lines = GetDIBits(
                    hdc,
                    ii.hbmColor,
                    0,
                    h as u32,
                    bgra.as_mut_ptr() as *mut _,
                    &mut bi,
                    DIB_RGB_COLORS,
                );
                DeleteDC(hdc);
                if lines > 0 {
                    // Composite icon centered on a sleek 256x256 dark card
                    let card = 256usize;
                    let mut canvas = vec![0u8; card * card * 4];
                    for y in 0..card {
                        for x in 0..card {
                            let idx = (y * card + x) * 4;
                            let grad = ((x + y) * 10 / (card * 2)) as u8;
                            canvas[idx] = 17 + grad;
                            canvas[idx + 1] = 22 + grad;
                            canvas[idx + 2] = 34 + grad;
                            canvas[idx + 3] = 255;
                        }
                    }
                    // Scale icon cleanly to 144x144 centered
                    let target = 144usize;
                    let ox = (card - target) / 2;
                    let oy = (card - target) / 2;
                    let has_alpha = bgra.chunks_exact(4).any(|p| p[3] != 0);
                    for ty in 0..target {
                        let sy = (ty * h) / target;
                        for tx in 0..target {
                            let sx = (tx * w) / target;
                            let s = (sy * w + sx) * 4;
                            let b = bgra[s] as u32;
                            let g = bgra[s + 1] as u32;
                            let r = bgra[s + 2] as u32;
                            let a = if has_alpha { bgra[s + 3] as u32 } else { 255 };
                            if a == 0 {
                                continue;
                            }
                            let d = ((oy + ty) * card + (ox + tx)) * 4;
                            let inv = 255 - a;
                            canvas[d] = ((r * a + canvas[d] as u32 * inv) / 255) as u8;
                            canvas[d + 1] = ((g * a + canvas[d + 1] as u32 * inv) / 255) as u8;
                            canvas[d + 2] = ((b * a + canvas[d + 2] as u32 * inv) / 255) as u8;
                            canvas[d + 3] = 255;
                        }
                    }
                    Some(encode_rgba_png(card as u32, card as u32, &canvas))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if !ii.hbmColor.is_null() {
            DeleteObject(ii.hbmColor as _);
        }
        if !ii.hbmMask.is_null() {
            DeleteObject(ii.hbmMask as _);
        }
        DestroyIcon(hicon);
        out
    };
    rgba_res
}

/// Minimal RGBA PNG encoder using fast zlib compression (`flate2`).
fn encode_rgba_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }
    fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let c = crc32(&out[start..]);
        out.extend_from_slice(&c.to_be_bytes());
    }

    let stride = (w as usize) * 4;
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    for y in 0..(h as usize) {
        let _ = enc.write_all(&[0u8]); // filter type None
        let _ = enc.write_all(&rgba[y * stride..(y + 1) * stride]);
    }
    let zlib = enc.finish().unwrap_or_default();

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &zlib);
    push_chunk(&mut png, b"IEND", &[]);
    png
}

fn downscale_if_large(w: u32, h: u32, rgba: Vec<u8>, max_side: u32) -> (u32, u32, Vec<u8>) {
    let longest = w.max(h);
    if longest <= max_side || w == 0 || h == 0 {
        return (w, h, rgba);
    }
    let scale = (max_side as f64) / (longest as f64);
    let nw = ((w as f64 * scale).round() as u32).max(1);
    let nh = ((h as f64 * scale).round() as u32).max(1);
    let mut out = vec![0u8; (nw as usize) * (nh as usize) * 4];
    for dy in 0..nh {
        let sy = ((dy as f64 + 0.5) * (h as f64) / (nh as f64) - 0.5).clamp(0.0, (h - 1) as f64);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(h - 1);
        let fy = sy - (y0 as f64);
        for dx in 0..nw {
            let sx = ((dx as f64 + 0.5) * (w as f64) / (nw as f64) - 0.5).clamp(0.0, (w - 1) as f64);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(w - 1);
            let fx = sx - (x0 as f64);

            let i00 = ((y0 * w + x0) * 4) as usize;
            let i10 = ((y0 * w + x1) * 4) as usize;
            let i01 = ((y1 * w + x0) * 4) as usize;
            let i11 = ((y1 * w + x1) * 4) as usize;
            let dst = ((dy * nw + dx) * 4) as usize;
            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;
            for c in 0..3 {
                let v = rgba[i00 + c] as f64 * w00
                    + rgba[i10 + c] as f64 * w10
                    + rgba[i01 + c] as f64 * w01
                    + rgba[i11 + c] as f64 * w11;
                out[dst + c] = v.round().clamp(0.0, 255.0) as u8;
            }
            out[dst + 3] = 255;
        }
    }
    (nw, nh, out)
}

pub fn bundle_shots_dir(mount_root: &Path, sha256: &str) -> PathBuf {
    mount_root
        .join(".lockedbooru")
        .join("bundle_shots")
        .join(sha256)
}

pub fn list_bundle_screenshots(mount_root: &Path, sha256: &str) -> Vec<BundleScreenshotInfo> {
    let dir = bundle_shots_dir(mount_root, sha256);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        let name = ent.file_name().to_string_lossy().to_string();
        let low = name.to_ascii_lowercase();
        if !(low.ends_with(".png") || low.ends_with(".jpg") || low.ends_with(".jpeg") || low.ends_with(".webp")) {
            continue;
        }
        let size = ent.metadata().map(|m| m.len()).unwrap_or(0);
        out.push(BundleScreenshotInfo {
            url_path: format!("{sha256}/{name}"),
            filename: name,
            size,
        });
    }
    out.sort_by(|a, b| a.filename.cmp(&b.filename));
    out
}

pub fn save_bundle_screenshot_png(
    mount_root: &Path,
    sha256: &str,
    png_bytes: &[u8],
) -> Result<BundleScreenshotInfo, String> {
    let dir = bundle_shots_dir(mount_root, sha256);
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create screenshots dir: {e}"))?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut filename = format!("shot_{ms}.png");
    let mut dst = dir.join(&filename);
    let mut seq = 1u32;
    while dst.exists() {
        filename = format!("shot_{ms}_{seq}.png");
        dst = dir.join(&filename);
        seq += 1;
    }
    std::fs::write(&dst, png_bytes).map_err(|e| format!("Failed to write screenshot: {e}"))?;
    Ok(BundleScreenshotInfo {
        url_path: format!("{sha256}/{filename}"),
        filename,
        size: png_bytes.len() as u64,
    })
}

pub fn delete_bundle_screenshot(
    mount_root: &Path,
    sha256: &str,
    filename: &str,
) -> Result<(), String> {
    let dir = bundle_shots_dir(mount_root, sha256);
    let target = safe_join(&dir, filename).ok_or("invalid screenshot filename")?;
    if target.is_file() {
        std::fs::remove_file(&target).map_err(|e| format!("Failed to remove screenshot: {e}"))?;
    }
    Ok(())
}

pub fn set_bundle_cover_from_screenshot(
    mount_root: &Path,
    sha256: &str,
    filename: &str,
) -> Result<(), String> {
    let dir = bundle_shots_dir(mount_root, sha256);
    let target = safe_join(&dir, filename).ok_or("invalid screenshot filename")?;
    if !target.is_file() {
        return Err("Screenshot file not found.".into());
    }
    set_bundle_cover_from_file(mount_root, sha256, &target)
}

#[cfg(windows)]
pub fn capture_window_crop_to_screenshot(
    hwnd: windows_sys::Win32::Foundation::HWND,
    mount_root: &Path,
    sha256: &str,
    crop: Option<(f64, f64, f64, f64, f64, f64)>,
) -> Result<BundleScreenshotInfo, String> {
    let (w, h, rgba) = capture_hwnd_rgba(hwnd, crop)?;
    let (dw, dh, scaled) = downscale_if_large(w, h, rgba, 1600);
    let png = encode_rgba_png(dw, dh, &scaled);
    save_bundle_screenshot_png(mount_root, sha256, &png)
}

#[cfg(windows)]
fn collect_bundle_pids(root_pid: u32, job_handle: windows_sys::Win32::Foundation::HANDLE) -> Vec<u32> {
    let mut pids = vec![root_pid];
    if !job_handle.is_null() {
        unsafe {
            use windows_sys::Win32::System::JobObjects::{
                JobObjectBasicProcessIdList, QueryInformationJobObject,
                JOBOBJECT_BASIC_PROCESS_ID_LIST,
            };
            let mut buf = vec![0u8; 4096];
            let mut ret_len = 0u32;
            let ok = QueryInformationJobObject(
                job_handle,
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr() as *mut _,
                buf.len() as u32,
                &mut ret_len,
            );
            if ok != 0 && ret_len as usize >= std::mem::size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() {
                let list = &*(buf.as_ptr() as *const JOBOBJECT_BASIC_PROCESS_ID_LIST);
                let count = list.NumberOfProcessIdsInList as usize;
                let base_ptr = list.ProcessIdList.as_ptr();
                for i in 0..count {
                    let p = *base_ptr.add(i) as u32;
                    if p != 0 && !pids.contains(&p) {
                        pids.push(p);
                    }
                }
            }
        }
    }
    pids
}

#[cfg(windows)]
fn find_best_window_for_pids(pids: &[u32]) -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetWindowRect, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible,
    };

    struct SearchCtx<'a> {
        pids: &'a [u32],
        best_vis: Option<(i64, HWND)>,
        best_any: Option<(i64, HWND)>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut SearchCtx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if !ctx.pids.contains(&pid) {
            return 1;
        }
        let mut rc: RECT = std::mem::zeroed();
        let mut w = 0i64;
        let mut h = 0i64;
        if GetClientRect(hwnd, &mut rc) != 0 {
            w = (rc.right - rc.left) as i64;
            h = (rc.bottom - rc.top) as i64;
        }
        if w < 16 || h < 16 {
            if GetWindowRect(hwnd, &mut rc) != 0 {
                w = (rc.right - rc.left) as i64;
                h = (rc.bottom - rc.top) as i64;
            }
        }
        if w < 16 || h < 16 {
            return 1;
        }
        let area = w * h;
        let vis = IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0;
        if vis {
            if ctx.best_vis.map(|(a, _)| area > a).unwrap_or(true) {
                ctx.best_vis = Some((area, hwnd));
            }
        }
        if ctx.best_any.map(|(a, _)| area > a).unwrap_or(true) {
            ctx.best_any = Some((area, hwnd));
        }
        1
    }

    let mut ctx = SearchCtx {
        pids,
        best_vis: None,
        best_any: None,
    };
    unsafe {
        EnumWindows(Some(enum_proc), &mut ctx as *mut _ as LPARAM);
    }
    ctx.best_vis.or(ctx.best_any).map(|(_, h)| h)
}

#[cfg(windows)]
fn capture_hwnd_rgba(
    hwnd: windows_sys::Win32::Foundation::HWND,
    crop: Option<(f64, f64, f64, f64, f64, f64)>,
) -> Result<(u32, u32, Vec<u8>), String> {
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        HDC, SRCCOPY,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};

    #[link(name = "user32")]
    extern "system" {
        fn PrintWindow(hwnd: HWND, hdc: HDC, flags: u32) -> i32;
    }

    unsafe fn grab_once(
        hwnd: HWND,
        use_client: bool,
        pw_flags: u32,
        fallback_bitblt: bool,
    ) -> Result<(u32, u32, Vec<u8>), String> {
        let mut rc: RECT = std::mem::zeroed();
        let ok_rc = if use_client {
            GetClientRect(hwnd, &mut rc) != 0
        } else {
            GetWindowRect(hwnd, &mut rc) != 0
        };
        if !ok_rc {
            return Err("Failed to query window bounds.".into());
        }
        let w = (rc.right - rc.left).max(0) as u32;
        let h = (rc.bottom - rc.top).max(0) as u32;
        if w < 4 || h < 4 {
            return Err("Window has zero visible size (it may be minimized).".into());
        }

        let src_dc = GetDC(hwnd);
        if src_dc.is_null() {
            return Err("GetDC failed.".into());
        }
        let mem_dc = CreateCompatibleDC(src_dc);
        let bmp = CreateCompatibleBitmap(src_dc, w as i32, h as i32);
        if mem_dc.is_null() || bmp.is_null() {
            if !bmp.is_null() {
                DeleteObject(bmp as _);
            }
            if !mem_dc.is_null() {
                DeleteDC(mem_dc);
            }
            ReleaseDC(hwnd, src_dc);
            return Err("Failed to allocate screenshot bitmap.".into());
        }
        let old = SelectObject(mem_dc, bmp as _);
        let mut captured = if fallback_bitblt {
            BitBlt(mem_dc, 0, 0, w as i32, h as i32, src_dc, 0, 0, SRCCOPY) != 0
        } else {
            PrintWindow(hwnd, mem_dc, pw_flags) != 0
        };
        if !captured && !fallback_bitblt {
            captured = BitBlt(mem_dc, 0, 0, w as i32, h as i32, src_dc, 0, 0, SRCCOPY) != 0;
        }

        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w as i32;
        bi.bmiHeader.biHeight = -(h as i32); // top-down
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB;
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = if captured {
            GetDIBits(
                mem_dc,
                bmp,
                0,
                h,
                bgra.as_mut_ptr() as *mut _,
                &mut bi,
                DIB_RGB_COLORS,
            )
        } else {
            0
        };

        SelectObject(mem_dc, old);
        DeleteObject(bmp as _);
        DeleteDC(mem_dc);
        ReleaseDC(hwnd, src_dc);

        if lines <= 0 {
            return Err("Could not read pixels from window.".into());
        }
        // Convert BGRA -> opaque RGBA
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        Ok((w, h, bgra))
    }

    fn has_non_black(rgba: &[u8]) -> bool {
        let step = (rgba.len() / 4 / 2048).max(1) * 4;
        let mut i = 0;
        while i + 2 < rgba.len() {
            if rgba[i] > 4 || rgba[i + 1] > 4 || rgba[i + 2] > 4 {
                return true;
            }
            i += step;
        }
        false
    }

    let (mut w, mut h, mut rgba) = unsafe {
        if crop.is_some() {
            // Embedded player: always capture client area so viewport coords align 1:1
            grab_once(hwnd, true, 0x3, false)?
        } else {
            match grab_once(hwnd, true, 0x3, false) {
                Ok((cw, ch, buf)) if has_non_black(&buf) => (cw, ch, buf),
                first_res => match grab_once(hwnd, false, 0x2, false) {
                    Ok((ww, wh, buf)) if has_non_black(&buf) => (ww, wh, buf),
                    second_res => match grab_once(hwnd, true, 0, true) {
                        Ok((bw, bh, buf)) if has_non_black(&buf) => (bw, bh, buf),
                        _ => first_res.or(second_res)?,
                    },
                },
            }
        }
    };

    if let Some((rx, ry, rw, rh, vw, vh)) = crop {
        if vw > 1.0 && vh > 1.0 && rw > 2.0 && rh > 2.0 {
            let sx = (w as f64) / vw;
            let sy = (h as f64) / vh;
            let x0 = ((rx * sx).round() as i64).clamp(0, (w as i64) - 1) as u32;
            let y0 = ((ry * sy).round() as i64).clamp(0, (h as i64) - 1) as u32;
            let cw = ((rw * sx).round() as u32).clamp(1, w - x0);
            let ch = ((rh * sy).round() as u32).clamp(1, h - y0);
            let mut cropped = vec![0u8; (cw as usize) * (ch as usize) * 4];
            for row in 0..ch {
                let src_off = (((y0 + row) * w + x0) * 4) as usize;
                let dst_off = ((row * cw) * 4) as usize;
                let len = (cw * 4) as usize;
                cropped[dst_off..dst_off + len].copy_from_slice(&rgba[src_off..src_off + len]);
            }
            w = cw;
            h = ch;
            rgba = cropped;
        }
    }

    Ok((w, h, rgba))
}
