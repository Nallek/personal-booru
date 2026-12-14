use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use vault::{dpapi, DropOutcome, LockedVault, VaultConfig};
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

pub const MAX_TAG_LEN: usize = 100;
pub const MAX_TAGS_PER_CATEGORY: usize = 500;
pub const MAX_URL_LEN: usize = 2048;
pub const MAX_PIPE_FRAME: usize = 64 * 1024 * 1024;
pub const LBT_MAGIC: &[u8; 4] = b"LBT1";
pub const MAX_LBT_JSON_LEN: usize = 16 * 1024 * 1024;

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

/// Suppresses Windows critical-error and crash dialogs on startup.
pub fn disable_error_dialogs() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX,
        };
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }
}

/// Registers per-user HKCU WER exclusions for all 8 app/worker executables.
pub fn ensure_wer_exclusions() -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
            REG_DWORD, REG_OPTION_NON_VOLATILE,
        };

        let subkey: Vec<u16> = OsStr::new(
            r"Software\Microsoft\Windows\Windows Error Reporting\ExcludedApplications",
        )
        .encode_wide()
        .chain(Some(0))
        .collect();

        let mut hkey: HKEY = std::ptr::null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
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
            return Err(format!("RegCreateKeyExW failed: {status}"));
        }

        let one: u32 = 1;
        for name in WER_EXCLUDED_EXES {
            let wname: Vec<u16> = OsStr::new(name).encode_wide().chain(Some(0)).collect();
            unsafe {
                let _ = RegSetValueExW(
                    hkey,
                    wname.as_ptr(),
                    0,
                    REG_DWORD,
                    &one as *const u32 as *const u8,
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
        unsafe {
            RegCloseKey(hkey);
        }
    }
    Ok(())
}

/// Resolves the LockedBooru local app-data directory (`LOCKED_BOORU_DATA_DIR` override aware).
pub fn default_data_dir() -> PathBuf {
    dpapi::default_data_dir()
}

/// Streams a local file in 256 KiB chunks to compute lowercase hex SHA-256 without loading
/// multi-GB files into RAM.
pub fn sha256_file_streaming(path: &Path) -> io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AddConfig {
    #[serde(default, alias = "container")]
    pub default_container: Option<String>,
    #[serde(default)]
    pub tag_on_add: Option<bool>,
    #[serde(default)]
    pub tag_quiet_sec: Option<u64>,
    #[serde(default)]
    pub tag_cap_mb: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct KnownContainers {
    #[serde(default)]
    paths: Vec<String>,
}

pub fn load_config(data_dir: &Path) -> AddConfig {
    let path = data_dir.join("config.json");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return AddConfig::default();
    };
    serde_json::from_str::<AddConfig>(raw.trim_start_matches('\u{feff}')).unwrap_or_default()
}

pub fn save_config(data_dir: &Path, cfg: &AddConfig) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|e| format!("create data dir failed: {e}"))?;
    let path = data_dir.join("config.json");
    let tmp = data_dir.join(format!("config.json.tmp.{}", std::process::id()));
    let body = serde_json::to_vec_pretty(cfg).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, &body).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        vault::winlock::replace_file(&tmp, &path).map_err(|e| e.to_string())?;
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Resolves the target `.lfb` container path:
/// 1. explicit `--container <path>`
/// 2. `<data_dir>/config.json` `default_container`
/// 3. first existing entry in `<data_dir>/known_containers.json`
pub fn resolve_container_path(
    explicit: Option<&Path>,
    data_dir: &Path,
) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.as_os_str().is_empty() {
            return Err("empty container path".into());
        }
        return Ok(p.to_path_buf());
    }

    let cfg = load_config(data_dir);
    if let Some(ref c) = cfg.default_container {
        let trimmed = c.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }

    let known_path = data_dir.join("known_containers.json");
    if let Ok(raw) = std::fs::read_to_string(&known_path) {
        if let Ok(known) = serde_json::from_str::<KnownContainers>(raw.trim_start_matches('\u{feff}')) {
            for candidate in known.paths {
                let p = PathBuf::from(&candidate);
                if p.exists() {
                    return Ok(p);
                }
            }
        }
    }

    Err("no_container_configured".into())
}

/// Canonical lowercase path matching `app/mount-host/src/main.rs`.
pub fn canonical_lower(path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy().to_lowercase();
    s.strip_prefix("\\\\?\\").unwrap_or(&s).to_string()
}

/// 16-hex-char SHA-256 prefix matching `app/mount-host/src/main.rs`.
pub fn path_hash_prefix(path: &Path) -> String {
    let canon = canonical_lower(path);
    let d = Sha256::digest(canon.as_bytes());
    hex::encode(&d[..8])
}

