//! Self-contained single-file runtime extractor.
//!
//! In release builds, `build.rs` gzip-embeds `lb-mount-host.exe`, `lb-add.exe`, `lb-tagd.exe`,
//! `worker/lbtagger/*.py`, and `requirements.txt` right inside `locked-booru.exe`.
//! On first launch of a given build stamp, `ensure_extracted()` unpacks them cleanly into
//! `%LOCALAPPDATA%\LockedBooru\runtime\<version>-<sha>\` so end users only ever download ONE `.exe`.

use flate2::read::GzDecoder;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use vault::dpapi;

#[cfg(has_embedded_worker)]
static EMBEDDED_WORKER_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/embedded_worker.bin.gz"));
#[cfg(has_embedded_mount_host)]
static EMBEDDED_MOUNT_HOST_GZ: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_mount_host.gz"));
#[cfg(has_embedded_lb_add)]
static EMBEDDED_LB_ADD_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/embedded_lb_add.gz"));
#[cfg(has_embedded_lb_tagd)]
static EMBEDDED_LB_TAGD_GZ: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_lb_tagd.gz"));

static EXTRACTED_ROOT: OnceLock<PathBuf> = OnceLock::new();

pub fn build_stamp() -> String {
    let ver = env!("CARGO_PKG_VERSION");
    let sha = option_env!("LB_GIT_SHA").unwrap_or("");
    if sha.is_empty() {
        format!("v{ver}")
    } else {
        format!("v{ver}-{sha}")
    }
}

pub fn runtime_root_dir() -> PathBuf {
    dpapi::default_data_dir().join("runtime").join(build_stamp())
}

pub fn managed_tools_dir() -> PathBuf {
    dpapi::default_data_dir().join("tools")
}

pub fn managed_ffmpeg_bin_dir() -> PathBuf {
    managed_tools_dir().join("ffmpeg").join("bin")
}

