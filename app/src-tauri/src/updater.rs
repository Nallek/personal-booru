//! Self-contained, security-hardened Auto-Update subsystem for Personal Booru.
//!
//! Ready to connect to any static HTTPS or Tailscale update server serving a JSON manifest:
//! ```json
//! {
//!   "version": "0.7.0",
//!   "channel": "stable",
//!   "notes": "Release highlights...",
//!   "pub_date": "2026-12-20",
//!   "url": "https://updates.example.com/locked-booru-0.7.0.exe",
//!   "sha256": "<64-hex-sha256>",
//!   "mount_host_url": "https://updates.example.com/lb-mount-host-0.7.0.exe",
//!   "mount_host_sha256": "<optional-64-hex-sha256>"
//! }
//! ```
//! Also supports multi-channel manifests: `{ "stable": { ... }, "beta": { ... } }`.
//! Zero outbound requests are ever made unless the user configures an update server URL
//! and explicitly clicks Check for Updates (or enables Auto-check on launch).

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

const MAX_MANIFEST_BYTES: usize = 512 * 1024;
const MAX_BINARY_BYTES: u64 = 200 * 1024 * 1024;

pub const DEFAULT_GITHUB_UPDATE_URL: &str =
    "https://github.com/Nallek/personal-booru/releases/latest/download/latest.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub pub_date: String,
    pub url: String,
    pub sha256: String,
    #[serde(default)]
    pub mount_host_url: Option<String>,
    #[serde(default)]
    pub mount_host_sha256: Option<String>,
}

fn default_channel() -> String {
    "stable".into()
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatusDto {
    pub current_version: String,
    /// One of: "idle", "checking", "up_to_date", "available", "downloading", "ready", "error"
    pub state: String,
    pub available_version: Option<String>,
    pub release_notes: String,
    pub pub_date: String,
    pub download_bytes: u64,
    pub total_bytes: u64,
    pub staged_ready: bool,
    pub error: Option<String>,
    pub last_checked_at: i64,
}

#[derive(Default)]
struct UpdateInner {
    state: String,
    manifest: Option<UpdateManifest>,
    download_bytes: u64,
    total_bytes: u64,
    staged_exe: Option<PathBuf>,
    staged_mount_host: Option<PathBuf>,
    error: Option<String>,
    last_checked_at: i64,
}

pub struct UpdateManager {
    inner: Mutex<UpdateInner>,
}

impl Default for UpdateManager {
    fn default() -> Self {
        Self {
            inner: Mutex::new(UpdateInner {
                state: "idle".into(),
                ..UpdateInner::default()
            }),
        }
    }
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Validates an update manifest or binary download URL.
/// Requires `https://`, or permits `http://` strictly for Tailscale hosts (`*.ts.net` or CGNAT `100.64.0.0/10`).
pub fn validate_update_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("No update server URL configured yet.".into());
    }
    if trimmed.len() > 2048 || trimmed.chars().any(|c| c.is_control()) {
        return Err("Invalid update URL.".into());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid update URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Update URL must not contain embedded credentials.".into());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "Update URL is missing a host.".to_string())?
        .to_ascii_lowercase();
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" => {
            let is_ts_dns = host.ends_with(".ts.net");
            let is_ts_ip = host
                .parse::<Ipv4Addr>()
                .map(|ip| {
                    let o = ip.octets();
                    o[0] == 100 && (64..=127).contains(&o[1])
                })
                .unwrap_or(false);
            if is_ts_dns || is_ts_ip {
                Ok(parsed)
            } else {
                Err("Update URL must use https:// (or Tailscale http://*.ts.net / 100.64.x.x).".into())
            }
        }
        _ => Err("Update URL must use https://.".into()),
    }
}

fn parse_semver_tuple(raw: &str) -> Option<((u64, u64, u64), bool, String)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    if clean.is_empty() {
        return None;
    }
    let (core, pre) = match clean.split_once('-') {
        Some((c, p)) => (c, p.to_ascii_lowercase()),
        None => (clean, String::new()),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let is_stable = pre.is_empty();
    Some(((major, minor, patch), is_stable, pre))
}

/// Returns `true` when `remote` is strictly newer than `current` (semver-aware).
pub fn is_newer_version(current: &str, remote: &str) -> bool {
    let Some((c_num, c_stable, c_pre)) = parse_semver_tuple(current) else {
        return false;
    };
    let Some((r_num, r_stable, r_pre)) = parse_semver_tuple(remote) else {
        return false;
    };
    if r_num != c_num {
        return r_num > c_num;
    }
    if r_stable != c_stable {
        return r_stable; // 0.7.0 > 0.7.0-beta.1
    }
    r_pre > c_pre
}