/// Mutex name used by `lb-mount-host.exe` while a container is mounted.
pub fn mounted_mutex_name(container_path: &Path) -> String {
    format!("Local\\lockedbooru-mounted-{}", path_hash_prefix(container_path))
}

/// Named pipe path for `lb-tagd.exe` for a given `data_dir`.
pub fn tagd_pipe_name(data_dir: &Path) -> String {
    format!(r"\\.\pipe\lockedbooru-tagd-{}", path_hash_prefix(data_dir))
}

/// Named mutex guarding single `lb-tagd.exe` instance per home.
pub fn tagd_mutex_name(data_dir: &Path) -> String {
    format!("Local\\lockedbooru-tagd-{}", path_hash_prefix(data_dir))
}

/// Named pipe path for `lb-add.exe` leader-follower batching.
pub fn add_batch_pipe_name(data_dir: &Path, container_path: &Path) -> String {
    let combined = format!(
        "{}|{}",
        canonical_lower(data_dir),
        canonical_lower(container_path)
    );
    let d = Sha256::digest(combined.as_bytes());
    format!(r"\\.\pipe\lockedbooru-add-batch-{}", hex::encode(&d[..8]))
}

/// Named mutex guarding leader election for `lb-add.exe` batching.
pub fn add_batch_mutex_name(data_dir: &Path, container_path: &Path) -> String {
    let combined = format!(
        "{}|{}",
        canonical_lower(data_dir),
        canonical_lower(container_path)
    );
    let d = Sha256::digest(combined.as_bytes());
    format!("Local\\lockedbooru-add-batch-{}", hex::encode(&d[..8]))
}

/// Checks whether `lb-mount-host.exe` currently holds `Local\lockedbooru-mounted-<hash>`.
#[cfg(windows)]
pub fn is_container_mounted(container_path: &Path) -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED};
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::OpenMutexW;

    let name = mounted_mutex_name(container_path);
    let wide: Vec<u16> = OsStr::new(&name).encode_wide().chain(Some(0)).collect();
    let h = unsafe { OpenMutexW(SYNCHRONIZE, 0, wide.as_ptr()) };
    if !h.is_null() {
        unsafe { CloseHandle(h) };
        return true;
    }
    let err = unsafe { GetLastError() };
    err == ERROR_ACCESS_DENIED
}

#[cfg(not(windows))]
pub fn is_container_mounted(_container_path: &Path) -> bool {
    false
}

