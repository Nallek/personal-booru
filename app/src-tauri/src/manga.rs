use flate2::read::DeflateDecoder;
use rand_core::RngCore;
use std::cmp::Ordering;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const MANGA_IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp", "avif", "jfif"];

pub fn is_manga_image_name(name: &str) -> bool {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    MANGA_IMAGE_EXTS.contains(&ext.as_str())
}

/// Natural human sort comparing embedded integers numerically (`ch2/page2.jpg` < `ch2/page10.jpg` < `ch10/page1.jpg`).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        let ca = ab[i];
        let cb = bb[j];
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let mut ia = i;
            while ia < ab.len() && ab[ia].is_ascii_digit() {
                ia += 1;
            }
            let mut jb = j;
            while jb < bb.len() && bb[jb].is_ascii_digit() {
                jb += 1;
            }
            let na = &a[i..ia];
            let nb = &b[j..jb];
            let sa = na.trim_start_matches('0');
            let sb = nb.trim_start_matches('0');
            let ord = sa.len().cmp(&sb.len()).then_with(|| sa.cmp(sb)).then_with(|| na.len().cmp(&nb.len()));
            if ord != Ordering::Equal {
                return ord;
            }
            i = ia;
            j = jb;
        } else {
            let la = ca.to_ascii_lowercase();
            let lb = cb.to_ascii_lowercase();
            if la != lb {
                return la.cmp(&lb);
            }
            i += 1;
            j += 1;
        }
    }
    ab.len().cmp(&bb.len())
}

pub struct PreparedMangaPage {
    pub local_path: PathBuf,
    pub rel_inside_series: String,
    pub chapter: String,
    pub size: u64,
    pub mtime: f64,
    pub width: i64,
    pub height: i64,
}

pub struct StagedManga {
    pub title: String,
    pub pages: Vec<PreparedMangaPage>,
    pub temp_dir: Option<PathBuf>,
    pub failed_entries: usize,
}

impl Drop for StagedManga {
    fn drop(&mut self) {
        if let Some(ref d) = self.temp_dir {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

pub fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "manga".into()
    } else {
        trimmed
    }
}

/// Fast header-only image dimension probe (PNG, GIF, JPEG, WebP, BMP) without decoding pixels.
pub fn probe_image_dims(path: &Path) -> (i64, i64) {
    let Ok(mut f) = std::fs::File::open(path) else {
        return (800, 1200);
    };
    let mut buf = vec![0u8; 65536];
    let Ok(n) = f.read(&mut buf) else {
        return (800, 1200);
    };
    let b = &buf[..n];
    // PNG
    if b.len() >= 24 && &b[0..8] == b"\x89PNG\r\n\x1a\n" {
        let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]) as i64;
        let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]) as i64;
        if w > 0 && h > 0 {
            return (w, h);
        }
    }
    // GIF
    if b.len() >= 10 && (&b[0..6] == b"GIF87a" || &b[0..6] == b"GIF89a") {
        let w = u16::from_le_bytes([b[6], b[7]]) as i64;
        let h = u16::from_le_bytes([b[8], b[9]]) as i64;
        if w > 0 && h > 0 {
            return (w, h);
        }
    }
    // BMP
    if b.len() >= 26 && &b[0..2] == b"BM" {
        let w = i32::from_le_bytes([b[18], b[19], b[20], b[21]]).unsigned_abs() as i64;
        let h = i32::from_le_bytes([b[22], b[23], b[24], b[25]]).unsigned_abs() as i64;
        if w > 0 && h > 0 {
            return (w, h);
        }
    }
    // WebP
    if b.len() >= 30 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        if &b[12..16] == b"VP8X" && b.len() >= 30 {
            let w = (1 + (b[24] as u32 | ((b[25] as u32) << 8) | ((b[26] as u32) << 16))) as i64;
            let h = (1 + (b[27] as u32 | ((b[28] as u32) << 8) | ((b[29] as u32) << 16))) as i64;
            if w > 0 && h > 0 {
                return (w, h);
            }
        } else if &b[12..16] == b"VP8 " && b.len() >= 30 && b[23] == 0x9d && b[24] == 0x01 && b[25] == 0x2a {
            let w = (u16::from_le_bytes([b[26], b[27]]) & 0x3FFF) as i64;
            let h = (u16::from_le_bytes([b[28], b[29]]) & 0x3FFF) as i64;
            if w > 0 && h > 0 {
                return (w, h);
            }
        } else if &b[12..16] == b"VP8L" && b.len() >= 25 && b[20] == 0x2f {
            let bits = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
            let w = ((bits & 0x3FFF) + 1) as i64;
            let h = (((bits >> 14) & 0x3FFF) + 1) as i64;
            if w > 0 && h > 0 {
                return (w, h);
            }
        }
    }
    // JPEG
    if b.len() >= 4 && b[0] == 0xFF && b[1] == 0xD8 {
        let mut i = 2usize;
        while i + 9 < b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < b.len() && b[i] == 0xFF {
                i += 1;
            }
            if i >= b.len() {
                break;
            }
            let marker = b[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if i + 2 > b.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([b[i], b[i + 1]]) as usize;
            if seg_len < 2 || i + seg_len > b.len() {
                break;
            }
            if matches!(
                marker,
                0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF
            ) && seg_len >= 7
            {
                let h = u16::from_be_bytes([b[i + 3], b[i + 4]]) as i64;
                let w = u16::from_be_bytes([b[i + 5], b[i + 6]]) as i64;
                if w > 0 && h > 0 {
                    return (w, h);
                }
            }
            i += seg_len;
        }
    }
    (800, 1200)
}