/// Parses either a single-channel manifest object or a `{ "stable": {...}, "beta": {...} }` map.
pub fn parse_manifest_json(body: &str, channel: &str) -> Result<UpdateManifest, String> {
    let val: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("Invalid update manifest JSON: {e}"))?;
    let ch = if channel.eq_ignore_ascii_case("beta") {
        "beta"
    } else {
        "stable"
    };

    let target = if val.get("version").is_some() {
        val
    } else if let Some(sub) = val.get(ch).or_else(|| val.get("stable")) {
        sub.clone()
    } else {
        return Err(format!("Manifest does not contain a '{ch}' release entry."));
    };

    let manifest: UpdateManifest = serde_json::from_value(target)
        .map_err(|e| format!("Malformed update manifest fields: {e}"))?;
    if manifest.version.trim().is_empty() {
        return Err("Manifest is missing 'version'.".into());
    }
    validate_update_url(&manifest.url)?;
    let sha = manifest.sha256.trim();
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Manifest must include a valid 64-char hex 'sha256' checksum.".into());
    }
    if let Some(ref murl) = manifest.mount_host_url {
        if !murl.trim().is_empty() {
            validate_update_url(murl)?;
            let msha = manifest
                .mount_host_sha256
                .as_deref()
                .unwrap_or("")
                .trim();
            if msha.len() != 64 || !msha.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Manifest with 'mount_host_url' must include a valid 'mount_host_sha256'.".into());
            }
        }
    }
    Ok(manifest)
}

fn build_agent() -> Result<ureq::Agent, String> {
    let tls = ureq::native_tls::TlsConnector::new()
        .map_err(|e| format!("TLS init failed: {e}"))?;
    Ok(ureq::AgentBuilder::new()
        .tls_connector(Arc::new(tls))
        .redirects(0)
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(30))
        .user_agent(&format!("PersonalBooru/{}", current_version()))
        .build())
}

/// Fetches a URL while validating every redirect hop with `validate_update_url` and
/// strictly forbidding `https://` -> `http://` downgrades.
fn get_with_validated_redirects(agent: &ureq::Agent, initial: &Url) -> Result<ureq::Response, String> {
    let mut current = initial.clone();
    let started_https = current.scheme() == "https";
    for _ in 0..=5 {
        let resp = match agent.get(current.as_str()).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(code, _)) => {
                return Err(format!("Update server returned HTTP {code}"));
            }
            Err(e) => return Err(format!("Update server unreachable: {e}")),
        };
        let status = resp.status();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = resp
                .header("Location")
                .ok_or_else(|| "Redirect response missing Location header.".to_string())?;
            let next_url = current
                .join(loc)
                .map_err(|e| format!("Invalid redirect URL: {e}"))?;
            let validated = validate_update_url(next_url.as_str())?;
            if started_https && validated.scheme() != "https" {
                return Err("Refused insecure HTTPS-to-HTTP redirect during update.".into());
            }
            current = validated;
            continue;
        }
        return Ok(resp);
    }
    Err("Too many redirects from update server.".into())
}

fn updates_dir() -> PathBuf {
    vault::dpapi::default_data_dir().join("updates")
}

impl UpdateManager {
    pub fn status(&self) -> UpdateStatusDto {
        let g = self.inner.lock();
        UpdateStatusDto {
            current_version: current_version().to_string(),
            state: g.state.clone(),
            available_version: g.manifest.as_ref().map(|m| m.version.clone()),
            release_notes: g.manifest.as_ref().map(|m| m.notes.clone()).unwrap_or_default(),
            pub_date: g.manifest.as_ref().map(|m| m.pub_date.clone()).unwrap_or_default(),
            download_bytes: g.download_bytes,
            total_bytes: g.total_bytes,
            staged_ready: g.staged_exe.as_ref().map(|p| p.is_file()).unwrap_or(false),
            error: g.error.clone(),
            last_checked_at: g.last_checked_at,
        }
    }