pub fn managed_ffmpeg_exe() -> Option<PathBuf> {
    let p = managed_ffmpeg_bin_dir().join("ffmpeg.exe");
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

pub fn managed_ffprobe_exe() -> Option<PathBuf> {
    let p = managed_ffmpeg_bin_dir().join("ffprobe.exe");
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

pub fn managed_ai_venv_dir() -> PathBuf {
    dpapi::default_data_dir().join("ai-venv")
}

pub fn managed_python_exe() -> Option<PathBuf> {
    let p = managed_ai_venv_dir().join("Scripts").join("python.exe");
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

pub fn managed_decoys_dir() -> PathBuf {
    dpapi::default_data_dir().join("decoys")
}

#[allow(dead_code)]
fn gunzip_to_file(gz_bytes: &[u8], dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    let tmp = dst.with_extension("tmp");
    let mut dec = GzDecoder::new(gz_bytes);
    let mut out = std::fs::File::create(&tmp).map_err(|e| format!("create tmp failed: {e}"))?;
    std::io::copy(&mut dec, &mut out).map_err(|e| format!("gunzip failed: {e}"))?;
    drop(out);
    let _ = std::fs::remove_file(dst);
    std::fs::rename(&tmp, dst).map_err(|e| format!("rename failed: {e}"))?;
    Ok(())
}

fn unpack_worker_archive(gz_bytes: &[u8], root: &Path) -> Result<usize, String> {
    let mut dec = GzDecoder::new(gz_bytes);
    let mut raw = Vec::new();
    dec.read_to_end(&mut raw)
        .map_err(|e| format!("gunzip worker failed: {e}"))?;
    unpack_worker_bytes(&raw, root)
}

fn unpack_worker_bytes(raw: &[u8], root: &Path) -> Result<usize, String> {
    if raw.len() < 4 {
        return Err("truncated worker archive".into());
    }
    let count = u32::from_le_bytes(raw[0..4].try_into().unwrap()) as usize;
    let mut pos = 4usize;
    let mut written = 0usize;
    for _ in 0..count {
        if pos + 4 > raw.len() {
            return Err("truncated entry path len".into());
        }
        let plen = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + plen + 4 > raw.len() {
            return Err("truncated entry path".into());
        }
        let rel = std::str::from_utf8(&raw[pos..pos + plen])
            .map_err(|_| "invalid utf8 in worker archive".to_string())?;
        pos += plen;
        let dlen = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        if pos + dlen > raw.len() {
            return Err("truncated entry data".into());
        }
        let data = &raw[pos..pos + dlen];
        pos += dlen;

        let norm_rel = rel.replace('\\', "/");
        if norm_rel.is_empty()
            || norm_rel.contains(':')
            || norm_rel.starts_with('/')
            || Path::new(&norm_rel)
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            continue;
        }
        let dst = root.join(norm_rel.replace('/', "\\"));
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&dst, data).map_err(|e| e.to_string())?;
        written += 1;
    }
    Ok(written)
}

/// Extracts all embedded runtime components once per build stamp and prunes older runtime dirs.
pub fn ensure_extracted() -> &'static PathBuf {
    EXTRACTED_ROOT.get_or_init(|| {
        let root = runtime_root_dir();
        let ready = root.join(".ready");
        let expected_ok = ready.is_file()
            && (!cfg!(has_embedded_mount_host)
                || root.join("bin").join("lb-mount-host.exe").is_file())
            && (!cfg!(has_embedded_worker)
                || root.join("worker").join("lbtagger").is_dir());
        if !expected_ok {
            let mut all_ok = std::fs::create_dir_all(root.join("bin")).is_ok();
            #[cfg(has_embedded_worker)]
            {
                if unpack_worker_archive(EMBEDDED_WORKER_GZ, &root).is_err() {
                    all_ok = false;
                }
            }
            #[cfg(has_embedded_mount_host)]
            {
                if gunzip_to_file(
                    EMBEDDED_MOUNT_HOST_GZ,
                    &root.join("bin").join("lb-mount-host.exe"),
                )
                .is_err()
                {
                    all_ok = false;
                }
            }
            #[cfg(has_embedded_lb_add)]
            {
                if gunzip_to_file(EMBEDDED_LB_ADD_GZ, &root.join("bin").join("lb-add.exe")).is_err()
                {
                    all_ok = false;
                }
            }
            #[cfg(has_embedded_lb_tagd)]
            {
                if gunzip_to_file(EMBEDDED_LB_TAGD_GZ, &root.join("bin").join("lb-tagd.exe"))
                    .is_err()
                {
                    all_ok = false;
                }
            }
            if all_ok {
                let _ = std::fs::write(&ready, build_stamp());
            }

            // Best-effort cleanup of stale older runtime stamps
            if let Some(parent) = root.parent() {
                if let Ok(rd) = std::fs::read_dir(parent) {
                    for ent in rd.flatten() {
                        let p = ent.path();
                        if p != root && p.is_dir() {
                            let _ = std::fs::remove_dir_all(&p);
                        }
                    }
                }
            }
        }
        root
    })
}

pub fn embedded_mount_host_path() -> Option<PathBuf> {
    let p = ensure_extracted().join("bin").join("lb-mount-host.exe");
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

pub fn embedded_worker_root() -> Option<PathBuf> {
    let p = ensure_extracted().join("worker");
    if p.join("lbtagger").is_dir() {
        Some(p)
    } else {
        None
    }
}

pub fn embedded_requirements_path() -> Option<PathBuf> {
    let p = ensure_extracted().join("requirements.txt");
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

pub fn is_single_file_embedded() -> bool {
    cfg!(has_embedded_mount_host) && cfg!(has_embedded_worker)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn worker_archive_roundtrips_and_rejects_traversal() {
        let entries = vec![
            ("worker/lbtagger/__init__.py", b"# init\n".as_slice()),
            ("requirements.txt", b"torch\n".as_slice()),
            ("../evil.txt", b"nope".as_slice()),
        ];
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&(entries.len() as u32).to_le_bytes()).unwrap();
        for (rel, data) in &entries {
            gz.write_all(&(rel.len() as u32).to_le_bytes()).unwrap();
            gz.write_all(rel.as_bytes()).unwrap();
            gz.write_all(&(data.len() as u32).to_le_bytes()).unwrap();
            gz.write_all(data).unwrap();
        }
        let compressed = gz.finish().unwrap();

        let tmp = std::env::temp_dir().join(format!("lb_rt_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let n = unpack_worker_archive(&compressed, &tmp).unwrap();
        assert_eq!(n, 2);
        assert_eq!(
            std::fs::read(tmp.join("worker").join("lbtagger").join("__init__.py")).unwrap(),
            b"# init\n"
        );
        assert_eq!(std::fs::read(tmp.join("requirements.txt")).unwrap(), b"torch\n");
        assert!(!tmp.parent().unwrap().join("evil.txt").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
