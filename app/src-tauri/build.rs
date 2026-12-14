use flate2::write::GzEncoder;
use flate2::Compression;
use std::io::Write;
use std::path::{Path, PathBuf};

fn compress_file(src: &Path, dst: &Path) -> bool {
    let Ok(bytes) = std::fs::read(src) else {
        return false;
    };
    if bytes.is_empty() {
        return false;
    }
    let Ok(out) = std::fs::File::create(dst) else {
        return false;
    };
    let mut gz = GzEncoder::new(out, Compression::new(6));
    if gz.write_all(&bytes).is_err() {
        return false;
    }
    gz.finish().is_ok()
}

fn pack_worker_bundle(out_file: &Path) -> bool {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.join("../..");
    let worker_dir = repo_root.join("worker").join("lbtagger");
    let req_path = repo_root.join("requirements.txt");

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&worker_dir) {
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.eq_ignore_ascii_case("py"))
                        .unwrap_or(false)
            })
            .collect();
        files.sort();
        for f in files {
            println!("cargo:rerun-if-changed={}", f.display());
            if let Some(name) = f.file_name().and_then(|s| s.to_str()) {
                if let Ok(bytes) = std::fs::read(&f) {
                    entries.push((format!("worker/lbtagger/{name}"), bytes));
                }
            }
        }
    }
    if req_path.is_file() {
        println!("cargo:rerun-if-changed={}", req_path.display());
        if let Ok(bytes) = std::fs::read(&req_path) {
            entries.push(("requirements.txt".to_string(), bytes));
        }
    }
    if entries.is_empty() {
        return false;
    }

    let Ok(out) = std::fs::File::create(out_file) else {
        return false;
    };
    let mut gz = GzEncoder::new(out, Compression::new(6));
    if gz
        .write_all(&(entries.len() as u32).to_le_bytes())
        .is_err()
    {
        return false;
    }
    for (rel, data) in &entries {
        let rb = rel.as_bytes();
        if gz.write_all(&(rb.len() as u32).to_le_bytes()).is_err()
            || gz.write_all(rb).is_err()
            || gz.write_all(&(data.len() as u32).to_le_bytes()).is_err()
            || gz.write_all(data).is_err()
        {
            return false;
        }
    }
    gz.finish().is_ok()
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_embedded_worker)");
    println!("cargo:rustc-check-cfg=cfg(has_embedded_mount_host)");
    println!("cargo:rustc-check-cfg=cfg(has_embedded_lb_add)");
    println!("cargo:rustc-check-cfg=cfg(has_embedded_lb_tagd)");

    let git_dir = Path::new("../../.git");
    let head_path = git_dir.join("HEAD");
    if head_path.exists() {
        println!("cargo:rerun-if-changed={}", head_path.display());
        if let Ok(head_txt) = std::fs::read_to_string(&head_path) {
            if let Some(ref_rel) = head_txt.trim().strip_prefix("ref: ") {
                let ref_path = git_dir.join(ref_rel);
                if ref_path.exists() {
                    println!("cargo:rerun-if-changed={}", ref_path.display());
                }
            }
        }
    }
    let sha = std::process::Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    println!("cargo:rustc-env=LB_GIT_SHA={sha}");

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| "debug".into());
    let target_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target")
        .join(&profile);

    // 1. Always embed Python worker scripts + requirements.txt (~35 KB gz)
    if pack_worker_bundle(&out_dir.join("embedded_worker.bin.gz")) {
        println!("cargo:rustc-cfg=has_embedded_worker");
    }

    // 2. Embed sibling helper executables when pre-built (gives true single-file PersonalBooru.exe!)
    //    Skip embedding in debug builds unless LB_EMBED_HELPERS=1 so debug iteration stays instant.
    let embed_helpers = profile == "release"
        || std::env::var("LB_EMBED_HELPERS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);

    if embed_helpers {
        for (exe_name, cfg_name, gz_name) in [
            (
                "lb-mount-host.exe",
                "has_embedded_mount_host",
                "embedded_mount_host.gz",
            ),
            ("lb-add.exe", "has_embedded_lb_add", "embedded_lb_add.gz"),
            ("lb-tagd.exe", "has_embedded_lb_tagd", "embedded_lb_tagd.gz"),
        ] {
            let src = target_dir.join(exe_name);
            println!("cargo:rerun-if-changed={}", src.display());
            if src.is_file() && compress_file(&src, &out_dir.join(gz_name)) {
                println!("cargo:rustc-cfg={cfg_name}");
            }
        }
    }

    tauri_build::build()
}