    pub fn check_for_updates(&self, url_raw: &str, channel: &str) -> Result<UpdateStatusDto, String> {
        let parsed_url = match validate_update_url(url_raw) {
            Ok(u) => u,
            Err(e) => {
                let mut g = self.inner.lock();
                g.state = "error".into();
                g.error = Some(e.clone());
                return Err(e);
            }
        };

        {
            let mut g = self.inner.lock();
            g.state = "checking".into();
            g.error = None;
        }

        let res: Result<UpdateManifest, String> = (|| {
            let agent = build_agent()?;
            let resp = get_with_validated_redirects(&agent, &parsed_url)?;
            let mut body = String::new();
            resp.into_reader()
                .take(MAX_MANIFEST_BYTES as u64)
                .read_to_string(&mut body)
                .map_err(|e| format!("Failed reading update manifest: {e}"))?;
            parse_manifest_json(&body, channel)
        })();

        let mut g = self.inner.lock();
        g.last_checked_at = now_unix();
        match res {
            Ok(manifest) => {
                if is_newer_version(current_version(), &manifest.version) {
                    let same_staged = g
                        .manifest
                        .as_ref()
                        .map(|m| m.version == manifest.version && m.sha256.eq_ignore_ascii_case(&manifest.sha256))
                        .unwrap_or(false)
                        && g.staged_exe.as_ref().map(|p| p.is_file()).unwrap_or(false);
                    g.manifest = Some(manifest);
                    if !same_staged {
                        g.staged_exe = None;
                        g.staged_mount_host = None;
                        g.download_bytes = 0;
                        g.total_bytes = 0;
                        g.state = "available".into();
                    } else {
                        g.state = "ready".into();
                    }
                } else {
                    g.manifest = Some(manifest);
                    g.staged_exe = None;
                    g.staged_mount_host = None;
                    g.state = "up_to_date".into();
                }
                g.error = None;
                drop(g);
                Ok(self.status())
            }
            Err(err) => {
                g.state = "error".into();
                g.error = Some(err.clone());
                Err(err)
            }
        }
    }

    pub fn download_staged(&self) -> Result<UpdateStatusDto, String> {
        let manifest = {
            let mut g = self.inner.lock();
            let Some(m) = g.manifest.clone() else {
                return Err("Check for updates first.".into());
            };
            if !is_newer_version(current_version(), &m.version) {
                return Err("You are already on the latest version.".into());
            }
            g.state = "downloading".into();
            g.download_bytes = 0;
            g.total_bytes = 0;
            g.error = None;
            m
        };

        let dir = updates_dir();
        let _ = std::fs::create_dir_all(&dir);
        let safe_ver: String = manifest
            .version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .take(32)
            .collect();
        let exe_dest = dir.join(format!("locked-booru-{safe_ver}.exe"));

        let dl_res: Result<(PathBuf, Option<PathBuf>), String> = (|| {
            self.download_verified_exe(&manifest.url, &manifest.sha256, &exe_dest)?;
            let mut host_staged = None;
            if let (Some(ref murl), Some(ref msha)) =
                (&manifest.mount_host_url, &manifest.mount_host_sha256)
            {
                if !murl.trim().is_empty() {
                    let host_dest = dir.join(format!("lb-mount-host-{safe_ver}.exe"));
                    self.download_verified_exe(murl, msha, &host_dest)?;
                    host_staged = Some(host_dest);
                }
            }
            Ok((exe_dest, host_staged))
        })();

        let mut g = self.inner.lock();
        match dl_res {
            Ok((exe_p, host_p)) => {
                g.staged_exe = Some(exe_p);
                g.staged_mount_host = host_p;
                g.state = "ready".into();
                g.error = None;
                drop(g);
                Ok(self.status())
            }
            Err(err) => {
                g.state = "error".into();
                g.error = Some(err.clone());
                Err(err)
            }
        }
    }