/// Plain-deletes a file via `DeleteFileW` (NEVER Recycle Bin).
#[cfg(windows)]
pub fn plain_delete_file(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::DeleteFileW;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let ok = unsafe { DeleteFileW(wide.as_ptr()) };
    if ok == 0 {
        return Err(format!("delete_failed: {}", io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn plain_delete_file(path: &Path) -> Result<(), String> {
    std::fs::remove_file(path).map_err(|e| format!("delete_failed: {e}"))
}

// ---------------------------------------------------------------------------
// Hashing helpers (SHA-256 + RFC 1321 MD5 without extra crates)
// ---------------------------------------------------------------------------

pub fn sha256_hex(data: &[u8]) -> String {
    let d = Sha256::digest(data);
    hex::encode(d)
}

/// Pure-Rust RFC 1321 MD5 hex digest for verifying booru post MD5s.
pub fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
        0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
        0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
        0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
        0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
        0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
        0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
        0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let full_blocks = data.len() / 64;
    let rem = &data[full_blocks * 64..];

    let process_block = |chunk: &[u8; 64], a0: &mut u32, b0: &mut u32, c0: &mut u32, d0: &mut u32| {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (*a0, *b0, *c0, *d0);
        for i in 0..64 {
            let (f, g) = if i < 16 {
                ((b & c) | ((!b) & d), i)
            } else if i < 32 {
                ((d & b) | ((!d) & c), (5 * i + 1) % 16)
            } else if i < 48 {
                (b ^ c ^ d, (3 * i + 5) % 16)
            } else {
                (c ^ (b | (!d)), (7 * i) % 16)
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        *a0 = a0.wrapping_add(a);
        *b0 = b0.wrapping_add(b);
        *c0 = c0.wrapping_add(c);
        *d0 = d0.wrapping_add(d);
    };

    for i in 0..full_blocks {
        let block: &[u8; 64] = data[i * 64..(i + 1) * 64].try_into().unwrap();
        process_block(block, &mut a0, &mut b0, &mut c0, &mut d0);
    }

    let mut pad = [0u8; 128];
    pad[..rem.len()].copy_from_slice(rem);
    pad[rem.len()] = 0x80;
    let total_pad_len = if rem.len() < 56 { 64 } else { 128 };
    pad[total_pad_len - 8..total_pad_len].copy_from_slice(&bit_len.to_le_bytes());

    let b1: &[u8; 64] = pad[0..64].try_into().unwrap();
    process_block(b1, &mut a0, &mut b0, &mut c0, &mut d0);
    if total_pad_len == 128 {
        let b2: &[u8; 64] = pad[64..128].try_into().unwrap();
        process_block(b2, &mut a0, &mut b0, &mut c0, &mut d0);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    hex::encode(digest)
}

// ---------------------------------------------------------------------------
// GivenBlock validation (`check_source`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteTags {
    #[serde(default)]
    pub general: Vec<String>,
    #[serde(default)]
    pub character: Vec<String>,
    #[serde(default)]
    pub copyright: Vec<String>,
    #[serde(default)]
    pub artist: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GivenBlock {
    Site {
        site: String,
        post: String,
        rating: String,
        tags: SiteTags,
    },
    Source {
        page: String,
        file: String,
    },
}

fn validate_http_url(s: &str, field: &str) -> Result<String, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(format!("empty {field} url"));
    }
    if trimmed.len() > MAX_URL_LEN {
        return Err(format!("{field} url too long"));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("{field} url contains invalid characters"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(format!("{field} url must be http or https"));
    }
    let after_scheme = if lower.starts_with("https://") {
        &trimmed[8..]
    } else {
        &trimmed[7..]
    };
    let host_part = after_scheme.split('/').next().unwrap_or("");
    if host_part.is_empty() || host_part.starts_with('.') {
        return Err(format!("{field} url missing host"));
    }
    Ok(trimmed.to_string())
}

fn validate_tag_list(val: Option<&serde_json::Value>, cat: &str) -> Result<Vec<String>, String> {
    let Some(v) = val else {
        return Ok(Vec::new());
    };
    if v.is_null() {
        return Ok(Vec::new());
    }
    let arr = v
        .as_array()
        .ok_or_else(|| format!("tags.{cat} must be an array"))?;
    if arr.len() > MAX_TAGS_PER_CATEGORY {
        return Err(format!("tags.{cat} exceeds max count ({MAX_TAGS_PER_CATEGORY})"));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .ok_or_else(|| format!("tags.{cat} contains non-string"))?
            .trim();
        if s.is_empty() {
            continue;
        }
        if s.chars().count() > MAX_TAG_LEN {
            return Err(format!("tag in {cat} exceeds {MAX_TAG_LEN} chars"));
        }
        if s.chars().any(|c| c.is_control()) {
            return Err(format!("tag in {cat} contains control character"));
        }
        if seen.insert(s.to_lowercase()) {
            out.push(s.to_string());
        }
    }
    Ok(out)
}

/// Validates and normalizes an incoming `given` JSON object from the browser extension or CLI.
/// Accepts either:
/// - Site block `{site, post, rating (g|s|q|e), tags: {general, character, copyright, artist}}`
///   (drops any `meta` / unknown tag categories, enforces <=100 chars/tag, <=500 tags/category)
/// - Source-only block `{page, file}` (valid http/https URLs <= 2048 chars).
pub fn check_source(val: &serde_json::Value) -> Result<GivenBlock, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| "given must be a JSON object".to_string())?;

    if obj.contains_key("site") || obj.contains_key("tags") || obj.contains_key("post") {
        let site = obj
            .get("site")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "site must be a non-empty string".to_string())?;
        if site.len() > 64
            || !site
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        {
            return Err("invalid site identifier".into());
        }

        let post = match obj.get("post") {
            Some(serde_json::Value::String(s)) => s.trim().to_string(),
            Some(serde_json::Value::Number(n)) => n.to_string(),
            _ => return Err("post must be a non-empty string or id".into()),
        };
        if post.is_empty() || post.len() > 128 || post.chars().any(|c| c.is_control()) {
            return Err("invalid post identifier".into());
        }

        let rating = obj
            .get("rating")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .ok_or_else(|| "rating must be a string".to_string())?;
        if !matches!(rating.as_str(), "g" | "s" | "q" | "e") {
            return Err("rating must be one of g, s, q, e".into());
        }

        let tags_obj = obj
            .get("tags")
            .and_then(|v| v.as_object())
            .ok_or_else(|| "tags must be an object".to_string())?;

        // Explicitly extract ONLY the 4 allowed categories; meta & unknown categories are dropped.
        let tags = SiteTags {
            general: validate_tag_list(tags_obj.get("general"), "general")?,
            character: validate_tag_list(tags_obj.get("character"), "character")?,
            copyright: validate_tag_list(tags_obj.get("copyright"), "copyright")?,
            artist: validate_tag_list(tags_obj.get("artist"), "artist")?,
        };

        return Ok(GivenBlock::Site {
            site,
            post,
            rating,
            tags,
        });
    }

    if obj.contains_key("page") || obj.contains_key("file") {
        let page_raw = obj
            .get("page")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "page must be a string url".to_string())?;
        let file_raw = obj
            .get("file")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "file must be a string url".to_string())?;
        let page = validate_http_url(page_raw, "page")?;
        let file = validate_http_url(file_raw, "file")?;
        return Ok(GivenBlock::Source { page, file });
    }

    Err("given must be a valid site block or {page, file} source block".into())
}

