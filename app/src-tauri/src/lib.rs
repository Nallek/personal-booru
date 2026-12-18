pub mod bundles;
pub mod clip_edit;
pub mod feeds;
pub mod ingest;
pub mod locked_drop;
pub mod manga;
pub mod prefs;
pub mod runtime_pack;
pub mod setup_env;
pub mod smoke;
pub mod stall;
pub mod syslock;
pub mod tagjob;
pub mod updater;

use crate::bundles::{BundleHotkeyEvent, BundleInfo, BundleRunner, BundleScreenshotInfo, SwfAutoCoverJob};
use crate::feeds::{FeedManager, SiteInfoDto, UiFeedPost};
use crate::prefs::Prefs;
use crate::stall::StallSample;
use crate::tagjob::{JobManager, JobSnapshot, PythonEnvCheck};
use base64::Engine as _;
use parking_lot::{Mutex, RwLock};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use store::{
    FeedRecord, Folder, ItemDetail, ItemSummary, MangaDetail, SearchResult, SetAsideEntry,
    SimilarPair, SiteAccount, Store, UnreadableEntry,
};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use vault::dpapi;
use zeroize::Zeroizing;

pub const WER_EXCLUDED_EXES: &[&str] = &[
    "locked-booru.exe",
    "lb-mount-host.exe",
    "lb-add.exe",
    "lb-add-nmhost.exe",
    "lb-tagd.exe",
    "python.exe",
    "ffmpeg.exe",
    "ffprobe.exe",
];

pub struct HostIpc {
    pub stdin: ChildStdin,
    pub stdout: BufReader<ChildStdout>,
}

pub struct HostProcess {
    pub child: Child,
    pub ipc: Arc<Mutex<HostIpc>>,
    pub container_path: PathBuf,
    pub mount_path: PathBuf,
    pub container_id: String,
    pub live_winfsp: bool,
    pub is_decoy: bool,
    pub last_merged_drops: u64,
}

pub struct StandbyDecoy {
    pub host: HostProcess,
    pub store: Option<Store>,
    pub prefs: Prefs,
    pub theme: String,
}

#[derive(Default)]
pub struct AppInner {
    pub host: Option<HostProcess>,
    pub prefs: Prefs,
    pub standby: Option<StandbyDecoy>,
    pub teardown_threads: Vec<std::thread::JoinHandle<()>>,
    pub quick_unlock_path: Option<PathBuf>,
    pub unlock_profile_dir: Option<PathBuf>,
    pub tray_rotated: bool,
}

#[derive(Clone)]
pub struct AppState {
    pub inner: Arc<Mutex<AppInner>>,
    pub store_lock: Arc<Mutex<Option<Store>>>,
    pub read_store_lock: Arc<Mutex<Option<Store>>>,
    pub active_mount: Arc<RwLock<Option<PathBuf>>>,
    pub standby_mount: Arc<RwLock<Option<PathBuf>>>,
    pub jobs: Arc<JobManager>,
    pub feed_mgr: Arc<FeedManager>,
    pub ingest: Arc<ingest::IngestManager>,
    pub bundles: Arc<BundleRunner>,
    pub updater: Arc<updater::UpdateManager>,
    pub feed_match_cache: Arc<Mutex<Option<((i64, i64, i64), Arc<store::FeedMatchIndex>)>>>,
    pub suppress_destroy_lock: Arc<AtomicBool>,
    pub suppress_standby_destroy_lock: Arc<AtomicBool>,
    pub standby_warming: Arc<AtomicBool>,
    pub standby_sync_lock: Arc<Mutex<()>>,
    pub import_cancel: Arc<AtomicBool>,
    pub import_active: Arc<AtomicBool>,
    pub locked_drop_cancel: Arc<AtomicBool>,
    pub session_gen: Arc<AtomicU64>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(AppInner::default())),
            store_lock: Arc::new(Mutex::new(None)),
            read_store_lock: Arc::new(Mutex::new(None)),
            active_mount: Arc::new(RwLock::new(None)),
            standby_mount: Arc::new(RwLock::new(None)),
            jobs: Arc::new(JobManager::default()),
            feed_mgr: Arc::new(FeedManager::default()),
            ingest: Arc::new(ingest::IngestManager::default()),
            bundles: Arc::new(BundleRunner::default()),
            updater: Arc::new(updater::UpdateManager::default()),
            feed_match_cache: Arc::new(Mutex::new(None)),
            suppress_destroy_lock: Arc::new(AtomicBool::new(false)),
            suppress_standby_destroy_lock: Arc::new(AtomicBool::new(false)),
            standby_warming: Arc::new(AtomicBool::new(false)),
            standby_sync_lock: Arc::new(Mutex::new(())),
            import_cancel: Arc::new(AtomicBool::new(false)),
            import_active: Arc::new(AtomicBool::new(false)),
            locked_drop_cancel: Arc::new(AtomicBool::new(false)),
            session_gen: Arc::new(AtomicU64::new(1)),
        }
    }
}

#[derive(Serialize)]
pub struct VaultStorageStats {
    pub file_len: u64,
    pub dead_bytes: u64,
    pub live_bytes: u64,
    pub dead_pct: f64,
    pub can_compact: bool,
}

#[derive(Serialize)]
pub struct SessionInfo {
    pub unlocked: bool,
    pub container_id: String,
    pub container_name: String,
    pub mount_path: String,
    pub file_count: usize,
    pub similar_count: i64,
    pub set_aside_count: i64,
    pub can_manage_decoy: bool,
}

#[derive(Serialize)]
pub struct DecoyThemeDto {
    pub id: String,
    pub label: String,
    pub description: String,
}

#[derive(Serialize, Deserialize, Default)]
struct KnownContainers {
    paths: Vec<String>,
}

fn known_containers_path() -> PathBuf {
    dpapi::default_data_dir().join("known_containers.json")
}

fn load_known_containers() -> Vec<String> {
    let p = known_containers_path();
    let Ok(txt) = std::fs::read_to_string(&p) else {
        return Vec::new();
    };
    let mut list = serde_json::from_str::<KnownContainers>(txt.trim_start_matches('\u{feff}'))
        .map(|k| k.paths)
        .unwrap_or_default();
    list.retain(|s| Path::new(s).exists());
    list
}

fn record_known_container(path: &Path) {
    let mut list = load_known_containers();
    let s = path.to_string_lossy().to_string();
    list.retain(|x| !x.eq_ignore_ascii_case(&s));
    list.insert(0, s);
    list.truncate(20);
    let p = known_containers_path();
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(
        &p,
        serde_json::to_vec_pretty(&KnownContainers { paths: list }).unwrap_or_default(),
    );
}

fn find_mount_host_exe() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("lb-mount-host.exe");
            if sibling.exists() {
                return sibling;
            }
            if let Some(parent) = dir.parent() {
                let candidate = parent.join("lb-mount-host.exe");
                if candidate.exists() {
                    return candidate;
                }
            }
        }
    }
    if let Some(embedded) = runtime_pack::embedded_mount_host_path() {
        return embedded;
    }
    let fallback = dpapi::default_data_dir().join("bin").join("lb-mount-host.exe");
    if fallback.exists() {
        return fallback;
    }
    PathBuf::from("lb-mount-host.exe")
}

pub fn ensure_wer_exclusions() -> Result<(), String> {
    lb_add_lib::ensure_wer_exclusions()
}

/// Canonical index database path inside an unlocked mount (matches `worker/lbtagger/config.py`).
/// Falls back to legacy `tags.db` only if `tags.db` exists and `index.db` does not.
pub fn index_db_path(mount: &Path) -> PathBuf {
    let dir = mount.join(".imagetagger");
    let primary = dir.join("index.db");
    let legacy = dir.join("tags.db");
    if !primary.exists() && legacy.exists() {
        legacy
    } else {
        primary
    }
}

