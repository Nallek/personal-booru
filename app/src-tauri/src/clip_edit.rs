//! Animated clip trimmer / multi-cut editor powered by ffmpeg (zero visible console windows).
//!
//! All temporary outputs are written exclusively inside the mounted vault's RAM-only
//! `.lockedbooru/tmp/` directory — never to host disk `%TEMP%`.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaProbeInfo {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub has_audio: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeSegment {
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipEditResult {
    pub item_id: i64,
    pub path: String,
    pub sha256: String,
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub size: u64,
    pub retag_started: bool,
}

fn new_silent_cmd(bin: &str) -> Command {
    let resolved: std::path::PathBuf = match bin {
        "ffmpeg" => crate::runtime_pack::managed_ffmpeg_exe()
            .unwrap_or_else(|| std::path::PathBuf::from("ffmpeg")),
        "ffprobe" => crate::runtime_pack::managed_ffprobe_exe()
            .unwrap_or_else(|| std::path::PathBuf::from("ffprobe")),
        other => std::path::PathBuf::from(other),
    };
    let mut cmd = Command::new(resolved);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Probes duration, dimensions, and audio presence via `ffprobe`.
pub fn probe_media_info(path: &Path) -> Result<MediaProbeInfo, String> {
    let out = new_silent_cmd("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-i",
        ])
        .arg(path)
        .output()
        .map_err(|e| format!("ffprobe failed to start (is ffmpeg installed?): {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("ffprobe failed: {}", err.trim()));
    }

    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("failed to parse ffprobe output: {e}"))?;

    let mut duration = v
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(|d| d.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| d.as_f64()))
        .unwrap_or(0.0);

    let mut width = 0u32;
    let mut height = 0u32;
    let mut has_audio = false;

    if let Some(streams) = v.get("streams").and_then(|s| s.as_array()) {
        for st in streams {
            let codec_type = st.get("codec_type").and_then(|c| c.as_str()).unwrap_or("");
            if codec_type == "video" && width == 0 {
                width = st.get("width").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                height = st.get("height").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
                if duration <= 0.0 {
                    duration = st
                        .get("duration")
                        .and_then(|d| {
                            d.as_str()
                                .and_then(|s| s.parse::<f64>().ok())
                                .or_else(|| d.as_f64())
                        })
                        .unwrap_or(0.0);
                }
            } else if codec_type == "audio" {
                has_audio = true;
            }
        }
    }

    Ok(MediaProbeInfo {
        duration: duration.max(0.0),
        width,
        height,
        has_audio,
    })
}

/// Normalizes and validates user-selected keep segments (`[(start, end), ...]`).
pub fn normalize_keep_segments(
    duration: f64,
    segments: &[TimeSegment],
) -> Result<Vec<(f64, f64)>, String> {
    if segments.is_empty() {
        return Err("At least one clip segment must be kept.".into());
    }
    let max_d = if duration > 0.05 { duration } else { 1e9 };
    let mut cleaned: Vec<(f64, f64)> = Vec::with_capacity(segments.len());
    for seg in segments {
        if !seg.start.is_finite() || !seg.end.is_finite() {
            continue;
        }
        let s = seg.start.max(0.0).min(max_d);
        let e = seg.end.max(0.0).min(max_d);
        if e - s >= 0.04 {
            cleaned.push((s, e));
        }
    }
    if cleaned.is_empty() {
        return Err("Remaining clip is too short (< 0.05s).".into());
    }
    cleaned.sort_by(|a, b| a.0.total_cmp(&b.0));

    // Merge overlapping or adjacent segments
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(cleaned.len());
    for (s, e) in cleaned {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 + 0.015 {
                if e > last.1 {
                    last.1 = e;
                }
                continue;
            }
        }
        merged.push((s, e));
    }

    let total_kept: f64 = merged.iter().map(|(s, e)| e - s).sum();
    if total_kept < 0.05 {
        return Err("Remaining clip is too short (< 0.05s).".into());
    }
    Ok(merged)
}

fn build_filter_complex(segments: &[(f64, f64)], has_audio: bool, is_gif: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut concat_inputs = String::new();
    for (i, (s, e)) in segments.iter().enumerate() {
        parts.push(format!(
            "[0:v]trim=start={s:.4}:end={e:.4},setpts=PTS-STARTPTS[v{i}]"
        ));
        if has_audio && !is_gif {
            parts.push(format!(
                "[0:a]atrim=start={s:.4}:end={e:.4},asetpts=PTS-STARTPTS[a{i}]"
            ));
            concat_inputs.push_str(&format!("[v{i}][a{i}]"));
        } else {
            concat_inputs.push_str(&format!("[v{i}]"));
        }
    }
    let n = segments.len();
    if is_gif {
        if n == 1 {
            parts.push(
                "[v0]split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3[outv]".into(),
            );
        } else {
            parts.push(format!(
                "{concat_inputs}concat=n={n}:v=1:a=0[catv];[catv]split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=3[outv]"
            ));
        }
    } else if has_audio {
        parts.push(format!("{concat_inputs}concat=n={n}:v=1:a=1[outv][outa]"));
    } else if n == 1 {
        parts.push("[v0]null[outv]".into());
    } else {
        parts.push(format!("{concat_inputs}concat=n={n}:v=1:a=0[outv]"));
    }
    parts.join(";")
}

