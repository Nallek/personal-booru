"""Media hashing, image decoding, thumbnails, and streaming ffmpeg video decoding.

All decoding operates in RAM or directly from/to the container mount — zero temp
files are ever written outside the mount.
"""

from __future__ import annotations

import hashlib
import io
import json
import os
import shutil
import struct
import subprocess
import threading
import time
from pathlib import Path
from typing import Any, Iterator

from PIL import Image, ImageOps

from .config import (
    LOSSLESS_EXTENSIONS,
    PREVIEW_MAX_SECONDS,
    PREVIEW_MAX_SIDE,
    PREVIEWS_REL,
    THUMB_MAX_SIDE,
    THUMBS_REL,
    VIDEO_FPS,
    VIDEO_MAX_FRAMES,
    VIDEO_MAX_SIDE,
)

_CHUNK_BYTES = 1024 * 1024  # 1 MiB
_SUBPROCESS_FLAGS = getattr(subprocess, "CREATE_NO_WINDOW", 0)


def hash_bytes(data: bytes) -> tuple[str, str, str]:
    """Single-pass SHA-256, MD5, and SHA-512 over in-memory bytes."""
    h256 = hashlib.sha256()
    hmd5 = hashlib.md5()
    h512 = hashlib.sha512()
    h256.update(data)
    hmd5.update(data)
    h512.update(data)
    return h256.hexdigest(), hmd5.hexdigest(), h512.hexdigest()


def hash_file(path: Path | str) -> tuple[str, str, str, int]:
    """Single-read SHA-256, MD5, SHA-512, and byte size for a file path."""
    h256 = hashlib.sha256()
    hmd5 = hashlib.md5()
    h512 = hashlib.sha512()
    total = 0
    with open(path, "rb") as fh:
        while True:
            chunk = fh.read(_CHUNK_BYTES)
            if not chunk:
                break
            total += len(chunk)
            h256.update(chunk)
            hmd5.update(chunk)
            h512.update(chunk)
    return h256.hexdigest(), hmd5.hexdigest(), h512.hexdigest(), total


def is_lossless_image(path_or_rel: str | Path, raw_bytes: bytes | None = None) -> bool:
    """Detect whether an image format is lossless (PNG/BMP/TIFF or WebP VP8L)."""
    ext = Path(str(path_or_rel)).suffix.lower()
    if ext in LOSSLESS_EXTENSIONS:
        return True
    if ext == ".webp":
        header = raw_bytes[:32] if raw_bytes is not None else b""
        if not header and isinstance(path_or_rel, Path) and path_or_rel.exists():
            try:
                with open(path_or_rel, "rb") as fh:
                    header = fh.read(32)
            except OSError:
                header = b""
        if b"VP8L" in header:
            return True
    return False


def _flatten_to_rgb(img: Image.Image) -> Image.Image:
    """Composite alpha onto white background and return an RGB copy."""
    if img.mode == "RGB":
        return img.copy()
    if img.mode in ("RGBA", "LA") or (img.mode == "P" and "transparency" in img.info):
        rgba = img.convert("RGBA")
        bg = Image.new("RGB", rgba.size, (255, 255, 255))
        bg.paste(rgba, mask=rgba.split()[3])
        return bg
    return img.convert("RGB")


def decode_image(
    source: Path | str | bytes,
    path_hint: str | Path = "",
) -> tuple[Image.Image, dict[str, Any]]:
    """Decode an image with EXIF orientation normalization (from file path or RAM bytes)."""
    raw_bytes = source if isinstance(source, (bytes, bytearray, memoryview)) else None
    hint = path_hint if path_hint else (source if not isinstance(source, (bytes, bytearray, memoryview)) else "")

    if raw_bytes is not None:
        bio = io.BytesIO(bytes(raw_bytes))
        cm = Image.open(bio)
    else:
        cm = Image.open(source)

    with cm as im:
        animated = bool(getattr(im, "is_animated", False)) and int(getattr(im, "n_frames", 1)) > 1
        n_frames = int(getattr(im, "n_frames", 1))
        transposed = ImageOps.exif_transpose(im)
        rgb = _flatten_to_rgb(transposed)
        width, height = rgb.size
        lossless = is_lossless_image(hint, bytes(raw_bytes[:64]) if raw_bytes is not None else None)

    return rgb, {
        "width": width,
        "height": height,
        "animated": animated,
        "n_frames": n_frames,
        "lossless": lossless,
    }