impl AppState {
    fn with_store<T, F>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&Path, &Store) -> Result<T, String>,
    {
        let mount = {
            let g = self.inner.lock();
            g.host
                .as_ref()
                .map(|h| h.mount_path.clone())
                .ok_or_else(|| "library is locked".to_string())?
        };
        let mut sg = self.store_lock.lock();
        if sg.is_none() {
            let db_path = index_db_path(&mount);
            let st = Store::open(&db_path).map_err(|e| e.to_string())?;
            *sg = Some(st);
        }
        let st = sg.as_ref().ok_or_else(|| "store unavailable".to_string())?;
        f(&mount, st)
    }

    /// Runs a read-only SQLite query on a dedicated WAL reader connection so Library, Folders,
    /// and tag autocomplete NEVER block behind bulk import writes or `AppState.inner`.
    fn with_read_store<T, F>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&Path, &Store) -> Result<T, String>,
    {
        let mount = {
            let g = self.inner.lock();
            g.host
                .as_ref()
                .map(|h| h.mount_path.clone())
                .ok_or_else(|| "library is locked".to_string())?
        };
        let mut rg = self.read_store_lock.lock();
        if rg.is_none() {
            let db_path = index_db_path(&mount);
            match Store::open_readonly(&db_path) {
                Ok(st) => *rg = Some(st),
                Err(_) => {
                    drop(rg);
                    return self.with_store(f);
                }
            }
        }
        let st = rg.as_ref().ok_or_else(|| "store unavailable".to_string())?;
        f(&mount, st)
    }

    pub fn unlock_via_host(
        &self,
        container_path: &Path,
        password: &str,
        is_create: bool,
        test_kdf: bool,
    ) -> Result<(PathBuf, String), String> {
        let (mnt, cid, _is_decoy) = self.unlock_via_host_with_decoy(
            container_path,
            password,
            is_create,
            test_kdf,
            None,
            None,
            None,
        )?;
        Ok((mnt, cid))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn unlock_via_host_with_decoy(
        &self,
        container_path: &Path,
        password: &str,
        is_create: bool,
        test_kdf: bool,
        decoy_password: Option<&str>,
        decoy_theme: Option<&str>,
        progress_app: Option<AppHandle>,
    ) -> Result<(PathBuf, String, bool), String> {
        // Stop tag-on-add daemon before unlock so it never competes with mount
        let _ = lb_add_lib::stop_tagd(&dpapi::default_data_dir());

        let mut pw = Zeroizing::new(password.to_string());
        let mut dpw = decoy_password.map(|s| Zeroizing::new(s.to_string()));
        let host_exe = find_mount_host_exe();
        let mut cmd = Command::new(&host_exe);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to launch lb-mount-host: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("no host stdin")?;
        let stdout = child.stdout.take().ok_or("no host stdout")?;
        let mut reader = BufReader::new(stdout);

        let payload = if is_create {
            let mut obj = serde_json::json!({
                "cmd": "create",
                "path": container_path.to_string_lossy(),
                "password": &*pw,
                "test_kdf": test_kdf,
            });
            if let (Some(dp), Some(th)) = (dpw.as_deref(), decoy_theme) {
                if !dp.is_empty() && !th.is_empty() {
                    obj["decoy_password"] = serde_json::json!(dp);
                    obj["decoy_theme"] = serde_json::json!(th);
                }
            }
            obj
        } else {
            serde_json::json!({
                "cmd": "unlock",
                "path": container_path.to_string_lossy(),
                "password": &*pw,
            })
        };
        let mut line_out = Zeroizing::new(payload.to_string());
        pw.clear();
        if let Some(ref mut d) = dpw {
            d.clear();
        }
        writeln!(stdin, "{}", &*line_out).map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())?;
        line_out.clear();

        let resp: serde_json::Value = loop {
            let mut resp_line = String::new();
            let n = reader
                .read_line(&mut resp_line)
                .map_err(|e| format!("host read failed: {e}"))?;
            if n == 0 {
                return Err("mount host closed unexpectedly while unlocking".into());
            }
            let val: serde_json::Value =
                serde_json::from_str(&resp_line).map_err(|e| format!("invalid host reply: {e}"))?;
            if val.get("progress").and_then(|v| v.as_bool()) == Some(true) {
                if let Some(ref app_h) = progress_app {
                    let _ = app_h.emit("unlock-progress", &val);
                }
                continue;
            }
            break val;
        };

        if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let _ = child.kill();
            let _ = child.wait();
            let err = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("unlock_failed");
            return Err(err.to_string());
        }

        let mount_str = resp
            .get("mount")
            .and_then(|v| v.as_str())
            .ok_or("missing mount path")?;
        let cid = resp
            .get("container_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let live_winfsp = resp
            .get("live_winfsp")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let is_decoy = resp
            .get("is_decoy")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mount_path = PathBuf::from(mount_str);

        let mut prefs = if live_winfsp {
            Prefs::load_from_mount(&mount_path)
        } else {
            Prefs::default()
        };
        if is_create {
            if let Some(th) = decoy_theme {
                if !th.is_empty() {
                    prefs.decoy_theme = th.to_string();
                    if live_winfsp {
                        let _ = prefs.save_to_mount(&mount_path);
                    }
                }
            }
        }
        if is_decoy {
            // Never expose or activate panic hotkey settings while inside a decoy session
            prefs.panic_hotkey.clear();
            prefs.decoy_theme.clear();
            prefs.hotkeys.remove("panic");
        }

        self.feed_mgr.set_network_enabled(prefs.feeds_network);
        let opened_store = if live_winfsp {
            match Store::open(index_db_path(&mount_path)) {
                Ok(st) => {
                    // Immediately apply any pending locked-drop pre-tags to already-indexed items
                    let _ = locked_drop::drain_pending_pretags(&mount_path, &st);
                    if let Ok(acs) = st.list_site_accounts() {
                        self.feed_mgr.sync_accounts(&acs);
                    }
                    Some(st)
                }
                Err(_) => None,
            }
        } else {
            None
        };

        *self.read_store_lock.lock() = None;
        *self.store_lock.lock() = opened_store;
        let mut guard = self.inner.lock();
        guard.host = Some(HostProcess {
            child,
            ipc: Arc::new(Mutex::new(HostIpc {
                stdin,
                stdout: reader,
            })),
            container_path: container_path.to_path_buf(),
            mount_path: mount_path.clone(),
            container_id: cid.clone(),
            live_winfsp,
            is_decoy,
            last_merged_drops: 0,
        });
        guard.prefs = prefs;
        drop(guard);
        *self.active_mount.write() = Some(mount_path.clone());

        record_known_container(container_path);
        Ok((mount_path, cid, is_decoy))
    }

    fn spawn_decoy_host(
        display_container_path: &Path,
        theme: &str,
    ) -> Result<(HostProcess, Option<Store>, Prefs), String> {
        let host_exe = find_mount_host_exe();
        let mut cmd = Command::new(&host_exe);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to launch lb-mount-host: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("no host stdin")?;
        let stdout = child.stdout.take().ok_or("no host stdout")?;
        let mut reader = BufReader::new(stdout);

        let payload = serde_json::json!({
            "cmd": "open_decoy_theme",
            "theme": theme,
        });
        writeln!(stdin, "{}", payload).map_err(|e| e.to_string())?;
        stdin.flush().map_err(|e| e.to_string())?;

        let resp: serde_json::Value = loop {
            let mut resp_line = String::new();
            let n = reader
                .read_line(&mut resp_line)
                .map_err(|e| format!("host read failed: {e}"))?;
            if n == 0 {
                return Err("mount host closed unexpectedly while opening decoy".into());
            }
            let val: serde_json::Value =
                serde_json::from_str(&resp_line).map_err(|e| format!("invalid host reply: {e}"))?;
            if val.get("progress").and_then(|v| v.as_bool()) == Some(true) {
                continue;
            }
            break val;
        };
        if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let _ = child.kill();
            let _ = child.wait();
            let err = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("open_decoy_failed");
            return Err(err.to_string());
        }

        let mount_str = resp
            .get("mount")
            .and_then(|v| v.as_str())
            .ok_or("missing mount path")?;
        let cid = resp
            .get("container_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let live_winfsp = resp
            .get("live_winfsp")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let mount_path = PathBuf::from(mount_str);

        let mut prefs = if live_winfsp {
            Prefs::load_from_mount(&mount_path)
        } else {
            Prefs::default()
        };
        prefs.panic_hotkey.clear();
        prefs.decoy_theme.clear();
        prefs.hotkeys.remove("panic");
        let opened_store = if live_winfsp {
            Store::open(index_db_path(&mount_path)).ok()
        } else {
            None
        };
        let hp = HostProcess {
            child,
            ipc: Arc::new(Mutex::new(HostIpc {
                stdin,
                stdout: reader,
            })),
            container_path: display_container_path.to_path_buf(),
            mount_path,
            container_id: cid,
            live_winfsp,
            is_decoy: true,
            last_merged_drops: 0,
        };
        Ok((hp, opened_store, prefs))
    }

    fn shutdown_host_process(mut hp: HostProcess) {
        {
            let mut ipc = hp.ipc.lock();
            let _ = writeln!(ipc.stdin, "{{\"cmd\":\"lock\"}}");
            let _ = ipc.stdin.flush();
            let mut reply = String::new();
            let _ = ipc.stdout.read_line(&mut reply);
        }
        drop(hp.ipc);
        let _ = hp.child.wait();

        for _ in 0..25 {
            if !hp.mount_path.exists() {
                break;
            }
            let _ = std::fs::remove_dir_all(&hp.mount_path);
            if !hp.mount_path.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    pub fn is_standby_window(&self, window: &tauri::WebviewWindow) -> bool {
        window.label() == "decoy-standby" && self.inner.lock().standby.is_some()
    }

    pub fn open_decoy_theme_via_host(
        &self,
        display_container_path: &Path,
        theme: &str,
    ) -> Result<PathBuf, String> {
        let (hp, opened_store, prefs) = Self::spawn_decoy_host(display_container_path, theme)?;
        let mount_path = hp.mount_path.clone();
        self.feed_mgr.set_network_enabled(prefs.feeds_network);
        *self.read_store_lock.lock() = None;
        *self.store_lock.lock() = opened_store;
        let mut guard = self.inner.lock();
        guard.host = Some(hp);
        guard.prefs = prefs;
        drop(guard);
        *self.active_mount.write() = Some(mount_path.clone());
        Ok(mount_path)
    }

    pub fn teardown_standby_decoy(&self, app: Option<&AppHandle>) {
        *self.standby_mount.write() = None;
        let sb_opt = self.inner.lock().standby.take();
        if let Some(app_h) = app {
            if let Some(w) = app_h.get_webview_window("decoy-standby") {
                self.suppress_standby_destroy_lock
                    .store(true, Ordering::SeqCst);
                let _ = w.close();
                let dl = std::time::Instant::now() + std::time::Duration::from_millis(400);
                while app_h.get_webview_window("decoy-standby").is_some()
                    && std::time::Instant::now() < dl
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                std::thread::sleep(std::time::Duration::from_millis(120));
                self.suppress_standby_destroy_lock
                    .store(false, Ordering::SeqCst);
            }
        }
        if let Some(sb) = sb_opt {
            drop(sb.store);
            Self::shutdown_host_process(sb.host);
        }
    }

    pub fn sync_standby_decoy(&self, app: &AppHandle) {
        let desired: Option<(PathBuf, String)> = {
            let g = self.inner.lock();
            match g.host.as_ref() {
                Some(hp)
                    if !hp.is_decoy
                        && g.prefs.panic_action == "switch_decoy"
                        && !g.prefs.decoy_theme.is_empty() =>
                {
                    Some((hp.container_path.clone(), g.prefs.decoy_theme.clone()))
                }
                _ => None,
            }
        };

        let Some((container_path, theme)) = desired else {
            self.teardown_standby_decoy(Some(app));
            return;
        };

        // Already warmed for this exact theme & hidden window exists
        {
            let g = self.inner.lock();
            if let Some(sb) = g.standby.as_ref() {
                if sb.theme == theme && app.get_webview_window("decoy-standby").is_some() {
                    return;
                }
            }
        }

        if self
            .standby_warming
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        struct WarmGuard(Arc<AtomicBool>);
        impl Drop for WarmGuard {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _warm_guard = WarmGuard(self.standby_warming.clone());

        self.teardown_standby_decoy(Some(app));
        let Ok((hp, opened_store, prefs)) = Self::spawn_decoy_host(&container_path, &theme) else {
            return;
        };
        let mount_path = hp.mount_path.clone();

        let _sync_guard = self.standby_sync_lock.lock();
        // Re-verify real vault is still unlocked and still wants this exact decoy theme
        let rejected = {
            let mut g = self.inner.lock();
            let ok = self.active_mount.read().is_some()
                && g.host.as_ref().map(|h| !h.is_decoy).unwrap_or(false)
                && g.prefs.panic_action == "switch_decoy"
                && g.prefs.decoy_theme == theme;
            if ok {
                g.standby = Some(StandbyDecoy {
                    host: hp,
                    store: opened_store,
                    prefs,
                    theme: theme.clone(),
                });
                None
            } else {
                Some((hp, opened_store))
            }
        };
        if let Some((hp_rej, st_rej)) = rejected {
            drop(st_rej);
            Self::shutdown_host_process(hp_rej);
            return;
        }
        *self.standby_mount.write() = Some(mount_path.clone());

        let wv2_dir = mount_path.join(".lockedbooru").join("wv2");
        let _ = std::fs::create_dir_all(&wv2_dir);
        let builder = WebviewWindowBuilder::new(
            app,
            "decoy-standby",
            WebviewUrl::App("index.html?standby=1".into()),
        )
        .title(format!("Personal Booru {}", app_version_label()))
        .inner_size(1280.0, 820.0)
        .visible(false)
        .skip_taskbar(true)
        .background_color(tauri::window::Color(15, 17, 23, 255))
        .data_directory(wv2_dir);

        match builder.build() {
            Ok(win) => {
                apply_window_icon(app, &win);
                let app_clone = app.clone();
                win.on_window_event(move |ev| {
                    if let tauri::WindowEvent::Destroyed = ev {
                        let app_bg = app_clone.clone();
                        std::thread::spawn(move || {
                            let st = app_bg.state::<AppState>();
                            if st.suppress_standby_destroy_lock.load(Ordering::SeqCst) {
                                return;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(150));
                            if st.suppress_standby_destroy_lock.load(Ordering::SeqCst) {
                                return;
                            }
                            let _ = st.lock_host_only();
                            if let Some(uwin) = app_bg.get_webview_window("unlock") {
                                let _ = uwin.show();
                                let _ = uwin.set_focus();
                            }
                        });
                    }
                });
            }
            Err(_) => {
                self.teardown_standby_decoy(Some(app));
            }
        }
    }

    pub fn spawn_sync_standby(&self, app: &AppHandle) {
        let st = self.clone();
        let app_c = app.clone();
        std::thread::spawn(move || {
            st.sync_standby_decoy(&app_c);
        });
    }

    pub fn join_teardown_threads(&self) {
        let handles: Vec<std::thread::JoinHandle<()>> = {
            let mut g = self.inner.lock();
            std::mem::take(&mut g.teardown_threads)
        };
        for h in handles {
            let _ = h.join();
        }
    }

    pub fn lock_host_only(&self) -> Result<(), String> {
        // Serialize with any in-flight standby decoy warm-up so standby never creates a new mount after lock
        let _sync_guard = self.standby_sync_lock.lock();

        // 1. Immediately disable feed network, clear active mount, & clear 512 MB RAM cache (<1s lock guarantee)
        *self.active_mount.write() = None;
        *self.standby_mount.write() = None;
        self.ingest.reset_for_lock();
        self.feed_mgr.lock();
        *self.feed_match_cache.lock() = None;

        // 1b. Stop any running vault-launched apps/games so WinFsp has no open file handles
        self.bundles.stop_all();

        // 2. Gracefully stop any active tagging job (brief 600ms grace, then force-kill so lock is always < 1s)
        let _ = self.jobs.request_stop();
        let stop_deadline = std::time::Instant::now() + std::time::Duration::from_millis(600);
        while self.jobs.is_running() && std::time::Instant::now() < stop_deadline {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        if self.jobs.is_running() {
            self.jobs.force_kill_active();
            let kill_dl = std::time::Instant::now() + std::time::Duration::from_millis(300);
            while self.jobs.is_running() && std::time::Instant::now() < kill_dl {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }
        self.jobs.shutdown_warm_worker();
        self.jobs.reset_snapshot();

        // Drop cached SQLite handles BEFORE unmounting WinFsp so all handles close cleanly.
        self.session_gen.fetch_add(1, Ordering::SeqCst);
        self.read_store_lock.lock().take();
        self.store_lock.lock().take();

        let (host_opt, standby_opt) = {
            let mut g = self.inner.lock();
            g.tray_rotated = false;
            let h = g.host.take();
            if let Some(ref hp) = h {
                if hp.live_winfsp {
                    let _ = g.prefs.save_to_mount(&hp.mount_path);
                }
            }
            let sb = g.standby.take();
            (h, sb)
        };

        if let Some(sb) = standby_opt {
            drop(sb.store);
            Self::shutdown_host_process(sb.host);
        }
        if let Some(hp) = host_opt {
            Self::shutdown_host_process(hp);
        }
        self.join_teardown_threads();
        Ok(())
    }

    pub fn host_import_dir(&self, src: &Path, dst_prefix: &str) -> Result<(usize, u64), String> {
        let ipc_arc = {
            let g = self.inner.lock();
            g.host
                .as_ref()
                .map(|hp| hp.ipc.clone())
                .ok_or_else(|| "library is locked".to_string())?
        };
        let req = serde_json::json!({
            "cmd": "import_dir",
            "src": src.to_string_lossy(),
            "dst_prefix": dst_prefix,
        });
        let mut ipc = ipc_arc.lock();
        writeln!(ipc.stdin, "{}", req).map_err(|e| e.to_string())?;
        ipc.stdin.flush().map_err(|e| e.to_string())?;
        let mut resp_line = String::new();
        ipc.stdout
            .read_line(&mut resp_line)
            .map_err(|e| format!("host read failed: {e}"))?;
        let resp: serde_json::Value =
            serde_json::from_str(&resp_line).map_err(|e| format!("invalid host reply: {e}"))?;
        if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            let fc = resp.get("file_count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let sz = resp.get("total_size").and_then(|v| v.as_u64()).unwrap_or(0);
            Ok((fc, sz))
        } else {
            Err(resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("import_dir_failed")
                .to_string())
        }
    }

    pub fn host_import_files(&self, pairs: &[(String, String)]) -> Result<(usize, u64), String> {
        let ipc_arc = {
            let g = self.inner.lock();
            g.host
                .as_ref()
                .map(|hp| hp.ipc.clone())
                .ok_or_else(|| "library is locked".to_string())?
        };
        let req = serde_json::json!({
            "cmd": "import_files",
            "pairs": pairs,
        });
        let mut ipc = ipc_arc.lock();
        writeln!(ipc.stdin, "{}", req).map_err(|e| e.to_string())?;
        ipc.stdin.flush().map_err(|e| e.to_string())?;
        let mut resp_line = String::new();
        ipc.stdout
            .read_line(&mut resp_line)
            .map_err(|e| format!("host read failed: {e}"))?;
        let resp: serde_json::Value =
            serde_json::from_str(&resp_line).map_err(|e| format!("invalid host reply: {e}"))?;
        if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            let fc = resp.get("file_count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let sz = resp.get("total_size").and_then(|v| v.as_u64()).unwrap_or(0);
            Ok((fc, sz))
        } else {
            Err(resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("import_files_failed")
                .to_string())
        }
    }

    pub fn host_storage_stats(&self) -> Result<VaultStorageStats, String> {
        let (ipc_arc, is_decoy) = {
            let g = self.inner.lock();
            let Some(hp) = g.host.as_ref() else {
                return Err("library is locked".into());
            };
            (hp.ipc.clone(), hp.is_decoy)
        };
        if is_decoy {
            return Ok(VaultStorageStats {
                file_len: 0,
                dead_bytes: 0,
                live_bytes: 0,
                dead_pct: 0.0,
                can_compact: false,
            });
        }
        let mut ipc = ipc_arc.lock();
        writeln!(ipc.stdin, "{{\"cmd\":\"status\"}}").map_err(|e| e.to_string())?;
        ipc.stdin.flush().map_err(|e| e.to_string())?;
        let mut resp_line = String::new();
        ipc.stdout
            .read_line(&mut resp_line)
            .map_err(|e| format!("host read failed: {e}"))?;
        let resp: serde_json::Value =
            serde_json::from_str(&resp_line).map_err(|e| format!("invalid host reply: {e}"))?;
        let stats = resp.get("stats");
        let file_len = stats
            .and_then(|s| s.get("file_len"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let dead_bytes = stats
            .and_then(|s| s.get("dead_bytes"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let live_bytes = file_len.saturating_sub(dead_bytes);
        let dead_pct = if file_len > 0 {
            (dead_bytes as f64 / file_len as f64) * 100.0
        } else {
            0.0
        };
        Ok(VaultStorageStats {
            file_len,
            dead_bytes,
            live_bytes,
            dead_pct,
            can_compact: dead_bytes > 4 * 1024 * 1024,
        })
    }

    pub fn host_compact(&self) -> Result<bool, String> {
        let (ipc_arc, is_decoy) = {
            let g = self.inner.lock();
            let Some(hp) = g.host.as_ref() else {
                return Err("library is locked".into());
            };
            (hp.ipc.clone(), hp.is_decoy)
        };
        if is_decoy {
            return Ok(false);
        }
        let mut ipc = ipc_arc.lock();
        writeln!(ipc.stdin, "{{\"cmd\":\"compact\"}}").map_err(|e| e.to_string())?;
        ipc.stdin.flush().map_err(|e| e.to_string())?;
        let mut resp_line = String::new();
        ipc.stdout
            .read_line(&mut resp_line)
            .map_err(|e| format!("host read failed: {e}"))?;
        let resp: serde_json::Value =
            serde_json::from_str(&resp_line).map_err(|e| format!("invalid host reply: {e}"))?;
        if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            Ok(resp.get("compacted").and_then(|v| v.as_bool()).unwrap_or(false))
        } else {
            Err(resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("compact_failed")
                .to_string())
        }
    }

    pub fn host_delete_prefix(&self, prefix: &str) -> Result<usize, String> {
        let ipc_arc = {
            let g = self.inner.lock();
            g.host
                .as_ref()
                .map(|hp| hp.ipc.clone())
                .ok_or_else(|| "library is locked".to_string())?
        };
        let req = serde_json::json!({
            "cmd": "delete_prefix",
            "prefix": prefix,
        });
        let mut ipc = ipc_arc.lock();
        writeln!(ipc.stdin, "{}", req).map_err(|e| e.to_string())?;
        ipc.stdin.flush().map_err(|e| e.to_string())?;
        let mut resp_line = String::new();
        ipc.stdout
            .read_line(&mut resp_line)
            .map_err(|e| format!("host read failed: {e}"))?;
        let resp: serde_json::Value =
            serde_json::from_str(&resp_line).map_err(|e| format!("invalid host reply: {e}"))?;
        if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            Ok(resp.get("removed").and_then(|v| v.as_u64()).unwrap_or(0) as usize)
        } else {
            Err(resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("delete_prefix_failed")
                .to_string())
        }
    }

    pub fn lock_all(&self, app: &AppHandle, show_unlock: bool) {
        self.suppress_standby_destroy_lock
            .store(true, Ordering::SeqCst);
        let mut closed_any = false;
        for lbl in ["library", "decoy-standby", "decoy-live"] {
            if let Some(w) = app.get_webview_window(lbl) {
                let _ = w.close();
                closed_any = true;
            }
        }
        if closed_any {
            // Let WebView2 finish tearing down while the RAM-only ephemeral WinFsp mount is still alive
            // so Chromium shutdown writes NEVER fall through to real NTFS.
            let dl = std::time::Instant::now() + std::time::Duration::from_millis(450);
            while (app.get_webview_window("library").is_some()
                || app.get_webview_window("decoy-standby").is_some()
                || app.get_webview_window("decoy-live").is_some())
                && std::time::Instant::now() < dl
            {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
        self.suppress_standby_destroy_lock
            .store(false, Ordering::SeqCst);
        let _ = self.lock_host_only();
        if show_unlock {
            if let Some(uwin) = app.get_webview_window("unlock") {
                let _ = uwin.show();
                let _ = uwin.set_focus();
            }
        }
    }

    pub fn cleanup_unlock_profile(&self) {
        let dir = self.inner.lock().unlock_profile_dir.take();
        if let Some(d) = dir {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

pub enum MediaServeResult {
    Ok {
        status: u16,
        mime: String,
        body: Vec<u8>,
        content_range: Option<String>,
        total_len: usize,
    },
    NotFound,
    Forbidden,
}

fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png" | "apng") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("swf") => "application/x-shockwave-flash",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("m4a") => "audio/mp4",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("xml") => "application/xml",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn safe_join_under(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut cur = root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => cur.push(seg),
            _ => return None,
        }
    }
    Some(cur)
}

fn media_cors_origin(origin: Option<&str>) -> String {
    match origin {
        Some(o)
            if o.eq_ignore_ascii_case("http://tauri.localhost")
                || o.eq_ignore_ascii_case("https://tauri.localhost")
                || o.eq_ignore_ascii_case("tauri://localhost") =>
        {
            o.to_string()
        }
        #[cfg(debug_assertions)]
        Some(o)
            if o.strip_prefix("http://localhost:")
                .or_else(|| o.strip_prefix("http://127.0.0.1:"))
                .map(|port| !port.is_empty() && port.len() <= 5 && port.chars().all(|c| c.is_ascii_digit()))
                .unwrap_or(false) =>
        {
            o.to_string()
        }
        _ => "http://tauri.localhost".to_string(),
    }
}

fn parse_byte_range(header: &str, total: usize) -> Option<(usize, usize)> {
    let rest = header.trim().strip_prefix("bytes=")?;
    let first = rest.split(',').next()?.trim();
    let (start_s, end_s) = first.split_once('-')?;
    if total == 0 {
        return None;
    }
    if start_s.is_empty() {
        let suffix: usize = end_s.parse().ok()?;
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: usize = start_s.parse().ok()?;
    if start >= total {
        return None;
    }
    let end: usize = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<usize>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn percent_decode_path(uri_path: &str) -> String {
    // Strip any raw query string (?...) without touching percent-encoded %3F, +, or &
    let path_only = uri_path.split_once('?').map(|(p, _)| p).unwrap_or(uri_path);
    let bytes = path_only.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn sanitize_path_token(raw: &str, fallback: &str, max_len: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(max_len)
        .collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

pub fn serve_media_path(
    mount_root: &Path,
    uri_path: &str,
    range_header: Option<&str>,
) -> MediaServeResult {
    let decoded = percent_decode_path(uri_path);

    let target = if let Some(rel) = decoded.strip_prefix("/file/") {
        // Block all internal/dot-prefixed vault directories and manifests (`.lockedbooru`, `.imagetagger`, `.lb-bundle.json`, etc.)
        if rel
            .split(['/', '\\'])
            .any(|seg| seg.starts_with('.'))
        {
            return MediaServeResult::Forbidden;
        }
        match safe_join_under(mount_root, rel) {
            Some(p) => p,
            None => return MediaServeResult::Forbidden,
        }
    } else if let Some(name) = decoded.strip_prefix("/thumb/") {
        let thumbs_root = mount_root.join(".imagetagger").join("thumbs");
        match safe_join_under(&thumbs_root, name) {
            Some(p) => {
                if p.is_file() {
                    p
                } else if let Some(stem) = name.strip_suffix(".jpg") {
                    // Fallback to .png / .webp / .svg thumbnails (used by game/app bundles)
                    let mut chosen = p;
                    for alt in ["png", "webp", "svg"] {
                        if let Some(cand) = safe_join_under(&thumbs_root, &format!("{stem}.{alt}")) {
                            if cand.is_file() {
                                chosen = cand;
                                break;
                            }
                        }
                    }
                    chosen
                } else {
                    p
                }
            }
            None => return MediaServeResult::Forbidden,
        }
    } else if let Some(name) = decoded.strip_prefix("/preview/") {
        match safe_join_under(&mount_root.join(".imagetagger").join("previews"), name) {
            Some(p) => p,
            None => return MediaServeResult::Forbidden,
        }
    } else if let Some(rel) = decoded.strip_prefix("/bundle-shot/") {
        match safe_join_under(&mount_root.join(".lockedbooru").join("bundle_shots"), rel) {
            Some(p) => p,
            None => return MediaServeResult::Forbidden,
        }
    } else {
        return MediaServeResult::Forbidden;
    };

    let Ok(mut file) = std::fs::File::open(&target) else {
        return MediaServeResult::NotFound;
    };
    let Ok(meta) = file.metadata() else {
        return MediaServeResult::NotFound;
    };
    let total = meta.len() as usize;
    let mime = mime_for_path(&target).to_string();

    const MAX_VIDEO_CHUNK: usize = 4 * 1024 * 1024;
    const MAX_RANGE_CHUNK: usize = 16 * 1024 * 1024;
    const MAX_FULL_READ: usize = 64 * 1024 * 1024;

    if let Some(rh) = range_header {
        if let Some((start, raw_end)) = parse_byte_range(rh, total) {
            // Stream only the requested slice; cap ALL ranges to protect RAM on multi-GB media
            let is_open_end = rh.trim().ends_with('-');
            let cap = if is_open_end && mime.starts_with("video/") {
                MAX_VIDEO_CHUNK
            } else {
                MAX_RANGE_CHUNK
            };
            let end = raw_end.min(start.saturating_add(cap - 1));
            let len = end.saturating_sub(start) + 1;
            if file.seek(SeekFrom::Start(start as u64)).is_err() {
                return MediaServeResult::NotFound;
            }
            let mut body = Vec::with_capacity(len);
            if file.take(len as u64).read_to_end(&mut body).is_err() {
                return MediaServeResult::NotFound;
            }
            let actual_end = start + body.len().saturating_sub(1);
            return MediaServeResult::Ok {
                status: 206,
                mime,
                body,
                content_range: Some(format!("bytes {start}-{actual_end}/{total}")),
                total_len: total,
            };
        }
    }

    if total > MAX_FULL_READ {
        // Large file requested without a Range header: return initial 4 MiB 206 slice so players switch to Range seeking without OOM.
        let len = MAX_VIDEO_CHUNK.min(total);
        let mut body = Vec::with_capacity(len);
        if file.take(len as u64).read_to_end(&mut body).is_err() {
            return MediaServeResult::NotFound;
        }
        let actual_end = body.len().saturating_sub(1);
        return MediaServeResult::Ok {
            status: 206,
            mime,
            body,
            content_range: Some(format!("bytes 0-{actual_end}/{total}")),
            total_len: total,
        };
    }

    let mut bytes = Vec::with_capacity(total);
    if file.read_to_end(&mut bytes).is_err() {
        return MediaServeResult::NotFound;
    }

    MediaServeResult::Ok {
        status: 200,
        mime,
        body: bytes,
        content_range: None,
        total_len: total,
    }
}

fn app_version_label() -> String {
    let ver = env!("CARGO_PKG_VERSION");
    let sha = option_env!("LB_GIT_SHA").unwrap_or("");
    if sha.is_empty() {
        format!("v{ver}")
    } else {
        format!("v{ver} ({sha})")
    }
}

fn open_library_window(app: &AppHandle, mount_path: &Path) -> Result<(), String> {
    open_library_window_with_label(app, "library", mount_path, None)
}

fn apply_window_icon(app: &AppHandle, win: &tauri::WebviewWindow) {
    if let Some(icon) = app.default_window_icon() {
        let _ = win.set_icon(icon.clone());
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            LoadImageW, SendMessageW, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, WM_SETICON,
        };
        const ICON_SMALL: usize = 0;
        const ICON_BIG: usize = 1;
        if let Ok(hwnd) = win.hwnd() {
            unsafe {
                let hinst = GetModuleHandleW(std::ptr::null());
                // Resource ID 32512 is where tauri-winres embeds icons/icon.ico (16..256px)
                let mut h_big = LoadImageW(hinst, 32512usize as *const u16, IMAGE_ICON, 48, 48, LR_SHARED);
                if h_big.is_null() {
                    h_big = LoadImageW(
                        hinst,
                        32512usize as *const u16,
                        IMAGE_ICON,
                        0,
                        0,
                        LR_DEFAULTSIZE | LR_SHARED,
                    );
                }
                if !h_big.is_null() {
                    SendMessageW(hwnd.0 as _, WM_SETICON, ICON_BIG, h_big as isize);
                }
                let h_sm = LoadImageW(hinst, 32512usize as *const u16, IMAGE_ICON, 16, 16, LR_SHARED);
                if !h_sm.is_null() {
                    SendMessageW(hwnd.0 as _, WM_SETICON, ICON_SMALL, h_sm as isize);
                }
            }
        }
    }
}

fn open_library_window_with_label(
    app: &AppHandle,
    label: &str,
    mount_path: &Path,
    bounds: Option<(f64, f64, f64, f64, bool)>,
) -> Result<(), String> {
    if let Some(existing) = app.get_webview_window(label) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }
    let wv2_dir = mount_path.join(".lockedbooru").join("wv2");
    let _ = std::fs::create_dir_all(&wv2_dir);

    let (w, h) = bounds.map(|(_, _, w, h, _)| (w, h)).unwrap_or((1280.0, 820.0));
    let mut builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App("index.html".into()))
        .title(format!("Personal Booru {}", app_version_label()))
        .inner_size(w, h)
        .background_color(tauri::window::Color(15, 17, 23, 255))
        .data_directory(wv2_dir);
    if let Some((x, y, _, _, is_max)) = bounds {
        if !is_max {
            builder = builder.position(x, y);
        } else {
            builder = builder.maximized(true);
        }
    }
    let win = builder.build().map_err(|e| e.to_string())?;
    apply_window_icon(app, &win);

    let app_clone = app.clone();
    let is_real_label = label == "library";
    win.on_window_event(move |ev| {
        if let tauri::WindowEvent::Destroyed = ev {
            let app_bg = app_clone.clone();
            std::thread::spawn(move || {
                let st = app_bg.state::<AppState>();
                if is_real_label && st.suppress_destroy_lock.load(Ordering::SeqCst) {
                    return;
                }
                // Give WebView2 child processes a brief moment to finish closing against RAM-only WinFsp
                std::thread::sleep(std::time::Duration::from_millis(150));
                if is_real_label && st.suppress_destroy_lock.load(Ordering::SeqCst) {
                    return;
                }
                let _ = st.lock_host_only();
                if let Some(uwin) = app_bg.get_webview_window("unlock") {
                    let _ = uwin.show();
                    let _ = uwin.set_focus();
                }
            });
        }
    });

    if let Some(uwin) = app.get_webview_window("unlock") {
        let _ = uwin.hide();
    }
    if let Some(qwin) = app.get_webview_window("quick-unlock") {
        let _ = qwin.close();
    }
    let _ = win.show();
    let _ = win.set_focus();

    // Automatically start unlock tag job (imports sealed .lbt first, then tags new files),
    // skipping pre-tagged decoy sessions and respecting the user's auto_tag_on_unlock setting.
    let st = app.state::<AppState>();
    let (is_decoy, auto_tag) = {
        let g = st.inner.lock();
        (
            g.host.as_ref().map(|h| h.is_decoy).unwrap_or(false),
            g.prefs.auto_tag_on_unlock,
        )
    };
    if !is_decoy {
        if auto_tag {
            let _ = st.jobs.start_job(mount_path.to_path_buf(), "tag", None, true, None);
        }
        // Pre-warm hidden standby decoy if user configured instant switch-to-decoy
        st.spawn_sync_standby(app);
    }
    Ok(())
}

// ---- Unlock & Session Commands ----

#[tauri::command]
async fn list_known_containers() -> Vec<String> {
    tauri::async_runtime::spawn_blocking(load_known_containers)
        .await
        .unwrap_or_default()
}

#[tauri::command]
fn get_quick_unlock_path(state: tauri::State<'_, AppState>) -> Option<String> {
    state
        .inner
        .lock()
        .quick_unlock_path
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
}

#[tauri::command]
async fn get_locked_vault_drop_count(path: String) -> usize {
    tauri::async_runtime::spawn_blocking(move || {
        locked_drop::get_drop_count(Path::new(&path), &dpapi::default_data_dir())
    })
    .await
    .unwrap_or(0)
}

#[tauri::command]
async fn pick_locked_drop_paths(app: AppHandle, folder: bool) -> Vec<String> {
    use tauri_plugin_dialog::DialogExt;
    if folder {
        app.dialog()
            .file()
            .blocking_pick_folders()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|f| f.into_path().ok())
            .map(|p| p.to_string_lossy().to_string())
            .collect()
    } else {
        app.dialog()
            .file()
            .blocking_pick_files()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|f| f.into_path().ok())
            .map(|p| p.to_string_lossy().to_string())
            .collect()
    }
}

#[tauri::command]
async fn inspect_locked_drop_paths(
    container_path: String,
    paths: Vec<String>,
) -> Result<locked_drop::DropPreviewInfo, String> {
    tauri::async_runtime::spawn_blocking(move || {
        locked_drop::inspect_drop_paths(
            Path::new(&container_path),
            &paths,
            &dpapi::default_data_dir(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn drop_into_locked_container(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    container_path: String,
    paths: Vec<String>,
    move_files: bool,
    pre_tags: Option<String>,
    subfolder: Option<String>,
    bg_tag: bool,
) -> Result<locked_drop::LockedDropSummary, String> {
    let cancel = state.locked_drop_cancel.clone();
    cancel.store(false, Ordering::SeqCst);
    let parsed_tags = parse_pre_tags(pre_tags.as_deref());
    let app_c = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let data_dir = dpapi::default_data_dir();
        locked_drop::execute_locked_drop(
            Path::new(&container_path),
            &paths,
            move_files,
            parsed_tags,
            subfolder.as_deref(),
            bg_tag,
            &data_dir,
            &cancel,
            |prog| {
                let _ = app_c.emit("locked-drop-progress", &prog);
            },
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn cancel_locked_drop(state: tauri::State<'_, AppState>) {
    state.locked_drop_cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
fn resize_unlock_window(window: tauri::WebviewWindow, width: f64, height: f64) {
    let w = width.clamp(380.0, 900.0);
    let h = height.clamp(220.0, 820.0);
    let _ = window.set_size(tauri::Size::Logical(tauri::LogicalSize::new(w, h)));
}

// ---- Environment Check & One-Click Component Installers ----

#[tauri::command]
async fn check_environment() -> setup_env::EnvStatusDto {
    tauri::async_runtime::spawn_blocking(setup_env::check_environment)
        .await
        .unwrap_or_else(|_| setup_env::EnvStatusDto {
            winfsp_installed: false,
            ffmpeg_installed: false,
            ai_ready: false,
            ai_cuda: false,
            ai_gpu_name: String::new(),
            nvidia_gpu_detected: false,
            nvidia_gpu_name: String::new(),
            installed_decoys: Vec::new(),
            lfb_registered: false,
            single_file_embedded: runtime_pack::is_single_file_embedded(),
        })
}

#[tauri::command]
async fn install_winfsp(app: AppHandle) -> Result<(), String> {
    let app_c = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        setup_env::install_winfsp(|ev| {
            let _ = app_c.emit("setup-progress", &ev);
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn install_ffmpeg(app: AppHandle) -> Result<(), String> {
    let app_c = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        setup_env::install_ffmpeg(|ev| {
            let _ = app_c.emit("setup-progress", &ev);
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn install_ai_tagger(app: AppHandle, use_cuda: bool) -> Result<(), String> {
    let app_c = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        setup_env::install_ai_tagger(use_cuda, |ev| {
            let _ = app_c.emit("setup-progress", &ev);
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn download_decoy_pack(app: AppHandle, theme: String) -> Result<(), String> {
    let app_c = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        setup_env::download_decoy_pack(&theme, |ev| {
            let _ = app_c.emit("setup-progress", &ev);
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_lfb_association(enable: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || setup_env::set_lfb_association(enable))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn pick_container_to_open(app: AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    app.dialog()
        .file()
        .add_filter("Locked Booru Container", &["lfb"])
        .blocking_pick_file()
        .and_then(|f| f.into_path().ok())
        .map(|p| p.to_string_lossy().to_string())
}

#[tauri::command]
async fn pick_container_to_create(app: AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    app.dialog()
        .file()
        .add_filter("Locked Booru Container", &["lfb"])
        .set_file_name("library.lfb")
        .blocking_save_file()
        .and_then(|f| f.into_path().ok())
        .map(|p| p.to_string_lossy().to_string())
}

#[tauri::command]
fn list_decoy_themes() -> Vec<DecoyThemeDto> {
    vec![
        DecoyThemeDto {
            id: "cats".into(),
            label: "Cats".into(),
            description: "SFW cats, kittens, and cozy feline photography".into(),
        },
        DecoyThemeDto {
            id: "nature".into(),
            label: "Nature".into(),
            description: "SFW mountains, forests, oceans, flowers, and landscapes".into(),
        },
        DecoyThemeDto {
            id: "sfw-assorted".into(),
            label: "SFW Assorted".into(),
            description: "SFW curated mix of architecture, travel, food, pets, and scenery".into(),
        },
        DecoyThemeDto {
            id: "sfw-anime".into(),
            label: "SFW Anime / Manga".into(),
            description: "SFW general-rated anime and manga illustrations".into(),
        },
    ]
}

#[tauri::command]
async fn create_container(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    path: String,
    password: String,
    decoy_password: Option<String>,
    decoy_theme: Option<String>,
) -> Result<(), String> {
    let st = state.inner().clone();
    let (mount_path, _, _) = tauri::async_runtime::spawn_blocking(move || {
        st.unlock_via_host_with_decoy(
            Path::new(&path),
            &password,
            true,
            false,
            decoy_password.as_deref(),
            decoy_theme.as_deref(),
            None,
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    open_library_window(&app, &mount_path)
}

#[tauri::command]
async fn set_vault_decoy(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    current_password: String,
    decoy_password: Option<String>,
    decoy_theme: Option<String>,
) -> Result<(), String> {
    let cur_pw = Zeroizing::new(current_password);
    let dpw = decoy_password.map(Zeroizing::new);
    let res = {
        let (ipc_arc, save_mnt) = {
            let g = state.inner.lock();
            let Some(hp) = g.host.as_ref() else {
                return Err("library is locked".into());
            };
            if hp.is_decoy {
                return Err("bad_password".into());
            }
            let mnt = if hp.live_winfsp {
                Some(hp.mount_path.clone())
            } else {
                None
            };
            (hp.ipc.clone(), mnt)
        };
        let mut req = serde_json::json!({
            "cmd": "set_decoy",
            "current_password": &*cur_pw,
        });
        if let (Some(dp), Some(th)) = (dpw.as_deref(), decoy_theme.as_deref()) {
            if !dp.is_empty() && !th.is_empty() {
                req["decoy_password"] = serde_json::json!(dp);
                req["decoy_theme"] = serde_json::json!(th);
            }
        }
        let mut line_out = Zeroizing::new(req.to_string());
        drop(cur_pw);
        drop(dpw);
        let resp_line = {
            let mut ipc = ipc_arc.lock();
            writeln!(ipc.stdin, "{}", &*line_out).map_err(|e| e.to_string())?;
            ipc.stdin.flush().map_err(|e| e.to_string())?;
            line_out.clear();

            let mut rl = String::new();
            ipc.stdout
                .read_line(&mut rl)
                .map_err(|e| format!("host read failed: {e}"))?;
            rl
        };
        let resp: serde_json::Value =
            serde_json::from_str(&resp_line).map_err(|e| format!("invalid host reply: {e}"))?;
        if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
            let new_theme = decoy_theme.unwrap_or_default();
            let mut g = state.inner.lock();
            g.prefs.decoy_theme = new_theme;
            if let Some(mnt) = save_mnt {
                let _ = g.prefs.save_to_mount(&mnt);
            }
            Ok(())
        } else {
            Err(resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("set_decoy_failed")
                .to_string())
        }
    };
    if res.is_ok() {
        state.spawn_sync_standby(&app);
    }
    res
}

#[tauri::command]
async fn unlock_container(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    path: String,
    password: String,
) -> Result<(), String> {
    let st = state.inner().clone();
    let app_prog = app.clone();
    let (mount_path, _, _) = tauri::async_runtime::spawn_blocking(move || {
        st.unlock_via_host_with_decoy(
            Path::new(&path),
            &password,
            false,
            false,
            None,
            None,
            Some(app_prog),
        )
    })
    .await
    .map_err(|e| e.to_string())??;
    open_library_window(&app, &mount_path)
}

#[tauri::command]
async fn trigger_panic_hotkey(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let (is_decoy, action, decoy_theme, container_path) = {
        let g = state.inner.lock();
        let Some(hp) = g.host.as_ref() else {
            return Ok(());
        };
        (
            hp.is_decoy,
            g.prefs.panic_action.clone(),
            g.prefs.decoy_theme.clone(),
            hp.container_path.clone(),
        )
    };
    if is_decoy {
        // Never react or expose panic behavior while already inside a decoy vault
        return Ok(());
    }

    let wants_decoy = action == "switch_decoy" && !decoy_theme.is_empty();

    // ---- LIGHTNING-FAST HOT PATH (< 30 ms): Pre-warmed standby decoy window is already rendered! ----
    if wants_decoy {
        if let Some(decoy_win) = app.get_webview_window("decoy-standby") {
            let promoted: Option<(HostProcess, Option<Store>, PathBuf)> = {
                let mut g = state.inner.lock();
                if let Some(sb) = g.standby.take() {
                    let old_host = g.host.take();
                    let new_mount = sb.host.mount_path.clone();
                    g.host = Some(sb.host);
                    g.prefs = sb.prefs;
                    g.tray_rotated = false;
                    old_host.map(|oh| (oh, sb.store, new_mount))
                } else {
                    None
                }
            };

            if let Some((old_host, new_store, new_mount)) = promoted {
                // Bump session generation & cancel all real-vault background writers IMMEDIATELY
                // so in-flight imports or feed ingest can NEVER write into the promoted decoy vault!
                state.session_gen.fetch_add(1, Ordering::SeqCst);
                state.import_cancel.store(true, Ordering::SeqCst);
                state.ingest.reset_for_lock();
                *state.active_mount.write() = Some(new_mount);
                *state.standby_mount.write() = None;
                state.jobs.reset_snapshot();
                state.suppress_destroy_lock.store(true, Ordering::SeqCst);

                // Match exact physical window geometry & bring pre-rendered decoy straight to front!
                let real_win = app.get_webview_window("library");
                if let Some(ref rw) = real_win {
                    if rw.is_maximized().unwrap_or(false) {
                        let _ = decoy_win.maximize();
                    } else {
                        let _ = decoy_win.unmaximize();
                        if let Ok(sz) = rw.inner_size() {
                            let _ = decoy_win.set_size(tauri::Size::Physical(sz));
                        }
                        if let Ok(pos) = rw.outer_position() {
                            let _ = decoy_win.set_position(tauri::Position::Physical(pos));
                        }
                    }
                }
                let _ = decoy_win.set_skip_taskbar(false);
                let _ = decoy_win.show();
                let _ = decoy_win.set_focus();
                if let Some(ref rw) = real_win {
                    let _ = rw.hide();
                }

                // Teardown real vault completely in the background without delaying the visual swap!
                let st_bg = state.inner().clone();
                let app_bg = app.clone();
                let handle = std::thread::spawn(move || {
                    st_bg.read_store_lock.lock().take();
                    let old_store = std::mem::replace(&mut *st_bg.store_lock.lock(), new_store);
                    drop(old_store);
                    st_bg.bundles.stop_all();
                    st_bg.feed_mgr.lock();
                    *st_bg.feed_match_cache.lock() = None;
                    st_bg.jobs.force_kill_active();
                    st_bg.jobs.reset_snapshot();

                    if let Some(rw) = app_bg.get_webview_window("library") {
                        let _ = rw.close();
                        let dl = std::time::Instant::now() + std::time::Duration::from_millis(400);
                        while app_bg.get_webview_window("library").is_some()
                            && std::time::Instant::now() < dl
                        {
                            std::thread::sleep(std::time::Duration::from_millis(20));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(120));
                    }
                    st_bg.suppress_destroy_lock.store(false, Ordering::SeqCst);
                    AppState::shutdown_host_process(old_host);
                });
                state.inner.lock().teardown_threads.push(handle);
                return Ok(());
            }
        }
    }

    // ---- LOCK & CLOSE PATH or COLD FALLBACK (if standby wasn't warmed yet) ----
    state.bundles.stop_all();
    state.suppress_destroy_lock.store(true, Ordering::SeqCst);

    let mut saved_bounds: Option<(f64, f64, f64, f64, bool)> = None;
    if let Some(lib_win) = app.get_webview_window("library") {
        let scale = lib_win.scale_factor().unwrap_or(1.0);
        let is_max = lib_win.is_maximized().unwrap_or(false);
        if let (Ok(pos), Ok(sz)) = (lib_win.outer_position(), lib_win.inner_size()) {
            saved_bounds = Some((
                (pos.x as f64) / scale,
                (pos.y as f64) / scale,
                (sz.width as f64) / scale,
                (sz.height as f64) / scale,
                is_max,
            ));
        }
        let _ = lib_win.hide();
        let _ = lib_win.close();
    }

    let st = state.inner().clone();
    let app_clone = app.clone();

    tauri::async_runtime::spawn_blocking(move || {
        let dl = std::time::Instant::now() + std::time::Duration::from_millis(400);
        while app_clone.get_webview_window("library").is_some() && std::time::Instant::now() < dl {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(120));

        // Completely lock & unmount the real vault (and any partial standby)
        st.teardown_standby_decoy(Some(&app_clone));
        let _ = st.lock_host_only();

        if wants_decoy {
            if let Ok(decoy_mount) = st.open_decoy_theme_via_host(&container_path, &decoy_theme) {
                let opened = open_library_window_with_label(
                    &app_clone,
                    "decoy-live",
                    &decoy_mount,
                    saved_bounds,
                )
                .is_ok();
                st.suppress_destroy_lock.store(false, Ordering::SeqCst);
                if opened {
                    return;
                }
            }
        }

        // Default (`lock_close`) or fallback if decoy wasn't configured: exit completely!
        st.suppress_destroy_lock.store(false, Ordering::SeqCst);
        st.cleanup_unlock_profile();
        app_clone.exit(0);
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
async fn lock_container(app: AppHandle, state: tauri::State<'_, AppState>) -> Result<(), String> {
    let st = state.inner().clone();
    let app_clone = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.lock_all(&app_clone, true);
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
async fn change_password(
    state: tauri::State<'_, AppState>,
    current_password: String,
    new_password: String,
) -> Result<(), String> {
    let cur_pw = Zeroizing::new(current_password);
    let new_pw = Zeroizing::new(new_password);
    if new_pw.is_empty() {
        return Err("new password cannot be empty".into());
    }
    let ipc_arc = {
        let g = state.inner.lock();
        g.host
            .as_ref()
            .map(|hp| hp.ipc.clone())
            .ok_or_else(|| "library is locked".to_string())?
    };
    let req = serde_json::json!({
        "cmd": "change_password",
        "current_password": &*cur_pw,
        "new_password": &*new_pw,
    });
    let mut line_out = Zeroizing::new(req.to_string());
    drop(cur_pw);
    drop(new_pw);
    let resp_line = {
        let mut ipc = ipc_arc.lock();
        writeln!(ipc.stdin, "{}", &*line_out).map_err(|e| e.to_string())?;
        ipc.stdin.flush().map_err(|e| e.to_string())?;
        line_out.clear();

        let mut rl = String::new();
        ipc.stdout
            .read_line(&mut rl)
            .map_err(|e| format!("host read failed: {e}"))?;
        rl
    };
    let resp: serde_json::Value =
        serde_json::from_str(&resp_line).map_err(|e| format!("invalid host reply: {e}"))?;
    if resp.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        Ok(())
    } else {
        Err(resp
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("change_password_failed")
            .to_string())
    }
}

#[tauri::command]
async fn get_session_info(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
) -> Result<SessionInfo, String> {
    let is_standby = state.is_standby_window(&window);
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if is_standby {
            let g = st.inner.lock();
            if let Some(sb) = g.standby.as_ref() {
                let container_name = sb
                    .host
                    .container_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("library.lfb")
                    .to_string();
                let (file_count, similar_count, set_aside_count) = if let Some(ref s) = sb.store {
                    (
                        s.count_items().unwrap_or(0),
                        s.count_open_similar().unwrap_or(0),
                        s.count_set_aside().unwrap_or(0) as i64,
                    )
                } else {
                    (0, 0, 0)
                };
                return SessionInfo {
                    unlocked: true,
                    container_id: sb.host.container_id.clone(),
                    container_name,
                    mount_path: sb.host.mount_path.to_string_lossy().to_string(),
                    file_count,
                    similar_count,
                    set_aside_count,
                    can_manage_decoy: false,
                };
            }
        }
        let mut trigger_retag_mount: Option<PathBuf> = None;
        let info = {
            let mut g = st.inner.lock();
            let Some(hp) = g.host.as_mut() else {
                return SessionInfo {
                    unlocked: false,
                    container_id: String::new(),
                    container_name: String::new(),
                    mount_path: String::new(),
                    file_count: 0,
                    similar_count: 0,
                    set_aside_count: 0,
                    can_manage_decoy: false,
                };
            };
            let can_manage_decoy = !hp.is_decoy;
            let container_id = hp.container_id.clone();
            let container_name = hp
                .container_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("library.lfb")
                .to_string();
            let mount_path = hp.mount_path.clone();
            let live = hp.live_winfsp;
            let ipc_arc = hp.ipc.clone();
            let prev_merged = hp.last_merged_drops;
            drop(g);

            let (file_count, similar_count, set_aside_count) = if live {
                st.with_read_store(|_, s| {
                    Ok((
                        s.count_items().unwrap_or(0),
                        s.count_open_similar().unwrap_or(0),
                        s.count_set_aside().unwrap_or(0) as i64,
                    ))
                })
                .unwrap_or((0, 0, 0))
            } else {
                (0, 0, 0)
            };

            // Check merged_drops OUTSIDE AppState.inner lock and only if the host IPC pipe is idle
            // (never stall get_session_info behind an active import or compaction!).
            if live {
                if let Some(mut ipc) = ipc_arc.try_lock() {
                    if writeln!(ipc.stdin, "{{\"cmd\":\"status\"}}").is_ok()
                        && ipc.stdin.flush().is_ok()
                    {
                        let mut line = String::new();
                        if ipc.stdout.read_line(&mut line).is_ok() {
                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                                if let Some(md) = v
                                    .get("stats")
                                    .and_then(|s| s.get("merged_drops"))
                                    .and_then(|x| x.as_u64())
                                {
                                    if md > prev_merged {
                                        if let Some(hp_m) = st.inner.lock().host.as_mut() {
                                            hp_m.last_merged_drops = md;
                                        }
                                        trigger_retag_mount = Some(mount_path.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }

            SessionInfo {
                unlocked: true,
                container_id,
                container_name,
                mount_path: mount_path.to_string_lossy().to_string(),
                file_count,
                similar_count,
                set_aside_count,
                can_manage_decoy,
            }
        };
        if let Some(m) = trigger_retag_mount {
            let _ = st.jobs.start_or_queue_tag(m);
        }
        info
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn load_prefs(window: tauri::WebviewWindow, state: tauri::State<'_, AppState>) -> Result<Prefs, String> {
    let is_sb = window.label() == "decoy-standby";
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let g = st.inner.lock();
        if is_sb {
            if let Some(sb) = g.standby.as_ref() {
                return sb.prefs.clone();
            }
        }
        g.prefs.clone()
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn save_prefs(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    mut prefs: Prefs,
) -> Result<(), String> {
    prefs.validate();
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let mut g = st.inner.lock();
        if let Some(hp) = &g.host {
            if hp.live_winfsp {
                prefs
                    .save_to_mount(&hp.mount_path)
                    .map_err(|e| e.to_string())?;
            }
        }
        g.prefs = prefs;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())??;
    state.spawn_sync_standby(&app);
    Ok(())
}

// ---- Store Commands (Library, Item, Folders, Similar, Accounts) ----

#[tauri::command]
async fn search_items(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    query: String,
    page: usize,
    page_size: Option<usize>,
) -> Result<SearchResult, String> {
    let is_standby = state.is_standby_window(&window);
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if is_standby {
            let g = st.inner.lock();
            if let Some(sb) = g.standby.as_ref() {
                let s = sb.store.as_ref().ok_or("standby store unavailable")?;
                return s.search(&query, page, page_size).map_err(|e| e.to_string());
            }
        }
        st.with_read_store(|_, s| s.search(&query, page, page_size).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn find_item_rank(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
    query: String,
    item_id: i64,
) -> Result<Option<usize>, String> {
    let is_standby = state.is_standby_window(&window);
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if is_standby {
            let g = st.inner.lock();
            if let Some(sb) = g.standby.as_ref() {
                let s = sb.store.as_ref().ok_or("standby store unavailable")?;
                return s.find_item_rank(&query, item_id).map_err(|e| e.to_string());
            }
        }
        st.with_read_store(|_, s| s.find_item_rank(&query, item_id).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_matching_tags(
    state: tauri::State<'_, AppState>,
    prefix: String,
    limit: Option<usize>,
) -> Result<Vec<store::TagCount>, String> {
    let st = state.inner().clone();
    let lim = limit.unwrap_or(12);
    tauri::async_runtime::spawn_blocking(move || {
        st.with_read_store(|_, s| s.list_matching_tags(&prefix, lim).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_item_detail(state: tauri::State<'_, AppState>, item_id: i64) -> Result<ItemDetail, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_read_store(|_, s| s.get_item_detail(item_id).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_items_summary(
    state: tauri::State<'_, AppState>,
    item_ids: Vec<i64>,
) -> Result<Vec<ItemSummary>, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_read_store(|_, s| s.get_items_summary(&item_ids).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_item_meta(
    state: tauri::State<'_, AppState>,
    item_id: i64,
    rating: Option<String>,
    media: Option<String>,
) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| {
            s.set_item_meta(item_id, rating.as_deref(), media.as_deref())
                .map_err(|e| e.to_string())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn add_manual_tag(
    state: tauri::State<'_, AppState>,
    item_id: i64,
    tag: String,
    category: String,
) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| {
            s.add_manual_tag(item_id, &tag, &category)
                .map_err(|e| e.to_string())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn remove_tag(state: tauri::State<'_, AppState>, item_id: i64, tag_name: String) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.remove_tag(item_id, &tag_name).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_emphasis(
    state: tauri::State<'_, AppState>,
    item_id: i64,
    tag_id: i64,
    level: i64,
) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.set_emphasis(item_id, tag_id, level).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn record_vote(
    state: tauri::State<'_, AppState>,
    item_id: i64,
    view_id: String,
    value: i64,
    query: String,
) -> Result<i64, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| {
            s.record_vote(item_id, &view_id, value, &query)
                .map_err(|e| e.to_string())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn toggle_favourite(state: tauri::State<'_, AppState>, item_id: i64) -> Result<bool, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.toggle_favourite(item_id).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_rotation(state: tauri::State<'_, AppState>, item_id: i64, deg: i64) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.set_rotation(item_id, deg).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn add_bookmark(
    state: tauri::State<'_, AppState>,
    item_id: i64,
    t: f64,
    label: String,
) -> Result<i64, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.add_bookmark(item_id, t, &label, false).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_bookmark(state: tauri::State<'_, AppState>, bookmark_id: i64) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.delete_bookmark(bookmark_id).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_loop(state: tauri::State<'_, AppState>, item_id: i64, a: f64, b: f64) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.set_loop(item_id, a, b).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn clear_loop(state: tauri::State<'_, AppState>, item_id: i64) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.clear_loop(item_id).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_frame_inside_container(
    state: tauri::State<'_, AppState>,
    item_id: i64,
    png_base64: String,
    t: f64,
) -> Result<String, String> {
    let (rel, mount_path) = state.with_store(|mount, _| {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(png_base64.as_bytes())
            .map_err(|e| e.to_string())?;
        let frames_dir = mount.join("saved_frames");
        std::fs::create_dir_all(&frames_dir).map_err(|e| e.to_string())?;
        let safe_t = if t.is_finite() { t.max(0.0) } else { 0.0 };
        let base_name = format!("item_{item_id}_{safe_t:.2}s.png");
        let dst = unique_dest_in(&frames_dir, &base_name);
        std::fs::write(&dst, &bytes).map_err(|e| e.to_string())?;
        let rel = format!(
            "saved_frames/{}",
            dst.file_name().and_then(|s| s.to_str()).unwrap_or(&base_name)
        );
        Ok((rel, mount.to_path_buf()))
    })?;
    let _ = state.jobs.start_or_queue_tag(mount_path);
    Ok(rel)
}

#[tauri::command]
async fn list_folders(state: tauri::State<'_, AppState>) -> Result<Vec<Folder>, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_read_store(|_, s| s.list_folders().map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn create_folder(
    state: tauri::State<'_, AppState>,
    name: String,
    rule: String,
) -> Result<i64, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.create_folder(&name, &rule).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn rename_folder(
    state: tauri::State<'_, AppState>,
    folder_id: i64,
    new_name: String,
) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.rename_folder(folder_id, &new_name).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_folder(state: tauri::State<'_, AppState>, folder_id: i64) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.delete_folder(folder_id).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_folder_rule(
    state: tauri::State<'_, AppState>,
    folder_id: i64,
    rule: String,
) -> Result<usize, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.set_folder_rule(folder_id, &rule).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_item_folder(
    state: tauri::State<'_, AppState>,
    folder_id: i64,
    item_id: i64,
    present: bool,
) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| {
            if present {
                s.add_item_to_folder(folder_id, item_id, "manual")
                    .map_err(|e| e.to_string())
            } else {
                s.remove_item_from_folder(folder_id, item_id)
                    .map_err(|e| e.to_string())
            }
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_open_similar(state: tauri::State<'_, AppState>) -> Result<Vec<SimilarPair>, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.list_open_similar().map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_all_set_aside(state: tauri::State<'_, AppState>) -> Result<Vec<SetAsideEntry>, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.list_all_set_aside().map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn resolve_similar(
    state: tauri::State<'_, AppState>,
    similar_id: i64,
    action: String,
) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|mount, s| {
            s.resolve_similar(similar_id, &action, Some(mount))
                .map_err(|e| e.to_string())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn init_session_tray(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<i64>, String> {
    if state.is_standby_window(&window) {
        return Ok(Vec::new());
    }
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let should_rotate = {
            let mut g = st.inner.lock();
            if !g.tray_rotated {
                g.tray_rotated = true;
                true
            } else {
                false
            }
        };
        st.with_store(|_, s| {
            if should_rotate {
                s.rotate_session_tray().map_err(|e| e.to_string())
            } else {
                s.get_valid_last_session_tray().map_err(|e| e.to_string())
            }
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_session_tray(
    state: tauri::State<'_, AppState>,
    item_ids: Vec<i64>,
) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| {
            s.set_meta_ids("tray_current", &item_ids)
                .map_err(|e| e.to_string())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_item(
    state: tauri::State<'_, AppState>,
    item_id: i64,
) -> Result<String, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
        state.bundles.stop(item_id);
        let bundle_or_manga: Option<(String, String, String, Vec<i64>)> = state
            .with_store(|_, st| {
                let det = st.get_item_detail(item_id).map_err(|e| e.to_string())?;
                if det.item.kind == "bundle" {
                    Ok(Some(("bundle".into(), det.item.path, det.item.sha256, Vec::new())))
                } else if det.item.kind == "manga" {
                    let page_ids = st.get_manga_page_ids(item_id).unwrap_or_default();
                    Ok(Some(("manga".into(), det.item.path, det.item.sha256, page_ids)))
                } else {
                    Ok(None)
                }
            })
            .unwrap_or(None);
        let parent_series_before = state
            .with_store(|_, st| {
                let det = st.get_item_detail(item_id).map_err(|e| e.to_string())?;
                Ok(det.item.series_id)
            })
            .unwrap_or(None);

        if let Some((kind, bpath, bsha, page_ids)) = bundle_or_manga {
            if kind == "bundle" {
                let _ = state.host_delete_prefix(&bpath);
                let save_slug = &bsha[..bsha.len().min(12)];
                let _ = state.host_delete_prefix(&format!(".lockedbooru/saves/{save_slug}"));
                let _ = state.host_delete_prefix(&format!(".lockedbooru/bundle_shots/{bsha}"));
            } else if kind == "manga" {
                let mut any_shared = false;
                let mut deletable_pids: Vec<i64> = Vec::new();
                for pid in page_ids {
                    let other_refs = state
                        .with_store(|_, st| {
                            st.count_other_manga_refs(pid, item_id)
                                .map_err(|e| e.to_string())
                        })
                        .unwrap_or(0);
                    if other_refs > 0 {
                        any_shared = true;
                    } else {
                        deletable_pids.push(pid);
                    }
                }
                if !any_shared && bpath.starts_with("manga/") {
                    let _ = state.host_delete_prefix(&bpath);
                }
                for pid in deletable_pids {
                    let _ = state.with_store(|mount, st| {
                        st.delete_item(pid, Some(mount)).map_err(|e| e.to_string())
                    });
                }
            }
        }
        let deleted = state.with_store(|mount, st| {
            st.delete_item(item_id, Some(mount))
                .map_err(|e| e.to_string())
        })?;
        if let Some(sid) = parent_series_before {
            let _ = state.with_store(|_, st| st.sync_manga_merged_tags(sid).map_err(|e| e.to_string()));
        }
        *state.feed_match_cache.lock() = None;
        Ok(deleted)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn import_bundle_path(
    state: tauri::State<'_, AppState>,
    path: String,
    move_files: bool,
    pre_tags: Option<String>,
) -> Result<i64, String> {
    let mount_path = state.active_mount.read().clone().ok_or("library is locked")?;
    let mount_for_move = mount_path.clone();
    let parsed_pre_tags = parse_pre_tags(pre_tags.as_deref());
    let src = PathBuf::from(&path);
    let src_for_move = src.clone();
    let st_clone = state.inner().clone();
    let imported = tauri::async_runtime::spawn_blocking(move || {
        let copier = |local_src: &Path, vault_prefix: &str| {
            st_clone.host_import_dir(local_src, vault_prefix)
        };
        bundles::import_bundle_with_copier(&mount_path, &src, false, Some(&copier))
    })
    .await
    .map_err(|e| e.to_string())??;

    let runtime_tag = match imported.manifest.runtime.as_str() {
        "html" => "html5",
        "swf" => "flash",
        _ => "windows_app",
    };
    let id = state.with_store(|_, st| {
        let id = st
            .insert_bundle_item(
                &imported.sha256,
                &imported.rel_path,
                "2d",
                "general",
                384,
                384,
                imported.manifest.total_size as i64,
                &[("game", "general"), (runtime_tag, "general")],
            )
            .map_err(|e| e.to_string())?;
        if !parsed_pre_tags.is_empty() {
            let _ = st.add_manual_tags_batch(&[id], &parsed_pre_tags);
        }
        Ok(id)
    })?;
    // Delete original source ONLY after confirming the copied bundle entry exists inside the vault!
    if move_files {
        let entry_dst = mount_for_move.join(imported.rel_path.replace('/', "\\"));
        if entry_dst.is_file() {
            if src_for_move.is_dir() {
                let _ = std::fs::remove_dir_all(&src_for_move);
            } else {
                let _ = lb_add_lib::plain_delete_file(&src_for_move);
            }
        }
    }
    *state.feed_match_cache.lock() = None;
    Ok(id)
}

#[tauri::command]
async fn import_bundle_dialog(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    folder: bool,
    move_files: bool,
    pre_tags: Option<String>,
) -> Result<Option<i64>, String> {
    use tauri_plugin_dialog::DialogExt;
    let picked: Option<PathBuf> = if folder {
        app.dialog()
            .file()
            .blocking_pick_folder()
            .and_then(|f| f.into_path().ok())
    } else {
        app.dialog()
            .file()
            .add_filter("Playable Games / Apps", &["swf", "html", "htm", "exe"])
            .blocking_pick_file()
            .and_then(|f| f.into_path().ok())
    };
    let Some(src) = picked else {
        return Ok(None);
    };
    let id = import_bundle_path(state, src.to_string_lossy().to_string(), move_files, pre_tags).await?;
    Ok(Some(id))
}

#[tauri::command]
async fn get_bundle_info(
    state: tauri::State<'_, AppState>,
    item_id: i64,
) -> Result<BundleInfo, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (mount_root, sha256, bundle_rel, manifest) = st.with_store(|mount, s| {
            let det = s.get_item_detail(item_id).map_err(|e| e.to_string())?;
            if det.item.kind != "bundle" {
                return Err("item is not a bundle".into());
            }
            let mf = bundles::read_manifest(mount, &det.item.path)?;
            Ok((mount.to_path_buf(), det.item.sha256, det.item.path, mf))
        })?;
        let entry_rel_url = format!("{}/{}", bundle_rel.trim_end_matches('/'), manifest.entry.trim_start_matches('/'));
        let screenshots = bundles::list_bundle_screenshots(&mount_root, &sha256);
        let has_cover = bundles::has_raster_cover(&mount_root, &sha256);
        Ok(BundleInfo {
            item_id,
            title: manifest.title,
            runtime: manifest.runtime,
            entry: manifest.entry,
            entries: manifest.entries,
            file_count: manifest.file_count,
            total_size: manifest.total_size,
            running: st.bundles.is_running(item_id),
            has_cover,
            entry_rel_url,
            screenshots,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Debug, Clone, Deserialize)]
struct BundleCropRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    vw: f64,
    vh: f64,
}

#[tauri::command]
async fn capture_bundle_screenshot(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    item_id: i64,
    crop_rect: Option<BundleCropRect>,
    set_as_cover_if_missing: Option<bool>,
) -> Result<BundleScreenshotInfo, String> {
    let (mount, sha256) = state.with_store(|mount, st| {
        let det = st.get_item_detail(item_id).map_err(|e| e.to_string())?;
        if det.item.kind != "bundle" {
            return Err("item is not a bundle".into());
        }
        Ok((mount.to_path_buf(), det.item.sha256))
    })?;
    let auto_cover = set_as_cover_if_missing.unwrap_or(false);

    if let Some(cr) = crop_rect {
        #[cfg(windows)]
        {
            let win = app
                .get_webview_window("library")
                .or_else(|| app.get_webview_window("decoy-standby"))
                .or_else(|| app.get_webview_window("decoy-live"))
                .ok_or_else(|| "Library window not found.".to_string())?;
            let hwnd_raw = win
                .hwnd()
                .map_err(|e| format!("Failed to get window handle: {e}"))?
                .0 as usize;
            let crop = Some((cr.x, cr.y, cr.w, cr.h, cr.vw, cr.vh));
            return tauri::async_runtime::spawn_blocking(move || {
                let hwnd = hwnd_raw as windows_sys::Win32::Foundation::HWND;
                let shot = bundles::capture_window_crop_to_screenshot(hwnd, &mount, &sha256, crop)?;
                if auto_cover && !bundles::has_raster_cover(&mount, &sha256) {
                    let _ = bundles::set_bundle_cover_from_screenshot(&mount, &sha256, &shot.filename);
                }
                Ok(shot)
            })
            .await
            .map_err(|e| e.to_string())?;
        }
        #[cfg(not(windows))]
        {
            let _ = (app, cr, mount, sha256, auto_cover);
            return Err("Window capture is only supported on Windows.".into());
        }
    }

    let runner = Arc::clone(&state.bundles);
    tauri::async_runtime::spawn_blocking(move || {
        let shot = runner.capture_running_exe(item_id)?;
        if auto_cover && !bundles::has_raster_cover(&mount, &sha256) {
            let _ = bundles::set_bundle_cover_from_screenshot(&mount, &sha256, &shot.filename);
        }
        Ok(shot)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_thumb_cache(
    state: tauri::State<'_, AppState>,
    sha256: String,
    jpeg_base64: String,
) -> Result<bool, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<bool, String> {
        let sha = sha256.trim().to_ascii_lowercase();
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid sha256".into());
        }
        let raw_b64 = jpeg_base64
            .trim()
            .strip_prefix("data:image/jpeg;base64,")
            .unwrap_or(jpeg_base64.trim());
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(raw_b64)
            .map_err(|e| format!("invalid base64 jpeg: {e}"))?;
        if bytes.len() < 32 || bytes.len() > 256 * 1024 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
            return Err("invalid JPEG thumbnail".into());
        }
        // Read active mount directly without acquiring SQLite store_lock so UI queries never contend.
        let mount = {
            let g = state.inner.lock();
            g.host
                .as_ref()
                .map(|h| h.mount_path.clone())
                .ok_or_else(|| "library is locked".to_string())?
        };
        let thumbs_dir = mount.join(".imagetagger").join("thumbs");
        std::fs::create_dir_all(&thumbs_dir).map_err(|e| e.to_string())?;
        for ext in ["jpg", "png", "webp", "svg"] {
            if thumbs_dir.join(format!("{sha}.{ext}")).is_file() {
                return Ok(false);
            }
        }
        let dst = thumbs_dir.join(format!("{sha}.jpg"));
        let tmp = thumbs_dir.join(format!(".{sha}.tmp.jpg"));
        if std::fs::write(&tmp, &bytes).is_ok() && std::fs::rename(&tmp, &dst).is_ok() {
            return Ok(true);
        }
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(&dst, &bytes).map_err(|e| e.to_string())?;
        Ok(true)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_bundle_screenshot_png_b64(
    state: tauri::State<'_, AppState>,
    item_id: i64,
    png_base64: String,
    set_as_cover_if_missing: Option<bool>,
    only_if_missing_cover: Option<bool>,
) -> Result<Option<BundleScreenshotInfo>, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<Option<BundleScreenshotInfo>, String> {
        let raw_b64 = png_base64
            .trim()
            .strip_prefix("data:image/png;base64,")
            .unwrap_or(png_base64.trim());
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(raw_b64)
            .map_err(|e| format!("invalid base64 png: {e}"))?;
        if bytes.len() < 32 || bytes.len() > 24 * 1024 * 1024 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
            return Err("invalid PNG data".into());
        }
        let auto_cover = set_as_cover_if_missing.unwrap_or(false);
        let skip_if_covered = only_if_missing_cover.unwrap_or(false);
        state.with_store(|mount, st| {
            let det = st.get_item_detail(item_id).map_err(|e| e.to_string())?;
            if det.item.kind != "bundle" {
                return Err("item is not a bundle".into());
            }
            let already_covered = bundles::has_raster_cover(mount, &det.item.sha256);
            if skip_if_covered && already_covered {
                return Ok(None);
            }
            let shot = bundles::save_bundle_screenshot_png(mount, &det.item.sha256, &bytes)?;
            if auto_cover && !already_covered {
                bundles::set_bundle_cover_png(mount, &det.item.sha256, &bytes)?;
            }
            Ok(Some(shot))
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_swfs_needing_cover(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<SwfAutoCoverJob>, String> {
    let st_arc = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st_arc.with_store(|mount, st| {
            let mut stmt = st
                .conn()
                .prepare("SELECT id, sha256, path FROM items WHERE kind = 'bundle' ORDER BY id DESC LIMIT 100")
                .map_err(|e| e.to_string())?;
            let rows: Vec<(i64, String, String)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| e.to_string())?
                .filter_map(|r| r.ok())
                .collect();
            let mut out = Vec::new();
            for (item_id, sha256, bundle_rel) in rows {
                if bundles::has_raster_cover(mount, &sha256) {
                    continue;
                }
                if let Ok(mf) = bundles::read_manifest(mount, &bundle_rel) {
                    if mf.runtime == "swf" && !mf.entry.is_empty() {
                        let entry_rel_url = format!(
                            "{}/{}",
                            bundle_rel.trim_end_matches('/'),
                            mf.entry.trim_start_matches('/')
                        );
                        out.push(SwfAutoCoverJob {
                            item_id,
                            sha256,
                            title: mf.title,
                            entry_rel_url,
                        });
                    }
                }
            }
            Ok(out)
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_bundle_screenshot(
    state: tauri::State<'_, AppState>,
    item_id: i64,
    filename: String,
) -> Result<(), String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        state.with_store(|mount, st| {
            let det = st.get_item_detail(item_id).map_err(|e| e.to_string())?;
            bundles::delete_bundle_screenshot(mount, &det.item.sha256, &filename)
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_bundle_cover_from_screenshot(
    state: tauri::State<'_, AppState>,
    item_id: i64,
    filename: String,
) -> Result<(), String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        state.with_store(|mount, st| {
            let det = st.get_item_detail(item_id).map_err(|e| e.to_string())?;
            bundles::set_bundle_cover_from_screenshot(mount, &det.item.sha256, &filename)
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn set_bundle_embed_active(
    state: tauri::State<'_, AppState>,
    item_id: Option<i64>,
) -> Result<(), String> {
    state.bundles.set_embedded_active(item_id);
    Ok(())
}

#[tauri::command]
async fn launch_bundle(
    state: tauri::State<'_, AppState>,
    item_id: i64,
) -> Result<(), String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (mount, bundle_rel, sha256) = state.with_read_store(|mount, st| {
            let det = st.get_item_detail(item_id).map_err(|e| e.to_string())?;
            if det.item.kind != "bundle" {
                return Err("item is not a bundle".into());
            }
            Ok((mount.to_path_buf(), det.item.path, det.item.sha256))
        })?;
        state.bundles.launch(item_id, &mount, &bundle_rel, &sha256)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn stop_bundle(
    state: tauri::State<'_, AppState>,
    item_id: i64,
) -> Result<bool, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || Ok(state.bundles.stop(item_id)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn open_bundle_folder(
    state: tauri::State<'_, AppState>,
    item_id: i64,
) -> Result<(), String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        state.with_read_store(|mount, st| {
            let det = st.get_item_detail(item_id).map_err(|e| e.to_string())?;
            bundles::open_bundle_in_explorer(mount, &det.item.path)
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_bundle_entry(
    state: tauri::State<'_, AppState>,
    item_id: i64,
    entry: String,
) -> Result<BundleInfo, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|mount, s| {
            let det = s.get_item_detail(item_id).map_err(|e| e.to_string())?;
            let mut mf = bundles::read_manifest(mount, &det.item.path)?;
            let low = entry.to_ascii_lowercase();
            mf.runtime = if low.ends_with(".html") || low.ends_with(".htm") {
                "html".into()
            } else if low.ends_with(".swf") {
                "swf".into()
            } else {
                "exe".into()
            };
            mf.entry = entry;
            bundles::write_manifest(mount, &det.item.path, &mf)
        })
    })
    .await
    .map_err(|e| e.to_string())??;
    get_bundle_info(state, item_id).await
}

#[tauri::command]
async fn set_bundle_cover_dialog(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    item_id: i64,
) -> Result<bool, String> {
    use tauri_plugin_dialog::DialogExt;
    let picked = app
        .dialog()
        .file()
        .add_filter("Cover Image", &["png", "jpg", "jpeg", "webp", "svg"])
        .blocking_pick_file()
        .and_then(|f| f.into_path().ok());
    let Some(img_path) = picked else {
        return Ok(false);
    };
    state.with_store(|mount, st| {
        let det = st.get_item_detail(item_id).map_err(|e| e.to_string())?;
        bundles::set_bundle_cover_from_file(mount, &det.item.sha256, &img_path)
    })?;
    Ok(true)
}

#[tauri::command]
async fn restore_set_aside(
    state: tauri::State<'_, AppState>,
    set_aside_id: i64,
) -> Result<String, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
        let (restored, mount_opt) = state.with_store(|mount, st| {
            let rel = st
                .restore_set_aside(set_aside_id, Some(mount))
                .map_err(|e| e.to_string())?;
            Ok((rel, mount.to_path_buf()))
        })?;
        let _ = state.jobs.start_or_queue_tag(mount_opt);
        Ok(restored)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---- Jobs, Stall, Start Over, Python Env ----

#[derive(Serialize)]
pub struct UntaggedStats {
    pub total_indexed: usize,
    pub untagged_indexed: usize,
    pub unindexed_files: usize,
    pub total_untagged: usize,
}

#[tauri::command]
async fn get_untagged_stats(state: tauri::State<'_, AppState>) -> Result<UntaggedStats, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<UntaggedStats, String> {
        let (mount, indexed_paths, unreadable_paths, total_indexed, untagged_indexed) =
            st.with_read_store(|mount, store| {
                let mut paths = std::collections::HashSet::<String>::new();
                let mut total_idx = 0usize;
                let mut untagged_idx = 0usize;
                let mut stmt = store
                    .conn()
                    .prepare(
                        "SELECT i.path,
                                (EXISTS(SELECT 1 FROM item_tags it WHERE it.item_id = i.id AND it.source != 'manual')
                                 OR EXISTS(SELECT 1 FROM emb e WHERE e.item_id = i.id)
                                 OR EXISTS(SELECT 1 FROM unreadable u WHERE LOWER(u.path) = LOWER(i.path)))
                         FROM items i WHERE i.kind IN ('image', 'video')",
                    )
                    .map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                    .map_err(|e| e.to_string())?;
                for r in rows.flatten() {
                    paths.insert(r.0.to_lowercase());
                    total_idx += 1;
                    if r.1 == 0 {
                        untagged_idx += 1;
                    }
                }
                let mut unr = std::collections::HashSet::<String>::new();
                if let Ok(mut ustmt) = store.conn().prepare("SELECT path FROM unreadable") {
                    if let Ok(urows) = ustmt.query_map([], |r| r.get::<_, String>(0)) {
                        for p in urows.flatten() {
                            unr.insert(p.to_lowercase());
                        }
                    }
                }
                Ok((mount.to_path_buf(), paths, unr, total_idx, untagged_idx))
            })?;

        // Skip walking the full WinFsp mount tree while a tagging job OR bulk import is actively running
        // (avoids fighting background I/O; v0.4.2+ indexes imported files directly into `items`).
        let mut unindexed_files = 0usize;
        if !st.jobs.is_running() && !st.import_active.load(Ordering::Relaxed) {
            const MEDIA_EXTS: &[&str] = &[
                "jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "avif", "jfif",
                "mp4", "webm", "mkv", "mov", "avi", "m4v", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts",
                "3gp", "ogv",
            ];
            let mut stack = vec![(mount.clone(), String::new())];
            while let Some((dir, prefix)) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for ent in rd.flatten() {
                    let name = ent.file_name().to_string_lossy().to_string();
                    if prefix.is_empty()
                        && (name.starts_with('.')
                            || name.eq_ignore_ascii_case("bundles")
                            || name.eq_ignore_ascii_case(".imagetagger")
                            || name.eq_ignore_ascii_case(".lockedbooru"))
                    {
                        continue;
                    }
                    let Ok(ft) = ent.file_type() else {
                        continue;
                    };
                    let rel = if prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{prefix}/{name}")
                    };
                    if ft.is_dir() {
                        stack.push((ent.path(), rel));
                    } else if ft.is_file() {
                        let ext = Path::new(&name)
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|s| s.to_ascii_lowercase())
                            .unwrap_or_default();
                        let rel_low = rel.to_lowercase();
                        if MEDIA_EXTS.contains(&ext.as_str())
                            && !indexed_paths.contains(&rel_low)
                            && !unreadable_paths.contains(&rel_low)
                        {
                            unindexed_files += 1;
                        }
                    }
                }
            }
        }

        Ok(UntaggedStats {
            total_indexed,
            untagged_indexed,
            unindexed_files,
            total_untagged: untagged_indexed + unindexed_files,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn get_job_status(state: tauri::State<'_, AppState>) -> JobSnapshot {
    state.jobs.snapshot()
}

#[tauri::command]
async fn clear_item_tags(
    state: tauri::State<'_, AppState>,
    item_id: i64,
) -> Result<usize, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let n = st.with_store(|_, s| s.clear_item_tags(item_id).map_err(|e| e.to_string()))?;
        *st.feed_match_cache.lock() = None;
        Ok(n)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn clear_item_chapters(
    state: tauri::State<'_, AppState>,
    item_id: i64,
) -> Result<usize, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.clear_item_chapters(item_id).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn start_item_job(
    state: tauri::State<'_, AppState>,
    kind: String,
    item_id: i64,
) -> Result<(), String> {
    if !matches!(kind.as_str(), "tag" | "chapter") {
        return Err(format!("unsupported item job kind: {kind}"));
    }
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mount = st
            .active_mount
            .read()
            .clone()
            .ok_or_else(|| "library is locked".to_string())?;
        let payload = serde_json::json!({ "item_id": item_id });
        st.jobs.start_job(mount, &kind, Some(payload), true, None)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn start_job(state: tauri::State<'_, AppState>, kind: String) -> Result<(), String> {
    if !matches!(kind.as_str(), "tag" | "chapter" | "dupes") {
        return Err(format!("unsupported job kind: {kind}"));
    }
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mount = st
            .active_mount
            .read()
            .clone()
            .ok_or_else(|| "library is locked".to_string())?;
        st.jobs.start_job(mount, &kind, None, true, None)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn stop_job(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || st.jobs.request_stop())
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn start_over(state: tauri::State<'_, AppState>) -> Result<(), String> {
    // 1. Stop jobs & warm worker, stop feeds, flush prefs
    let _ = state.jobs.request_stop();
    let dl = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while state.jobs.is_running() && std::time::Instant::now() < dl {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    state.jobs.shutdown_warm_worker();
    state.feed_mgr.lock();
    let mount = {
        let mut g = state.inner.lock();
        let m = g
            .host
            .as_ref()
            .map(|h| h.mount_path.clone())
            .ok_or_else(|| "library is locked".to_string())?;
        let _ = g.prefs.save_to_mount(&m);
        m
    };

    // 2. Restore set-aside files back before wiping store
    {
        state.read_store_lock.lock().take();
        state.store_lock.lock().take();

        let st = Store::open(index_db_path(&mount)).map_err(|e| e.to_string())?;
        let ids: Vec<i64> = st
            .conn()
            .prepare("SELECT id FROM set_aside")
            .and_then(|mut s| {
                s.query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()
            })
            .unwrap_or_default();
        for id in ids {
            let _ = st.restore_set_aside(id, Some(&mount));
        }
        st.clear_for_start_over().map_err(|e| e.to_string())?;
    }

    // 3. Clear thumbs, previews, and prompt caches
    let it_dir = mount.join(".imagetagger");
    let _ = std::fs::remove_dir_all(it_dir.join("thumbs"));
    let _ = std::fs::remove_dir_all(it_dir.join("previews"));
    let _ = std::fs::remove_file(it_dir.join("prompt_cache.npz"));
    if let Ok(rd) = std::fs::read_dir(&it_dir) {
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            if name.starts_with("siglip_text_") && name.ends_with(".npz") {
                let _ = std::fs::remove_file(ent.path());
            }
        }
    }

    // 4. Start a fresh normal tag job
    state.jobs.start_job(mount, "tag", None, true, None)
}

#[tauri::command]
async fn get_stall_status(state: tauri::State<'_, AppState>) -> Result<StallSample, String> {
    let snap = state.jobs.snapshot();
    let feed_busy = state.feed_mgr.is_busy();
    if !snap.running && !feed_busy {
        return Ok(StallSample::default());
    }
    tauri::async_runtime::spawn_blocking(move || {
        stall::sample_stall(
            snap.running,
            &snap.stage,
            &snap.wait_cause,
            snap.wait_s,
            feed_busy,
        )
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_python_env() -> PythonEnvCheck {
    tauri::async_runtime::spawn_blocking(tagjob::check_python_env)
        .await
        .unwrap_or_else(|e| PythonEnvCheck {
            ok: false,
            python_path: String::new(),
            python_version: String::new(),
            lbtagger_import: false,
            torch_installed: false,
            cuda_available: false,
            gpu_name: String::new(),
            error: e.to_string(),
        })
}

// ---- Browse Feeds & Site Accounts ----

#[tauri::command]
async fn list_feeds(state: tauri::State<'_, AppState>) -> Result<Vec<FeedRecord>, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.list_feeds().map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn upsert_feed(
    state: tauri::State<'_, AppState>,
    id: Option<i64>,
    name: String,
    sfw: bool,
    sources: Vec<String>,
    query: String,
) -> Result<i64, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| {
            s.upsert_feed(id, &name, sfw, &sources, &query)
                .map_err(|e| e.to_string())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn reorder_feeds(state: tauri::State<'_, AppState>, ordered_ids: Vec<i64>) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.reorder_feeds(&ordered_ids).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_feed(state: tauri::State<'_, AppState>, feed_id: i64) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.delete_feed(feed_id).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn list_feed_sites(state: tauri::State<'_, AppState>, filter: String) -> Vec<SiteInfoDto> {
    state.feed_mgr.list_sites(&filter)
}

#[tauri::command]
async fn set_feeds_network(state: tauri::State<'_, AppState>, enabled: bool) -> Result<(), String> {
    state.feed_mgr.set_network_enabled(enabled);
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut g = st.inner.lock();
        g.prefs.feeds_network = enabled;
        let mnt = g
            .host
            .as_ref()
            .filter(|h| h.live_winfsp)
            .map(|h| h.mount_path.clone());
        if let Some(m) = mnt {
            let _ = g.prefs.save_to_mount(&m);
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
async fn list_site_accounts(state: tauri::State<'_, AppState>) -> Result<Vec<SiteAccount>, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.list_site_accounts().map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn upsert_site_account(
    state: tauri::State<'_, AppState>,
    site: String,
    user: String,
    key: String,
) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let acs = st.with_store(|_, s| {
            s.upsert_site_account(&site, &user, &key)
                .map_err(|e| e.to_string())?;
            s.list_site_accounts().map_err(|e| e.to_string())
        })?;
        st.feed_mgr.sync_accounts(&acs);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_site_account(state: tauri::State<'_, AppState>, site: String) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let acs = st.with_store(|_, s| {
            s.delete_site_account(&site).map_err(|e| e.to_string())?;
            s.list_site_accounts().map_err(|e| e.to_string())
        })?;
        st.feed_mgr.sync_accounts(&acs);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn preview_browse_query(
    state: tauri::State<'_, AppState>,
    sources: Vec<String>,
    query: String,
    sfw: bool,
) -> Vec<crate::feeds::SiteQueryPreviewDto> {
    state.feed_mgr.preview_query(&sources, &query, sfw)
}

#[tauri::command]
async fn fetch_feed_page(
    state: tauri::State<'_, AppState>,
    feed_id: i64,
    page: u32,
) -> Result<Vec<UiFeedPost>, String> {
    // 1. Read only the feed definition under the lock, then release immediately!
    let feed = state.with_store(|_, st| {
        let feeds = st.list_feeds().map_err(|e| e.to_string())?;
        feeds
            .into_iter()
            .find(|f| f.id == feed_id)
            .ok_or_else(|| "feed not found".to_string())
    })?;

    // 2. Run parallel network JSON fetch completely lock-free off the async executor
    let feed_mgr = state.feed_mgr.clone();
    let mut posts = tauri::async_runtime::spawn_blocking(move || {
        feed_mgr.fetch_feed_page(None, &feed.sources, &feed.query, page, feed.sfw)
    })
    .await
    .map_err(|e| e.to_string())??;

    // 3. Reuse cached Arc<FeedMatchIndex> when library fingerprint is unchanged (~0.5ms vs rebuilding on every page!)
    let match_idx_opt: Option<Arc<store::FeedMatchIndex>> = state
        .with_store(|_, st| {
            let fp = st.library_fingerprint().map_err(|e| e.to_string())?;
            if let Some((cached_fp, ref cached_idx)) = *state.feed_match_cache.lock() {
                if cached_fp == fp {
                    return Ok(Arc::clone(cached_idx));
                }
            }
            let built = Arc::new(st.build_feed_match_index().map_err(|e| e.to_string())?);
            *state.feed_match_cache.lock() = Some((fp, Arc::clone(&built)));
            Ok(built)
        })
        .ok();
    if let Some(match_idx) = match_idx_opt {
        for p in &mut posts {
            let mut pairs: Vec<(String, String)> = p
                .sources
                .iter()
                .map(|s| (s.site_id.clone(), s.post_id.clone()))
                .collect();
            if pairs.is_empty() {
                pairs.push((p.site.clone(), p.post_id.clone()));
            }
            let mut strong: Vec<String> = Vec::new();
            strong.extend(p.tags.artist.iter().cloned());
            strong.extend(p.tags.character.iter().cloned());
            strong.extend(p.tags.copyright.iter().cloned());
            let m = match_idx.match_post(
                p.md5.as_deref(),
                p.sha512.as_deref(),
                &pairs,
                p.width,
                p.height,
                p.file_size,
                &p.file_ext,
                &p.tags.general,
                &strong,
            );
            p.in_library = matches!(m.as_ref().map(|x| x.status.as_str()), Some("exact"));
            p.library_match = m;
        }
    }

    Ok(posts)
}

#[tauri::command]
async fn fetch_feed_manga_detail(
    state: tauri::State<'_, AppState>,
    site: String,
    post_id: String,
    chapter_id: Option<String>,
) -> Result<feeds::UiFeedMangaDetail, String> {
    let feed_mgr = state.feed_mgr.clone();
    tauri::async_runtime::spawn_blocking(move || {
        feed_mgr.fetch_manga_detail(&site, &post_id, chapter_id.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_feed_manga_to_vault(
    state: tauri::State<'_, AppState>,
    post: UiFeedPost,
    chapter_id: Option<String>,
    chapter_label: Option<String>,
) -> Result<i64, String> {
    let (mount_path, expected_cid, auto_tag) = {
        let g = state.inner.lock();
        let hp = g.host.as_ref().ok_or("library is locked")?;
        if !hp.live_winfsp {
            return Err("live_mount_unavailable".into());
        }
        (
            hp.mount_path.clone(),
            hp.container_id.clone(),
            g.prefs.auto_tag_on_unlock,
        )
    };

    let feed_mgr = state.feed_mgr.clone();
    let st = state.inner().clone();
    let mount_for_job = mount_path.clone();
    let series_id = tauri::async_runtime::spawn_blocking(move || -> Result<i64, String> {
        let (info, pages) =
            feed_mgr.download_manga_pages(&post.site, &post.post_id, chapter_id.as_deref())?;

        // Verify the same vault is still unlocked (prevents cross-vault contamination on panic switch!)
        {
            let g = st.inner.lock();
            match g.host.as_ref() {
                Some(hp) if hp.container_id == expected_cid && !hp.is_decoy => {}
                _ => return Err("Vault changed or locked while downloading manga.".into()),
            }
        }

        let raw_title = post
            .title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!info.title.trim().is_empty()).then_some(info.title.as_str()))
            .unwrap_or(&post.post_id);
        let full_title = match chapter_label.as_deref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            Some(ch) => format!("{raw_title} — {ch}"),
            None => raw_title.to_string(),
        };

        // Stage inside the WinFsp RAM-only `.lockedbooru/tmp` subtree so zero plaintext touches real NTFS!
        let mut rnd = [0u8; 6];
        OsRng.fill_bytes(&mut rnd);
        let stage_dir = mount_path
            .join(".lockedbooru")
            .join("tmp")
            .join(format!("fmg_{}", hex::encode(rnd)));
        std::fs::create_dir_all(&stage_dir)
            .map_err(|e| format!("temp staging failed: {e}"))?;
        struct CleanDir(PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _clean = CleanDir(stage_dir.clone());
        let slug = format!("{}-{}", manga::sanitize_slug(&full_title), hex::encode(&rnd[..4]));
        let series_rel_dir = format!("manga/{slug}");

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);

        let mut pairs: Vec<(String, String)> = Vec::with_capacity(pages.len());
        let mut page_meta: Vec<(String, String, i64, i64, i64, f64, String)> =
            Vec::with_capacity(pages.len());
        let chap_name = chapter_label.unwrap_or_default();

        for (seq, (_orig_idx, ext, bytes)) in pages.into_iter().enumerate() {
            let local_file = stage_dir.join(format!("{:04}.{ext}", seq + 1));
            std::fs::write(&local_file, &bytes).map_err(|e| e.to_string())?;
            let (w, h) = manga::probe_image_dims(&local_file);
            let sha = lb_add_lib::sha256_hex(&bytes);
            let vault_rel = format!("{series_rel_dir}/{:04}.{ext}", seq + 1);
            pairs.push((local_file.to_string_lossy().to_string(), vault_rel.clone()));
            page_meta.push((sha, vault_rel, w, h, bytes.len() as i64, now, chap_name.clone()));
        }

        if pairs.is_empty() {
            return Err("No readable pages downloaded.".into());
        }
        for chunk in pairs.chunks(200) {
            st.host_import_files(chunk)?;
        }

        let mut series_sha_bytes = [0u8; 32];
        OsRng.fill_bytes(&mut series_sha_bytes);
        let series_sha = format!("manga_{}", hex::encode(&series_sha_bytes[..28]));

        let sid = st.with_store(|_, store| {
            store
                .conn()
                .execute_batch("SAVEPOINT lb_save_feed_manga;")
                .map_err(|e| e.to_string())?;
            let tx_res: Result<i64, String> = (|| {
                let mut linked: Vec<(i64, String)> = Vec::with_capacity(page_meta.len());
                for (sha, rel, w, h, sz, mt, ch) in &page_meta {
                    let pid = store
                        .insert_manga_page_item(sha, rel, *w, *h, *sz, *mt)
                        .map_err(|e| e.to_string())?;
                    linked.push((pid, ch.clone()));
                }
                let sid = store
                    .create_manga_series(&full_title, &series_rel_dir, &series_sha, &linked, "rtl")
                    .map_err(|e| e.to_string())?;
                let norm_rating = match post.rating.as_str() {
                    "g" => "general",
                    "s" => "sensitive",
                    "q" => "questionable",
                    _ => "explicit",
                };
                let _ = store.set_item_meta(sid, Some(norm_rating), Some("2d"));
                let _ = store.conn().execute(
                    "INSERT OR IGNORE INTO site_posts (sha256, site, post, rating, at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![&series_sha, &post.site, &post.post_id, norm_rating, now as i64],
                );
                for t in &post.tags.general {
                    let _ = store.add_manual_tag(sid, t, "general");
                }
                for t in &post.tags.character {
                    let _ = store.add_manual_tag(sid, t, "character");
                }
                for t in &post.tags.copyright {
                    let _ = store.add_manual_tag(sid, t, "copyright");
                }
                for t in &post.tags.artist {
                    let _ = store.add_manual_tag(sid, t, "artist");
                }
                Ok(sid)
            })();
            match tx_res {
                Ok(id) => {
                    let _ = store.conn().execute_batch("RELEASE SAVEPOINT lb_save_feed_manga;");
                    Ok(id)
                }
                Err(e) => {
                    let _ = store.conn().execute_batch(
                        "ROLLBACK TO SAVEPOINT lb_save_feed_manga; RELEASE SAVEPOINT lb_save_feed_manga;",
                    );
                    Err(e)
                }
            }
        })?;

        *st.feed_match_cache.lock() = None;
        Ok(sid)
    })
    .await
    .map_err(|e| e.to_string())??;

    if auto_tag {
        let _ = state.jobs.start_or_queue_tag(mount_for_job);
    }
    Ok(series_id)
}

#[tauri::command]
async fn add_feed_post(state: tauri::State<'_, AppState>, post: UiFeedPost) -> Result<(), String> {
    let mount = state
        .active_mount
        .read()
        .clone()
        .ok_or_else(|| "library is locked".to_string())?;
    let feed_mgr = state.feed_mgr.clone();
    let post_for_dl = post.clone();
    let bytes = tauri::async_runtime::spawn_blocking(move || {
        feed_mgr.download_post_original(&post_for_dl)
    })
    .await
    .map_err(|e| e.to_string())??;
    let sha256 = lb_add_lib::sha256_hex(&bytes);

    // Check exact SHA-256 duplicate before writing
    let already_exists = state
        .with_store(|_, st| st.has_sha256(&sha256).map_err(|e| e.to_string()))
        .unwrap_or(false);
    if already_exists {
        return Ok(());
    }

    let safe_site = sanitize_path_token(&post.site, "booru", 48);
    let safe_post_id = sanitize_path_token(&post.post_id, "post", 64);
    let safe_ext = sanitize_path_token(&post.file_ext, "bin", 16).to_ascii_lowercase();
    let dir = mount.join("boorus").join(&safe_site);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dst = unique_dest_in(&dir, &format!("{safe_site}-{safe_post_id}.{safe_ext}"));
    std::fs::write(&dst, &bytes).map_err(|e| e.to_string())?;

    // Write `.lockedbooru/given/<sha256>.json` sidecar so pipeline.py attaches exact booru tags & site_posts
    let given_dir = mount.join(".lockedbooru").join("given");
    std::fs::create_dir_all(&given_dir).map_err(|e| e.to_string())?;
    let given = serde_json::json!({
        "site": post.site,
        "post": post.post_id,
        "rating": post.rating,
        "tags": {
            "general": post.tags.general,
            "character": post.tags.character,
            "copyright": post.tags.copyright,
            "artist": post.tags.artist,
        }
    });
    let given_path = given_dir.join(format!("{sha256}.json"));
    let _ = std::fs::write(&given_path, serde_json::to_vec(&given).unwrap_or_default());

    // Start immediately or queue onto the active warm worker (never fails with BUSY_MESSAGE!)
    state.jobs.start_or_queue_tag(mount)
}

// ---- Background Browse Search Auto-Ingest ----

#[tauri::command]
fn get_feed_ingest_status(state: tauri::State<'_, AppState>) -> ingest::IngestProgress {
    state.ingest.snapshot()
}

#[tauri::command]
fn cancel_feed_ingest(state: tauri::State<'_, AppState>) -> Result<(), String> {
    state.ingest.request_cancel();
    Ok(())
}

#[tauri::command]
async fn start_feed_ingest(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    req: ingest::IngestRequest,
) -> Result<(), String> {
    if state.ingest.is_running() {
        return Err("An auto-ingest task is already running. Stop it first or wait for it to finish.".into());
    }
    let mount = state
        .active_mount
        .read()
        .clone()
        .ok_or_else(|| "library is locked".to_string())?;
    let sources: Vec<String> = req
        .sources
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if sources.is_empty() {
        return Err("Select at least one site to ingest from.".into());
    }
    let query = req.query.trim().to_string();
    let max_posts = req.max_posts.clamp(1, 2000);
    let sfw = req.sfw;
    let skip_existing = req.skip_existing;
    let auto_tag = req.auto_tag;
    let folder_id = req.folder_id;

    // Ensure network browsing is enabled for this session
    state.feed_mgr.set_network_enabled(true);
    {
        let mut g = state.inner.lock();
        g.prefs.feeds_network = true;
    }

    state.ingest.cancel.store(false, Ordering::SeqCst);
    let init_prog = ingest::IngestProgress {
        running: true,
        done: 0,
        saved: 0,
        skipped: 0,
        failed: 0,
        max_posts,
        page: 1,
        current_site: sources[0].clone(),
        query: query.clone(),
        message: format!("Searching {}…", sources.join(", ")),
        cancelled: false,
        finished: false,
    };
    *state.ingest.status.lock() = init_prog.clone();
    let _ = app.emit("feed-ingest-progress", &init_prog);

    let st = state.inner().clone();
    let app_h = app.clone();
    std::thread::Builder::new()
        .name("lb-feed-ingest".into())
        .spawn(move || {
            let emit_snap = |p: &ingest::IngestProgress| {
                *st.ingest.status.lock() = p.clone();
                let _ = app_h.emit("feed-ingest-progress", p);
            };

            let mut prog = init_prog;
            let mut seen_posts: std::collections::HashSet<(String, String)> =
                std::collections::HashSet::new();

            // Build fast dedup index once up front (checks MD5, SHA-512, and site_posts BEFORE downloading!)
            let match_idx: Option<Arc<store::FeedMatchIndex>> = if skip_existing {
                st.with_store(|_, store| {
                    store
                        .build_feed_match_index()
                        .map(Arc::new)
                        .map_err(|e| e.to_string())
                })
                .ok()
            } else {
                None
            };

            let start_gen = st.session_gen.load(Ordering::SeqCst);
            let mut since_last_tag = 0usize;
            let max_pages: u32 = ((max_posts / 20) as u32 + 6).clamp(5, 60);

            'pages: for page in 1..=max_pages {
                if st.ingest.cancel.load(Ordering::SeqCst)
                    || st.active_mount.read().is_none()
                    || st.session_gen.load(Ordering::SeqCst) != start_gen
                {
                    prog.cancelled = true;
                    break;
                }
                prog.page = page;
                prog.message = format!(
                    "Fetching page {page} for \"{}\"…",
                    if query.is_empty() { "all" } else { &query }
                );
                emit_snap(&prog);

                let posts = match st
                    .feed_mgr
                    .fetch_feed_page(None, &sources, &query, page, sfw)
                {
                    Ok(p) => p,
                    Err(e) => {
                        prog.message = format!("Page {page} fetch error: {e}");
                        emit_snap(&prog);
                        break;
                    }
                };
                if posts.is_empty() {
                    break;
                }

                let mut fresh_on_page = 0usize;
                for post in posts {
                    if st.ingest.cancel.load(Ordering::SeqCst)
                        || st.active_mount.read().is_none()
                        || st.session_gen.load(Ordering::SeqCst) != start_gen
                    {
                        prog.cancelled = true;
                        break 'pages;
                    }
                    if prog.saved >= max_posts {
                        break 'pages;
                    }
                    let key = (post.site.clone(), post.post_id.clone());
                    if !seen_posts.insert(key) {
                        continue;
                    }
                    fresh_on_page += 1;
                    prog.current_site = post.site.clone();

                    // Skip multi-chapter manga listings & excessively huge >300 MiB files
                    if post.is_manga || post.file_size > 300 * 1024 * 1024 {
                        prog.skipped += 1;
                        prog.done += 1;
                        continue;
                    }

                    // Fast zero-bandwidth dedup check before downloading
                    if let Some(ref idx) = match_idx {
                        let mut pairs: Vec<(String, String)> = post
                            .sources
                            .iter()
                            .map(|s| (s.site_id.clone(), s.post_id.clone()))
                            .collect();
                        if pairs.is_empty() {
                            pairs.push((post.site.clone(), post.post_id.clone()));
                        }
                        let mut strong = Vec::new();
                        strong.extend(post.tags.artist.iter().cloned());
                        strong.extend(post.tags.character.iter().cloned());
                        strong.extend(post.tags.copyright.iter().cloned());
                        if let Some(m) = idx.match_post(
                            post.md5.as_deref(),
                            post.sha512.as_deref(),
                            &pairs,
                            post.width,
                            post.height,
                            post.file_size,
                            &post.file_ext,
                            &post.tags.general,
                            &strong,
                        ) {
                            if m.status == "exact" {
                                prog.skipped += 1;
                                prog.done += 1;
                                if prog.done % 5 == 0 {
                                    emit_snap(&prog);
                                }
                                continue;
                            }
                        }
                    }

                    prog.message = format!(
                        "Downloading {}:{} ({} / {} saved)…",
                        post.site, post.post_id, prog.saved, max_posts
                    );
                    emit_snap(&prog);

                    let bytes = match st.feed_mgr.download_post_original(&post) {
                        Ok(b) if !b.is_empty() => b,
                        _ => {
                            prog.failed += 1;
                            prog.done += 1;
                            emit_snap(&prog);
                            continue;
                        }
                    };

                    let sha256 = lb_add_lib::sha256_hex(&bytes);
                    let already = st
                        .with_store(|_, s| s.has_sha256(&sha256).map_err(|e| e.to_string()))
                        .unwrap_or(false);
                    if already {
                        prog.skipped += 1;
                        prog.done += 1;
                        emit_snap(&prog);
                        continue;
                    }

                    let safe_site = sanitize_path_token(&post.site, "booru", 48);
                    let safe_post_id = sanitize_path_token(&post.post_id, "post", 64);
                    let safe_ext = sanitize_path_token(&post.file_ext, "bin", 16).to_ascii_lowercase();
                    let dir = mount.join("boorus").join(&safe_site);
                    if std::fs::create_dir_all(&dir).is_err() {
                        prog.failed += 1;
                        prog.done += 1;
                        continue;
                    }
                    let dst = unique_dest_in(&dir, &format!("{safe_site}-{safe_post_id}.{safe_ext}"));
                    if std::fs::write(&dst, &bytes).is_err() {
                        prog.failed += 1;
                        prog.done += 1;
                        continue;
                    }

                    // Write `.lockedbooru/given/<sha256>.json` sidecar so tagger attaches exact booru tags & source
                    let given_dir = mount.join(".lockedbooru").join("given");
                    let _ = std::fs::create_dir_all(&given_dir);
                    let given = serde_json::json!({
                        "site": post.site,
                        "post": post.post_id,
                        "rating": post.rating,
                        "tags": {
                            "general": post.tags.general,
                            "character": post.tags.character,
                            "copyright": post.tags.copyright,
                            "artist": post.tags.artist,
                        }
                    });
                    let _ = std::fs::write(
                        given_dir.join(format!("{sha256}.json")),
                        serde_json::to_vec(&given).unwrap_or_default(),
                    );

                    // Immediately index into SQLite so posts show up in Library right away
                    let rel_path = dst
                        .strip_prefix(&mount)
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|_| format!("boorus/{safe_site}/{safe_site}-{safe_post_id}.{safe_ext}"));
                    let kind = if matches!(safe_ext.as_str(), "mp4" | "webm" | "mkv" | "mov" | "avi" | "m4v") {
                        "video"
                    } else {
                        "image"
                    };
                    let now_secs = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(0.0);
                    let sz = bytes.len() as i64;
                    let w = post.width as i64;
                    let h = post.height as i64;
                    let _ = st.with_store(|_, s| {
                        let id = s
                            .insert_imported_item(&sha256, &rel_path, kind, w, h, sz, now_secs)
                            .map_err(|e| e.to_string())?;
                        if let Some(fid) = folder_id {
                            let _ = s.add_item_to_folder(fid, id, "manual");
                        }
                        Ok(id)
                    });

                    prog.saved += 1;
                    prog.done += 1;
                    since_last_tag += 1;
                    *st.feed_match_cache.lock() = None;
                    emit_snap(&prog);

                    if auto_tag && since_last_tag >= 16 {
                        since_last_tag = 0;
                        let _ = st.jobs.start_or_queue_tag(mount.clone());
                    }
                    // Polite brief pause between downloads so public boorus don't throttle us
                    std::thread::sleep(std::time::Duration::from_millis(90));
                }

                if fresh_on_page == 0 {
                    break;
                }
            }

            if auto_tag && prog.saved > 0 && st.active_mount.read().is_some() {
                let _ = st.jobs.start_or_queue_tag(mount.clone());
            }

            prog.running = false;
            prog.finished = true;
            prog.message = if prog.cancelled {
                format!(
                    "Stopped — saved {} post{} ({} skipped)",
                    prog.saved,
                    if prog.saved == 1 { "" } else { "s" },
                    prog.skipped
                )
            } else {
                format!(
                    "Finished — saved {} post{} ({} skipped{})",
                    prog.saved,
                    if prog.saved == 1 { "" } else { "s" },
                    prog.skipped,
                    if prog.failed > 0 {
                        format!(", {} failed", prog.failed)
                    } else {
                        String::new()
                    }
                )
            };
            emit_snap(&prog);
        })
        .map_err(|e| format!("failed to launch ingest thread: {e}"))?;

    Ok(())
}

// ---- Hover Slideshow Frames for Manga & Complex Bundles ----

#[derive(Serialize)]
struct HoverFrameDto {
    thumb: Option<String>,
    file: String,
}

#[tauri::command]
async fn get_item_hover_frames(
    state: tauri::State<'_, AppState>,
    item_id: i64,
) -> Result<Vec<HoverFrameDto>, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<Vec<HoverFrameDto>, String> {
        let (mount, kind, sha256) = st.with_store(|m, store| {
            let det = store
                .get_item_detail(item_id)
                .map_err(|e| e.to_string())?;
            Ok((m.to_path_buf(), det.item.kind, det.item.sha256))
        })?;

        if kind == "bundle" {
            let shots = bundles::list_bundle_screenshots(&mount, &sha256);
            if shots.is_empty() {
                return Ok(Vec::new());
            }
            let max_frames = 10usize;
            let mut out = Vec::with_capacity(shots.len().min(max_frames));
            if shots.len() <= max_frames {
                for s in shots {
                    out.push(HoverFrameDto {
                        thumb: None,
                        file: format!("http://media.localhost/bundle-shot/{}", s.url_path),
                    });
                }
            } else {
                for i in 0..max_frames {
                    let idx = (i * (shots.len() - 1)) / (max_frames - 1);
                    out.push(HoverFrameDto {
                        thumb: None,
                        file: format!("http://media.localhost/bundle-shot/{}", shots[idx].url_path),
                    });
                }
            }
            return Ok(out);
        }

        if kind == "manga" {
            let detail = st.with_store(|_, store| {
                store.get_manga_detail(item_id).map_err(|e| e.to_string())
            })?;
            let pages = detail.pages;
            if pages.len() <= 1 {
                return Ok(Vec::new());
            }
            let max_frames = 8usize;
            let mut indices: Vec<usize> = Vec::with_capacity(pages.len().min(max_frames));
            if pages.len() <= max_frames {
                indices.extend(0..pages.len());
            } else {
                for i in 0..max_frames {
                    indices.push((i * (pages.len() - 1)) / (max_frames - 1));
                }
            }
            let mut out = Vec::with_capacity(indices.len());
            for idx in indices {
                let p = &pages[idx];
                let enc_path: String = p
                    .path
                    .split('/')
                    .map(|seg| {
                        let mut s = String::with_capacity(seg.len());
                        for b in seg.bytes() {
                            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                                s.push(b as char);
                            } else {
                                s.push_str(&format!("%{b:02X}"));
                            }
                        }
                        s
                    })
                    .collect::<Vec<_>>()
                    .join("/");
                out.push(HoverFrameDto {
                    thumb: Some(format!("http://media.localhost/thumb/{}.jpg", p.sha256)),
                    file: format!("http://media.localhost/file/{enc_path}"),
                });
            }
            return Ok(out);
        }

        Ok(Vec::new())
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---- Animated Clip Editor (Trim / Multi-Cut + Auto-Retag) ----

#[tauri::command]
async fn probe_item_media(
    state: tauri::State<'_, AppState>,
    item_id: i64,
) -> Result<clip_edit::MediaProbeInfo, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<clip_edit::MediaProbeInfo, String> {
        let full_path = st.with_store(|mount, store| {
            let det = store
                .get_item_detail(item_id)
                .map_err(|e| e.to_string())?;
            Ok(mount.join(det.item.path.replace('/', "\\")))
        })?;
        clip_edit::probe_media_info(&full_path)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn trim_animated_item(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    item_id: i64,
    keep_segments: Vec<clip_edit::TimeSegment>,
    replace_original: bool,
) -> Result<clip_edit::ClipEditResult, String> {
    let st = state.inner().clone();
    let app_h = app.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<clip_edit::ClipEditResult, String> {
        let (mount, orig_item) = st.with_store(|mount, store| {
            let det = store
                .get_item_detail(item_id)
                .map_err(|e| e.to_string())?;
            Ok((mount.to_path_buf(), det.item))
        })?;

        let src_full = mount.join(orig_item.path.replace('/', "\\"));
        if !src_full.is_file() {
            return Err("Source file is missing from vault mount.".into());
        }
        let ext = Path::new(&orig_item.path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mp4")
            .to_ascii_lowercase();

        let _ = app_h.emit(
            "clip-edit-progress",
            serde_json::json!({ "active": true, "message": "Trimming clip with ffmpeg…" }),
        );

        let tmp_dir = mount.join(".lockedbooru").join("tmp");
        std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
        let mut rnd = [0u8; 6];
        OsRng.fill_bytes(&mut rnd);
        let tmp_out = tmp_dir.join(format!("clip_edit_{}.{ext}", hex::encode(rnd)));

        let probe_res = clip_edit::render_trimmed_clip(&src_full, &tmp_out, &ext, &keep_segments);
        let new_probe = match probe_res {
            Ok(info) => info,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp_out);
                let _ = app_h.emit(
                    "clip-edit-progress",
                    serde_json::json!({ "active": false, "message": "" }),
                );
                return Err(e);
            }
        };

        // Stream SHA-256 directly from temp render (never loads multi-GB clips into RAM!)
        let new_size = std::fs::metadata(&tmp_out)
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp_out);
                format!("failed to stat edited clip: {e}")
            })?
            .len();
        let new_sha = lb_add_lib::sha256_file_streaming(&tmp_out).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_out);
            let _ = app_h.emit(
                "clip-edit-progress",
                serde_json::json!({ "active": false, "message": "" }),
            );
            format!("failed to hash edited clip: {e}")
        })?;
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);

        let target_id = if replace_original {
            // Atomic swap with rollback backup so crash/ENOSPC can never destroy the original clip!
            let bak_path = src_full.with_extension(format!("{ext}.lbbak"));
            let _ = std::fs::remove_file(&bak_path);
            std::fs::rename(&src_full, &bak_path)
                .map_err(|e| format!("failed to back up original clip before replace: {e}"))?;
            if let Err(e) = std::fs::rename(&tmp_out, &src_full).or_else(|_| {
                std::fs::copy(&tmp_out, &src_full)?;
                let _ = std::fs::remove_file(&tmp_out);
                Ok::<(), std::io::Error>(())
            }) {
                let _ = std::fs::rename(&bak_path, &src_full);
                let _ = std::fs::remove_file(&tmp_out);
                return Err(format!("failed to replace edited clip: {e}"));
            }
            let _ = std::fs::remove_file(&bak_path);
            let _ = std::fs::remove_file(
                mount
                    .join(".imagetagger")
                    .join("thumbs")
                    .join(format!("{}.jpg", orig_item.sha256)),
            );
            let _ = std::fs::remove_file(
                mount
                    .join(".imagetagger")
                    .join("previews")
                    .join(format!("{}.webm", orig_item.sha256)),
            );
            let _ = std::fs::remove_file(
                mount
                    .join(".imagetagger")
                    .join("previews")
                    .join(format!("{}.mp4", orig_item.sha256)),
            );
            st.with_store(|_, store| {
                store
                    .reset_item_after_clip_edit(
                        item_id,
                        &new_sha,
                        &orig_item.path,
                        new_probe.width as i64,
                        new_probe.height as i64,
                        new_probe.duration,
                        new_size as i64,
                        now_secs,
                    )
                    .map_err(|e| e.to_string())
            })?;
            item_id
        } else {
            let parent_dir = src_full.parent().unwrap_or(&mount);
            let stem = Path::new(&orig_item.path)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("clip");
            let dst_full = unique_dest_in(parent_dir, &format!("{stem}_edit.{ext}"));
            std::fs::rename(&tmp_out, &dst_full)
                .or_else(|_| {
                    std::fs::copy(&tmp_out, &dst_full)?;
                    let _ = std::fs::remove_file(&tmp_out);
                    Ok::<(), std::io::Error>(())
                })
                .map_err(|e| format!("failed to save edited copy: {e}"))?;
            let new_rel = dst_full
                .strip_prefix(&mount)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| format!("{stem}_edit.{ext}"));
            let kind = if ext == "gif" || ext == "webp" || ext == "apng" {
                "image"
            } else {
                "video"
            };
            st.with_store(|_, store| {
                let id = store
                    .insert_imported_item(
                        &new_sha,
                        &new_rel,
                        kind,
                        new_probe.width as i64,
                        new_probe.height as i64,
                        new_size as i64,
                        now_secs,
                    )
                    .map_err(|e| e.to_string())?;
                let _ = store.conn().execute(
                    "UPDATE items SET duration = ?1 WHERE id = ?2",
                    rusqlite::params![new_probe.duration, id],
                );
                Ok(id)
            })?
        };

        *st.feed_match_cache.lock() = None;
        let _ = app_h.emit(
            "clip-edit-progress",
            serde_json::json!({ "active": false, "message": "" }),
        );

        let retag_started = st
            .jobs
            .start_job(
                mount.clone(),
                "tag",
                Some(serde_json::json!({ "item_id": target_id })),
                true,
                None,
            )
            .is_ok()
            || st.jobs.start_or_queue_tag(mount).is_ok();

        let final_path = st
            .with_store(|_, store| {
                store
                    .get_item_detail(target_id)
                    .map_err(|e| e.to_string())
                    .map(|d| d.item.path)
            })
            .unwrap_or(orig_item.path);

        Ok(clip_edit::ClipEditResult {
            item_id: target_id,
            path: final_path,
            sha256: new_sha,
            duration: new_probe.duration,
            width: new_probe.width,
            height: new_probe.height,
            size: new_size,
            retag_started,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---- In-app Add (writes directly into live unlocked mount & kicks off tag job) ----

fn unique_dest_in(dir: &Path, name: &str) -> PathBuf {
    let base = dir.join(name);
    if !base.exists() {
        return base;
    }
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    for n in 2..10_000u32 {
        let cand = dir.join(format!("{stem} ({n}){ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    let mut rnd = [0u8; 4];
    OsRng.fill_bytes(&mut rnd);
    dir.join(format!("{stem}_{}{ext}", hex::encode(rnd)))
}

fn unique_vault_rel(
    mount_path: &Path,
    rel_dir: &Path,
    filename: &str,
    reserved: &mut std::collections::HashSet<String>,
) -> String {
    let dir_part = rel_dir.to_string_lossy().replace('\\', "/");
    let clean_dir = dir_part.trim_matches('/');
    let prefix = if clean_dir.is_empty() {
        "imported".to_string()
    } else {
        format!("imported/{clean_dir}")
    };
    let check_free = |cand: &str, res: &std::collections::HashSet<String>| -> bool {
        let low = cand.to_lowercase();
        if res.contains(&low) {
            return false;
        }
        !mount_path.join(cand.replace('/', "\\")).exists()
    };

    let first = format!("{prefix}/{filename}");
    if check_free(&first, reserved) {
        reserved.insert(first.to_lowercase());
        return first;
    }
    let p = Path::new(filename);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    for n in 2..100_000u32 {
        let cand = format!("{prefix}/{stem} ({n}){ext}");
        if check_free(&cand, reserved) {
            reserved.insert(cand.to_lowercase());
            return cand;
        }
    }
    let mut rnd = [0u8; 4];
    OsRng.fill_bytes(&mut rnd);
    let cand = format!("{prefix}/{stem}_{}{ext}", hex::encode(rnd));
    reserved.insert(cand.to_lowercase());
    cand
}

/// Parses a space- and/or comma-separated list of user pre-tags into `(tag_name, category)` pairs.
/// Supports optional category prefixes: `artist:`, `character:`/`char:`, `copyright:`/`series:`/`parody:`, `general:`.
fn parse_pre_tags(raw: Option<&str>) -> Vec<(String, String)> {
    let Some(s) = raw else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for piece in s.split(|c: char| c == ',' || c.is_whitespace()) {
        let tok = piece.trim();
        if tok.is_empty() {
            continue;
        }
        let (cat, name_raw) = if let Some((pfx, rest)) = tok.split_once(':') {
            match pfx.trim().to_ascii_lowercase().as_str() {
                "artist" => ("artist", rest),
                "character" | "char" => ("character", rest),
                "copyright" | "series" | "parody" => ("copyright", rest),
                "general" => ("general", rest),
                _ => ("general", tok),
            }
        } else {
            ("general", tok)
        };
        let norm = name_raw.trim().to_ascii_lowercase().replace(' ', "_");
        if norm.is_empty() || norm.len() > 100 {
            continue;
        }
        if seen.insert(norm.clone()) {
            out.push((norm, cat.to_string()));
        }
    }
    out
}

fn import_paths_into_mount(
    app: &AppHandle,
    state: &AppState,
    targets: Vec<PathBuf>,
    move_files: bool,
    pre_tags: Vec<(String, String)>,
) -> Result<usize, String> {
    let (mount_path, mount_prefix, live_winfsp, auto_tag) = {
        let g = state.inner.lock();
        let hp = g.host.as_ref().ok_or("not_unlocked")?;
        (
            hp.mount_path.clone(),
            hp.mount_path.to_string_lossy().to_lowercase(),
            hp.live_winfsp,
            g.prefs.auto_tag_on_unlock,
        )
    };
    if !live_winfsp {
        return Err("live_mount_unavailable".into());
    }
    if state
        .import_active
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("Another import is already in progress.".into());
    }
    struct ImportGuard {
        flag: Arc<AtomicBool>,
        app: AppHandle,
    }
    impl Drop for ImportGuard {
        fn drop(&mut self) {
            self.flag.store(false, Ordering::SeqCst);
            let _ = self.app.emit(
                "import-progress",
                serde_json::json!({ "active": false }),
            );
        }
    }
    let _import_guard = ImportGuard {
        flag: state.import_active.clone(),
        app: app.clone(),
    };
    state.import_cancel.store(false, Ordering::SeqCst);

    let started = std::time::Instant::now();
    let emit_prog_raw = |done_files: usize,
                         total_files_now: usize,
                         done_bytes: u64,
                         total_bytes_now: u64,
                         added: usize,
                         skipped_dups: usize,
                         phase: &str,
                         current_name: &str,
                         active: bool,
                         cancelled: bool| {
        let elapsed_s = started.elapsed().as_secs_f64().max(0.05);
        let mb_s = (done_bytes as f64 / (1024.0 * 1024.0)) / elapsed_s;
        let payload = serde_json::json!({
            "active": active,
            "done_files": done_files,
            "total_files": total_files_now,
            "done_bytes": done_bytes,
            "total_bytes": total_bytes_now,
            "added": added,
            "skipped_dups": skipped_dups,
            "mb_s": (mb_s * 10.0).round() / 10.0,
            "phase": phase,
            "current_name": current_name,
            "cancelled": cancelled,
        });
        let _ = app.emit("import-progress", payload);
    };

    emit_prog_raw(0, 0, 0, 0, 0, 0, "Scanning folder…", "", true, false);

    // Collect (source_path, dest_subdir, file_size, mtime) while preserving nested folder hierarchy
    let mut files_to_import: Vec<(PathBuf, PathBuf, u64, f64)> = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut last_scan_emit = std::time::Instant::now();
    let mut stack: Vec<(PathBuf, PathBuf)> = targets
        .into_iter()
        .map(|p| {
            let sub = if p.is_dir() {
                p.file_name()
                    .map(PathBuf::from)
                    .unwrap_or_else(PathBuf::new)
            } else {
                PathBuf::new()
            };
            (p, sub)
        })
        .collect();

    while let Some((path, rel_dir)) = stack.pop() {
        if state.import_cancel.load(Ordering::SeqCst) {
            emit_prog_raw(0, 0, 0, 0, 0, 0, "", "", false, true);
            return Ok(0);
        }
        if !mount_prefix.is_empty()
            && path.to_string_lossy().to_lowercase().starts_with(&mount_prefix)
        {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&path) {
                let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
                entries.sort();
                entries.reverse();
                for ep in entries {
                    let next_rel = if ep.is_dir() {
                        if let Some(name) = ep.file_name() {
                            rel_dir.join(name)
                        } else {
                            rel_dir.clone()
                        }
                    } else {
                        rel_dir.clone()
                    };
                    stack.push((ep, next_rel));
                }
            }
            continue;
        }
        if meta.is_file() {
            let sz = meta.len();
            let mt = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            total_bytes = total_bytes.saturating_add(sz);
            files_to_import.push((path, rel_dir, sz, mt));
            if last_scan_emit.elapsed() >= std::time::Duration::from_millis(180) {
                emit_prog_raw(
                    0,
                    files_to_import.len(),
                    0,
                    total_bytes,
                    0,
                    0,
                    "Scanning folder…",
                    "",
                    true,
                    false,
                );
                last_scan_emit = std::time::Instant::now();
            }
        }
    }

    let total_files = files_to_import.len();
    if total_files == 0 {
        emit_prog_raw(0, 0, 0, 0, 0, 0, "", "", false, false);
        return Ok(0);
    }

    let emit_prog = |done_files: usize,
                     done_bytes: u64,
                     added: usize,
                     skipped_dups: usize,
                     phase: &str,
                     current_name: &str,
                     active: bool,
                     cancelled: bool| {
        emit_prog_raw(
            done_files,
            total_files,
            done_bytes,
            total_bytes,
            added,
            skipped_dups,
            phase,
            current_name,
            active,
            cancelled,
        );
    };

    const BATCH_MAX_FILES: usize = 16;
    const BATCH_MAX_BYTES: u64 = 12 * 1024 * 1024; // 12 MiB bursts so UI reads stay snappy even on heavily saturated drives

    let mut last_emit = std::time::Instant::now() - std::time::Duration::from_secs(1);
    // Preload all existing SHA-256 hashes in ONE fast read query instead of hitting SQLite per file!
    let mut seen_shas: std::collections::HashSet<String> = state
        .with_read_store(|_, st| st.list_all_sha256().map_err(|e| e.to_string()))
        .unwrap_or_default();
    let mut reserved_rels: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut batch_pairs: Vec<(String, String)> = Vec::new();
    let mut batch_meta: Vec<(String, String, &'static str, i64, i64, i64, f64)> = Vec::new();
    let mut batch_move_srcs: Vec<PathBuf> = Vec::new();
    let mut batch_bytes: u64 = 0;

    let mut done_files = 0usize;
    let mut done_bytes = 0u64;
    let mut added = 0usize;
    let mut skipped_dups = 0usize;
    let mut cancelled = false;

    emit_prog(0, 0, 0, 0, "Importing files…", "", true, false);

    let start_gen = state.session_gen.load(Ordering::SeqCst);
    let flush_batch = |batch_pairs: &mut Vec<(String, String)>,
                       batch_meta: &mut Vec<(String, String, &'static str, i64, i64, i64, f64)>,
                       batch_move_srcs: &mut Vec<PathBuf>,
                       batch_bytes: &mut u64,
                       added: &mut usize| -> Result<(), String> {
        if batch_pairs.is_empty() {
            return Ok(());
        }
        // Guard against panic-switch or lock happening while hashing a large file!
        if state.session_gen.load(Ordering::SeqCst) != start_gen {
            batch_pairs.clear();
            batch_meta.clear();
            batch_move_srcs.clear();
            *batch_bytes = 0;
            return Err("vault locked or switched during import".into());
        }
        let (fc, _) = state.host_import_files(batch_pairs)?;
        if state.session_gen.load(Ordering::SeqCst) != start_gen {
            batch_pairs.clear();
            batch_meta.clear();
            batch_move_srcs.clear();
            *batch_bytes = 0;
            return Err("vault locked or switched during import".into());
        }
        // Verify each destination actually exists on the mounted vault with expected size
        // BEFORE inserting DB rows or deleting any original file on Move!
        let cur_mount = state.active_mount.read().clone();
        let mut confirmed_flags: Vec<bool> = Vec::with_capacity(batch_meta.len());
        let mut confirmed_count = 0usize;
        for (_, rel, _, _, _, sz, _) in batch_meta.iter() {
            let ok = cur_mount
                .as_ref()
                .map(|m| {
                    let dst = m.join(rel.replace('/', "\\"));
                    std::fs::metadata(&dst)
                        .map(|md| md.is_file() && md.len() == (*sz).max(0) as u64)
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            if ok {
                confirmed_count += 1;
            }
            confirmed_flags.push(ok);
        }
        *added += if confirmed_count > 0 { confirmed_count } else { fc };
        // Immediately index confirmed files using BEGIN IMMEDIATE (avoids SQLITE_BUSY_SNAPSHOT)
        let _ = state.with_store(|_, store| {
            store
                .conn()
                .execute_batch("BEGIN IMMEDIATE;")
                .map_err(|e| e.to_string())?;
            let tx_res: Result<(), String> = (|| {
                let mut batch_ids: Vec<i64> = Vec::with_capacity(batch_meta.len());
                for (idx, (sha, rel, kind, w, h, sz, mt)) in batch_meta.iter().enumerate() {
                    if !confirmed_flags.get(idx).copied().unwrap_or(false) {
                        continue;
                    }
                    if let Ok(item_id) = store.insert_imported_item(sha, rel, kind, *w, *h, *sz, *mt) {
                        batch_ids.push(item_id);
                    }
                }
                if !pre_tags.is_empty() && !batch_ids.is_empty() {
                    store
                        .add_manual_tags_batch(&batch_ids, &pre_tags)
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
            })();
            match tx_res {
                Ok(()) => {
                    let _ = store.conn().execute_batch("COMMIT;");
                    Ok(())
                }
                Err(e) => {
                    let _ = store.conn().execute_batch("ROLLBACK;");
                    Err(e)
                }
            }
        });
        *state.feed_match_cache.lock() = None;
        if move_files {
            for (idx, src) in batch_move_srcs.drain(..).enumerate() {
                if confirmed_flags.get(idx).copied().unwrap_or(false) {
                    let _ = lb_add_lib::plain_delete_file(&src);
                }
            }
        } else {
            batch_move_srcs.clear();
        }
        batch_pairs.clear();
        batch_meta.clear();
        *batch_bytes = 0;
        // Brief breather between commit bursts so WinFsp readers (UI queries & thumbs) never starve
        std::thread::sleep(std::time::Duration::from_millis(25));
        Ok(())
    };

    const VIDEO_EXTS: &[&str] = &[
        "mp4", "webm", "mkv", "mov", "avi", "m4v", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts",
        "3gp", "ogv",
    ];
    const SUPPORTED_MEDIA_EXTS: &[&str] = &[
        "jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "avif", "jfif",
        "mp4", "webm", "mkv", "mov", "avi", "m4v", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts",
        "3gp", "ogv",
    ];
    let record_issue = |p: &Path, sz: u64, reason: &str| {
        let display_path = p.to_string_lossy().to_string();
        let _ = state.with_store(|_, st| {
            st.record_unreadable(&display_path, sz as i64, 0.0, reason)
                .map_err(|e| e.to_string())
        });
    };

    for (path, rel_dir, sz, mt) in files_to_import {
        if state.import_cancel.load(Ordering::SeqCst) {
            cancelled = true;
            break;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            done_files += 1;
            done_bytes = done_bytes.saturating_add(sz);
            continue;
        };
        let low_name = name.to_ascii_lowercase();
        if matches!(low_name.as_str(), "thumbs.db" | "desktop.ini" | ".ds_store") {
            done_files += 1;
            done_bytes = done_bytes.saturating_add(sz);
            continue;
        }
        if sz == 0 {
            record_issue(&path, 0, "Empty (0-byte) file — skipped during import");
            done_files += 1;
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !SUPPORTED_MEDIA_EXTS.contains(&ext.as_str()) {
            let label = if ext.is_empty() {
                "Unsupported file format (no extension) — not a recognized image or video".to_string()
            } else if ext == "cbz" || ext == "zip" {
                format!("Archive (.{ext}) — use Add Files → Import Manga (.cbz / Folder) instead")
            } else if matches!(ext.as_str(), "swf" | "exe" | "html" | "htm") {
                format!("Playable media (.{ext}) — use Add Files → Playable Game / App instead")
            } else {
                format!("Unsupported file format (.{ext}) — quarantined and left untouched on disk")
            };
            record_issue(&path, sz, &label);
            done_files += 1;
            done_bytes = done_bytes.saturating_add(sz);
            continue;
        }
        let sha = match lb_add_lib::sha256_file_streaming(&path) {
            Ok(s) => s,
            Err(e) => {
                record_issue(&path, sz, &format!("Could not read file from disk: {e}"));
                done_files += 1;
                done_bytes = done_bytes.saturating_add(sz);
                continue;
            }
        };
        if !seen_shas.insert(sha.clone()) {
            skipped_dups += 1;
            done_files += 1;
            done_bytes = done_bytes.saturating_add(sz);
            continue;
        }

        let kind: &'static str = if VIDEO_EXTS.contains(&ext.as_str()) {
            "video"
        } else {
            "image"
        };
        let (w, h) = if kind == "image" {
            manga::probe_image_dims(&path)
        } else {
            (0, 0)
        };
        let vault_rel = unique_vault_rel(&mount_path, &rel_dir, name, &mut reserved_rels);
        batch_pairs.push((path.to_string_lossy().to_string(), vault_rel.clone()));
        batch_meta.push((sha, vault_rel, kind, w, h, sz as i64, mt));
        if move_files {
            batch_move_srcs.push(path.clone());
        }
        batch_bytes = batch_bytes.saturating_add(sz);
        done_files += 1;
        done_bytes = done_bytes.saturating_add(sz);

        if batch_pairs.len() >= BATCH_MAX_FILES || batch_bytes >= BATCH_MAX_BYTES {
            emit_prog(done_files, done_bytes, added, skipped_dups, "Encrypting batch into vault…", name, true, false);
            flush_batch(&mut batch_pairs, &mut batch_meta, &mut batch_move_srcs, &mut batch_bytes, &mut added)?;
            emit_prog(done_files, done_bytes, added, skipped_dups, "Importing files…", name, true, false);
            last_emit = std::time::Instant::now();
        } else if last_emit.elapsed() >= std::time::Duration::from_millis(140) {
            emit_prog(done_files, done_bytes, added, skipped_dups, "Checking & preparing…", name, true, false);
            last_emit = std::time::Instant::now();
        }
    }

    if !cancelled && !batch_pairs.is_empty() {
        emit_prog(done_files, done_bytes, added, skipped_dups, "Encrypting final batch…", "", true, false);
        flush_batch(&mut batch_pairs, &mut batch_meta, &mut batch_move_srcs, &mut batch_bytes, &mut added)?;
    }

    emit_prog(done_files, done_bytes, added, skipped_dups, "", "", false, cancelled);

    if added > 0 && auto_tag {
        let _ = state.jobs.start_or_queue_tag(mount_path);
    }
    Ok(added)
}

/// Fast background sync that registers any unindexed media files already sitting in the mounted
/// vault (e.g. from older imports before auto-indexing) directly into SQLite `items` so they
/// appear in the Library immediately without waiting for GPU tagging.
#[tauri::command]
async fn sync_unindexed_media(state: tauri::State<'_, AppState>) -> Result<usize, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<usize, String> {
        let (mount, indexed_paths, unreadable_paths, initial_pretagged) = st.with_store(|mount, store| {
            // Drain any pending pre-tags immediately for items already in SQLite
            let pre_init = locked_drop::drain_pending_pretags(mount, store);
            let mut paths = std::collections::HashSet::<String>::new();
            if let Ok(mut stmt) = store.conn().prepare("SELECT path FROM items") {
                if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                    for p in rows.flatten() {
                        paths.insert(p.to_lowercase());
                    }
                }
            }
            let mut unr = std::collections::HashSet::<String>::new();
            if let Ok(mut ustmt) = store.conn().prepare("SELECT path FROM unreadable") {
                if let Ok(urows) = ustmt.query_map([], |r| r.get::<_, String>(0)) {
                    for p in urows.flatten() {
                        unr.insert(p.to_lowercase());
                    }
                }
            }
            Ok((mount.to_path_buf(), paths, unr, pre_init))
        })?;

        const VIDEO_EXTS: &[&str] = &[
            "mp4", "webm", "mkv", "mov", "avi", "m4v", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts",
            "3gp", "ogv",
        ];
        const MEDIA_EXTS: &[&str] = &[
            "jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "avif", "jfif",
            "mp4", "webm", "mkv", "mov", "avi", "m4v", "wmv", "flv", "mpg", "mpeg", "ts", "m2ts",
            "3gp", "ogv",
        ];

        let mut missing: Vec<(PathBuf, String, &'static str)> = Vec::new();
        let mut stack = vec![(mount.clone(), String::new())];
        while let Some((dir, prefix)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().to_string();
                if prefix.is_empty()
                    && (name.starts_with('.')
                        || name.eq_ignore_ascii_case("bundles")
                        || name.eq_ignore_ascii_case(".imagetagger")
                        || name.eq_ignore_ascii_case(".lockedbooru"))
                {
                    continue;
                }
                let Ok(ft) = ent.file_type() else {
                    continue;
                };
                let rel = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                if ft.is_dir() {
                    let ep = ent.path();
                    if ep.join(".lb-bundle.json").is_file() {
                        continue;
                    }
                    stack.push((ep, rel));
                } else if ft.is_file() {
                    let ext = Path::new(&name)
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    let rel_low = rel.to_lowercase();
                    if MEDIA_EXTS.contains(&ext.as_str())
                        && !indexed_paths.contains(&rel_low)
                        && !unreadable_paths.contains(&rel_low)
                    {
                        let kind = if VIDEO_EXTS.contains(&ext.as_str()) {
                            "video"
                        } else {
                            "image"
                        };
                        missing.push((ent.path(), rel, kind));
                    }
                }
            }
        }
        let mut inserted = 0usize;
        let mut pretagged = initial_pretagged;
        if !missing.is_empty() {
            for chunk in missing.chunks(32) {
                if st.active_mount.read().is_none() {
                    break;
                }
                let mut prepared = Vec::with_capacity(chunk.len());
                for (full_path, rel, kind) in chunk {
                    if st.active_mount.read().is_none() {
                        break;
                    }
                    let Ok(meta) = std::fs::metadata(full_path) else {
                        continue;
                    };
                    let sz = meta.len();
                    if sz == 0 {
                        continue;
                    }
                    let mt = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(0.0);
                    let Ok(sha) = lb_add_lib::sha256_file_streaming(full_path) else {
                        continue;
                    };
                    let (w, h) = if *kind == "image" {
                        manga::probe_image_dims(full_path)
                    } else {
                        (0, 0)
                    };
                    prepared.push((sha, rel.clone(), *kind, w, h, sz as i64, mt));
                    // Yield briefly between files so live UI/media reads always preempt background indexing
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                if prepared.is_empty() {
                    continue;
                }
                let _ = st.with_store(|m, store| {
                    store
                        .conn()
                        .execute_batch("SAVEPOINT lb_sync_unidx;")
                        .map_err(|e| e.to_string())?;
                    for (sha, rel, kind, w, h, sz, mt) in &prepared {
                        if store.insert_imported_item(sha, rel, kind, *w, *h, *sz, *mt).is_ok() {
                            inserted += 1;
                        }
                    }
                    let _ = store.conn().execute_batch("RELEASE SAVEPOINT lb_sync_unidx;");
                    // Apply matching locked-drop pre-tags immediately after every chunk so items
                    // never appear in the Library without their user-configured pre-tags.
                    pretagged += locked_drop::drain_pending_pretags(m, store);
                    Ok(())
                });
            }
        }
        pretagged += st
            .with_store(|m, store| Ok(locked_drop::drain_pending_pretags(m, store)))
            .unwrap_or(0);
        if inserted > 0 || pretagged > 0 {
            *st.feed_match_cache.lock() = None;
        }
        Ok(inserted + pretagged)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn list_unreadable(state: tauri::State<'_, AppState>) -> Result<Vec<UnreadableEntry>, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.list_unreadable().map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn dismiss_unreadable(state: tauri::State<'_, AppState>, path: String) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.dismiss_unreadable(&path).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn clear_all_unreadable(state: tauri::State<'_, AppState>) -> Result<usize, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.clear_all_unreadable().map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---- Manga / Image Series Commands ----

#[tauri::command]
async fn import_manga_path(
    state: tauri::State<'_, AppState>,
    path: String,
    move_files: bool,
    read_dir: Option<String>,
    pre_tags: Option<String>,
) -> Result<i64, String> {
    let parsed_pre_tags = parse_pre_tags(pre_tags.as_deref());
    let (mount_path, expected_cid, auto_tag) = {
        let g = state.inner.lock();
        let hp = g.host.as_ref().ok_or("library is locked")?;
        if !hp.live_winfsp {
            return Err("live_mount_unavailable".into());
        }
        (
            hp.mount_path.clone(),
            hp.container_id.clone(),
            g.prefs.auto_tag_on_unlock,
        )
    };

    let src_path = PathBuf::from(&path);
    let st = state.inner().clone();
    let rdir = read_dir.unwrap_or_else(|| "rtl".into());
    let mount_for_job = mount_path.clone();

    let series_id = tauri::async_runtime::spawn_blocking(move || -> Result<i64, String> {
        let stage_parent = mount_path.join(".lockedbooru").join("tmp");
        let _ = std::fs::create_dir_all(&stage_parent);
        let staged = manga::stage_manga_source(&src_path, Some(&stage_parent))?;

        {
            let g = st.inner.lock();
            match g.host.as_ref() {
                Some(hp) if hp.container_id == expected_cid && !hp.is_decoy => {}
                _ => return Err("Vault changed or locked during manga import.".into()),
            }
        }

        let mut rnd = [0u8; 4];
        OsRng.fill_bytes(&mut rnd);
        let slug = format!("{}-{}", manga::sanitize_slug(&staged.title), hex::encode(rnd));
        let series_rel_dir = format!("manga/{slug}");

        let mut pairs: Vec<(String, String)> = Vec::with_capacity(staged.pages.len());
        let mut page_meta: Vec<(String, String, i64, i64, i64, f64, String)> =
            Vec::with_capacity(staged.pages.len());
        let mut imported_sources: Vec<PathBuf> = Vec::with_capacity(staged.pages.len());

        for (idx, pg) in staged.pages.iter().enumerate() {
            let sha = match lb_add_lib::sha256_file_streaming(&pg.local_path) {
                Ok(s) => s,
                Err(e) => {
                    let _ = st.with_store(|_, store| {
                        store
                            .record_unreadable(
                                &pg.local_path.to_string_lossy(),
                                pg.size as i64,
                                pg.mtime,
                                &format!("Manga page unreadable: {e}"),
                            )
                            .map_err(|er| er.to_string())
                    });
                    continue;
                }
            };
            let ext = pg
                .local_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("jpg")
                .to_ascii_lowercase();
            let vault_rel = format!("{series_rel_dir}/{:04}.{ext}", idx + 1);
            pairs.push((pg.local_path.to_string_lossy().to_string(), vault_rel.clone()));
            imported_sources.push(pg.local_path.clone());
            page_meta.push((
                sha,
                vault_rel,
                pg.width,
                pg.height,
                pg.size as i64,
                pg.mtime,
                pg.chapter.clone(),
            ));
        }

        if pairs.is_empty() {
            return Err("No readable manga pages could be imported.".into());
        }

        // Stream pages into encrypted .lfb in batches of 200 files (1 atomic commit per batch!)
        for chunk in pairs.chunks(200) {
            st.host_import_files(chunk)?;
        }

        let mut series_sha_bytes = [0u8; 32];
        OsRng.fill_bytes(&mut series_sha_bytes);
        let series_sha = format!("manga_{}", hex::encode(&series_sha_bytes[..28]));

        let series_id = st.with_store(|_, store| {
            store
                .conn()
                .execute_batch("SAVEPOINT lb_import_manga;")
                .map_err(|e| e.to_string())?;
            let tx_res: Result<i64, String> = (|| {
                let mut linked: Vec<(i64, String)> = Vec::with_capacity(page_meta.len());
                for (sha, rel, w, h, sz, mt, chap) in &page_meta {
                    let pid = store
                        .insert_manga_page_item(sha, rel, *w, *h, *sz, *mt)
                        .map_err(|e| e.to_string())?;
                    linked.push((pid, chap.clone()));
                }
                let sid = store
                    .create_manga_series(&staged.title, &series_rel_dir, &series_sha, &linked, &rdir)
                    .map_err(|e| e.to_string())?;
                if !parsed_pre_tags.is_empty() {
                    let _ = store.add_manual_tags_batch(&[sid], &parsed_pre_tags);
                }
                Ok(sid)
            })();
            match tx_res {
                Ok(id) => {
                    let _ = store.conn().execute_batch("RELEASE SAVEPOINT lb_import_manga;");
                    Ok(id)
                }
                Err(e) => {
                    let _ = store.conn().execute_batch(
                        "ROLLBACK TO SAVEPOINT lb_import_manga; RELEASE SAVEPOINT lb_import_manga;",
                    );
                    Err(e)
                }
            }
        })?;

        if move_files {
            if src_path.is_dir() {
                // Only delete individually imported image files — never destroy unrelated files in the folder!
                for p in &imported_sources {
                    let _ = lb_add_lib::plain_delete_file(p);
                }
                // Prune any now-empty subdirectories cleanly
                let mut prune_dirs: Vec<PathBuf> = imported_sources
                    .iter()
                    .filter_map(|p| p.parent().map(|d| d.to_path_buf()))
                    .collect();
                prune_dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
                prune_dirs.dedup();
                for d in prune_dirs {
                    if d.starts_with(&src_path) {
                        let _ = std::fs::remove_dir(&d);
                    }
                }
                let _ = std::fs::remove_dir(&src_path);
            } else if staged.failed_entries == 0 && imported_sources.len() == staged.pages.len() {
                let _ = lb_add_lib::plain_delete_file(&src_path);
            }
        }
        drop(staged);
        *st.feed_match_cache.lock() = None;
        Ok(series_id)
    })
    .await
    .map_err(|e| e.to_string())??;

    if auto_tag {
        let _ = state.jobs.start_or_queue_tag(mount_for_job);
    }
    Ok(series_id)
}

#[tauri::command]
async fn import_manga_dialog(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    folder: bool,
    move_files: bool,
    pre_tags: Option<String>,
) -> Result<Option<i64>, String> {
    use tauri_plugin_dialog::DialogExt;
    let picked: Option<PathBuf> = if folder {
        app.dialog()
            .file()
            .blocking_pick_folder()
            .and_then(|f| f.into_path().ok())
    } else {
        app.dialog()
            .file()
            .add_filter("Manga Archives (.cbz, .zip)", &["cbz", "zip"])
            .blocking_pick_file()
            .and_then(|f| f.into_path().ok())
    };
    let Some(src) = picked else {
        return Ok(None);
    };
    let id = import_manga_path(
        state,
        src.to_string_lossy().to_string(),
        move_files,
        None,
        pre_tags,
    )
    .await?;
    Ok(Some(id))
}

#[tauri::command]
async fn create_manga_from_items(
    state: tauri::State<'_, AppState>,
    title: String,
    item_ids: Vec<i64>,
    read_dir: Option<String>,
) -> Result<i64, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<i64, String> {
        if item_ids.is_empty() {
            return Err("Select at least one image to create a manga series.".into());
        }
        let mut rnd = [0u8; 28];
        OsRng.fill_bytes(&mut rnd);
        let series_sha = format!("manga_{}", hex::encode(rnd));
        let rel_dir = format!("manga_group/{}", manga::sanitize_slug(&title));
        let pages: Vec<(i64, String)> = item_ids.into_iter().map(|id| (id, String::new())).collect();
        let sid = state.with_store(|_, st| {
            st.create_manga_series(&title, &rel_dir, &series_sha, &pages, read_dir.as_deref().unwrap_or("rtl"))
                .map_err(|e| e.to_string())
        })?;
        *state.feed_match_cache.lock() = None;
        Ok(sid)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn get_manga_detail(state: tauri::State<'_, AppState>, series_id: i64) -> Result<MangaDetail, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| s.get_manga_detail(series_id).map_err(|e| e.to_string()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn update_manga_meta(
    state: tauri::State<'_, AppState>,
    series_id: i64,
    last_page: Option<i64>,
    read_mode: Option<String>,
    read_dir: Option<String>,
    cover_offset: Option<bool>,
    cover_item_id: Option<i64>,
    title: Option<String>,
) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| {
            s.update_manga_meta(
                series_id,
                last_page,
                read_mode.as_deref(),
                read_dir.as_deref(),
                cover_offset,
                cover_item_id,
                title.as_deref(),
            )
            .map_err(|e| e.to_string())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn reorder_manga_pages(
    state: tauri::State<'_, AppState>,
    series_id: i64,
    ordered_page_ids: Vec<i64>,
) -> Result<(), String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        st.with_store(|_, s| {
            s.reorder_manga_pages(series_id, &ordered_page_ids)
                .map_err(|e| e.to_string())
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn cancel_import(state: tauri::State<'_, AppState>) {
    state.import_cancel.store(true, Ordering::SeqCst);
}

#[tauri::command]
async fn get_vault_storage_stats(state: tauri::State<'_, AppState>) -> Result<VaultStorageStats, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || st.host_storage_stats())
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn compact_vault(state: tauri::State<'_, AppState>) -> Result<bool, String> {
    let st = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || st.host_compact())
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn add_via_dialog(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    folder: bool,
    move_files: bool,
    pre_tags: Option<String>,
) -> Result<usize, String> {
    use tauri_plugin_dialog::DialogExt;
    let targets: Vec<PathBuf> = if folder {
        match app.dialog().file().blocking_pick_folder() {
            Some(f) => f.into_path().ok().into_iter().collect(),
            None => Vec::new(),
        }
    } else {
        match app.dialog().file().blocking_pick_files() {
            Some(list) => list.into_iter().filter_map(|f| f.into_path().ok()).collect(),
            None => Vec::new(),
        }
    };
    if targets.is_empty() {
        return Ok(0);
    }
    let parsed_pre_tags = parse_pre_tags(pre_tags.as_deref());
    let st = state.inner().clone();
    let app_c = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        import_paths_into_mount(&app_c, &st, targets, move_files, parsed_pre_tags)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Invalid URL characters".into());
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| "Invalid URL".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("Only http/https URLs with a valid host can be opened".into());
    }
    let canonical = parsed.as_str();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", canonical])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Failed to open browser: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = canonical;
        Err("Unsupported platform".into())
    }
}

#[tauri::command]
async fn add_paths(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
    paths: Vec<String>,
    move_files: bool,
    pre_tags: Option<String>,
) -> Result<usize, String> {
    let targets: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    if targets.is_empty() {
        return Ok(0);
    }
    let parsed_pre_tags = parse_pre_tags(pre_tags.as_deref());
    let st = state.inner().clone();
    let app_c = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        import_paths_into_mount(&app_c, &st, targets, move_files, parsed_pre_tags)
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---- Auto-Update Commands ----

#[tauri::command]
fn get_update_status(state: tauri::State<'_, AppState>) -> updater::UpdateStatusDto {
    state.updater.status()
}

#[tauri::command]
async fn check_for_updates(
    state: tauri::State<'_, AppState>,
    url: Option<String>,
    channel: Option<String>,
) -> Result<updater::UpdateStatusDto, String> {
    let (eff_url, eff_ch) = {
        let g = state.inner.lock();
        let u = url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| g.prefs.update_url.clone());
        let c = channel
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| g.prefs.update_channel.clone());
        (u, c)
    };
    let upd = state.updater.clone();
    tauri::async_runtime::spawn_blocking(move || upd.check_for_updates(&eff_url, &eff_ch))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn download_update(
    state: tauri::State<'_, AppState>,
) -> Result<updater::UpdateStatusDto, String> {
    let upd = state.updater.clone();
    tauri::async_runtime::spawn_blocking(move || upd.download_staged())
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn install_and_restart_update(
    app: AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let st = state.inner().clone();
    let app_c = app.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        // Lock & unmount vault cleanly BEFORE swapping the executable so vault data is 100% safe!
        st.lock_all(&app_c, false);
        st.updater.spawn_windows_installer()?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())??;
    app.exit(0);
    Ok(())
}

pub fn run() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX,
        };
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }

    let _ = ensure_wer_exclusions();
    let app_state = AppState::default();

    if std::env::var("LOCKED_BOORU_SMOKE").as_deref() == Ok("1") {
        smoke::run_smoke_and_exit(&app_state);
    }

    let initial_lfb = std::env::args().nth(1).and_then(|a| {
        let p = PathBuf::from(&a);
        if p.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("lfb"))
            .unwrap_or(false)
            && p.exists()
        {
            Some(p)
        } else {
            None
        }
    });

    if let Some(ref p) = initial_lfb {
        app_state.inner.lock().quick_unlock_path = Some(p.clone());
    }

    let mut rand_hex = [0u8; 6];
    OsRng.fill_bytes(&mut rand_hex);
    let ui_root = dpapi::default_data_dir().join("ui");
    let unlock_profile = ui_root.join(hex::encode(rand_hex));
    // Sweep any stale unlock WebView2 profile dirs left over from previous crashes
    if let Ok(rd) = std::fs::read_dir(&ui_root) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p != unlock_profile && p.is_dir() {
                let _ = std::fs::remove_dir_all(&p);
            }
        }
    }
    let _ = std::fs::create_dir_all(&unlock_profile);
    app_state.inner.lock().unlock_profile_dir = Some(unlock_profile.clone());

    let proto_state = app_state.clone();
    let exit_state = app_state.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            for lbl in ["library", "decoy-standby", "decoy-live"] {
                if let Some(win) = app.get_webview_window(lbl) {
                    if win.is_visible().unwrap_or(false) || lbl == "library" {
                        let _ = win.unminimize();
                        let _ = win.show();
                        let _ = win.set_focus();
                        return;
                    }
                }
            }
            if let Some(arg) = args.get(1) {
                let p = PathBuf::from(arg);
                if p.extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("lfb"))
                    .unwrap_or(false)
                {
                    let st = app.state::<AppState>();
                    st.inner.lock().quick_unlock_path = Some(p);
                }
            }
            if let Some(u) = app.get_webview_window("unlock") {
                let _ = u.unminimize();
                let _ = u.show();
                let _ = u.set_focus();
            }
        }))
        .manage(app_state.clone())
        .register_asynchronous_uri_scheme_protocol("media", move |_ctx, req, responder| {
            let method = req.method().clone();
            let uri_path = req.uri().path().to_string();
            let cors_origin = media_cors_origin(
                req.headers()
                    .get("origin")
                    .and_then(|v| v.to_str().ok()),
            );
            if method == tauri::http::Method::OPTIONS {
                let resp = tauri::http::Response::builder()
                    .status(204)
                    .header("Access-Control-Allow-Origin", cors_origin.as_str())
                    .header("Access-Control-Allow-Methods", "GET, HEAD, OPTIONS")
                    .header("Access-Control-Allow-Headers", "Range, Content-Type")
                    .header("Access-Control-Max-Age", "600")
                    .header("Vary", "Origin")
                    .header("Cache-Control", "no-store")
                    .body(Vec::new())
                    .unwrap();
                responder.respond(resp);
                return;
            }
            let range_hdr = req
                .headers()
                .get("range")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string());
            let proto = proto_state.clone();

            tauri::async_runtime::spawn_blocking(move || {
                if let Some(key) = uri_path.strip_prefix("/feed/") {
                    let resp = if let Some(asset) = proto.feed_mgr.get_or_fetch_media_arc(key) {
                        // Strict MIME allowlist for remote untrusted feed bytes (never serve SVG/HTML/JS inline!).
                        // If a CDN returns application/octet-stream, sniff safe binary media magic bytes so
                        // `X-Content-Type-Options: nosniff` never blocks valid images/videos from rendering.
                        let safe_mime: &str = {
                            let m = asset.mime.to_ascii_lowercase();
                            if (m.starts_with("image/") && m != "image/svg+xml")
                                || m.starts_with("video/")
                                || m.starts_with("audio/")
                            {
                                asset.mime.as_str()
                            } else {
                                let b = asset.bytes.as_slice();
                                if b.len() >= 3 && b[0] == 0xFF && b[1] == 0xD8 && b[2] == 0xFF {
                                    "image/jpeg"
                                } else if b.len() >= 8 && &b[..8] == b"\x89PNG\r\n\x1a\n" {
                                    "image/png"
                                } else if b.len() >= 6 && (&b[..6] == b"GIF87a" || &b[..6] == b"GIF89a") {
                                    "image/gif"
                                } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
                                    "image/webp"
                                } else if b.len() >= 4 && &b[..4] == b"\x1A\x45\xDF\xA3" {
                                    "video/webm"
                                } else if b.len() >= 12 && &b[4..8] == b"ftyp" {
                                    let brand = &b[8..12];
                                    if brand == b"avif" || brand == b"avis" {
                                        "image/avif"
                                    } else {
                                        "video/mp4"
                                    }
                                } else {
                                    "application/octet-stream"
                                }
                            }
                        };
                        let total = asset.bytes.len();
                        if let Some(rh) = range_hdr.as_deref() {
                            if let Some((start, end)) = parse_byte_range(rh, total) {
                                let slice = asset.bytes[start..=end].to_vec();
                                tauri::http::Response::builder()
                                    .status(206)
                                    .header("Content-Type", safe_mime)
                                    .header("X-Content-Type-Options", "nosniff")
                                    .header("Content-Security-Policy", "sandbox")
                                    .header("Accept-Ranges", "bytes")
                                    .header("Content-Range", format!("bytes {start}-{end}/{total}"))
                                    .header("Access-Control-Allow-Origin", cors_origin.as_str())
                                    .header("Access-Control-Expose-Headers", "Content-Range, Accept-Ranges, Content-Length, Content-Type")
                                    .header("Vary", "Origin")
                                    .header("Cache-Control", "no-store")
                                    .header("Pragma", "no-cache")
                                    .body(slice)
                                    .unwrap()
                            } else {
                                tauri::http::Response::builder()
                                    .status(416)
                                    .header("X-Content-Type-Options", "nosniff")
                                    .header("Content-Range", format!("bytes */{total}"))
                                    .header("Access-Control-Allow-Origin", cors_origin.as_str())
                                    .header("Vary", "Origin")
                                    .header("Cache-Control", "no-store")
                                    .body(Vec::new())
                                    .unwrap()
                            }
                        } else {
                            tauri::http::Response::builder()
                                .status(200)
                                .header("Content-Type", safe_mime)
                                .header("X-Content-Type-Options", "nosniff")
                                .header("Content-Security-Policy", "sandbox")
                                .header("Accept-Ranges", "bytes")
                                .header("Access-Control-Allow-Origin", cors_origin.as_str())
                                .header("Access-Control-Expose-Headers", "Content-Range, Accept-Ranges, Content-Length, Content-Type")
                                .header("Vary", "Origin")
                                .header("Cache-Control", "no-store")
                                .header("Pragma", "no-cache")
                                .body(asset.bytes.clone())
                                .unwrap()
                        }
                    } else {
                        tauri::http::Response::builder()
                            .status(404)
                            .header("X-Content-Type-Options", "nosniff")
                            .header("Access-Control-Allow-Origin", cors_origin.as_str())
                            .header("Vary", "Origin")
                            .header("Cache-Control", "no-store")
                            .body(Vec::new())
                            .unwrap()
                    };
                    responder.respond(resp);
                    return;
                }

                let (effective_uri, mount_root) = if let Some(rest) = uri_path.strip_prefix("/sb/") {
                    let m = proto
                        .standby_mount
                        .read()
                        .clone()
                        .or_else(|| proto.active_mount.read().clone());
                    (format!("/{rest}"), m)
                } else {
                    (uri_path.clone(), proto.active_mount.read().clone())
                };
                let Some(root) = mount_root else {
                    responder.respond(
                        tauri::http::Response::builder()
                            .status(403)
                            .header("X-Content-Type-Options", "nosniff")
                            .header("Access-Control-Allow-Origin", cors_origin.as_str())
                            .header("Vary", "Origin")
                            .header("Cache-Control", "no-store")
                            .body(Vec::new())
                            .unwrap(),
                    );
                    return;
                };

                let resp = match serve_media_path(&root, &effective_uri, range_hdr.as_deref()) {
                    MediaServeResult::Ok {
                        status,
                        mime,
                        body,
                        content_range,
                        ..
                    } => {
                        let is_html = mime.starts_with("text/html");
                        let is_thumb = effective_uri.starts_with("/thumb/");
                        let mut builder = tauri::http::Response::builder()
                            .status(status)
                            .header("Content-Type", mime)
                            .header("X-Content-Type-Options", "nosniff")
                            .header("Accept-Ranges", "bytes")
                            .header("Access-Control-Allow-Origin", cors_origin.as_str())
                            .header("Access-Control-Expose-Headers", "Content-Range, Accept-Ranges, Content-Length, Content-Type")
                            .header("Vary", "Origin");
                        if is_thumb {
                            // WebView2's profile (.lockedbooru/wv2) lives 100% inside RAM-only zeroized WinFsp,
                            // so private caching on tiny /thumb/ JPEGs keeps thumbnails instant across tab switches
                            // with zero plaintext ever touching real NTFS!
                            builder = builder.header("Cache-Control", "private, max-age=600");
                        } else {
                            builder = builder
                                .header("Cache-Control", "no-store")
                                .header("Pragma", "no-cache");
                        }
                        if is_html {
                            builder = builder.header(
                                "Content-Security-Policy",
                                "default-src 'self'; base-uri 'none'; form-action 'none'; connect-src 'self'; img-src 'self' data: blob:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval'",
                            );
                        }
                        if let Some(cr) = content_range {
                            builder = builder.header("Content-Range", cr);
                        }
                        builder.body(body).unwrap()
                    }
                    MediaServeResult::Forbidden => tauri::http::Response::builder()
                        .status(403)
                        .header("X-Content-Type-Options", "nosniff")
                        .header("Access-Control-Allow-Origin", cors_origin.as_str())
                        .header("Vary", "Origin")
                        .header("Cache-Control", "no-store")
                        .body(Vec::new())
                        .unwrap(),
                    MediaServeResult::NotFound => tauri::http::Response::builder()
                        .status(404)
                        .header("X-Content-Type-Options", "nosniff")
                        .header("Access-Control-Allow-Origin", cors_origin.as_str())
                        .header("Vary", "Origin")
                        .header("Cache-Control", "no-store")
                        .body(Vec::new())
                        .unwrap(),
                };
                responder.respond(resp);
            });
        })
        .setup(move |app| {
            // Unpack embedded single-file helpers & worker scripts once per build stamp
            let _ = runtime_pack::ensure_extracted();
            let handle = app.handle().clone();
            let lock_state = app.state::<AppState>().inner().clone();
            let hk_handle = app.handle().clone();
            lock_state.bundles.set_hotkey_callback(Arc::new(move |ev| {
                let target_win = hk_handle
                    .get_webview_window("library")
                    .or_else(|| hk_handle.get_webview_window("decoy-standby"))
                    .or_else(|| hk_handle.get_webview_window("decoy-live"));
                if let Some(lib) = target_win {
                    match ev {
                        BundleHotkeyEvent::ExeCaptured {
                            item_id,
                            title,
                            filename,
                            count,
                        } => {
                            let _ = lib.emit(
                                "bundle-screenshot-captured",
                                serde_json::json!({
                                    "item_id": item_id,
                                    "title": title,
                                    "filename": filename,
                                    "count": count,
                                }),
                            );
                        }
                        BundleHotkeyEvent::CaptureEmbedded { item_id } => {
                            let _ = lib.emit(
                                "bundle-hotkey-embed",
                                serde_json::json!({ "item_id": item_id }),
                            );
                        }
                        BundleHotkeyEvent::Error { message } => {
                            let _ = lib.emit(
                                "bundle-screenshot-error",
                                serde_json::json!({ "message": message }),
                            );
                        }
                    }
                }
            }));
            syslock::start_system_lock_watcher(Arc::new(move || {
                lock_state.lock_all(&handle, false);
            }));

            let attach_drop_events = |w: &tauri::WebviewWindow| {
                let w_clone = w.clone();
                w.on_window_event(move |ev| {
                    if let tauri::WindowEvent::DragDrop(dd) = ev {
                        match dd {
                            tauri::DragDropEvent::Enter { paths, .. } => {
                                let _ = w_clone.emit("locked-drop-enter", paths.len());
                            }
                            tauri::DragDropEvent::Leave => {
                                let _ = w_clone.emit("locked-drop-leave", ());
                            }
                            tauri::DragDropEvent::Drop { paths, .. } => {
                                let list: Vec<String> = paths
                                    .iter()
                                    .map(|p| p.to_string_lossy().to_string())
                                    .collect();
                                let _ = w_clone.emit("locked-drop-paths", list);
                            }
                            _ => {}
                        }
                    }
                });
            };

            let profile_dir = unlock_profile.clone();
            if initial_lfb.is_some() {
                let qwin = WebviewWindowBuilder::new(
                    app,
                    "quick-unlock",
                    WebviewUrl::App("unlock/quick.html".into()),
                )
                .title(format!("Unlock Container — v{}", env!("CARGO_PKG_VERSION")))
                .inner_size(460.0, 355.0)
                .min_inner_size(430.0, 320.0)
                .resizable(true)
                .background_color(tauri::window::Color(15, 17, 23, 255))
                .data_directory(profile_dir)
                .build()?;
                apply_window_icon(app.handle(), &qwin);
                attach_drop_events(&qwin);
            } else {
                let uwin = WebviewWindowBuilder::new(
                    app,
                    "unlock",
                    WebviewUrl::App("unlock/index.html".into()),
                )
                .title(format!("Personal Booru {} — Unlock", app_version_label()))
                .inner_size(640.0, 560.0)
                .background_color(tauri::window::Color(15, 17, 23, 255))
                .data_directory(profile_dir)
                .build()?;
                apply_window_icon(app.handle(), &uwin);
                attach_drop_events(&uwin);
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_known_containers,
            get_quick_unlock_path,
            get_locked_vault_drop_count,
            pick_locked_drop_paths,
            inspect_locked_drop_paths,
            drop_into_locked_container,
            cancel_locked_drop,
            resize_unlock_window,
            check_environment,
            install_winfsp,
            install_ffmpeg,
            install_ai_tagger,
            download_decoy_pack,
            set_lfb_association,
            pick_container_to_open,
            pick_container_to_create,
            list_decoy_themes,
            create_container,
            unlock_container,
            lock_container,
            trigger_panic_hotkey,
            change_password,
            set_vault_decoy,
            get_session_info,
            load_prefs,
            save_prefs,
            search_items,
            find_item_rank,
            list_matching_tags,
            get_item_detail,
            get_items_summary,
            set_item_meta,
            add_manual_tag,
            remove_tag,
            set_emphasis,
            record_vote,
            toggle_favourite,
            set_rotation,
            add_bookmark,
            delete_bookmark,
            set_loop,
            clear_loop,
            save_frame_inside_container,
            list_folders,
            create_folder,
            rename_folder,
            delete_folder,
            set_folder_rule,
            set_item_folder,
            list_open_similar,
            list_all_set_aside,
            resolve_similar,
            restore_set_aside,
            delete_item,
            init_session_tray,
            save_session_tray,
            clear_item_tags,
            clear_item_chapters,
            start_item_job,
            get_job_status,
            get_untagged_stats,
            start_job,
            stop_job,
            start_over,
            get_stall_status,
            check_python_env,
            list_feeds,
            upsert_feed,
            reorder_feeds,
            delete_feed,
            list_feed_sites,
            set_feeds_network,
            list_site_accounts,
            upsert_site_account,
            delete_site_account,
            fetch_feed_page,
            preview_browse_query,
            fetch_feed_manga_detail,
            save_feed_manga_to_vault,
            add_feed_post,
            get_feed_ingest_status,
            start_feed_ingest,
            cancel_feed_ingest,
            get_item_hover_frames,
            probe_item_media,
            trim_animated_item,
            open_external_url,
            add_via_dialog,
            add_paths,
            sync_unindexed_media,
            cancel_import,
            get_vault_storage_stats,
            compact_vault,
            list_unreadable,
            dismiss_unreadable,
            clear_all_unreadable,
            import_manga_path,
            import_manga_dialog,
            create_manga_from_items,
            get_manga_detail,
            update_manga_meta,
            reorder_manga_pages,
            import_bundle_path,
            import_bundle_dialog,
            get_bundle_info,
            launch_bundle,
            stop_bundle,
            open_bundle_folder,
            set_bundle_entry,
            set_bundle_cover_dialog,
            capture_bundle_screenshot,
            save_thumb_cache,
            save_bundle_screenshot_png_b64,
            list_swfs_needing_cover,
            delete_bundle_screenshot,
            set_bundle_cover_from_screenshot,
            set_bundle_embed_active,
            get_update_status,
            check_for_updates,
            download_update,
            install_and_restart_update,
        ])
        .build(tauri::generate_context!())
        .unwrap_or_else(|e| {
            #[cfg(windows)]
            {
                use std::ffi::OsStr;
                use std::os::windows::ffi::OsStrExt;
                use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
                let title: Vec<u16> = OsStr::new("Personal Booru — Startup Error")
                    .encode_wide()
                    .chain(Some(0))
                    .collect();
                let msg = format!(
                    "Personal Booru could not start.\n\nIf Microsoft Edge WebView2 Runtime is missing on this PC, download it from:\nhttps://developer.microsoft.com/en-us/microsoft-edge/webview2/\n\nDetails: {e}"
                );
                let body: Vec<u16> = OsStr::new(&msg).encode_wide().chain(Some(0)).collect();
                unsafe {
                    MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
                }
            }
            std::process::exit(1);
        })
        .run(move |_app, event| match event {
            tauri::RunEvent::ExitRequested { api, code, .. } => {
                if code.is_none()
                    && (exit_state.suppress_destroy_lock.load(Ordering::SeqCst)
                        || exit_state
                            .suppress_standby_destroy_lock
                            .load(Ordering::SeqCst))
                {
                    api.prevent_exit();
                }
            }
            tauri::RunEvent::Exit => {
                if exit_state.active_mount.read().is_some()
                    || exit_state.standby_mount.read().is_some()
                {
                    // Brief grace window so WebView2 child processes finish closing handles against
                    // the RAM-only WinFsp mount before unmount (prevents NTFS leftover directories).
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    let _ = exit_state.lock_host_only();
                }
                exit_state.cleanup_unlock_profile();
                // Sweep any non-reparse Crashpad stub directories recreated by WebView2 right after unmount.
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
                    let mnt_root = vault::dpapi::default_data_dir().join("mnt");
                    if let Ok(entries) = std::fs::read_dir(&mnt_root) {
                        for ent in entries.flatten() {
                            let p = ent.path();
                            if let Ok(sym) = std::fs::symlink_metadata(&p) {
                                if sym.is_dir() && (sym.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
                                    let _ = std::fs::remove_dir_all(&p);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        });
}