/// Renders the kept segments of `src_path` into `dst_path` preserving format & audio.
pub fn render_trimmed_clip(
    src_path: &Path,
    dst_path: &Path,
    ext: &str,
    keep_segments: &[TimeSegment],
) -> Result<MediaProbeInfo, String> {
    let src_info = probe_media_info(src_path)?;
    let segs = normalize_keep_segments(src_info.duration, keep_segments)?;
    let ext_low = ext.trim_start_matches('.').to_ascii_lowercase();
    let is_gif = ext_low == "gif";
    let use_audio = src_info.has_audio && !is_gif;
    let fc = build_filter_complex(&segs, use_audio, is_gif);

    // Ensure even dimensions for H.264/yuv420p compatibility when needed
    let attempts: Vec<Vec<&str>> = if is_gif {
        vec![vec!["-f", "gif"]]
    } else if ext_low == "webm" {
        let mut vp9 = vec![
            "-c:v", "libvpx-vp9", "-crf", "28", "-b:v", "0", "-deadline", "good",
            "-cpu-used", "4", "-row-mt", "1", "-threads", "0", "-pix_fmt", "yuv420p",
        ];
        if use_audio {
            vp9.extend(["-c:a", "libopus", "-b:a", "128k"]);
        }
        vp9.extend(["-f", "webm"]);

        let mut vp8 = vec![
            "-c:v", "libvpx", "-crf", "24", "-b:v", "2M", "-deadline", "realtime",
            "-cpu-used", "4", "-threads", "0", "-pix_fmt", "yuv420p",
        ];
        if use_audio {
            vp8.extend(["-c:a", "libvorbis", "-q:a", "4"]);
        }
        vp8.extend(["-f", "webm"]);
        vec![vp9, vp8]
    } else {
        // .mp4 / .m4v / .mov / .mkv / fallback: try fast NVIDIA NVENC first, then libx264
        let fmt_name = match ext_low.as_str() {
            "mkv" => "matroska",
            "mov" => "mov",
            _ => "mp4",
        };
        let mut nvenc = vec![
            "-c:v", "h264_nvenc", "-preset", "p4", "-cq", "20", "-pix_fmt", "yuv420p",
        ];
        if use_audio {
            nvenc.extend(["-c:a", "aac", "-b:a", "160k"]);
        }
        if fmt_name == "mp4" || fmt_name == "mov" {
            nvenc.extend(["-movflags", "+faststart"]);
        }
        nvenc.extend(["-f", fmt_name]);

        let mut x264 = vec![
            "-c:v", "libx264", "-preset", "fast", "-crf", "19", "-pix_fmt", "yuv420p",
        ];
        if use_audio {
            x264.extend(["-c:a", "aac", "-b:a", "160k"]);
        }
        if fmt_name == "mp4" || fmt_name == "mov" {
            x264.extend(["-movflags", "+faststart"]);
        }
        x264.extend(["-f", fmt_name]);

        vec![nvenc, x264]
    };

    let mut last_err = String::new();
    for codec_args in attempts {
        let _ = std::fs::remove_file(dst_path);
        let mut cmd = new_silent_cmd("ffmpeg");
        cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(src_path)
            .args(["-filter_complex", &fc, "-map", "[outv]"]);
        if use_audio {
            cmd.args(["-map", "[outa]"]);
        }
        cmd.args(&codec_args).arg(dst_path);

        let out = cmd
            .output()
            .map_err(|e| format!("ffmpeg failed to start: {e}"))?;
        if out.status.success()
            && dst_path
                .metadata()
                .map(|m| m.len() > 0)
                .unwrap_or(false)
        {
            return probe_media_info(dst_path).or_else(|_| {
                let dur: f64 = segs.iter().map(|(s, e)| e - s).sum();
                Ok(MediaProbeInfo {
                    duration: dur,
                    width: src_info.width,
                    height: src_info.height,
                    has_audio: use_audio,
                })
            });
        }
        last_err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    }

    let _ = std::fs::remove_file(dst_path);
    Err(if last_err.is_empty() {
        "ffmpeg failed to render edited clip".into()
    } else {
        format!("ffmpeg failed: {last_err}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_merges_and_clamps_segments() {
        let segs = vec![
            TimeSegment { start: 5.0, end: 8.0 },
            TimeSegment { start: -1.0, end: 2.0 },
            TimeSegment { start: 2.005, end: 3.5 },
            TimeSegment { start: 9.0, end: 15.0 },
        ];
        let norm = normalize_keep_segments(10.0, &segs).unwrap();
        assert_eq!(norm.len(), 3);
        assert!((norm[0].0 - 0.0).abs() < 1e-6);
        assert!((norm[0].1 - 3.5).abs() < 1e-6);
        assert!((norm[1].0 - 5.0).abs() < 1e-6);
        assert!((norm[1].1 - 8.0).abs() < 1e-6);
        assert!((norm[2].0 - 9.0).abs() < 1e-6);
        assert!((norm[2].1 - 10.0).abs() < 1e-6);
    }

    #[test]
    fn normalize_rejects_empty_result() {
        let segs = vec![TimeSegment { start: 2.0, end: 2.01 }];
        assert!(normalize_keep_segments(10.0, &segs).is_err());
    }
}
