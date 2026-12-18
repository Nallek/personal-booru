use parking_lot::Mutex;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeroize::Zeroize;

pub const JOB_MUTEX_NAME: &str = "Local\\LockedBooruJob";
pub const BUSY_MESSAGE: &str = "another job is running; try again when it finishes";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JobCounters {
    pub scanned: u64,
    pub skipped: u64,
    pub errors: u64,
    pub set_aside: u64,
    pub videos: u64,
    pub frames_scored: u64,
    pub hashed: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JobSnapshot {
    pub running: bool,
    pub job_kind: String,
    pub stoppable: bool,
    pub stopping: bool,
    pub stage: String,
    #[serde(default)]
    pub detail: String,
    pub overall_done: u64,
    pub overall_total: u64,
    #[serde(default)]
    pub overall_unit: String,
    pub current_rel: String,
    pub current_kind: String,
    pub file_done: u64,
    pub file_total: u64,
    #[serde(default)]
    pub file_unit: String,
    pub counters: JobCounters,
    pub recent_item_ids: Vec<i64>,
    #[serde(default)]
    pub activity_log: Vec<String>,
    pub wait_cause: String,
    pub wait_s: f64,
    pub elapsed_ms: u64,
    pub last_outcome: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PythonEnvCheck {
    pub ok: bool,
    pub python_path: String,
    pub python_version: String,
    pub lbtagger_import: bool,
    pub torch_installed: bool,
    pub cuda_available: bool,
    pub gpu_name: String,
    pub error: String,
}

#[cfg(windows)]
struct WorkerJobGuard(windows_sys::Win32::Foundation::HANDLE);
#[cfg(windows)]
unsafe impl Send for WorkerJobGuard {}
#[cfg(windows)]
impl Drop for WorkerJobGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn attach_kill_on_close_job(child: &Child) -> Option<WorkerJobGuard> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok1 = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if ok1 == 0 {
            windows_sys::Win32::Foundation::CloseHandle(job);
            return None;
        }
        let ok2 = AssignProcessToJobObject(job, child.as_raw_handle() as _);
        if ok2 == 0 {
            windows_sys::Win32::Foundation::CloseHandle(job);
            return None;
        }
        Some(WorkerJobGuard(job))
    }
}

struct WarmWorker {
    mount_root: PathBuf,
    tmp_dir: PathBuf,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    #[cfg(windows)]
    _job: Option<WorkerJobGuard>,
}

impl WarmWorker {
    fn shutdown(mut self) {
        let _ = writeln!(self.stdin, "{{\"cmd\":\"quit\"}}");
        let _ = self.stdin.flush();
        drop(self.stdin);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                let _ = std::fs::remove_dir_all(&self.tmp_dir);
                return;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.tmp_dir);
    }
}

pub struct JobManager {
    snapshot: Arc<Mutex<JobSnapshot>>,
    started_at: Arc<Mutex<Option<Instant>>>,
    stop_file: Arc<Mutex<Option<PathBuf>>>,
    cancel_flag: Arc<AtomicBool>,
    active_pid: Arc<AtomicU32>,
    warm: Arc<Mutex<Option<WarmWorker>>>,
    pending_retag: Arc<Mutex<Option<PathBuf>>>,
}

impl Default for JobManager {
    fn default() -> Self {
        Self {
            snapshot: Arc::new(Mutex::new(JobSnapshot::default())),
            started_at: Arc::new(Mutex::new(None)),
            stop_file: Arc::new(Mutex::new(None)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            active_pid: Arc::new(AtomicU32::new(0)),
            warm: Arc::new(Mutex::new(None)),
            pending_retag: Arc::new(Mutex::new(None)),
        }
    }
}

struct JobMutexGuard {
    _file: std::fs::File,
}

impl JobMutexGuard {
    fn try_acquire() -> Result<Self, String> {
        let dir = vault::dpapi::default_data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let lock_path = dir.join("tagjob.lock");
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Exclusive OS file lock (share_mode = 0): safe to move across threads AND
            // automatically released by the Windows kernel if a process ever crashes/exits!
            let file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&lock_path)
                .map_err(|_| BUSY_MESSAGE.to_string())?;
            Ok(Self { _file: file })
        }
        #[cfg(not(windows))]
        {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(&lock_path)
                .map_err(|_| BUSY_MESSAGE.to_string())?;
            Ok(Self { _file: file })
        }
    }
}

