//! In-app one-click environment checks & on-demand component installers.
//!
//! Keeps Personal Booru a lean single-file download (~32 MB) while letting end users
//! install WinFsp, FFmpeg, the Python AI Tagger (CUDA or CPU via standalone `uv`),
//! Decoy Vault Packs, and `.lfb` file associations with one click and zero terminal commands.

use crate::runtime_pack;
use crate::tagjob;
use flate2::read::DeflateDecoder;
use serde::Serialize;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;
use vault::dpapi;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const DEFAULT_DECOY_RELEASE_BASE: &str =
    "https://github.com/Nallek/personal-booru/releases/download/decoys-v1";

#[derive(Debug, Clone, Serialize)]
pub struct EnvStatusDto {
    pub winfsp_installed: bool,
    pub ffmpeg_installed: bool,
    pub ai_ready: bool,
    pub ai_cuda: bool,
    pub ai_gpu_name: String,
    pub nvidia_gpu_detected: bool,
    pub nvidia_gpu_name: String,
    pub installed_decoys: Vec<String>,
    pub lfb_registered: bool,
    pub single_file_embedded: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SetupProgressEvent {
    pub component: String,
    pub stage: String,
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub active: bool,
    pub ok: bool,
    pub error: Option<String>,
}

fn silent_cmd(bin: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn build_http_agent() -> Result<ureq::Agent, String> {
    let tls = ureq::native_tls::TlsConnector::new()
        .map_err(|e| format!("TLS init failed: {e}"))?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(tls))
        .redirects(0)
        .timeout_connect(Duration::from_secs(12))
        .timeout_read(Duration::from_secs(60))
        .user_agent(&format!("PersonalBooru/{}", env!("CARGO_PKG_VERSION")))
        .build())
}

/// Strictly enforces HTTPS on the initial URL and every redirect hop (blocks HTTPS->HTTP downgrades).
fn get_https_only(agent: &ureq::Agent, initial_url: &str, accept: Option<&str>) -> Result<ureq::Response, String> {
    let mut current = Url::parse(initial_url).map_err(|e| format!("Invalid URL: {e}"))?;
    if current.scheme() != "https" {
        return Err("Refused non-HTTPS download URL.".into());
    }
    for _ in 0..=6 {
        let mut req = agent.get(current.as_str());
        if let Some(acc) = accept {
            req = req.set("Accept", acc);
        }
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => return Err(format!("Server returned HTTP {code}")),
            Err(e) => return Err(format!("Download failed: {e}")),
        };
        if matches!(resp.status(), 301 | 302 | 303 | 307 | 308) {
            let loc = resp
                .header("Location")
                .ok_or_else(|| "Redirect missing Location header.".to_string())?;
            let next = current
                .join(loc)
                .map_err(|e| format!("Invalid redirect URL: {e}"))?;
            if next.scheme() != "https" {
                return Err("Refused insecure HTTPS-to-HTTP redirect.".into());
            }
            current = next;
            continue;
        }
        return Ok(resp);
    }
    Err("Too many redirects.".into())
}