def decode_animated_image_frames(
    source: Path | str | bytes,
    max_frames: int = VIDEO_MAX_FRAMES,
    max_side: int = VIDEO_MAX_SIDE,
) -> tuple[list[tuple[float, Image.Image]], float]:
    """Extract evenly spaced frames from an animated GIF/WebP in memory."""
    raw_bytes = source if isinstance(source, (bytes, bytearray, memoryview)) else None
    cm = Image.open(io.BytesIO(bytes(raw_bytes))) if raw_bytes is not None else Image.open(source)
    frames: list[tuple[float, Image.Image]] = []
    total_dur_s = 0.0
    with cm as im:
        n_frames = max(1, int(getattr(im, "n_frames", 1)))
        durations_ms: list[float] = []
        for idx in range(n_frames):
            try:
                im.seek(idx)
                d = float(im.info.get("duration", 100) or 100)
                durations_ms.append(max(10.0, d))
            except EOFError:
                break
        n_actual = len(durations_ms)
        total_dur_s = sum(durations_ms) / 1000.0
        if n_actual == 0:
            return [], 0.0
        step = max(1, (n_actual + max_frames - 1) // max_frames)
        t_acc = 0.0
        for idx in range(n_actual):
            if idx % step == 0 and len(frames) < max_frames:
                im.seek(idx)
                rgb = _flatten_to_rgb(im)
                w, h = rgb.size
                if max(w, h) > max_side:
                    scale = max_side / float(max(w, h))
                    rgb = rgb.resize(
                        (max(1, int(round(w * scale))), max(1, int(round(h * scale)))),
                        Image.Resampling.BICUBIC,
                    )
                frames.append((t_acc, rgb))
            t_acc += durations_ms[idx] / 1000.0
    return frames, total_dur_s


def prepare_wd_image(img: Image.Image, target_size: int = 448) -> Image.Image:
    """Resize preserving aspect ratio to fit target_size, then pad onto a white target_size square."""
    rgb = _flatten_to_rgb(img)
    w, h = rgb.size
    side = max(w, h, 1)
    if side != target_size:
        scale = target_size / float(side)
        nw = max(1, min(target_size, int(round(w * scale))))
        nh = max(1, min(target_size, int(round(h * scale))))
        rgb = rgb.resize((nw, nh), Image.Resampling.BICUBIC)
    else:
        nw, nh = w, h
    if nw != target_size or nh != target_size:
        canvas = Image.new("RGB", (target_size, target_size), (255, 255, 255))
        canvas.paste(rgb, ((target_size - nw) // 2, (target_size - nh) // 2))
        return canvas
    return rgb


def make_thumbnail_bytes(img: Image.Image, max_side: int = THUMB_MAX_SIDE) -> bytes:
    """Generate a JPEG thumbnail in memory."""
    rgb = _flatten_to_rgb(img)
    w, h = rgb.size
    if max(w, h) > max_side:
        scale = max_side / float(max(w, h))
        nw = max(1, int(round(w * scale)))
        nh = max(1, int(round(h * scale)))
        rgb = rgb.resize((nw, nh), Image.Resampling.LANCZOS)
    buf = io.BytesIO()
    rgb.save(buf, format="JPEG", quality=85, optimize=True)
    return buf.getvalue()


def write_thumbnail(
    mount_root: Path | str,
    sha256: str,
    img: Image.Image | None,
    max_side: int = THUMB_MAX_SIDE,
    precomputed_bytes: bytes | None = None,
) -> Path:
    """Write thumbnail directly inside the container mount at `.imagetagger/thumbs/<sha256>.jpg`."""
    thumbs_dir = Path(mount_root) / THUMBS_REL
    thumbs_dir.mkdir(parents=True, exist_ok=True)
    dst = thumbs_dir / f"{sha256}.jpg"
    if precomputed_bytes is not None:
        data = precomputed_bytes
    else:
        assert img is not None
        data = make_thumbnail_bytes(img, max_side=max_side)
    # Write directly so WinFsp batches all thumbnails in one atomic background commit
    # instead of triggering a per-file rename + sync flush.
    dst.write_bytes(data)
    return dst


def find_ffmpeg() -> str | None:
    return shutil.which("ffmpeg")


def find_ffprobe() -> str | None:
    return shutil.which("ffprobe")


def probe_video(source: Path | str | bytes) -> dict[str, Any]:
    """Probe video duration, dimensions, bitrate, and fps via ffprobe (file or stdin pipe)."""
    ffprobe = find_ffprobe()
    default = {"duration": 0.0, "width": 0, "height": 0, "bitrate": 0, "fps": 0.0}
    if not ffprobe:
        return default

    is_bytes = isinstance(source, (bytes, bytearray, memoryview))
    cmd = [
        ffprobe,
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
        "-i",
        "pipe:0" if is_bytes else str(source),
    ]
    try:
        proc = subprocess.run(
            cmd,
            input=bytes(source) if is_bytes else None,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=30,
            creationflags=_SUBPROCESS_FLAGS,
        )
    except (OSError, subprocess.SubprocessError):
        return default

    if proc.returncode != 0 or not proc.stdout:
        return default

    try:
        info = json.loads(proc.stdout.decode("utf-8", errors="replace"))
    except json.JSONDecodeError:
        return default

    fmt = info.get("format") or {}
    duration = _safe_float(fmt.get("duration"), 0.0)
    bitrate = _safe_int(fmt.get("bit_rate"), 0)
    width = 0
    height = 0
    fps = 0.0
    for st in info.get("streams") or []:
        if st.get("codec_type") == "video":
            width = _safe_int(st.get("width"), 0)
            height = _safe_int(st.get("height"), 0)
            if duration <= 0.0:
                duration = _safe_float(st.get("duration"), 0.0)
            if bitrate <= 0:
                bitrate = _safe_int(st.get("bit_rate"), 0)
            fps = _parse_rate(st.get("avg_frame_rate") or st.get("r_frame_rate"))
            break
    return {
        "duration": max(0.0, duration),
        "width": width,
        "height": height,
        "bitrate": max(0, bitrate),
        "fps": max(0.0, fps),
    }


def _safe_float(val: Any, default: float = 0.0) -> float:
    try:
        f = float(val)
        return f if f == f else default
    except (TypeError, ValueError):
        return default


def _safe_int(val: Any, default: int = 0) -> int:
    try:
        return int(val)
    except (TypeError, ValueError):
        return default


def _parse_rate(rate: Any) -> float:
    if not rate or not isinstance(rate, str):
        return 0.0
    if "/" in rate:
        num, den = rate.split("/", 1)
        d = _safe_float(den, 0.0)
        return _safe_float(num, 0.0) / d if d > 0.0 else 0.0
    return _safe_float(rate, 0.0)


def _read_exact(stream, n: int) -> bytes:
    chunks: list[bytes] = []
    remaining = n
    while remaining > 0:
        buf = stream.read(remaining)
        if not buf:
            break
        chunks.append(buf)
        remaining -= len(buf)
    return b"".join(chunks)


def iter_video_frames(
    source: Path | str | bytes,
    fps: float = VIDEO_FPS,
    max_frames: int = VIDEO_MAX_FRAMES,
    max_side: int = VIDEO_MAX_SIDE,
    start_s: float = 0.0,
) -> Iterator[tuple[float, Image.Image]]:
    """Stream video frames from ffmpeg one-by-one as BMP over stdout pipe — zero temp files on disk.

    Works identically from a file path OR from in-memory bytes via `-i pipe:0`.
    """
    ffmpeg = find_ffmpeg()
    if not ffmpeg:
        raise RuntimeError("ffmpeg not found on PATH")

    is_bytes = isinstance(source, (bytes, bytearray, memoryview))
    vf = (
        f"fps={fps:.6f},"
        f"scale='if(gte(iw,ih),min({int(max_side)},iw),-2)':'if(gte(iw,ih),-2,min({int(max_side)},ih))'"
    )

    cmd = [ffmpeg, "-hide_banner", "-loglevel", "error", "-threads", "0"]
    if start_s > 0.0 and not is_bytes:
        cmd.extend(["-ss", f"{start_s:.3f}"])
    cmd.extend(["-i", "pipe:0" if is_bytes else str(source)])
    if start_s > 0.0 and is_bytes:
        cmd.extend(["-ss", f"{start_s:.3f}"])
    cmd.extend(
        [
            "-vf",
            vf,
            "-sws_flags",
            "fast_bilinear",
            "-fps_mode",
            "cfr",
            "-an",
            "-sn",
            "-dn",
        ]
    )
    if max_frames > 0:
        cmd.extend(["-frames:v", str(int(max_frames))])
    cmd.extend(["-f", "image2pipe", "-vcodec", "bmp", "pipe:1"])

    # CRITICAL: Never pass stderr=subprocess.PIPE without actively draining it!
    # On Windows, an anonymous pipe buffer is only 4 KB; any slightly damaged video
    # that emits >4 KB of ffmpeg decoder errors deadlocks ffmpeg <-> Python forever.
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.PIPE if is_bytes else subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        creationflags=_SUBPROCESS_FLAGS,
    )

    # Per-video watchdog: kills ffmpeg if it stalls >30s without emitting a frame
    # or exceeds 180s total wall time so a malformed video can never hang the tagger.
    wd_done = threading.Event()
    wd_started = time.monotonic()
    wd_last_frame = [wd_started]

    def _watchdog() -> None:
        while not wd_done.wait(1.0):
            now = time.monotonic()
            if (now - wd_last_frame[0] > 30.0) or (now - wd_started > 180.0):
                try:
                    proc.kill()
                except OSError:
                    pass
                break

    wd_thread = threading.Thread(target=_watchdog, daemon=True)
    wd_thread.start()

    writer_thread: threading.Thread | None = None
    if is_bytes and proc.stdin is not None:
        raw = bytes(source)

        def _feed_stdin() -> None:
            try:
                assert proc.stdin is not None
                mv = memoryview(raw)
                step = 256 * 1024
                for off in range(0, len(mv), step):
                    proc.stdin.write(mv[off : off + step])
                proc.stdin.flush()
            except (BrokenPipeError, OSError, ValueError):
                pass
            finally:
                try:
                    if proc.stdin is not None:
                        proc.stdin.close()
                except OSError:
                    pass

        writer_thread = threading.Thread(target=_feed_stdin, daemon=True)
        writer_thread.start()

    yielded = 0
    dt = 1.0 / max(fps, 1e-6)
    try:
        assert proc.stdout is not None
        while max_frames <= 0 or yielded < max_frames:
            hdr = _read_exact(proc.stdout, 14)
            if len(hdr) < 14:
                break
            if hdr[:2] != b"BM":
                break
            total_size = struct.unpack("<I", hdr[2:6])[0]
            if total_size <= 14 or total_size > 128 * 1024 * 1024:
                break
            body = _read_exact(proc.stdout, total_size - 14)
            if len(body) < total_size - 14:
                break
            wd_last_frame[0] = time.monotonic()
            bmp_bytes = hdr + body
            with Image.open(io.BytesIO(bmp_bytes)) as im:
                rgb = im.convert("RGB")
            t_sec = start_s + yielded * dt
            yielded += 1
            yield (t_sec, rgb)
    finally:
        wd_done.set()
        try:
            if proc.stdout:
                proc.stdout.close()
        except OSError:
            pass
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
        if writer_thread is not None:
            writer_thread.join(timeout=2)
        wd_thread.join(timeout=1.5)


def decode_video_frames(
    source: Path | str | bytes,
    fps: float = VIDEO_FPS,
    max_frames: int = VIDEO_MAX_FRAMES,
    max_side: int = VIDEO_MAX_SIDE,
    start_s: float = 0.0,
) -> list[tuple[float, Image.Image]]:
    """Stream video frames from ffmpeg as BMP over stdout pipe — zero frames ever touch disk.

    Works identically from a file path OR from in-memory bytes via `-i pipe:0`.
    """
    return list(
        iter_video_frames(
            source,
            fps=fps,
            max_frames=max_frames,
            max_side=max_side,
            start_s=start_s,
        )
    )


def generate_hover_preview(
    source_path: Path | str,
    mount_root: Path | str,
    sha256: str,
    max_side: int = PREVIEW_MAX_SIDE,
    max_seconds: float = PREVIEW_MAX_SECONDS,
) -> Path | None:
    """Generate a muted hover preview clip directly inside `.imagetagger/previews/`."""
    ffmpeg = find_ffmpeg()
    if not ffmpeg:
        return None

    previews_dir = Path(mount_root) / PREVIEWS_REL
    previews_dir.mkdir(parents=True, exist_ok=True)
    scale = (
        f"scale='if(gte(iw,ih),min({int(max_side)},iw),-2)':"
        f"'if(gte(iw,ih),-2,min({int(max_side)},ih))'"
    )

    attempts = [
        (
            previews_dir / f"{sha256}.mp4",
            previews_dir / f".{sha256}.tmp.mp4",
            [
                "-c:v",
                "h264_nvenc",
                "-preset",
                "p1",
                "-cq",
                "32",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
                "-f",
                "mp4",
            ],
        ),
        (
            previews_dir / f"{sha256}.mp4",
            previews_dir / f".{sha256}.tmp.mp4",
            [
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "30",
                "-pix_fmt",
                "yuv420p",
                "-movflags",
                "+faststart",
                "-f",
                "mp4",
            ],
        ),
        (
            previews_dir / f"{sha256}.webm",
            previews_dir / f".{sha256}.tmp.webm",
            ["-c:v", "libvpx", "-deadline", "realtime", "-cpu-used", "8", "-threads", "4", "-b:v", "400k", "-crf", "34", "-f", "webm"],
        ),
    ]

    for dst, tmp, codec_args in attempts:
        cmd = [
            ffmpeg,
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-i",
            str(source_path),
            "-t",
            f"{max_seconds:.2f}",
            "-an",
            "-sn",
            "-dn",
            "-vf",
            scale,
            *codec_args,
            str(tmp),
        ]
        try:
            proc = subprocess.run(
                cmd,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=30,
                creationflags=_SUBPROCESS_FLAGS,
            )
            if proc.returncode == 0 and tmp.exists() and tmp.stat().st_size > 0:
                os.replace(tmp, dst)
                return dst
        except (OSError, subprocess.SubprocessError):
            pass
        tmp.unlink(missing_ok=True)
    return None