// ---------------------------------------------------------------------------
// Sealed .lbt helper (`LBT1` | u32 LE json_len | UTF-8 JSON | 32-byte HMAC-SHA-256)
// ---------------------------------------------------------------------------

pub fn load_addtag_key(
    data_dir: &Path,
    container_id: &[u8; 16],
) -> Result<Option<Zeroizing<[u8; 32]>>, String> {
    let key_path = dpapi::addtag_key_dpapi_path(data_dir, container_id);
    dpapi::read_protected_32(&key_path).map_err(|e| format!("read_addtag_key failed: {e}"))
}

pub fn seal_lbt(tag_key: &[u8; 32], payload: &serde_json::Value) -> Result<Zeroizing<Vec<u8>>, String> {
    let json_bytes = Zeroizing::new(serde_json::to_vec(payload).map_err(|e| e.to_string())?);
    if json_bytes.len() > MAX_LBT_JSON_LEN {
        return Err("lbt payload exceeds max size".into());
    }
    let header_len = json_bytes.len() as u32;
    let mut out = Zeroizing::new(Vec::with_capacity(4 + 4 + json_bytes.len() + 32));
    out.extend_from_slice(LBT_MAGIC);
    out.extend_from_slice(&header_len.to_le_bytes());
    out.extend_from_slice(&json_bytes);

    let mut mac = HmacSha256::new_from_slice(tag_key).map_err(|e| e.to_string())?;
    mac.update(&out);
    let sig = mac.finalize().into_bytes();
    out.extend_from_slice(&sig);
    Ok(out)
}

pub fn verify_lbt(tag_key: &[u8; 32], blob: &[u8]) -> Result<serde_json::Value, String> {
    if blob.len() < 4 + 4 + 32 {
        return Err("lbt blob too short".into());
    }
    if &blob[0..4] != LBT_MAGIC {
        return Err("bad lbt magic".into());
    }
    let header_len = u32::from_le_bytes(blob[4..8].try_into().unwrap()) as usize;
    if header_len > MAX_LBT_JSON_LEN {
        return Err("lbt json length exceeds limit".into());
    }
    let expected_total = 8usize
        .checked_add(header_len)
        .and_then(|n| n.checked_add(32))
        .ok_or_else(|| "lbt length overflow".to_string())?;
    if blob.len() != expected_total {
        return Err("lbt length mismatch".into());
    }

    let body = &blob[..8 + header_len];
    let sig = &blob[8 + header_len..];
    let mut mac = HmacSha256::new_from_slice(tag_key).map_err(|e| e.to_string())?;
    mac.update(body);
    mac.verify_slice(sig)
        .map_err(|_| "lbt hmac verification failed".to_string())?;

    let json_slice = &blob[8..8 + header_len];
    serde_json::from_slice(json_slice).map_err(|e| format!("invalid lbt json: {e}"))
}

// ---------------------------------------------------------------------------
// Path sanitization for relative drop names
// ---------------------------------------------------------------------------

pub fn sanitize_rel_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    let mut clean_parts: Vec<String> = Vec::new();
    for seg in replaced.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." || s == ".." {
            continue;
        }
        let cleaned: String = s
            .chars()
            .filter(|&c| c != ':' && c != '\0' && !c.is_control())
            .collect();
        let cleaned = cleaned.trim().trim_end_matches('.');
        if !cleaned.is_empty() && cleaned != "." && cleaned != ".." {
            clean_parts.push(cleaned.to_string());
        }
    }
    if clean_parts
        .first()
        .map(|s| s.eq_ignore_ascii_case(".lockedbooru") || s.eq_ignore_ascii_case(".imagetagger"))
        .unwrap_or(false)
    {
        clean_parts[0] = format!("_{}", clean_parts[0].trim_start_matches('.'));
    }
    if clean_parts.is_empty() {
        "file.bin".to_string()
    } else {
        clean_parts.join("/")
    }
}

// ---------------------------------------------------------------------------
// Named pipe framed IPC helpers (4-byte u32 LE length + UTF-8 JSON)
// ---------------------------------------------------------------------------

pub fn write_len_prefixed_frame<W: Write>(w: &mut W, data: &[u8]) -> io::Result<()> {
    let len: u32 = data
        .len()
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame too large"))?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(data)?;
    w.flush()
}