pub fn locate_worker_root() -> PathBuf {
    if let Ok(p) = std::env::var("LOCKED_BOORU_WORKER_DIR") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return pb;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors() {
            let cand = anc.join("worker");
            if cand.join("lbtagger").exists() {
                return cand;
            }
        }
    }
    let cwd_cand = PathBuf::from("worker");
    if cwd_cand.join("lbtagger").exists() {
        return cwd_cand;
    }
    if let Some(embedded) = crate::runtime_pack::embedded_worker_root() {
        return embedded;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../worker")
}

pub fn locate_python_exe() -> PathBuf {
    if let Ok(p) = std::env::var("LOCKED_BOORU_PYTHON") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return pb;
        }
    }
    if let Some(managed) = crate::runtime_pack::managed_python_exe() {
        return managed;
    }
    let worker_root = locate_worker_root();
    if let Some(repo_root) = worker_root.parent() {
        let venv_py = repo_root.join(".venv").join("Scripts").join("python.exe");
        if venv_py.exists() {
            return venv_py;
        }
    }
    PathBuf::from("python")
}

pub fn check_python_env() -> PythonEnvCheck {
    let py = locate_python_exe();
    let worker_root = locate_worker_root();
    let mut cmd = Command::new(&py);
    cmd.args([
        "-c",
        "import json, sys; info={'py': sys.version.split()[0], 'lbtagger': False, 'torch': False, 'cuda': False, 'gpu': ''}\ntry:\n import lbtagger\n info['lbtagger']=True\nexcept Exception as e:\n info['err']=str(e)\ntry:\n import torch\n info['torch']=True\n info['cuda']=bool(torch.cuda.is_available())\n info['gpu']=torch.cuda.get_device_name(0) if info['cuda'] else ''\nexcept Exception:\n pass\nprint(json.dumps(info))",
    ])
    .env("PYTHONPATH", &worker_root)
    .env("PYTHONUTF8", "1")
    .env("PYTHONIOENCODING", "utf-8")
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }

    match cmd.output() {
        Ok(out) if out.status.success() => {
            let txt = String::from_utf8_lossy(&out.stdout);
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(txt.trim()) {
                let lb = v.get("lbtagger").and_then(|x| x.as_bool()).unwrap_or(false);
                return PythonEnvCheck {
                    ok: lb,
                    python_path: py.to_string_lossy().to_string(),
                    python_version: v.get("py").and_then(|x| x.as_str()).unwrap_or("").into(),
                    lbtagger_import: lb,
                    torch_installed: v.get("torch").and_then(|x| x.as_bool()).unwrap_or(false),
                    cuda_available: v.get("cuda").and_then(|x| x.as_bool()).unwrap_or(false),
                    gpu_name: v.get("gpu").and_then(|x| x.as_str()).unwrap_or("").into(),
                    error: v.get("err").and_then(|x| x.as_str()).unwrap_or("").into(),
                };
            }
            PythonEnvCheck {
                ok: false,
                python_path: py.to_string_lossy().to_string(),
                python_version: String::new(),
                lbtagger_import: false,
                torch_installed: false,
                cuda_available: false,
                gpu_name: String::new(),
                error: "invalid probe output".into(),
            }
        }
        Ok(out) => PythonEnvCheck {
            ok: false,
            python_path: py.to_string_lossy().to_string(),
            python_version: String::new(),
            lbtagger_import: false,
            torch_installed: false,
            cuda_available: false,
            gpu_name: String::new(),
            error: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        },
        Err(e) => PythonEnvCheck {
            ok: false,
            python_path: py.to_string_lossy().to_string(),
            python_version: String::new(),
            lbtagger_import: false,
            torch_installed: false,
            cuda_available: false,
            gpu_name: String::new(),
            error: e.to_string(),
        },
    }
}

impl JobManager {
    pub fn snapshot(&self) -> JobSnapshot {
        let mut s = self.snapshot.lock().clone();
        if s.running {
            if let Some(t0) = *self.started_at.lock() {
                s.elapsed_ms = t0.elapsed().as_millis() as u64;
            }
        }
        s
    }

    pub fn is_running(&self) -> bool {
        self.snapshot.lock().running
    }