/// Stages a manga folder OR `.cbz`/`.zip` archive into naturally sorted pages ready for streaming import.
/// When `stage_parent` is provided (e.g. `<mount>/.lockedbooru/tmp`), `.cbz` archives extract strictly inside
/// the volatile RAM-only WinFsp subtree so plaintext never touches real NTFS.
pub fn stage_manga_source(src_path: &Path, stage_parent: Option<&Path>) -> Result<StagedManga, String> {
    if src_path.is_dir() {
        let title = src_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Manga")
            .to_string();
        let mut found: Vec<(String, PathBuf, String)> = Vec::new();
        let mut stack = vec![(src_path.to_path_buf(), String::new())];
        while let Some((dir, rel_dir)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for ent in rd.flatten() {
                let p = ent.path();
                let name = ent.file_name().to_string_lossy().to_string();
                if name.starts_with('.') || name.eq_ignore_ascii_case("__MACOSX") {
                    continue;
                }
                let Ok(meta) = std::fs::symlink_metadata(&p) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                let rel = if rel_dir.is_empty() {
                    name.clone()
                } else {
                    format!("{rel_dir}/{name}")
                };
                if meta.is_dir() {
                    stack.push((p, rel));
                } else if meta.is_file() && is_manga_image_name(&name) {
                    found.push((rel, p, rel_dir.clone()));
                }
            }
        }
        if found.is_empty() {
            return Err("No manga page images (.jpg, .png, .webp, .gif) found in that folder.".into());
        }
        found.sort_by(|a, b| natural_cmp(&a.0, &b.0));

        let mut pages = Vec::with_capacity(found.len());
        for (rel, lp, chapter) in found {
            let meta = std::fs::metadata(&lp).map_err(|e| e.to_string())?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let (w, h) = probe_image_dims(&lp);
            pages.push(PreparedMangaPage {
                local_path: lp,
                rel_inside_series: rel,
                chapter,
                size: meta.len(),
                mtime,
                width: w,
                height: h,
            });
        }
        return Ok(StagedManga {
            title,
            pages,
            temp_dir: None,
            failed_entries: 0,
        });
    }

    if src_path.is_file() {
        let ext = src_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if ext == "cbz" || ext == "zip" {
            return extract_cbz_archive(src_path, stage_parent);
        }
    }
    Err("Select a manga folder of images or a .cbz / .zip archive.".into())
}