/// Pure-Rust ZIP extractor (Stored=0 and Deflate=8) extracting ONLY explicitly allowlisted
/// leaf filenames into `dst_dir` with strict output size caps — zero PowerShell / zero injection.
pub fn extract_named_zip_files(
    zip_path: &Path,
    dst_dir: &Path,
    allowed_names: &[&str],
    max_file_bytes: u64,
) -> Result<Vec<PathBuf>, String> {
    let mut f = File::open(zip_path).map_err(|e| format!("Cannot open ZIP: {e}"))?;
    let file_len = f.metadata().map_err(|e| e.to_string())?.len();
    if file_len < 22 {
        return Err("Archive is too small or invalid ZIP.".into());
    }
    let tail_len = file_len.min(65557) as usize;
    f.seek(SeekFrom::Start(file_len - tail_len as u64))
        .map_err(|e| e.to_string())?;
    let mut tail = vec![0u8; tail_len];
    f.read_exact(&mut tail).map_err(|e| e.to_string())?;

    let mut eocd = None;
    for i in (0..=tail.len().saturating_sub(22)).rev() {
        if tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06] {
            eocd = Some(i);
            break;
        }
    }
    let epos = eocd.ok_or_else(|| "Invalid ZIP archive (missing EOCD).".to_string())?;
    let cd_size = u32::from_le_bytes(tail[epos + 12..epos + 16].try_into().unwrap()) as u64;
    let cd_off = u32::from_le_bytes(tail[epos + 16..epos + 20].try_into().unwrap()) as u64;
    if cd_off + cd_size > file_len || cd_size > 32 * 1024 * 1024 {
        return Err("ZIP central directory out of bounds.".into());
    }

    f.seek(SeekFrom::Start(cd_off)).map_err(|e| e.to_string())?;
    let mut cd = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd).map_err(|e| e.to_string())?;

    std::fs::create_dir_all(dst_dir).map_err(|e| e.to_string())?;
    let mut extracted = Vec::new();
    let mut pos = 0usize;
    while pos + 46 <= cd.len() {
        if cd[pos..pos + 4] != [0x50, 0x4b, 0x01, 0x02] {
            break;
        }
        let method = u16::from_le_bytes(cd[pos + 10..pos + 12].try_into().unwrap());
        let comp_sz = u32::from_le_bytes(cd[pos + 20..pos + 24].try_into().unwrap()) as u64;
        let uncomp_sz = u32::from_le_bytes(cd[pos + 24..pos + 28].try_into().unwrap()) as u64;
        let name_len = u16::from_le_bytes(cd[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(cd[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let comment_len = u16::from_le_bytes(cd[pos + 32..pos + 34].try_into().unwrap()) as usize;
        let local_off = u32::from_le_bytes(cd[pos + 42..pos + 46].try_into().unwrap()) as u64;
        if pos + 46 + name_len > cd.len() {
            break;
        }
        let raw_name = String::from_utf8_lossy(&cd[pos + 46..pos + 46 + name_len]).to_string();
        pos += 46 + name_len + extra_len + comment_len;

        if raw_name.ends_with('/') || raw_name.ends_with('\\') {
            continue;
        }
        let leaf = raw_name
            .rsplit(|c| c == '/' || c == '\\')
            .next()
            .unwrap_or("");
        let Some(matched_name) = allowed_names
            .iter()
            .find(|&&a| a.eq_ignore_ascii_case(leaf))
            .copied()
        else {
            continue;
        };
        if uncomp_sz > max_file_bytes || comp_sz > max_file_bytes {
            return Err(format!("ZIP entry {matched_name} exceeds safety size limit."));
        }

        // Read local file header to find exact compressed payload offset
        f.seek(SeekFrom::Start(local_off)).map_err(|e| e.to_string())?;
        let mut lh = [0u8; 30];
        f.read_exact(&mut lh).map_err(|e| e.to_string())?;
        if lh[0..4] != [0x50, 0x4b, 0x03, 0x04] {
            return Err("Invalid ZIP local file header.".into());
        }
        let lh_name = u16::from_le_bytes(lh[26..28].try_into().unwrap()) as u64;
        let lh_extra = u16::from_le_bytes(lh[28..30].try_into().unwrap()) as u64;
        let data_off = local_off + 30 + lh_name + lh_extra;
        if data_off + comp_sz > file_len {
            return Err("ZIP entry data out of bounds.".into());
        }
        f.seek(SeekFrom::Start(data_off)).map_err(|e| e.to_string())?;

        let dst_path = dst_dir.join(matched_name);
        let tmp_path = dst_dir.join(format!("{matched_name}.part"));
        let mut out = File::create(&tmp_path).map_err(|e| e.to_string())?;
        let mut limited = (&f).take(comp_sz);
        let written = match method {
            0 => std::io::copy(&mut limited, &mut out).map_err(|e| e.to_string())?,
            8 => {
                let mut dec = DeflateDecoder::new(limited).take(max_file_bytes + 1);
                let n = std::io::copy(&mut dec, &mut out).map_err(|e| e.to_string())?;
                if n > max_file_bytes {
                    drop(out);
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err("Decompressed ZIP entry exceeded safety limit.".into());
                }
                n
            }
            other => {
                drop(out);
                let _ = std::fs::remove_file(&tmp_path);
                return Err(format!("Unsupported ZIP compression method {other}"));
            }
        };
        out.flush().map_err(|e| e.to_string())?;
        drop(out);
        if written == 0 {
            let _ = std::fs::remove_file(&tmp_path);
            continue;
        }
        let _ = std::fs::remove_file(&dst_path);
        std::fs::rename(&tmp_path, &dst_path).map_err(|e| e.to_string())?;
        extracted.push(dst_path);
    }
    Ok(extracted)
}

pub fn is_winfsp_installed() -> bool {
    let candidates = [
        r"C:\Program Files (x86)\WinFsp\bin\winfsp-x64.dll",
        r"C:\Program Files\WinFsp\bin\winfsp-x64.dll",
        r"C:\Program Files (x86)\WinFsp\bin\winfsp-a64.dll",
    ];
    candidates.iter().any(|p| Path::new(p).is_file())
}

pub fn is_ffmpeg_installed() -> bool {
    if runtime_pack::managed_ffmpeg_exe().is_some() {
        return true;
    }
    silent_cmd("where.exe")
        .arg("ffmpeg.exe")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn detect_nvidia_gpu() -> (bool, String) {
    let out = silent_cmd("nvidia-smi")
        .args(["--query-gpu=name", "--format=csv,noheader"])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let name = String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            (!name.is_empty(), name)
        }
        _ => (false, String::new()),
    }
}

pub fn list_installed_decoys() -> Vec<String> {
    let themes = ["cats", "nature", "sfw-assorted", "sfw-anime"];
    let mut dirs = vec![
        runtime_pack::managed_decoys_dir(),
        dpapi::default_data_dir().join("bin").join("decoys"),
    ];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            dirs.push(d.join("decoys"));
            if let Some(p2) = d.parent().and_then(|p| p.parent()) {
                dirs.push(p2.join("app").join("decoys"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("app").join("decoys"));
        dirs.push(cwd.join("decoys"));
    }

    let mut found = Vec::new();
    for t in themes {
        let fname = format!("{t}.lfb");
        if dirs.iter().any(|d| d.join(&fname).is_file()) {
            found.push(t.to_string());
        }
    }
    found
}

#[cfg(windows)]
pub fn is_lfb_registered() -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    };
    let sub: Vec<u16> = OsStr::new(r"Software\Classes\.lfb")
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    let st = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut hkey) };
    if st == 0 {
        unsafe { RegCloseKey(hkey) };
        true
    } else {
        false
    }
}