    fn download_verified_exe(&self, url: &str, expected_sha: &str, dest: &Path) -> Result<(), String> {
        let parsed = validate_update_url(url)?;
        let agent = build_agent()?;
        let resp = get_with_validated_redirects(&agent, &parsed)?;

        let content_len = resp
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        if content_len > MAX_BINARY_BYTES {
            return Err("Update binary exceeds 200 MiB safety limit.".into());
        }
        {
            let mut g = self.inner.lock();
            g.total_bytes = content_len;
            g.download_bytes = 0;
        }

        let tmp = dest.with_extension("exe.part");
        let mut out = File::create(&tmp).map_err(|e| format!("Cannot stage update file: {e}"))?;
        let mut reader = resp.into_reader().take(MAX_BINARY_BYTES + 1);
        let mut buf = [0u8; 64 * 1024];
        let mut written = 0u64;
        let mut magic = [0u8; 2];
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("Download interrupted: {e}"))?;
            if n == 0 {
                break;
            }
            if written == 0 && n >= 2 {
                magic = [buf[0], buf[1]];
            }
            written += n as u64;
            if written > MAX_BINARY_BYTES {
                let _ = std::fs::remove_file(&tmp);
                return Err("Update binary exceeded 200 MiB safety limit.".into());
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("Write failed: {e}"))?;
            self.inner.lock().download_bytes = written;
        }
        out.flush().map_err(|e| e.to_string())?;
        drop(out);

        if written < 1024 || &magic != b"MZ" {
            let _ = std::fs::remove_file(&tmp);
            return Err("Downloaded file is not a valid Windows executable.".into());
        }
        let actual_sha = lb_add_lib::sha256_file_streaming(&tmp)
            .map_err(|e| format!("SHA-256 verification failed: {e}"))?;
        if !actual_sha.eq_ignore_ascii_case(expected_sha.trim()) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "SHA-256 mismatch! Expected {}, got {}. Update aborted.",
                &expected_sha[..expected_sha.len().min(12)],
                &actual_sha[..actual_sha.len().min(12)]
            ));
        }
        let _ = std::fs::remove_file(dest);
        std::fs::rename(&tmp, dest).map_err(|e| format!("Failed finalizing staged update: {e}"))?;
        Ok(())
    }

    /// Launches a hidden (`CREATE_NO_WINDOW`) Windows swapper script that waits for this process
    /// to exit cleanly, backs up the old `.exe`, moves the verified staged binary into place,
    /// and relaunches Personal Booru.
    pub fn spawn_windows_installer(&self) -> Result<(), String> {
        let (staged_exe, staged_host, expected_exe_sha, expected_host_sha) = {
            let g = self.inner.lock();
            let Some(ref exe) = g.staged_exe else {
                return Err("No downloaded update is staged yet.".into());
            };
            if !exe.is_file() {
                return Err("Staged update file is missing; download it again.".into());
            }
            let manifest = g.manifest.as_ref();
            let exe_sha = manifest.map(|m| m.sha256.trim().to_ascii_lowercase()).unwrap_or_default();
            let host_sha = manifest
                .and_then(|m| m.mount_host_sha256.as_deref())
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            (exe.clone(), g.staged_mount_host.clone(), exe_sha, host_sha)
        };

        // Re-verify SHA-256 right before spawning swapper (closes TOCTOU window after download)
        if !expected_exe_sha.is_empty() {
            let actual = lb_add_lib::sha256_file_streaming(&staged_exe)
                .map_err(|e| format!("Could not re-verify staged executable: {e}"))?;
            if !actual.eq_ignore_ascii_case(&expected_exe_sha) {
                return Err("Staged executable failed pre-install SHA-256 verification.".into());
            }
        }
        if let Some(ref host_src) = staged_host {
            if host_src.is_file() && !expected_host_sha.is_empty() {
                let actual = lb_add_lib::sha256_file_streaming(host_src)
                    .map_err(|e| format!("Could not re-verify staged mount host: {e}"))?;
                if !actual.eq_ignore_ascii_case(&expected_host_sha) {
                    return Err("Staged mount host failed pre-install SHA-256 verification.".into());
                }
            }
        }

        let cur_exe = std::env::current_exe()
            .map_err(|e| format!("Cannot locate running executable: {e}"))?;
        let pid = std::process::id();
        let bin_dir = vault::dpapi::default_data_dir().join("bin");
        let host_next_to_exe = cur_exe
            .parent()
            .map(|d| d.join("lb-mount-host.exe"))
            .unwrap_or_else(|| bin_dir.join("lb-mount-host.exe"));

        // Static PowerShell script reads all paths strictly from environment variables (zero string interpolation / quote injection!)
        let script = r#"$ErrorActionPreference = 'Stop'
$targetPid = [int]$env:LB_UPD_PID
for ($i = 0; $i -lt 60; $i++) {
  if (-not (Get-Process -Id $targetPid -ErrorAction SilentlyContinue)) { break }
  Start-Sleep -Milliseconds 250
}
$srcExe = $env:LB_UPD_SRC_EXE
$dstExe = $env:LB_UPD_DST_EXE
$expSha = $env:LB_UPD_EXE_SHA
if ($expSha) {
  $gotSha = (Get-FileHash -Algorithm SHA256 -LiteralPath $srcExe).Hash.ToLower()
  if ($gotSha -ne $expSha.ToLower()) { throw 'Pre-swap SHA-256 mismatch' }
}
$bakExe = "$dstExe.prev"
if (Test-Path -LiteralPath $bakExe) { Remove-Item -Force -LiteralPath $bakExe -ErrorAction SilentlyContinue }
Move-Item -Force -LiteralPath $dstExe -Destination $bakExe
try {
  Copy-Item -Force -LiteralPath $srcExe -Destination $dstExe
} catch {
  Move-Item -Force -LiteralPath $bakExe -Destination $dstExe
  throw
}
$binDir = $env:LB_UPD_BIN_DIR
if ($binDir -and (Test-Path -LiteralPath $binDir)) {
  $binExe = Join-Path $binDir 'locked-booru.exe'
  if ($binExe -ne $dstExe) { Copy-Item -Force -LiteralPath $srcExe -Destination $binExe -ErrorAction SilentlyContinue }
}
$srcHost = $env:LB_UPD_SRC_HOST
$dstHost = $env:LB_UPD_DST_HOST
if ($srcHost -and (Test-Path -LiteralPath $srcHost)) {
  if (Test-Path -LiteralPath $dstHost) { Move-Item -Force -LiteralPath $dstHost -Destination "$dstHost.prev" -ErrorAction SilentlyContinue }
  Copy-Item -Force -LiteralPath $srcHost -Destination $dstHost -ErrorAction SilentlyContinue
  if ($binDir -and (Test-Path -LiteralPath $binDir)) {
    $binHost = Join-Path $binDir 'lb-mount-host.exe'
    if ($binHost -ne $dstHost) { Copy-Item -Force -LiteralPath $srcHost -Destination $binHost -ErrorAction SilentlyContinue }
  }
}
Start-Process -FilePath $dstExe
Remove-Item -Force -LiteralPath $MyInvocation.MyCommand.Path -ErrorAction SilentlyContinue
"#;

        let script_path = updates_dir().join(format!("apply_update_{pid}.ps1"));
        std::fs::write(&script_path, script)
            .map_err(|e| format!("Failed writing update installer script: {e}"))?;

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let mut cmd = Command::new("powershell.exe");
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-File",
            ])
            .arg(&script_path)
            .env("LB_UPD_PID", pid.to_string())
            .env("LB_UPD_SRC_EXE", &staged_exe)
            .env("LB_UPD_DST_EXE", &cur_exe)
            .env("LB_UPD_EXE_SHA", &expected_exe_sha)
            .env("LB_UPD_BIN_DIR", &bin_dir)
            .env("LB_UPD_DST_HOST", &host_next_to_exe);
            if let Some(ref host_src) = staged_host {
                if host_src.is_file() {
                    cmd.env("LB_UPD_SRC_HOST", host_src);
                }
            }
            cmd.creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("Failed launching updater helper: {e}"))?;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (&staged_exe, &staged_host, &cur_exe, &bin_dir, &host_next_to_exe, &script_path);
            Err("Self-update installer is Windows-only.".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_stable_and_prerelease() {
        assert!(is_newer_version("0.6.0", "0.6.1"));
        assert!(is_newer_version("0.6.1", "0.7.0"));
        assert!(is_newer_version("0.6.1", "v1.0.0"));
        assert!(is_newer_version("0.7.0-beta.1", "0.7.0"));
        assert!(is_newer_version("0.7.0-beta.1", "0.7.0-beta.2"));
        assert!(!is_newer_version("0.6.1", "0.6.1"));
        assert!(!is_newer_version("0.6.1", "0.6.0"));
        assert!(!is_newer_version("0.7.0", "0.7.0-beta.1"));
    }

    #[test]
    fn url_validation_enforces_https_or_tailscale() {
        assert!(validate_update_url(DEFAULT_GITHUB_UPDATE_URL).is_ok());
        assert!(validate_update_url("https://updates.example.com/manifest.json").is_ok());
        assert!(validate_update_url("http://example.tail1234.ts.net/manifest.json").is_ok());
        assert!(validate_update_url("http://100.64.0.1:8080/manifest.json").is_ok());
        assert!(validate_update_url("http://example.com/manifest.json").is_err());
        assert!(validate_update_url("file:///C:/manifest.json").is_err());
        assert!(validate_update_url("https://user:pass@example.com/manifest.json").is_err());
    }

    #[test]
    fn parses_single_and_multichannel_manifests() {
        let sha = "a".repeat(64);
        let single = format!(
            r#"{{"version":"0.7.0","notes":"Faster!","url":"https://example.com/lb.exe","sha256":"{sha}"}}"#
        );
        let m = parse_manifest_json(&single, "stable").unwrap();
        assert_eq!(m.version, "0.7.0");

        let multi = format!(
            r#"{{
                "stable":{{"version":"0.7.0","url":"https://example.com/s.exe","sha256":"{sha}"}},
                "beta":{{"version":"0.8.0-beta.1","url":"https://example.com/b.exe","sha256":"{sha}"}}
            }}"#
        );
        assert_eq!(parse_manifest_json(&multi, "stable").unwrap().version, "0.7.0");
        assert_eq!(parse_manifest_json(&multi, "beta").unwrap().version, "0.8.0-beta.1");
    }
}