/// Zero-dependency ZIP / CBZ extractor supporting Stored (0) and Deflate (8) via `flate2`.
/// Enforces strict entry-count, per-page, and total-output caps against ZIP bombs.
fn extract_cbz_archive(archive_path: &Path, stage_parent: Option<&Path>) -> Result<StagedManga, String> {
    const MAX_ENTRIES: usize = 2_000;
    const MAX_PAGE_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB per page
    const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB total archive output

    let title = archive_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Manga")
        .to_string();

    let mut f = std::fs::File::open(archive_path)
        .map_err(|e| format!("Failed to open archive: {e}"))?;
    let file_len = f.metadata().map_err(|e| e.to_string())?.len();
    if file_len < 22 {
        return Err("Archive is too small or invalid ZIP/CBZ.".into());
    }

    // Locate End of Central Directory (EOCD) signature 0x06054b50 in the trailing 65 KiB
    let tail_len = file_len.min(65_557) as usize;
    let tail_start = file_len - (tail_len as u64);
    f.seek(SeekFrom::Start(tail_start)).map_err(|e| e.to_string())?;
    let mut tail = vec![0u8; tail_len];
    f.read_exact(&mut tail).map_err(|e| e.to_string())?;

    let mut eocd_pos = None;
    for i in (0..=tail_len.saturating_sub(22)).rev() {
        if &tail[i..i + 4] == b"PK\x05\x06" {
            eocd_pos = Some(i);
            break;
        }
    }
    let epos = eocd_pos.ok_or_else(|| "Not a valid ZIP / CBZ archive (missing EOCD).".to_string())?;
    let cd_size = u32::from_le_bytes(tail[epos + 12..epos + 16].try_into().unwrap()) as usize;
    let cd_offset = u32::from_le_bytes(tail[epos + 16..epos + 20].try_into().unwrap()) as u64;
    if cd_offset + (cd_size as u64) > file_len {
        return Err("ZIP central directory out of bounds.".into());
    }

    f.seek(SeekFrom::Start(cd_offset)).map_err(|e| e.to_string())?;
    let mut cd = vec![0u8; cd_size];
    f.read_exact(&mut cd).map_err(|e| e.to_string())?;

    struct ZipEnt {
        name: String,
        method: u16,
        comp_size: u64,
        local_off: u64,
    }
    let mut entries = Vec::new();
    let mut pos = 0usize;
    while pos + 46 <= cd.len() {
        if &cd[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let method = u16::from_le_bytes(cd[pos + 10..pos + 12].try_into().unwrap());
        let comp_size = u32::from_le_bytes(cd[pos + 20..pos + 24].try_into().unwrap()) as u64;
        let name_len = u16::from_le_bytes(cd[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(cd[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let comment_len = u16::from_le_bytes(cd[pos + 32..pos + 34].try_into().unwrap()) as usize;
        let local_off = u32::from_le_bytes(cd[pos + 42..pos + 46].try_into().unwrap()) as u64;
        let header_end = pos + 46 + name_len + extra_len + comment_len;
        if header_end > cd.len() {
            break;
        }
        let raw_name = String::from_utf8_lossy(&cd[pos + 46..pos + 46 + name_len]).replace('\\', "/");
        pos = header_end;

        if raw_name.ends_with('/')
            || raw_name.starts_with('/')
            || raw_name.split('/').any(|seg| seg == "..")
        {
            continue;
        }
        if raw_name.split('/').any(|seg| seg.starts_with('.') || seg.eq_ignore_ascii_case("__MACOSX")) {
            continue;
        }
        if is_manga_image_name(&raw_name) && (method == 0 || method == 8) {
            if entries.len() >= MAX_ENTRIES {
                return Err(format!("Archive exceeds maximum {MAX_ENTRIES} image pages."));
            }
            entries.push(ZipEnt {
                name: raw_name,
                method,
                comp_size,
                local_off,
            });
        }
    }

    if entries.is_empty() {
        return Err("No supported page images found inside this .cbz / .zip archive.".into());
    }
    entries.sort_by(|a, b| natural_cmp(&a.name, &b.name));

    let mut rnd = [0u8; 6];
    rand_core::OsRng.fill_bytes(&mut rnd);
    let base_tmp = stage_parent
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| vault::dpapi::default_data_dir().join("tmp"));
    let stage_dir = base_tmp.join(format!("manga_{}", hex::encode(rnd)));
    std::fs::create_dir_all(&stage_dir).map_err(|e| e.to_string())?;

    let mut pages = Vec::with_capacity(entries.len());
    let mut failed_entries = 0usize;
    let mut total_extracted = 0u64;
    for (idx, ent) in entries.into_iter().enumerate() {
        if ent.comp_size > MAX_PAGE_BYTES || ent.local_off.saturating_add(30) > file_len {
            failed_entries += 1;
            continue;
        }
        if f.seek(SeekFrom::Start(ent.local_off)).is_err() {
            failed_entries += 1;
            continue;
        }
        let mut lhdr = [0u8; 30];
        if f.read_exact(&mut lhdr).is_err() || &lhdr[0..4] != b"PK\x03\x04" {
            failed_entries += 1;
            continue;
        }
        let ln_len = u16::from_le_bytes([lhdr[26], lhdr[27]]) as u64;
        let le_len = u16::from_le_bytes([lhdr[28], lhdr[29]]) as u64;
        let data_off = ent.local_off.saturating_add(30).saturating_add(ln_len).saturating_add(le_len);
        if data_off.saturating_add(ent.comp_size) > file_len {
            failed_entries += 1;
            continue;
        }
        if f.seek(SeekFrom::Start(data_off)).is_err() {
            failed_entries += 1;
            continue;
        }

        let mut comp = vec![0u8; ent.comp_size as usize];
        if f.read_exact(&mut comp).is_err() {
            failed_entries += 1;
            continue;
        }
        let plain = if ent.method == 0 {
            comp
        } else {
            let mut dec = DeflateDecoder::new(&comp[..]).take(MAX_PAGE_BYTES.saturating_add(1));
            let mut out = Vec::new();
            if dec.read_to_end(&mut out).is_err() || (out.len() as u64) > MAX_PAGE_BYTES {
                failed_entries += 1;
                continue;
            }
            out
        };
        total_extracted = total_extracted.saturating_add(plain.len() as u64);
        if total_extracted > MAX_TOTAL_BYTES {
            let _ = std::fs::remove_dir_all(&stage_dir);
            return Err("Archive exceeds maximum 2 GiB total extracted size.".into());
        }

        let ext = Path::new(&ent.name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("jpg");
        let chapter = ent
            .name
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_default();
        let clean_rel = format!("{:04}.{}", idx + 1, ext.to_ascii_lowercase());
        let out_path = stage_dir.join(&clean_rel);
        if std::fs::write(&out_path, &plain).is_err() {
            failed_entries += 1;
            continue;
        }
        let (w, h) = probe_image_dims(&out_path);
        pages.push(PreparedMangaPage {
            local_path: out_path,
            rel_inside_series: clean_rel,
            chapter,
            size: plain.len() as u64,
            mtime: 0.0,
            width: w,
            height: h,
        });
    }

    if pages.is_empty() {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err("Failed to extract any readable images from archive.".into());
    }

    Ok(StagedManga {
        title,
        pages,
        temp_dir: Some(stage_dir),
        failed_entries,
    })
}