pub fn read_len_prefixed_frame<R: Read>(
    r: &mut R,
    max_len: usize,
) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
    let mut len_buf = [0u8; 4];
    let mut read_so_far = 0usize;
    while read_so_far < 4 {
        let n = r.read(&mut len_buf[read_so_far..])?;
        if n == 0 {
            if read_so_far == 0 {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated frame header",
            ));
        }
        read_so_far += n;
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame_too_large",
        ));
    }
    let mut buf = Zeroizing::new(vec![0u8; len]);
    r.read_exact(&mut buf)?;
    Ok(Some(buf))
}

#[cfg(windows)]
pub mod winpipe {
    use super::*;
    use std::ffi::OsStr;
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, RawHandle};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY,
        ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FlushFileBuffers, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_FIRST_PIPE_INSTANCE,
        OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
        WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    /// Reads the TokenUser SID bytes for a process handle.
    fn process_user_sid(proc_handle: HANDLE) -> io::Result<Vec<u8>> {
        let mut tok: HANDLE = std::ptr::null_mut();
        let ok = unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &mut tok) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut needed: u32 = 0;
        unsafe {
            GetTokenInformation(tok, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            unsafe { CloseHandle(tok) };
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u8; needed as usize];
        let ok2 = unsafe {
            GetTokenInformation(
                tok,
                TokenUser,
                buf.as_mut_ptr() as *mut _,
                needed,
                &mut needed,
            )
        };
        unsafe { CloseHandle(tok) };
        if ok2 == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buf)
    }

    fn verify_pipe_server_same_user(pipe_handle: HANDLE) -> io::Result<()> {
        let mut server_pid: u32 = 0;
        let ok = unsafe { GetNamedPipeServerProcessId(pipe_handle, &mut server_pid) };
        if ok == 0 || server_pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "could not identify named pipe server process",
            ));
        }
        let srv_proc = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, server_pid) };
        if srv_proc.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "pipe server process owned by another account",
            ));
        }
        let srv_buf = process_user_sid(srv_proc);
        unsafe { CloseHandle(srv_proc) };
        let srv_buf = srv_buf?;
        let my_buf = process_user_sid(unsafe { GetCurrentProcess() })?;
        let srv_tu = unsafe { &*(srv_buf.as_ptr() as *const TOKEN_USER) };
        let my_tu = unsafe { &*(my_buf.as_ptr() as *const TOKEN_USER) };
        let same = unsafe { EqualSid(srv_tu.User.Sid, my_tu.User.Sid) != 0 };
        if !same {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "pipe server SID mismatch",
            ));
        }
        Ok(())
    }

    pub struct PipeServerHandle {
        pub handle: HANDLE,
    }

    unsafe impl Send for PipeServerHandle {}

    impl PipeServerHandle {
        pub fn create(pipe_name: &str) -> io::Result<Self> {
            let wide = to_wide(pipe_name);
            // Protected DACL: Owner + SYSTEM full access only (blocks Everyone/Anonymous/other local users)
            let sddl = to_wide("D:P(A;;GA;;;OW)(A;;GA;;;SY)");
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            let sd_ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    std::ptr::null_mut(),
                )
            };
            if sd_ok == 0 || sd.is_null() {
                return Err(io::Error::last_os_error());
            }
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd,
                bInheritHandle: 0,
            };
            let h = unsafe {
                CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    65536,
                    65536,
                    0,
                    &sa,
                )
            };
            unsafe { LocalFree(sd as _) };
            if h == INVALID_HANDLE_VALUE || h.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle: h })
        }

        pub fn accept_client(&self) -> io::Result<()> {
            let ok = unsafe { ConnectNamedPipe(self.handle, std::ptr::null_mut()) };
            if ok != 0 {
                return Ok(());
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_PIPE_CONNECTED {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(err as i32))
            }
        }

        /// Converts into an owned `File` (remember to call disconnect/flush before drop or use helper).
        pub fn into_file(self) -> File {
            let h = self.handle;
            std::mem::forget(self);
            unsafe { File::from_raw_handle(h as RawHandle) }
        }

        pub fn disconnect_and_close(self) {
            unsafe {
                let _ = FlushFileBuffers(self.handle);
                let _ = DisconnectNamedPipe(self.handle);
                let _ = CloseHandle(self.handle);
            }
            std::mem::forget(self);
        }
    }

    impl Drop for PipeServerHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }

    /// Connects to a named pipe once (with optional busy wait in ms).
    /// Returns `Ok(None)` immediately if the pipe does not exist (`ERROR_FILE_NOT_FOUND`).
    pub fn connect_client(pipe_name: &str, busy_wait_ms: u32) -> io::Result<Option<File>> {
        let wide = to_wide(pipe_name);
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(busy_wait_ms as u64);
        loop {
            let h = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    std::ptr::null_mut(),
                )
            };
            if h != INVALID_HANDLE_VALUE && !h.is_null() {
                if let Err(e) = verify_pipe_server_same_user(h) {
                    unsafe { CloseHandle(h) };
                    return Err(e);
                }
                return Ok(Some(unsafe { File::from_raw_handle(h as RawHandle) }));
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            if err == ERROR_PIPE_BUSY {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                let rem = (deadline - now).as_millis().clamp(1, 200) as u32;
                unsafe {
                    let _ = WaitNamedPipeW(wide.as_ptr(), rem);
                }
                continue;
            }
            return Err(io::Error::from_raw_os_error(err as i32));
        }
    }

    /// Sends one JSON frame and receives one JSON reply over a named pipe.
    pub fn rpc_call(
        pipe_name: &str,
        req_bytes: &[u8],
        busy_wait_ms: u32,
    ) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
        let Some(mut file) = connect_client(pipe_name, busy_wait_ms)? else {
            return Ok(None);
        };
        write_len_prefixed_frame(&mut file, req_bytes)?;
        read_len_prefixed_frame(&mut file, MAX_PIPE_FRAME)
    }

    /// Wakes a server blocked in `ConnectNamedPipe` by opening and immediately closing the pipe.
    pub fn wake_server(pipe_name: &str) {
        let _ = connect_client(pipe_name, 50);
    }

    /// Named mutex guard using `CreateMutexW`.
    pub struct NamedMutexGuard {
        handle: HANDLE,
    }

    unsafe impl Send for NamedMutexGuard {}

    impl NamedMutexGuard {
        /// Acquires a fresh named mutex. Returns `Ok(Some(guard))` if we created it (leader),
        /// or `Ok(None)` if it already exists (`ERROR_ALREADY_EXISTS`).
        pub fn try_acquire(name: &str) -> io::Result<Option<Self>> {
            use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;
            use windows_sys::Win32::System::Threading::CreateMutexW;

            let wide = to_wide(name);
            let h = unsafe { CreateMutexW(std::ptr::null(), 1, wide.as_ptr()) };
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            let err = unsafe { GetLastError() };
            if err == ERROR_ALREADY_EXISTS {
                unsafe { CloseHandle(h) };
                return Ok(None);
            }
            Ok(Some(Self { handle: h }))
        }
    }

    impl Drop for NamedMutexGuard {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Threading::ReleaseMutex;
            unsafe {
                let _ = ReleaseMutex(self.handle);
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Core add-path: seal_and_store_drop
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealStoreOutcome {
    Added { entry_id: [u8; 16], sha256: String },
    Duplicate,
}

/// Best-effort handoff of plaintext bytes in RAM to `lb-tagd.exe`.
/// Never touches disk; auto-spawns sibling `lb-tagd.exe` on demand when the container is locked
/// and its DPAPI `addtag.key` exists.
pub fn forward_to_tagd_best_effort(
    container_path: &Path,
    rel_name: &str,
    bytes: &Zeroizing<Vec<u8>>,
    sha256: &str,
    given: Option<&GivenBlock>,
    data_dir: &Path,
) {
    let cfg = load_config(data_dir);
    if cfg.tag_on_add == Some(false) {
        return;
    }
    if is_container_mounted(container_path) {
        return;
    }

    #[cfg(windows)]
    {
        let pipe_name = tagd_pipe_name(data_dir);
        let b64 = Zeroizing::new(BASE64.encode(bytes.as_slice()));
        let payload = serde_json::json!({
            "cmd": "enqueue",
            "container": container_path.to_string_lossy(),
            "rel": rel_name,
            "sha256": sha256,
            "data": &*b64,
            "given": given,
        });
        let req_bytes = Zeroizing::new(serde_json::to_vec(&payload).unwrap_or_default());
        drop(b64);

        if let Ok(Some(_)) = winpipe::rpc_call(&pipe_name, &req_bytes, 150) {
            return;
        }

        // Auto-spawn sibling lb-tagd.exe if addtag.key is present for this container
        let has_key = LockedVault::open(
            container_path,
            VaultConfig {
                data_dir: data_dir.to_path_buf(),
            },
        )
        .ok()
        .and_then(|l| l.container_id().ok())
        .and_then(|cid| load_addtag_key(data_dir, &cid).ok().flatten())
        .is_some();
        if !has_key {
            return;
        }

        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let tagd_exe = dir.join("lb-tagd.exe");
                if tagd_exe.is_file() && spawn_tagd_detached(&tagd_exe, data_dir) {
                    for _ in 0..16 {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        if let Ok(Some(_)) = winpipe::rpc_call(&pipe_name, &req_bytes, 150) {
                            break;
                        }
                    }
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        let _ = (container_path, rel_name, bytes, sha256, given, data_dir);
    }
}

#[cfg(windows)]
fn quote_win_arg(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in s.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Spawns `lb-tagd.exe` fully detached with `bInheritHandles = FALSE` so it NEVER inherits
/// stdout/stderr/stdin pipe handles from `lb-add.exe` or `lb-add-nmhost.exe`.
#[cfg(windows)]
fn spawn_tagd_detached(tagd_exe: &Path, data_dir: &Path) -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW, DETACHED_PROCESS,
        PROCESS_INFORMATION, STARTUPINFOW,
    };

    let app_wide: Vec<u16> = tagd_exe
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let cmd_str = format!(
        "{} --data-dir {}",
        quote_win_arg(&tagd_exe.to_string_lossy()),
        quote_win_arg(&data_dir.to_string_lossy()),
    );
    let mut cmd_wide: Vec<u16> = OsStr::new(&cmd_str)
        .encode_wide()
        .chain(Some(0))
        .collect();

    let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
    si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

    let cwd_wide: Option<Vec<u16>> = tagd_exe.parent().map(|d| {
        d.as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect()
    });
    let ok = unsafe {
        CreateProcessW(
            app_wide.as_ptr(),
            cmd_wide.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0, // bInheritHandles = FALSE
            CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS | DETACHED_PROCESS,
            std::ptr::null(),
            cwd_wide
                .as_ref()
                .map(|w| w.as_ptr())
                .unwrap_or(std::ptr::null()),
            &si,
            &mut pi,
        )
    };
    if ok != 0 {
        unsafe {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
        true
    } else {
        false
    }
}

/// Sends a best-effort stop command to `lb-tagd.exe` on unlock.
pub fn stop_tagd(data_dir: &Path) {
    #[cfg(windows)]
    {
        let pipe_name = tagd_pipe_name(data_dir);
        let _ = winpipe::rpc_call(&pipe_name, br#"{"cmd":"stop"}"#, 150);
    }
    #[cfg(not(windows))]
    {
        let _ = data_dir;
    }
}

/// Seals a file into `LockedVault::add_drop`, also seals `.lockedbooru/given/<sha256>.json`
/// if `given` is present, and best-effort forwards bytes in RAM to `lb-tagd.exe`.
pub fn seal_and_store_drop(
    container_path: &Path,
    rel_name: &str,
    bytes: &Zeroizing<Vec<u8>>,
    given: Option<&GivenBlock>,
    data_dir: &Path,
) -> Result<SealStoreOutcome, String> {
    let cfg = VaultConfig {
        data_dir: data_dir.to_path_buf(),
    };
    let locked = LockedVault::open(container_path, cfg).map_err(|e| e.to_string())?;
    let clean_rel = sanitize_rel_path(rel_name);

    match locked.add_drop(&clean_rel, bytes.as_slice()).map_err(|e| e.to_string())? {
        DropOutcome::Duplicate => Ok(SealStoreOutcome::Duplicate),
        DropOutcome::Added { entry_id } => {
            let sha256 = sha256_hex(bytes.as_slice());

            if let Some(g) = given {
                let given_bytes =
                    Zeroizing::new(serde_json::to_vec(g).map_err(|e| e.to_string())?);
                let given_rel = format!(".lockedbooru/given/{sha256}.json");
                let _ = locked
                    .add_drop(&given_rel, given_bytes.as_slice())
                    .map_err(|e| e.to_string())?;
            }

            forward_to_tagd_best_effort(container_path, &clean_rel, bytes, &sha256, given, data_dir);

            Ok(SealStoreOutcome::Added { entry_id, sha256 })
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use vault::{KdfParams, Vault};

    #[test]
    fn md5_vectors_match_rfc1321() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
    }

    #[test]
    fn check_source_site_drops_meta_and_enforces_limits() {
        let raw = serde_json::json!({
            "site": "Danbooru",
            "post": 123456,
            "rating": "S",
            "tags": {
                "general": ["1girl", "blue_sky", "1girl"],
                "character": ["hatsune_miku"],
                "copyright": ["vocaloid"],
                "artist": ["sample_artist"],
                "meta": ["highres", "commentary_request"]
            }
        });
        let parsed = check_source(&raw).expect("valid site block");
        match parsed {
            GivenBlock::Site {
                site,
                post,
                rating,
                tags,
            } => {
                assert_eq!(site, "danbooru");
                assert_eq!(post, "123456");
                assert_eq!(rating, "s");
                assert_eq!(tags.general, vec!["1girl", "blue_sky"]);
                assert_eq!(tags.character, vec!["hatsune_miku"]);
                assert_eq!(tags.copyright, vec!["vocaloid"]);
                assert_eq!(tags.artist, vec!["sample_artist"]);
            }
            _ => panic!("expected site block"),
        }

        // Bad rating rejected
        let bad_rating = serde_json::json!({
            "site": "danbooru",
            "post": "1",
            "rating": "x",
            "tags": { "general": [] }
        });
        assert!(check_source(&bad_rating).is_err());

        // Overlong tag rejected
        let long_tag = "a".repeat(MAX_TAG_LEN + 1);
        let bad_tag = serde_json::json!({
            "site": "danbooru",
            "post": "1",
            "rating": "g",
            "tags": { "general": [long_tag] }
        });
        assert!(check_source(&bad_tag).is_err());

        // Too many tags rejected
        let too_many: Vec<String> = (0..=MAX_TAGS_PER_CATEGORY).map(|i| format!("t{i}")).collect();
        let bad_count = serde_json::json!({
            "site": "danbooru",
            "post": "1",
            "rating": "g",
            "tags": { "general": too_many }
        });
        assert!(check_source(&bad_count).is_err());
    }

    #[test]
    fn check_source_url_validation() {
        let ok = serde_json::json!({
            "page": "https://example.com/gallery/1",
            "file": "https://cdn.example.com/img/full.png"
        });
        assert!(matches!(check_source(&ok), Ok(GivenBlock::Source { .. })));

        let js_scheme = serde_json::json!({
            "page": "javascript:alert(1)",
            "file": "https://cdn.example.com/a.png"
        });
        assert!(check_source(&js_scheme).is_err());

        let file_scheme = serde_json::json!({
            "page": "https://example.com/",
            "file": "file:///C:/Windows/win.ini"
        });
        assert!(check_source(&file_scheme).is_err());

        let long_url = format!("https://example.com/{}", "a".repeat(MAX_URL_LEN));
        let too_long = serde_json::json!({
            "page": "https://example.com/",
            "file": long_url
        });
        assert!(check_source(&too_long).is_err());
    }

    #[test]
    fn lbt_seal_verify_and_tamper_rejection() {
        let key = [0x42u8; 32];
        let payload = serde_json::json!({
            "sha256": "deadbeef",
            "tags": ["1girl", "solo"],
            "rating": "g"
        });
        let sealed = seal_lbt(&key, &payload).expect("seal");
        assert_eq!(&sealed[0..4], b"LBT1");
        let parsed = verify_lbt(&key, &sealed).expect("verify");
        assert_eq!(parsed, payload);

        // Wrong key fails
        assert!(verify_lbt(&[0x43u8; 32], &sealed).is_err());

        // Flipped byte fails
        let mut tampered = sealed.to_vec();
        tampered[10] ^= 0x01;
        assert!(verify_lbt(&key, &tampered).is_err());
    }

    #[test]
    fn seal_and_store_drop_with_given_and_dedup() {
        let tmp = std::env::temp_dir().join(format!(
            "lb_add_unit_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let data_dir = tmp.join("data");
        let lfb = tmp.join("test.lfb");

        let v = Vault::create(
            &lfb,
            b"unit-pw",
            KdfParams::TEST,
            VaultConfig {
                data_dir: data_dir.clone(),
            },
        )
        .unwrap();
        v.lock().unwrap();

        let bytes = Zeroizing::new(b"hello personal booru image bytes".to_vec());
        let given = GivenBlock::Source {
            page: "https://example.com/p/1".into(),
            file: "https://example.com/i/1.png".into(),
        };

        let out1 = seal_and_store_drop(&lfb, "folder/img.png", &bytes, Some(&given), &data_dir)
            .expect("first add");
        assert!(matches!(out1, SealStoreOutcome::Added { .. }));

        // Unlock & merge
        let mut v2 = Vault::open(
            &lfb,
            b"unit-pw",
            VaultConfig {
                data_dir: data_dir.clone(),
            },
        )
        .unwrap();
        let rep = v2.merge_drops().unwrap();
        assert_eq!(rep.added.len(), 2); // image + .lockedbooru/given/<sha256>.json
        let sha = sha256_hex(&bytes);
        let given_read = v2.read_file(&format!(".lockedbooru/given/{sha}.json")).unwrap();
        let parsed_given: GivenBlock = serde_json::from_slice(&given_read).unwrap();
        assert_eq!(parsed_given, given);
        v2.lock().unwrap();

        // Duplicate while locked
        let out2 = seal_and_store_drop(&lfb, "folder/img_copy.png", &bytes, None, &data_dir)
            .expect("dup add");
        assert_eq!(out2, SealStoreOutcome::Duplicate);

        // Plain delete check
        let del_target = tmp.join("todelete.bin");
        std::fs::write(&del_target, b"bye").unwrap();
        plain_delete_file(&del_target).unwrap();
        assert!(!del_target.exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
