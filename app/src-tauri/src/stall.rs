//! Live resource & stall monitor (non-blocking delta CPU + TTL-cached GPU telemetry).

use parking_lot::Mutex;
use serde::Serialize;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const GPU_CACHE_TTL: Duration = Duration::from_millis(2500);
const SAMPLE_CACHE_TTL: Duration = Duration::from_millis(1800);

static PREV_CPU: OnceLock<Mutex<Option<(u64, u64)>>> = OnceLock::new();
static GPU_CACHE: OnceLock<Mutex<Option<(Instant, Option<(u32, u32, u32)>)>>> = OnceLock::new();
static LAST_SAMPLE: OnceLock<Mutex<Option<(Instant, String, StallSample)>>> = OnceLock::new();

#[derive(Debug, Clone, Default, Serialize)]
pub struct StallSample {
    pub active: bool,
    pub cpu_pct: u32,
    pub mem_pct: u32,
    pub gpu_pct: Option<u32>,
    pub vram_used_mb: Option<u32>,
    pub vram_total_mb: Option<u32>,
    pub line: String,
}

#[cfg(windows)]
fn sample_mem_pct() -> u32 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 {
        status.dwMemoryLoad
    } else {
        0
    }
}

#[cfg(not(windows))]
fn sample_mem_pct() -> u32 {
    0
}

#[cfg(windows)]
fn sample_cpu_pct() -> u32 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    fn ft_u64(ft: FILETIME) -> u64 {
        ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
    }

    let (mut i, mut k, mut u): (FILETIME, FILETIME, FILETIME) = unsafe { std::mem::zeroed() };
    unsafe {
        if GetSystemTimes(&mut i, &mut k, &mut u) == 0 {
            return 0;
        }
    }
    let cur_idle = ft_u64(i);
    let cur_total = ft_u64(k).saturating_add(ft_u64(u));

    let cell = PREV_CPU.get_or_init(|| Mutex::new(None));
    let mut guard = cell.lock();
    let pct = if let Some((prev_idle, prev_total)) = *guard {
        let d_idle = cur_idle.saturating_sub(prev_idle);
        let d_total = cur_total.saturating_sub(prev_total);
        if d_total == 0 {
            0
        } else {
            (((d_total.saturating_sub(d_idle)) * 100) / d_total).min(100) as u32
        }
    } else {
        0
    };
    *guard = Some((cur_idle, cur_total));
    pct
}

#[cfg(not(windows))]
fn sample_cpu_pct() -> u32 {
    0
}

fn sample_gpu() -> Option<(u32, u32, u32)> {
    let mut cmd = Command::new("nvidia-smi");
    cmd.args([
        "--query-gpu=utilization.gpu,memory.used,memory.total",
        "--format=csv,noheader,nounits",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let first = line.lines().next()?.trim();
    let parts: Vec<&str> = first.split(',').map(|s| s.trim()).collect();
    if parts.len() < 3 {
        return None;
    }
    Some((
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ))
}

fn sample_gpu_cached() -> Option<(u32, u32, u32)> {
    let cell = GPU_CACHE.get_or_init(|| Mutex::new(None));
    {
        let guard = cell.lock();
        if let Some((ts, cached)) = *guard {
            if ts.elapsed() < GPU_CACHE_TTL {
                return cached;
            }
        }
    }
    let fresh = sample_gpu();
    *cell.lock() = Some((Instant::now(), fresh));
    fresh
}

pub fn sample_stall(
    job_running: bool,
    job_stage: &str,
    wait_cause: &str,
    wait_s: f64,
    feed_busy: bool,
) -> StallSample {
    let active = job_running || feed_busy;
    if !active {
        return StallSample::default();
    }
    let state_key = format!("{job_running}|{job_stage}|{wait_cause}|{feed_busy}");
    let sc = LAST_SAMPLE.get_or_init(|| Mutex::new(None));
    {
        let guard = sc.lock();
        if let Some((ts, ref k, ref s)) = *guard {
            if k == &state_key && ts.elapsed() < SAMPLE_CACHE_TTL {
                return s.clone();
            }
        }
    }
    let cpu = sample_cpu_pct();
    let mem = sample_mem_pct();
    let gpu = sample_gpu_cached();

    let mut parts = Vec::new();
    if job_running {
        if !wait_cause.is_empty() {
            parts.push(format!("Tagger: waiting on {wait_cause} ({wait_s:.0}s)"));
        } else if !job_stage.is_empty() {
            parts.push(format!("Tagger: {job_stage}"));
        } else {
            parts.push("Tagger: running".into());
        }
    }
    if feed_busy {
        parts.push("Browse: waiting on network".into());
    }

    if let Some((util, used, total)) = gpu {
        parts.push(format!("GPU {util}% ({used}/{total} MiB)"));
    }
    parts.push(format!("CPU {cpu}%"));
    parts.push(format!("RAM {mem}%"));

    let bottleneck = if !wait_cause.is_empty() {
        format!("waiting on {wait_cause}")
    } else if let Some((util, _, _)) = gpu {
        if util >= 85 {
            "GPU bound".into()
        } else if cpu >= 85 {
            "CPU bound".into()
        } else if feed_busy && !job_running {
            "network bound".into()
        } else {
            "I/O or model load".into()
        }
    } else if cpu >= 85 {
        "CPU bound".into()
    } else {
        "active".into()
    };
    parts.push(bottleneck);

    let sample = StallSample {
        active,
        cpu_pct: cpu,
        mem_pct: mem,
        gpu_pct: gpu.map(|g| g.0),
        vram_used_mb: gpu.map(|g| g.1),
        vram_total_mb: gpu.map(|g| g.2),
        line: parts.join(" · "),
    };
    *sc.lock() = Some((Instant::now(), state_key, sample.clone()));
    sample
}