#[cfg(not(windows))]
pub fn is_lfb_registered() -> bool {
    false
}

#[cfg(windows)]
pub fn set_lfb_association(enable: bool) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }
    fn set_sz(subkey: &str, name: Option<&str>, val: &str) -> Result<(), String> {
        let wsub = to_wide(subkey);
        let mut hkey: HKEY = std::ptr::null_mut();
        let st = unsafe {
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
        if st != 0 {
            return Err(format!("RegCreateKeyExW({subkey}) failed: {st}"));
        }
        let wname = name.map(to_wide);
        let wval = to_wide(val);
        let rc = unsafe {
            RegSetValueExW(
                hkey,
                wname.as_ref().map(|v| v.as_ptr()).unwrap_or(std::ptr::null()),
                0,
                REG_SZ,
                wval.as_ptr() as *const u8,
                (wval.len() * 2) as u32,
            )
        };
        unsafe { RegCloseKey(hkey) };
        if rc != 0 {
            return Err(format!("RegSetValueExW({subkey}) failed: {rc}"));
        }
        Ok(())
    }

    if enable {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe_s = exe.to_string_lossy().to_string();
        set_sz(r"Software\Classes\.lfb", None, "PersonalBooru.Vault")?;
        set_sz(
            r"Software\Classes\PersonalBooru.Vault",
            None,
            "Personal Booru Encrypted Vault",
        )?;
        set_sz(
            r"Software\Classes\PersonalBooru.Vault\DefaultIcon",
            None,
            &format!("\"{exe_s}\",0"),
        )?;
        set_sz(
            r"Software\Classes\PersonalBooru.Vault\shell\open\command",
            None,
            &format!("\"{exe_s}\" \"%1\""),
        )?;
    } else {
        for sub in [
            r"Software\Classes\.lfb",
            r"Software\Classes\PersonalBooru.Vault",
        ] {
            let w = to_wide(sub);
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, w.as_ptr());
            }
        }
    }
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn set_lfb_association(_enable: bool) -> Result<(), String> {
    Ok(())
}