    /// Starts an incremental tag job immediately, or queues one to run automatically
    /// on the same warm worker as soon as the currently running job finishes.
    pub fn start_or_queue_tag(&self, mount_root: PathBuf) -> Result<(), String> {
        if self.is_running() {
            *self.pending_retag.lock() = Some(mount_root);
            return Ok(());
        }
        match self.start_job(mount_root.clone(), "tag", None, true, None) {
            Ok(()) => Ok(()),
            Err(e) if e == BUSY_MESSAGE => {
                *self.pending_retag.lock() = Some(mount_root);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// Cleanly terminates any warm idle worker process (called before locking/unmounting).
    pub fn shutdown_warm_worker(&self) {
        *self.pending_retag.lock() = None;
        if let Some(w) = self.warm.lock().take() {
            w.shutdown();
        }
    }

    /// Immediately wipes & zeroizes the in-memory job snapshot (called on lock & panic switch
    /// so no real-vault filenames, paths, or counts survive into a decoy session).
    pub fn reset_snapshot(&self) {
        *self.pending_retag.lock() = None;
        *self.started_at.lock() = None;
        let mut s = self.snapshot.lock();
        s.job_kind.zeroize();
        s.stage.zeroize();
        s.detail.zeroize();
        s.current_rel.zeroize();
        s.current_kind.zeroize();
        s.wait_cause.zeroize();
        s.last_outcome.zeroize();
        for line in &mut s.activity_log {
            line.zeroize();
        }
        *s = JobSnapshot::default();
    }

    /// Immediately terminates any active running Python worker process (used by panic switch
    /// and lock timeout fallback so shutdown completes in < 1 s even mid-model-load).
    pub fn force_kill_active(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
        *self.pending_retag.lock() = None;
        if let Some(ref sf) = *self.stop_file.lock() {
            let _ = std::fs::write(sf, b"stop");
        }
        let pid = self.active_pid.load(Ordering::SeqCst);
        if pid != 0 {
            #[cfg(windows)]
            unsafe {
                use windows_sys::Win32::Foundation::CloseHandle;
                use windows_sys::Win32::System::Threading::{
                    OpenProcess, TerminateProcess, PROCESS_TERMINATE,
                };
                let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
                if !h.is_null() {
                    let _ = TerminateProcess(h, 1);
                    let _ = CloseHandle(h);
                }
            }
        }
        if let Some(mut w) = self.warm.lock().take() {
            let _ = w.child.kill();
            let _ = w.child.wait();
            let _ = std::fs::remove_dir_all(&w.tmp_dir);
        }
    }

    pub fn request_stop(&self) -> Result<(), String> {
        let mut snap = self.snapshot.lock();
        if !snap.running {
            return Ok(());
        }
        if !snap.stoppable {
            return Err("this job cannot be stopped".into());
        }
        snap.stopping = true;
        snap.stage = "Stopping after the current item...".into();
        drop(snap);

        self.cancel_flag.store(true, Ordering::SeqCst);
        if let Some(ref sf) = *self.stop_file.lock() {
            let _ = std::fs::write(sf, b"stop");
        }
        Ok(())
    }

    pub fn start_job(
        &self,
        mount_root: PathBuf,
        cmd_name: &str,
        extra_payload: Option<serde_json::Value>,
        stoppable: bool,
        on_update: Option<Arc<dyn Fn(JobSnapshot) + Send + Sync>>,
    ) -> Result<(), String> {
        {
            let snap = self.snapshot.lock();
            if snap.running {
                return Err(BUSY_MESSAGE.into());
            }
        }

        let mutex_guard = JobMutexGuard::try_acquire()?;

        self.cancel_flag.store(false, Ordering::SeqCst);

        let t0_start = Instant::now();
        *self.started_at.lock() = Some(t0_start);
        {
            let mut snap = self.snapshot.lock();
            *snap = JobSnapshot {
                running: true,
                job_kind: cmd_name.to_string(),
                stoppable,
                stopping: false,
                stage: friendly_stage_label(cmd_name).into(),
                detail: "Initializing AI worker…".into(),
                activity_log: vec![format!("[0:00] Started {}", friendly_stage_label(cmd_name).to_lowercase())],
                ..Default::default()
            };
        }

        let snap_arc = Arc::clone(&self.snapshot);
        let started_arc = Arc::clone(&self.started_at);
        let stop_arc = Arc::clone(&self.stop_file);
        let cancel_arc = Arc::clone(&self.cancel_flag);
        let active_pid_arc = Arc::clone(&self.active_pid);
        let warm_arc = Arc::clone(&self.warm);
        let pending_arc = Arc::clone(&self.pending_retag);
        let cmd_owned = cmd_name.to_string();

        std::thread::Builder::new()
            .name(format!("lb-job-{cmd_owned}"))
            .spawn(move || {
                let _guard = mutex_guard;
                let t0 = t0_start;

                let spawn_worker = |mroot: &PathBuf| -> Result<WarmWorker, String> {
                    // Never recreate a mount directory on plain NTFS after vault lock/unmount!
                    // Note: Rust's symlink_metadata().is_dir() returns false for Windows reparse/mount points,
                    // so inspect raw Win32 attributes (DIRECTORY | REPARSE_POINT) and verify metadata() resolves.
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::MetadataExt;
                        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
                        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
                        let is_reparse_dir = std::fs::symlink_metadata(mroot)
                            .map(|m| {
                                let a = m.file_attributes();
                                (a & FILE_ATTRIBUTE_DIRECTORY) != 0
                                    && (a & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                            })
                            .unwrap_or(false);
                        let resolves_dir = std::fs::metadata(mroot)
                            .map(|m| m.is_dir())
                            .unwrap_or(false);
                        if !is_reparse_dir || !resolves_dir {
                            return Err("vault mount is no longer active".into());
                        }
                    }
                    let mut rand_hex = [0u8; 6];
                    OsRng.fill_bytes(&mut rand_hex);
                    let tmp_dir = mroot
                        .join(".lockedbooru")
                        .join("tmp")
                        .join(hex::encode(rand_hex));
                    std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
                    let py = locate_python_exe();
                    let worker_root = locate_worker_root();
                    let mut proc_cmd = Command::new(&py);
                    proc_cmd
                        .args(["-P", "-u", "-m", "lbtagger", "worker"])
                        .current_dir(&worker_root)
                        .env("PYTHONPATH", &worker_root)
                        .env("PYTHONUTF8", "1")
                        .env("PYTHONIOENCODING", "utf-8")
                        .env("TEMP", &tmp_dir)
                        .env("TMP", &tmp_dir)
                        .env("PYTHONDONTWRITEBYTECODE", "1")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null());
                    let ff_bin = crate::runtime_pack::managed_ffmpeg_bin_dir();
                    if ff_bin.is_dir() {
                        let cur_path = std::env::var_os("PATH").unwrap_or_default();
                        let mut paths = vec![ff_bin];
                        paths.extend(std::env::split_paths(&cur_path));
                        if let Ok(joined) = std::env::join_paths(paths) {
                            proc_cmd.env("PATH", joined);
                        }
                    }
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        // BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW
                        proc_cmd.creation_flags(0x00004000 | 0x08000000);
                    }
                    let mut child = proc_cmd.spawn().map_err(|e| e.to_string())?;
                    // Record PID immediately (before blocking on hello banner) so force_kill_active can always terminate a hung startup!
                    active_pid_arc.store(child.id(), Ordering::SeqCst);
                    #[cfg(windows)]
                    let _job = attach_kill_on_close_job(&child);
                    let stdin = child.stdin.take().ok_or_else(|| "no worker stdin".to_string())?;
                    let stdout = child.stdout.take().ok_or_else(|| "no worker stdout".to_string())?;
                    let mut reader = BufReader::new(stdout);
                    // Consume initial `hello` banner line (lossy UTF-8 so non-UTF-8 bytes never break)
                    let mut hello_buf = Vec::new();
                    let _ = reader.read_until(b'\n', &mut hello_buf);
                    Ok(WarmWorker {
                        mount_root: mroot.clone(),
                        tmp_dir,
                        child,
                        stdin,
                        stdout: reader,
                        #[cfg(windows)]
                        _job,
                    })
                };

                // Reuse warm worker for the same mount if still alive; otherwise spawn fresh
                let mut worker_opt = warm_arc.lock().take().and_then(|mut w| {
                    if w.mount_root == mount_root && w.child.try_wait().ok().flatten().is_none() {
                        Some(w)
                    } else {
                        w.shutdown();
                        None
                    }
                });

                let mut cur_cmd = cmd_owned;
                let mut cur_payload = extra_payload;
                let mut cur_mount = mount_root;

                loop {
                    let mut worker = match worker_opt.take() {
                        Some(w) => {
                            let mut s = snap_arc.lock();
                            s.detail = "Connected to warm AI worker — starting task…".into();
                            w
                        }
                        None => {
                            {
                                let mut s = snap_arc.lock();
                                s.detail = "Launching Python AI worker process…".into();
                            }
                            match spawn_worker(&cur_mount) {
                                Ok(w) => {
                                    let mut s = snap_arc.lock();
                                    let ms = t0.elapsed().as_millis() as u64;
                                    s.elapsed_ms = ms;
                                    s.detail = "AI worker ready — starting task…".into();
                                    push_activity_log(&mut s, ms, "Python AI worker ready");
                                    w
                                }
                                Err(e) => {
                                    let mut s = snap_arc.lock();
                                    s.running = false;
                                    s.stage = format!("Failed to start worker: {e}");
                                    s.detail = e;
                                    s.last_outcome = "error".into();
                                    break;
                                }
                            }
                        }
                    };

                    active_pid_arc.store(worker.child.id(), Ordering::SeqCst);
                    if cancel_arc.load(Ordering::SeqCst) {
                        let _ = worker.child.kill();
                        let _ = worker.child.wait();
                        let _ = std::fs::remove_dir_all(&worker.tmp_dir);
                        active_pid_arc.store(0, Ordering::SeqCst);
                        break;
                    }

                    let mut sf_hex = [0u8; 4];
                    OsRng.fill_bytes(&mut sf_hex);
                    let stop_path = worker.tmp_dir.join(format!("stop_{}.flag", hex::encode(sf_hex)));
                    let _ = std::fs::remove_file(&stop_path);
                    *stop_arc.lock() = Some(stop_path.clone());

                    let mut payload = cur_payload.take().unwrap_or_else(|| serde_json::json!({}));
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert("cmd".into(), serde_json::json!(cur_cmd));
                        obj.insert(
                            "folder".into(),
                            serde_json::json!(cur_mount.to_string_lossy()),
                        );
                        obj.insert(
                            "stop_file".into(),
                            serde_json::json!(stop_path.to_string_lossy()),
                        );
                        if cur_cmd == "tag" && !obj.contains_key("batch_size") {
                            obj.insert("batch_size".into(), serde_json::json!(24));
                        }
                    }
                    let write_ok = writeln!(worker.stdin, "{}", payload).is_ok()
                        && worker.stdin.flush().is_ok();

                    let mut finished_cleanly = false;
                    let mut stop_deadline: Option<Instant> = None;

                    if write_ok {
                        let mut raw_buf = Vec::new();
                        loop {
                            raw_buf.clear();
                            let n = worker.stdout.read_until(b'\n', &mut raw_buf).unwrap_or(0);
                            if n == 0 {
                                break; // Worker exited unexpectedly (EOF)
                            }
                            let line = String::from_utf8_lossy(&raw_buf);
                            if cancel_arc.load(Ordering::SeqCst) {
                                if stop_deadline.is_none() {
                                    stop_deadline = Some(Instant::now() + Duration::from_secs(15));
                                    let _ = writeln!(worker.stdin, "{{\"cmd\":\"stop\"}}");
                                    let _ = worker.stdin.flush();
                                } else if let Some(dl) = stop_deadline {
                                    if Instant::now() > dl {
                                        let _ = worker.child.kill();
                                        break;
                                    }
                                }
                            }
                            if let Ok(ev) = serde_json::from_str::<serde_json::Value>(&line) {
                                let mut s = snap_arc.lock();
                                s.elapsed_ms = t0.elapsed().as_millis() as u64;
                                apply_worker_event(&mut s, &ev);
                                let cloned = s.clone();
                                drop(s);
                                if let Some(ref cb) = on_update {
                                    cb(cloned);
                                }
                                if ev.get("event").and_then(|v| v.as_str()) == Some("finished") {
                                    finished_cleanly = true;
                                    break;
                                }
                            }
                        }
                    }

                    let _ = std::fs::remove_file(&stop_path);
                    *stop_arc.lock() = None;
                    active_pid_arc.store(0, Ordering::SeqCst);

                    if finished_cleanly && worker.child.try_wait().ok().flatten().is_none() {
                        // If new files arrived while this job was running (and user didn't stop),
                        // immediately run an incremental tag pass on the SAME warm worker!
                        if !cancel_arc.load(Ordering::SeqCst) {
                            if let Some(next_mount) = pending_arc.lock().take() {
                                if next_mount == worker.mount_root {
                                    cur_mount = next_mount;
                                    cur_cmd = "tag".into();
                                    cur_payload = None;
                                    worker_opt = Some(worker);
                                    let mut s = snap_arc.lock();
                                    s.job_kind = "tag".into();
                                    s.stage = "Tagging newly added files".into();
                                    drop(s);
                                    continue;
                                }
                            }
                        }
                        // Keep worker warm for instant subsequent tag/chapter/dupes jobs!
                        *warm_arc.lock() = Some(worker);
                    } else {
                        let _ = worker.child.kill();
                        let _ = worker.child.wait();
                        let _ = std::fs::remove_dir_all(&worker.tmp_dir);
                        if !finished_cleanly && !cancel_arc.load(Ordering::SeqCst) {
                            let mut s = snap_arc.lock();
                            let ms = t0.elapsed().as_millis() as u64;
                            s.elapsed_ms = ms;
                            s.last_outcome = "error".into();
                            s.stage = "Worker exited unexpectedly".into();
                            s.detail = "AI worker process exited before completing the task.".into();
                            push_activity_log(&mut s, ms, "AI worker exited unexpectedly");
                        }
                    }
                    break;
                }

                let mut s = snap_arc.lock();
                s.running = false;
                s.stopping = false;
                s.elapsed_ms = t0.elapsed().as_millis() as u64;
                *started_arc.lock() = None;
                if s.last_outcome.is_empty() {
                    s.last_outcome = "ok".into();
                }
                let cloned = s.clone();
                drop(s);
                if let Some(ref cb) = on_update {
                    cb(cloned);
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(())
    }
}

fn friendly_stage_label(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "scan" => "Scanning vault files".into(),
        "tag" => "Tagging media".into(),
        "chapter" | "chapters" => "Detecting video chapters".into(),
        "dupes" => "Scanning for duplicates".into(),
        "import_lbt" => "Importing pre-tagged items".into(),
        "clear" | "start_over" => "Resetting index".into(),
        _ => raw.trim().to_string(),
    }
}

fn fmt_elapsed_stamp(ms: u64) -> String {
    let sec = ms / 1000;
    format!("{}:{:02}", sec / 60, sec % 60)
}

fn push_activity_log(s: &mut JobSnapshot, ms: u64, msg: &str) {
    let clean = msg.trim();
    if clean.is_empty() {
        return;
    }
    let line = format!("[{}] {}", fmt_elapsed_stamp(ms), clean);
    if s.activity_log.last().map(|x| x.as_str()) == Some(line.as_str()) {
        return;
    }
    s.activity_log.push(line);
    if s.activity_log.len() > 14 {
        let excess = s.activity_log.len() - 14;
        s.activity_log.drain(0..excess);
    }
}

fn apply_worker_event(s: &mut JobSnapshot, ev: &serde_json::Value) {
    let kind = ev.get("event").and_then(|v| v.as_str()).unwrap_or("");
    let ms = s.elapsed_ms;
    match kind {
        "stage" => {
            if let Some(msg) = ev.get("stage").and_then(|v| v.as_str()) {
                if !s.stopping {
                    let nice = friendly_stage_label(msg);
                    s.stage = nice.to_string();
                }
            }
            s.wait_cause.clear();
        }
        "detail" => {
            if let Some(msg) = ev.get("detail").and_then(|v| v.as_str()) {
                if !s.stopping {
                    s.detail = msg.to_string();
                }
            }
        }
        "log" => {
            if let Some(msg) = ev.get("message").and_then(|v| v.as_str()) {
                push_activity_log(s, ms, msg);
            }
        }
        "total" => {
            s.overall_total = ev.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
            if let Some(u) = ev.get("unit").and_then(|v| v.as_str()) {
                s.overall_unit = u.to_string();
            }
        }
        "progress" => {
            s.overall_done = ev.get("done").and_then(|v| v.as_u64()).unwrap_or(s.overall_done);
            if let Some(t) = ev.get("total").and_then(|v| v.as_u64()) {
                s.overall_total = t;
            }
        }
        "start" => {
            s.current_rel = ev.get("rel").and_then(|v| v.as_str()).unwrap_or("").into();
            s.current_kind = ev.get("kind").and_then(|v| v.as_str()).unwrap_or("").into();
            s.file_done = 0;
            s.file_total = 0;
            s.file_unit.clear();
        }
        "file" => {
            s.file_done = ev.get("done").and_then(|v| v.as_u64()).unwrap_or(0);
            s.file_total = ev.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
            if let Some(u) = ev.get("unit").and_then(|v| v.as_str()) {
                s.file_unit = u.to_string();
            }
            if let Some(fd) = ev.get("frames_delta").and_then(|v| v.as_u64()) {
                s.counters.frames_scored += fd;
            }
        }
        "item" => {
            if let Some(id) = ev.get("item_id").and_then(|v| v.as_i64()) {
                s.recent_item_ids.retain(|&x| x != id);
                s.recent_item_ids.insert(0, id);
                s.recent_item_ids.truncate(24);
            }
            s.counters.scanned += 1;
            s.counters.hashed += 1;
            if ev.get("kind").and_then(|v| v.as_str()) == Some("video") {
                s.counters.videos += 1;
            }
            if let Some(fr) = ev.get("frames").and_then(|v| v.as_u64()) {
                s.counters.frames_scored += fr;
            }
        }
        "aside" => {
            let delta = ev.get("count").and_then(|v| v.as_u64()).unwrap_or(1);
            s.counters.set_aside += delta;
        }
        "wait" => {
            s.wait_cause = ev.get("cause").and_then(|v| v.as_str()).unwrap_or("").into();
            s.wait_s = ev.get("s").and_then(|v| v.as_f64()).unwrap_or(0.0);
        }
        "finished" => {
            s.last_outcome = ev
                .get("outcome")
                .and_then(|v| v.as_str())
                .unwrap_or("ok")
                .into();
            if let Some(sum) = ev.get("summary") {
                if let Some(v) = sum
                    .get("scanned")
                    .or_else(|| sum.get("tagged"))
                    .and_then(|x| x.as_u64())
                {
                    s.counters.scanned = v;
                }
                if let Some(v) = sum.get("skipped").and_then(|x| x.as_u64()) {
                    s.counters.skipped = v;
                }
                if let Some(v) = sum
                    .get("errors")
                    .or_else(|| sum.get("unreadable"))
                    .and_then(|x| x.as_u64())
                {
                    s.counters.errors = v;
                }
                if let Some(v) = sum
                    .get("set_aside")
                    .or_else(|| sum.get("aside"))
                    .and_then(|x| x.as_u64())
                {
                    s.counters.set_aside = v;
                }
                if let Some(v) = sum.get("videos").and_then(|x| x.as_u64()) {
                    s.counters.videos = v;
                }
                if let Some(v) = sum.get("frames_scored").and_then(|x| x.as_u64()) {
                    s.counters.frames_scored = v;
                }
                if let Some(v) = sum
                    .get("hashed")
                    .or_else(|| sum.get("tagged"))
                    .and_then(|x| x.as_u64())
                {
                    s.counters.hashed = v;
                }
            }
            let err_txt = ev
                .get("summary")
                .and_then(|sum| sum.get("error").and_then(|x| x.as_str()))
                .unwrap_or("");
            if s.last_outcome == "error" {
                s.stage = "Error".into();
                s.detail = if err_txt.is_empty() {
                    "AI worker encountered an error.".into()
                } else {
                    format!("Worker error: {err_txt}")
                };
                push_activity_log(s, ms, &format!("Error: {}", if err_txt.is_empty() { "unknown error" } else { err_txt }));
            } else {
                s.stage = if s.last_outcome == "stopped" {
                    "Stopped".into()
                } else {
                    "Finished".into()
                };
                s.detail = if s.last_outcome == "stopped" {
                    "Stopped by user.".into()
                } else {
                    format!("Completed in {}.", fmt_elapsed_stamp(ms))
                };
                push_activity_log(
                    s,
                    ms,
                    if s.last_outcome == "stopped" { "Job stopped" } else { "Job finished" },
                );
            }
        }
        _ => {}
    }
}