pub fn check_environment() -> EnvStatusDto {
    let py = tagjob::check_python_env();
    let (nv, nv_name) = detect_nvidia_gpu();
    EnvStatusDto {
        winfsp_installed: is_winfsp_installed(),
        ffmpeg_installed: is_ffmpeg_installed(),
        ai_ready: py.ok && py.torch_installed,
        ai_cuda: py.cuda_available,
        ai_gpu_name: py.gpu_name,
        nvidia_gpu_detected: nv,
        nvidia_gpu_name: nv_name,
        installed_decoys: list_installed_decoys(),
        lfb_registered: is_lfb_registered(),
        single_file_embedded: runtime_pack::is_single_file_embedded(),
    }
}

fn download_url_to_file<F>(
    agent: &ureq::Agent,
    url: &str,
    dst: &Path,
    max_bytes: u64,
    component: &str,
    stage: &str,
    emit: &mut F,
) -> Result<(), String>
where
    F: FnMut(SetupProgressEvent),
{
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let resp = get_https_only(agent, url, None)?;
    let total = resp
        .header("content-length")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    if total > max_bytes {
        return Err("Remote file exceeds safety size limit.".into());
    }
    let tmp = dst.with_extension("part");
    let mut out = File::create(&tmp).map_err(|e| e.to_string())?;
    let mut reader = resp.into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    let mut last_emit = Instant::now() - Duration::from_secs(1);

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Network read error: {e}"))?;
        if n == 0 {
            break;
        }
        done = done.saturating_add(n as u64);
        if done > max_bytes {
            let _ = std::fs::remove_file(&tmp);
            return Err("Download exceeded size limit.".into());
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        if last_emit.elapsed() >= Duration::from_millis(120) {
            last_emit = Instant::now();
            emit(SetupProgressEvent {
                component: component.into(),
                stage: stage.into(),
                done_bytes: done,
                total_bytes: total,
                active: true,
                ok: false,
                error: None,
            });
        }
    }
    out.flush().map_err(|e| e.to_string())?;
    drop(out);
    let _ = std::fs::remove_file(dst);
    std::fs::rename(&tmp, dst).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn install_winfsp<F>(mut emit: F) -> Result<(), String>
where
    F: FnMut(SetupProgressEvent),
{
    emit(SetupProgressEvent {
        component: "winfsp".into(),
        stage: "Fetching latest official WinFsp release…".into(),
        done_bytes: 0,
        total_bytes: 0,
        active: true,
        ok: false,
        error: None,
    });
    let agent = build_http_agent()?;
    let raw_json = get_https_only(
        &agent,
        "https://api.github.com/repos/winfsp/winfsp/releases/latest",
        Some("application/vnd.github+json"),
    )?
    .into_string()
    .map_err(|e| format!("Could not read WinFsp release response: {e}"))?;
    let rel: serde_json::Value = serde_json::from_str(&raw_json)
        .map_err(|e| format!("Invalid WinFsp release JSON: {e}"))?;

    let msi_url = rel
        .get("assets")
        .and_then(|a| a.as_array())
        .and_then(|arr| {
            arr.iter().find_map(|item| {
                let name = item.get("name")?.as_str()?;
                if name.ends_with(".msi") && name.to_ascii_lowercase().contains("winfsp") {
                    item.get("browser_download_url")?.as_str().map(|s| s.to_string())
                } else {
                    None
                }
            })
        })
        .ok_or_else(|| "Could not find WinFsp .msi asset on GitHub.".to_string())?;

    let msi_path = dpapi::default_data_dir()
        .join("downloads")
        .join("winfsp-latest.msi");
    download_url_to_file(
        &agent,
        &msi_url,
        &msi_path,
        25 * 1024 * 1024,
        "winfsp",
        "Downloading official WinFsp installer…",
        &mut emit,
    )?;

    // Verify Compound File Binary (MSI) magic header: D0 CF 11 E0
    let mut head = [0u8; 4];
    let mut f = File::open(&msi_path).map_err(|e| e.to_string())?;
    f.read_exact(&mut head).map_err(|e| e.to_string())?;
    if head != [0xD0, 0xCF, 0x11, 0xE0] {
        let _ = std::fs::remove_file(&msi_path);
        return Err("Downloaded file is not a valid Windows MSI installer.".into());
    }

    emit(SetupProgressEvent {
        component: "winfsp".into(),
        stage: "Opening WinFsp installer (accept the Windows prompt)…".into(),
        done_bytes: 0,
        total_bytes: 0,
        active: true,
        ok: false,
        error: None,
    });

    let status = Command::new("msiexec.exe")
        .arg("/i")
        .arg(&msi_path)
        .status()
        .map_err(|e| format!("Failed to start WinFsp installer: {e}"))?;
    let _ = std::fs::remove_file(&msi_path);

    if !status.success() && !is_winfsp_installed() {
        return Err("WinFsp installer was cancelled or did not finish.".into());
    }
    emit(SetupProgressEvent {
        component: "winfsp".into(),
        stage: "WinFsp installed!".into(),
        done_bytes: 1,
        total_bytes: 1,
        active: false,
        ok: true,
        error: None,
    });
    Ok(())
}

pub fn install_ffmpeg<F>(mut emit: F) -> Result<(), String>
where
    F: FnMut(SetupProgressEvent),
{
    let agent = build_http_agent()?;
    let zip_path = dpapi::default_data_dir()
        .join("downloads")
        .join("ffmpeg-essentials.zip");
    let url = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";

    download_url_to_file(
        &agent,
        url,
        &zip_path,
        160 * 1024 * 1024,
        "ffmpeg",
        "Downloading FFmpeg essentials…",
        &mut emit,
    )?;

    emit(SetupProgressEvent {
        component: "ffmpeg".into(),
        stage: "Extracting ffmpeg.exe and ffprobe.exe…".into(),
        done_bytes: 0,
        total_bytes: 0,
        active: true,
        ok: false,
        error: None,
    });

    let dst_bin = runtime_pack::managed_ffmpeg_bin_dir();
    let extracted = extract_named_zip_files(
        &zip_path,
        &dst_bin,
        &["ffmpeg.exe", "ffprobe.exe"],
        200 * 1024 * 1024,
    );
    let _ = std::fs::remove_file(&zip_path);
    extracted?;

    if runtime_pack::managed_ffmpeg_exe().is_none() {
        return Err("ffmpeg.exe was not found inside the downloaded archive.".into());
    }

    emit(SetupProgressEvent {
        component: "ffmpeg".into(),
        stage: "FFmpeg ready!".into(),
        done_bytes: 1,
        total_bytes: 1,
        active: false,
        ok: true,
        error: None,
    });
    Ok(())
}

pub fn install_ai_tagger<F>(use_cuda: bool, mut emit: F) -> Result<(), String>
where
    F: FnMut(SetupProgressEvent),
{
    let agent = build_http_agent()?;
    let uv_dir = runtime_pack::managed_tools_dir().join("uv");
    let uv_exe = uv_dir.join("uv.exe");

    if !uv_exe.is_file() {
        let uv_zip = dpapi::default_data_dir()
            .join("downloads")
            .join("uv-win64.zip");
        download_url_to_file(
            &agent,
            "https://github.com/astral-sh/uv/releases/latest/download/uv-x86_64-pc-windows-msvc.zip",
            &uv_zip,
            40 * 1024 * 1024,
            "ai",
            "Downloading portable Python manager (uv)…",
            &mut emit,
        )?;
        let ex = extract_named_zip_files(&uv_zip, &uv_dir, &["uv.exe"], 80 * 1024 * 1024);
        let _ = std::fs::remove_file(&uv_zip);
        ex?;
        if !uv_exe.is_file() {
            return Err("uv.exe was not found inside the downloaded archive.".into());
        }
    }

    let venv_dir = runtime_pack::managed_ai_venv_dir();
    emit(SetupProgressEvent {
        component: "ai".into(),
        stage: "Setting up portable Python 3.12 environment…".into(),
        done_bytes: 0,
        total_bytes: 0,
        active: true,
        ok: false,
        error: None,
    });
    let mk = silent_cmd(&uv_exe)
        .args(["venv", "--python", "3.12", "--clear"])
        .arg(&venv_dir)
        .output()
        .map_err(|e| format!("Failed to create Python venv: {e}"))?;
    if !mk.status.success() {
        return Err(format!(
            "Python venv setup failed: {}",
            String::from_utf8_lossy(&mk.stderr).trim()
        ));
    }

    let py_exe = venv_dir.join("Scripts").join("python.exe");
    let torch_idx = if use_cuda {
        "https://download.pytorch.org/whl/cu124"
    } else {
        "https://download.pytorch.org/whl/cpu"
    };
    emit(SetupProgressEvent {
        component: "ai".into(),
        stage: if use_cuda {
            "Installing PyTorch (NVIDIA CUDA 12.4) — this may take a few minutes…".into()
        } else {
            "Installing PyTorch (CPU) — this may take a minute…".into()
        },
        done_bytes: 0,
        total_bytes: 0,
        active: true,
        ok: false,
        error: None,
    });
    let pt = silent_cmd(&uv_exe)
        .args(["pip", "install", "--python"])
        .arg(&py_exe)
        .args(["torch", "torchvision", "--index-url", torch_idx])
        .output()
        .map_err(|e| format!("PyTorch install failed: {e}"))?;
    if !pt.status.success() {
        return Err(format!(
            "PyTorch install failed: {}",
            String::from_utf8_lossy(&pt.stderr).trim()
        ));
    }

    emit(SetupProgressEvent {
        component: "ai".into(),
        stage: "Installing AI tagger packages (timm, transformers, pillow, opencv)…".into(),
        done_bytes: 0,
        total_bytes: 0,
        active: true,
        ok: false,
        error: None,
    });

    let req_path = runtime_pack::embedded_requirements_path().or_else(|| {
        let c = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../requirements.txt");
        if c.is_file() { Some(c) } else { None }
    });
    let mut deps_cmd = silent_cmd(&uv_exe);
    deps_cmd.args(["pip", "install", "--python"]).arg(&py_exe);
    if let Some(rp) = req_path {
        deps_cmd.arg("-r").arg(rp);
    } else {
        deps_cmd.args([
            "Pillow",
            "numpy",
            "timm",
            "transformers",
            "huggingface-hub",
            "safetensors",
            "opencv-python-headless",
        ]);
    }
    let deps_out = deps_cmd
        .output()
        .map_err(|e| format!("Package install failed: {e}"))?;
    if !deps_out.status.success() {
        return Err(format!(
            "Package install failed: {}",
            String::from_utf8_lossy(&deps_out.stderr).trim()
        ));
    }

    emit(SetupProgressEvent {
        component: "ai".into(),
        stage: "AI Tagger ready! Models will download automatically on your first tag run.".into(),
        done_bytes: 1,
        total_bytes: 1,
        active: false,
        ok: true,
        error: None,
    });
    Ok(())
}

pub fn download_decoy_pack<F>(theme: &str, mut emit: F) -> Result<(), String>
where
    F: FnMut(SetupProgressEvent),
{
    if !matches!(theme, "cats" | "nature" | "sfw-assorted" | "sfw-anime") {
        return Err("Unknown decoy theme.".into());
    }
    let agent = build_http_agent()?;
    let url = format!("{DEFAULT_DECOY_RELEASE_BASE}/decoy-{theme}.lfb");
    let dst = runtime_pack::managed_decoys_dir().join(format!("{theme}.lfb"));
    download_url_to_file(
        &agent,
        &url,
        &dst,
        80 * 1024 * 1024,
        &format!("decoy:{theme}"),
        &format!("Downloading decoy pack ({theme})…"),
        &mut emit,
    )?;

    // Validate the downloaded file is a well-formed .lfb container before keeping it
    let vcfg = vault::VaultConfig {
        data_dir: dpapi::default_data_dir(),
    };
    if let Err(e) = vault::LockedVault::open(&dst, vcfg) {
        let _ = std::fs::remove_file(&dst);
        return Err(format!("Downloaded decoy pack failed container validation: {e}"));
    }

    emit(SetupProgressEvent {
        component: format!("decoy:{theme}"),
        stage: format!("Decoy pack '{theme}' installed!"),
        done_bytes: 1,
        total_bytes: 1,
        active: false,
        ok: true,
        error: None,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_rust_zip_extractor_extracts_only_allowlisted_files() {
        let tmp = std::env::temp_dir().join(format!("lb_zip_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let zip_path = tmp.join("sample.zip");
        let dst_dir = tmp.join("out");

        // Build a minimal valid Stored ZIP with two entries: nested bin/ffmpeg.exe + evil.exe
        let mut buf: Vec<u8> = Vec::new();
        let mut cd: Vec<u8> = Vec::new();
        for (name, payload) in [
            ("ffmpeg-7.1/bin/ffmpeg.exe", b"MZ-FAKE-FFMPEG".as_slice()),
            ("evil.exe", b"SHOULD-NOT-EXTRACT".as_slice()),
        ] {
            let local_off = buf.len() as u32;
            let nb = name.as_bytes();
            buf.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
            buf.extend_from_slice(&20u16.to_le_bytes()); // version
            buf.extend_from_slice(&0u16.to_le_bytes()); // flags
            buf.extend_from_slice(&0u16.to_le_bytes()); // stored
            buf.extend_from_slice(&0u32.to_le_bytes()); // time/date
            buf.extend_from_slice(&0u32.to_le_bytes()); // crc
            buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            buf.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(nb);
            buf.extend_from_slice(payload);

            cd.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(nb);
        }
        let cd_off = buf.len() as u32;
        buf.extend_from_slice(&cd);
        buf.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&(cd.len() as u32).to_le_bytes());
        buf.extend_from_slice(&cd_off.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        std::fs::write(&zip_path, &buf).unwrap();

        let got = extract_named_zip_files(&zip_path, &dst_dir, &["ffmpeg.exe"], 1024 * 1024).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(std::fs::read(dst_dir.join("ffmpeg.exe")).unwrap(), b"MZ-FAKE-FFMPEG");
        assert!(!dst_dir.join("evil.exe").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
