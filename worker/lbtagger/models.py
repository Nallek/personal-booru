"""Model loading & inference (WD-EVA02-Large, SigLIP2, Florence-2) + deterministic fallback."""

from __future__ import annotations

import csv
import importlib
import json
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable

import numpy as np
from PIL import Image

from .config import (
    CHAPTER_SPARSE_TAG_MIN,
    CHARACTER_TAG_MIN,
    FLORENCE_MODEL_ID,
    GENERAL_TAG_MIN,
    PROMPT_CACHE_REL,
    SIGLIP_MODEL_ID,
    WD_MODEL_ID,
    get_model_dir,
    use_mock_models,
)
from .media import find_ffmpeg, find_ffprobe, prepare_wd_image

STYLE_PROMPTS: dict[str, list[str]] = {
    "photo": [
        "This is a photo.",
        "This is a still frame from a live-action video.",
    ],
    "2d": [
        "This is an illustration.",
        "This is an anime drawing.",
    ],
    "3d": [
        "This is a 3D render.",
        "This is a CGI animation.",
        "This is a screenshot of a 3D video game.",
    ],
}

_MOCK_GENERAL_TAGS: tuple[str, ...] = (
    "scenery",
    "outdoors",
    "indoors",
    "sky",
    "landscape",
    "night",
    "bright",
    "blue_theme",
    "warm_colors",
    "green_theme",
    "high_contrast",
    "minimalist",
    "geometric",
    "abstract",
    "gradient",
    "city",
    "nature",
    "portrait",
    "colorful",
    "monochrome",
)

_MOCK_CHARACTER_TAGS: tuple[str, ...] = (
    "mascot_alpha",
    "mascot_beta",
)


@dataclass
class WDResult:
    rating: str
    tags: list[tuple[str, str, float]]  # (name, category, score) above threshold
    sparse_general: dict[str, float]  # general tags >= sparse_min


@dataclass
class SigLIPResult:
    media: str  # 'photo' | '2d' | '3d'
    embedding: np.ndarray  # L2-normalized float32 vector
    style_scores: dict[str, float]


def check_env() -> dict[str, Any]:
    """Read-only environment report for Settings diagnostics."""
    modules = (
        "torch",
        "timm",
        "transformers",
        "safetensors",
        "PIL",
        "numpy",
        "cv2",
        "scipy",
    )
    imports: dict[str, str | None] = {}
    for mod_name in modules:
        try:
            mod = importlib.import_module(mod_name)
            imports[mod_name] = str(getattr(mod, "__version__", "ok"))
        except Exception:
            imports[mod_name] = None

    cuda_available = False
    cuda_device = None
    if imports.get("torch") is not None:
        try:
            import torch  # type: ignore

            cuda_available = bool(torch.cuda.is_available())
            if cuda_available:
                cuda_device = str(torch.cuda.get_device_name(0))
        except Exception:
            cuda_available = False

    model_dir = get_model_dir()
    models_present: dict[str, bool] = {}
    for label, repo_id in (
        ("wd", WD_MODEL_ID),
        ("siglip", SIGLIP_MODEL_ID),
        ("florence", FLORENCE_MODEL_ID),
    ):
        models_present[label] = _resolve_model_path(model_dir, repo_id) is not None

    return {
        "python_version": sys.version.split()[0],
        "executable": sys.executable,
        "imports": imports,
        "cuda_available": cuda_available,
        "cuda_device": cuda_device,
        "ffmpeg": find_ffmpeg(),
        "ffprobe": find_ffprobe(),
        "model_dir": str(model_dir),
        "models_present": models_present,
        "mock_requested": use_mock_models(),
    }


def _resolve_model_path(model_dir: Path, repo_id: str) -> Path | None:
    """Look up a local model directory under model_dir without downloading or writing."""
    if not model_dir.exists():
        return None
    candidates = [
        model_dir / repo_id,
        model_dir / repo_id.replace("/", "--"),
        model_dir / repo_id.split("/")[-1],
    ]
    for cand in candidates:
        if cand.is_dir() and any(cand.iterdir()):
            return cand
    return None


def _mock_pixel_features(img: Image.Image) -> tuple[np.ndarray, dict[str, float]]:
    """Extract deterministic, path-independent features purely from decoded image pixels."""
    rgb = img.convert("RGB")
    small = rgb.resize((16, 16), Image.Resampling.BILINEAR)
    arr = np.asarray(small, dtype=np.float32) / 255.0  # (16, 16, 3)

    mean_rgb = arr.mean(axis=(0, 1))
    std_rgb = arr.std(axis=(0, 1))
    r, g, b = float(mean_rgb[0]), float(mean_rgb[1]), float(mean_rgb[2])
    lum = float(0.299 * r + 0.587 * g + 0.114 * b)
    sat = float((arr.max(axis=2) - arr.min(axis=2)).mean())

    # Edge energy (horizontal + vertical gradients)
    dx = np.abs(np.diff(arr, axis=1)).mean()
    dy = np.abs(np.diff(arr, axis=0)).mean()
    edge = float(dx + dy)

    # Top vs bottom luminance / color contrast
    top_b = float(arr[:8, :, 2].mean())
    bot_g = float(arr[8:, :, 1].mean())

    # 64-dim L2-normalised visual embedding (4x4x3 spatial RGB = 48 + 4x4 gradient mag = 16)
    tiny4 = rgb.resize((4, 4), Image.Resampling.BILINEAR)
    t4 = np.asarray(tiny4, dtype=np.float32) / 255.0  # (4, 4, 3)
    gray8 = np.asarray(
        rgb.convert("L").resize((8, 8), Image.Resampling.BILINEAR), dtype=np.float32
    ) / 255.0
    gx = np.abs(np.diff(gray8, axis=1, append=gray8[:, -1:]))
    gy = np.abs(np.diff(gray8, axis=0, append=gray8[-1:, :]))
    grad4 = (gx + gy).reshape(4, 2, 4, 2).mean(axis=(1, 3))
    emb = np.concatenate([t4.reshape(-1) - 0.5, grad4.reshape(-1) * 2.0]).astype(
        np.float32
    )
    norm = float(np.linalg.norm(emb))
    if norm > 1e-8:
        emb = emb / norm
    else:
        emb = np.zeros(64, dtype=np.float32)
        emb[0] = 1.0

    stats = {
        "r": r,
        "g": g,
        "b": b,
        "lum": lum,
        "sat": sat,
        "std": float(std_rgb.mean()),
        "edge": edge,
        "top_b": top_b,
        "bot_g": bot_g,
    }
    return emb, stats


def _truncate_words(text: str, max_len: int) -> str:
    clean = " ".join(text.strip().split())
    if len(clean) <= max_len:
        return clean
    cut = clean[:max_len].rsplit(" ", 1)[0]
    return cut if cut else clean[:max_len]


class ModelHub:
    """Unified inference hub with real CUDA/CPU backend and deterministic mock fallback."""

    def __init__(
        self,
        mount_root: Path | str | None = None,
        force_mock: bool | None = None,
    ) -> None:
        self.mount_root = Path(mount_root) if mount_root is not None else None
        self.model_dir = get_model_dir()
        self._force_mock = use_mock_models() if force_mock is None else bool(force_mock)
        self._real_available = False if self._force_mock else self._probe_real_backend()
        self.is_mock: bool = not self._real_available

        # Lazy-loaded real model handles
        self._device: Any = None
        self._wd_model: Any = None
        self._wd_tags: list[tuple[str, int]] = []
        self._wd_cat_arr: np.ndarray | None = None
        self._wd_rating_idx: np.ndarray | None = None
        self._wd_size: int = 448
        self._wd_chunk_sz: int = 32
        self._siglip_model: Any = None
        self._siglip_processor: Any = None
        self._siglip_size: int = 384
        self._siglip_chunk_sz: int = 32
        self._style_text_emb: dict[str, np.ndarray] | None = None
        self._florence_model: Any = None
        self._florence_processor: Any = None
        self._status_cb: Callable[[str, bool], None] | None = None
        self._prep_pool: ThreadPoolExecutor | None = None

    def _get_prep_pool(self) -> ThreadPoolExecutor:
        if self._prep_pool is None:
            self._prep_pool = ThreadPoolExecutor(max_workers=4, thread_name_prefix="lb-imgprep")
        return self._prep_pool

    def set_status_callback(self, cb: Callable[[str, bool], None] | None) -> None:
        """Register an optional callback `(message, is_milestone_log)` for model load telemetry."""
        self._status_cb = cb

    def _report_status(self, msg: str, log: bool = False) -> None:
        if self._status_cb is not None:
            try:
                self._status_cb(msg, log)
            except Exception:
                pass

    def _device_label(self) -> str:
        try:
            import torch  # type: ignore

            if self._device is not None and getattr(self._device, "type", "") == "cuda":
                return f"CUDA ({torch.cuda.get_device_name(0)})"
        except Exception:
            pass
        return "CPU"

    def _probe_real_backend(self) -> bool:
        import importlib.util

        for mod in ("safetensors", "timm", "torch", "transformers"):
            if importlib.util.find_spec(mod) is None:
                return False
        wd_dir = _resolve_model_path(self.model_dir, WD_MODEL_ID)
        sig_dir = _resolve_model_path(self.model_dir, SIGLIP_MODEL_ID)
        return wd_dir is not None and sig_dir is not None

    # ---- WD Tagger ----

    def _ensure_wd(self) -> None:
        if self._wd_model is not None or self.is_mock:
            return
        import timm  # type: ignore
        import torch  # type: ignore
        from safetensors.torch import load_file  # type: ignore

        wd_dir = _resolve_model_path(self.model_dir, WD_MODEL_ID)
        if wd_dir is None:
            self.is_mock = True
            return

        self._device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
        if self._device.type == "cuda":
            torch.backends.cuda.matmul.allow_tf32 = True
            torch.backends.cudnn.allow_tf32 = True
            torch.backends.cudnn.benchmark = True
        dev_lbl = self._device_label()
        t_load = time.monotonic()
        self._report_status(f"Loading WD-EVA02 tagger onto {dev_lbl}…", log=True)
        cfg_path = wd_dir / "config.json"
        cfg = json.loads(cfg_path.read_text(encoding="utf-8")) if cfg_path.exists() else {}
        arch = cfg.get("architecture", "eva02_large_patch14_448.mim_m38m_ft_in22k_in1k")
        self._wd_size = int((cfg.get("pretrained_cfg") or {}).get("input_size", [3, 448, 448])[-1])

        tags: list[tuple[str, int]] = []
        csv_path = wd_dir / "selected_tags.csv"
        with open(csv_path, "r", encoding="utf-8", newline="") as fh:
            reader = csv.DictReader(fh)
            for row in reader:
                tags.append((str(row["name"]).strip().lower().replace(" ", "_"), int(row["category"])))
        self._wd_tags = tags
        self._wd_cat_arr = np.array([c for _, c in tags], dtype=np.int16)
        self._wd_rating_idx = np.flatnonzero(self._wd_cat_arr == 9)

        model = timm.create_model(arch, pretrained=False, num_classes=len(tags))
        weights_path = wd_dir / "model.safetensors"
        state = load_file(str(weights_path))
        model.load_state_dict(state, strict=False)
        model.eval().to(self._device)
        if self._device.type == "cuda":
            model = model.half()
        self._wd_model = model
        self._report_status(
            f"Loaded WD-EVA02 tagger on {dev_lbl} ({time.monotonic() - t_load:.1f}s)",
            log=True,
        )

    def tag_images_batch(
        self,
        images: list[Image.Image],
        general_min: float = GENERAL_TAG_MIN,
        character_min: float = CHARACTER_TAG_MIN,
        sparse_min: float = CHAPTER_SPARSE_TAG_MIN,
    ) -> list[WDResult]:
        if not images:
            return []
        if not self.is_mock:
            self._ensure_wd()
        if self.is_mock:
            return [
                self._mock_tag_image(im, general_min, character_min, sparse_min)
                for im in images
            ]

        import torch  # type: ignore

        # Parallel CPU resize + pinned uint8 H2D transfer + GPU fp16 BGR normalization
        # (4x less PCIe bandwidth, 4x faster resize, and adaptive CUDA micro-batching up to 32)
        wd_size = self._wd_size
        is_cuda = self._device.type == "cuda"

        def _prep_one_wd(im: Image.Image) -> np.ndarray:
            return np.asarray(prepare_wd_image(im, wd_size), dtype=np.uint8)

        probs_chunks: list[np.ndarray] = []
        i = 0
        chunk_sz = max(1, self._wd_chunk_sz)
        pool = self._get_prep_pool() if len(images) >= 4 else None
        while i < len(images):
            sub_imgs = images[i : i + chunk_sz]
            if pool is not None and len(sub_imgs) >= 4:
                arrs = list(pool.map(_prep_one_wd, sub_imgs))
            else:
                arrs = [_prep_one_wd(im) for im in sub_imgs]

            x_u8 = torch.from_numpy(np.stack(arrs, axis=0))
            try:
                if is_cuda:
                    x_dev = x_u8.pin_memory().to(self._device, non_blocking=True)
                    # RGB -> BGR, NHWC -> NCHW, normalize [0, 255] -> [-1, 1] directly in fp16 on GPU
                    x = x_dev.flip(-1).permute(0, 3, 1, 2).contiguous().to(dtype=torch.float16)
                    x.mul_(2.0 / 255.0).sub_(1.0)
                else:
                    x = x_u8.flip(-1).permute(0, 3, 1, 2).contiguous().to(dtype=torch.float32)
                    x.mul_(2.0 / 255.0).sub_(1.0)
                with torch.inference_mode():
                    probs_chunks.append(torch.sigmoid(self._wd_model(x)).float().cpu().numpy())
                i += len(sub_imgs)
            except RuntimeError as exc:
                if "out of memory" in str(exc).lower() and chunk_sz > 1 and is_cuda:
                    del x_u8
                    torch.cuda.empty_cache()
                    chunk_sz = max(1, chunk_sz // 2)
                    self._wd_chunk_sz = chunk_sz
                    continue
                raise
        probs = np.concatenate(probs_chunks, axis=0) if len(probs_chunks) > 1 else probs_chunks[0]

        # Vectorized threshold filtering (checks ~35 active indices instead of all 10,861 tags per image)
        min_keep = min(general_min, character_min, sparse_min)
        cat_arr = self._wd_cat_arr
        rating_idx = self._wd_rating_idx
        results: list[WDResult] = []
        for row in probs:
            if rating_idx is not None and len(rating_idx) > 0:
                best_r_pos = int(rating_idx[int(np.argmax(row[rating_idx]))])
                rating_name = self._wd_tags[best_r_pos][0]
            else:
                rating_name = "general"

            tags_out: list[tuple[str, str, float]] = []
            sparse: dict[str, float] = {}
            active_idx = np.flatnonzero(row >= min_keep)
            for idx_np in active_idx:
                idx = int(idx_np)
                cat = int(cat_arr[idx]) if cat_arr is not None else self._wd_tags[idx][1]
                if cat == 0:
                    score = float(row[idx])
                    name = self._wd_tags[idx][0]
                    rscore = round(score, 4)
                    if score >= sparse_min:
                        sparse[name] = rscore
                    if score >= general_min:
                        tags_out.append((name, "general", rscore))
                elif cat == 4:
                    score = float(row[idx])
                    if score >= character_min:
                        tags_out.append((self._wd_tags[idx][0], "character", round(score, 4)))
            tags_out.sort(key=lambda t: (-t[2], t[0]))
            results.append(
                WDResult(
                    rating=rating_name,
                    tags=tags_out,
                    sparse_general=sparse,
                )
            )
        return results

    def _mock_tag_image(
        self,
        img: Image.Image,
        general_min: float,
        character_min: float,
        sparse_min: float,
    ) -> WDResult:
        _, s = _mock_pixel_features(img)
        raw_scores: dict[str, float] = {
            "scenery": min(0.96, 0.30 + 0.55 * (1.0 - s["edge"]) + 0.15 * s["lum"]),
            "outdoors": min(0.95, 0.20 + 0.65 * s["top_b"] + 0.25 * s["bot_g"]),
            "indoors": min(0.95, 0.15 + 0.70 * max(0.0, s["r"] - s["b"]) + 0.20 * (1.0 - s["lum"])),
            "sky": min(0.97, 0.10 + 0.85 * max(0.0, s["top_b"] - 0.5 * s["r"])),
            "landscape": min(0.92, 0.15 + 0.55 * s["bot_g"] + 0.30 * s["top_b"]),
            "night": min(0.96, max(0.02, 0.92 - 1.5 * s["lum"])),
            "bright": min(0.96, max(0.02, 1.15 * s["lum"] - 0.10)),
            "blue_theme": min(0.97, max(0.02, 1.20 * s["b"] - 0.35 * s["r"])),
            "warm_colors": min(0.97, max(0.02, 1.15 * s["r"] - 0.35 * s["b"])),
            "green_theme": min(0.97, max(0.02, 1.20 * s["g"] - 0.35 * (s["r"] + s["b"]) * 0.5)),
            "high_contrast": min(0.95, max(0.02, 1.8 * s["std"])),
            "minimalist": min(0.95, max(0.02, 0.90 - 2.2 * s["edge"])),
            "geometric": min(0.95, max(0.02, 0.20 + 2.0 * s["edge"])),
            "abstract": min(0.94, max(0.02, 0.25 + 1.1 * s["sat"] + 0.8 * s["edge"])),
            "colorful": min(0.95, max(0.02, 1.25 * s["sat"])),
            "monochrome": min(0.95, max(0.02, 0.90 - 2.0 * s["sat"])),
        }

        tags_out: list[tuple[str, str, float]] = []
        sparse: dict[str, float] = {}
        for name, score in raw_scores.items():
            sc = round(float(score), 4)
            if sc >= sparse_min:
                sparse[name] = sc
            if sc >= general_min:
                tags_out.append((name, "general", sc))

        # Deterministic character tag only on distinctive vivid-edge high-sat scenes
        char_score = round(min(0.99, 0.40 * s["sat"] + 1.2 * s["edge"] + 0.3 * s["r"]), 4)
        if char_score >= character_min:
            tags_out.append((_MOCK_CHARACTER_TAGS[0], "character", char_score))

        # Guarantee at least one general tag
        if not any(cat == "general" for _, cat, _ in tags_out):
            tags_out.append(("scenery", "general", round(max(general_min, 0.55), 4)))
            sparse["scenery"] = round(max(general_min, 0.55), 4)

        tags_out.sort(key=lambda t: (-t[2], t[0]))
        return WDResult(rating="general", tags=tags_out, sparse_general=sparse)

    # ---- SigLIP2 Embeddings & Style ----

    def _load_or_save_prompt_cache(self, style_embs: dict[str, np.ndarray] | None = None) -> dict[str, np.ndarray] | None:
        if self.mount_root is None:
            return style_embs
        cache_path = self.mount_root / PROMPT_CACHE_REL
        if style_embs is None:
            if cache_path.is_file():
                try:
                    data = np.load(str(cache_path))
                    if all(k in data for k in ("photo", "2d", "3d")):
                        out = {k: np.asarray(data[k], dtype=np.float32) for k in data.files}
                        if not self.is_mock and ("_logit_scale" not in out or "_logit_bias" not in out):
                            return None
                        return out
                except Exception:
                    return None
            return None
        try:
            cache_path.parent.mkdir(parents=True, exist_ok=True)
            np.savez(str(cache_path), **style_embs)
        except Exception:
            pass
        return style_embs

    def _ensure_siglip(self) -> None:
        if self._siglip_model is not None or self.is_mock:
            return
        import torch  # type: ignore
        from transformers import AutoModel, AutoProcessor  # type: ignore

        sig_dir = _resolve_model_path(self.model_dir, SIGLIP_MODEL_ID)
        if sig_dir is None:
            self.is_mock = True
            return

        self._device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
        dev_lbl = self._device_label()
        t_load = time.monotonic()
        self._report_status(f"Loading SigLIP2 vision model onto {dev_lbl}…", log=True)
        self._siglip_processor = AutoProcessor.from_pretrained(str(sig_dir), local_files_only=True)
        model = AutoModel.from_pretrained(str(sig_dir), local_files_only=True)
        model.eval().to(self._device)
        if self._device.type == "cuda":
            model = model.half()
        self._siglip_model = model
        try:
            self._siglip_size = int(getattr(getattr(model.config, "vision_config", None), "image_size", 384) or 384)
        except Exception:
            self._siglip_size = 384
        self._report_status(
            f"Loaded SigLIP2 on {dev_lbl} ({time.monotonic() - t_load:.1f}s)",
            log=True,
        )

        cached = self._load_or_save_prompt_cache()
        if cached is not None:
            self._style_text_emb = cached
        else:
            style_embs: dict[str, np.ndarray] = {}
            with torch.no_grad():
                for style, prompts in STYLE_PROMPTS.items():
                    inputs = self._siglip_processor(
                        text=[p.lower() for p in prompts],
                        padding="max_length",
                        max_length=64,
                        truncation=True,
                        return_tensors="pt",
                    )
                    inputs = {k: v.to(self._device) for k, v in inputs.items()}
                    raw = self._siglip_model.get_text_features(**inputs)
                    feats = (raw.pooler_output if hasattr(raw, "pooler_output") else raw).float()
                    feats = feats / feats.norm(dim=-1, keepdim=True).clamp(min=1e-8)
                    style_embs[style] = feats.cpu().numpy().astype(np.float32)
                lscale = (
                    float(self._siglip_model.logit_scale.detach().float().exp().cpu().item())
                    if hasattr(self._siglip_model, "logit_scale")
                    else 10.0
                )
                lbias = (
                    float(self._siglip_model.logit_bias.detach().float().cpu().item())
                    if hasattr(self._siglip_model, "logit_bias")
                    else -10.0
                )
                style_embs["_logit_scale"] = np.array([lscale], dtype=np.float32)
                style_embs["_logit_bias"] = np.array([lbias], dtype=np.float32)
            self._style_text_emb = self._load_or_save_prompt_cache(style_embs)

    def embed_and_style_batch(self, images: list[Image.Image]) -> list[SigLIPResult]:
        if not images:
            return []
        if not self.is_mock:
            self._ensure_siglip()
        if self.is_mock:
            return [self._mock_embed_style(im) for im in images]

        import torch  # type: ignore

        # Fast parallel PIL bilinear resize + pinned uint8 H2D transfer + GPU fp16 normalize
        # (matches SiglipImageProcessor: size=384, BILINEAR, rescale 1/255, mean=0.5, std=0.5)
        sig_size = self._siglip_size
        is_cuda = self._device.type == "cuda"

        def _prep_one_siglip(im: Image.Image) -> np.ndarray:
            rgb = im if im.mode == "RGB" else im.convert("RGB")
            if rgb.size != (sig_size, sig_size):
                rgb = rgb.resize((sig_size, sig_size), Image.Resampling.BILINEAR)
            return np.asarray(rgb, dtype=np.uint8)

        emb_chunks: list[np.ndarray] = []
        i = 0
        chunk_sz = max(1, self._siglip_chunk_sz)
        pool = self._get_prep_pool() if len(images) >= 4 else None
        while i < len(images):
            sub_imgs = images[i : i + chunk_sz]
            if pool is not None and len(sub_imgs) >= 4:
                arrs = list(pool.map(_prep_one_siglip, sub_imgs))
            else:
                arrs = [_prep_one_siglip(im) for im in sub_imgs]
            x_u8 = torch.from_numpy(np.stack(arrs, axis=0))
            try:
                if is_cuda:
                    x_dev = x_u8.pin_memory().to(self._device, non_blocking=True)
                    px = x_dev.permute(0, 3, 1, 2).contiguous().to(dtype=torch.float16)
                    px.mul_(2.0 / 255.0).sub_(1.0)
                else:
                    px = x_u8.permute(0, 3, 1, 2).contiguous().to(dtype=torch.float32)
                    px.mul_(2.0 / 255.0).sub_(1.0)
                with torch.inference_mode():
                    raw = self._siglip_model.get_image_features(pixel_values=px)
                    feats = (raw.pooler_output if hasattr(raw, "pooler_output") else raw).float()
                    feats = feats / feats.norm(dim=-1, keepdim=True).clamp(min=1e-8)
                emb_chunks.append(feats.cpu().numpy().astype(np.float32))
                i += len(sub_imgs)
            except RuntimeError as exc:
                if "out of memory" in str(exc).lower() and chunk_sz > 1 and is_cuda:
                    del x_u8
                    torch.cuda.empty_cache()
                    chunk_sz = max(1, chunk_sz // 2)
                    self._siglip_chunk_sz = chunk_sz
                    continue
                raise
        embs = np.concatenate(emb_chunks, axis=0) if len(emb_chunks) > 1 else emb_chunks[0]

        assert self._style_text_emb is not None
        lscale = float(self._style_text_emb.get("_logit_scale", np.array([10.0]))[0])
        lbias = float(self._style_text_emb.get("_logit_bias", np.array([-10.0]))[0])

        out: list[SigLIPResult] = []
        for vec in embs:
            scores: dict[str, float] = {}
            for style in STYLE_PROMPTS.keys():
                proto = self._style_text_emb[style]
                if proto.ndim == 1:
                    dots = np.array([float(np.dot(vec, proto))], dtype=np.float32)
                else:
                    dots = proto @ vec
                logits = dots * lscale + lbias
                probs = 1.0 / (1.0 + np.exp(-np.clip(logits, -40.0, 40.0)))
                scores[style] = float(np.max(probs))
            best = max(scores.items(), key=lambda kv: kv[1])[0]
            out.append(SigLIPResult(media=best, embedding=vec, style_scores=scores))
        return out

    def _mock_embed_style(self, img: Image.Image) -> SigLIPResult:
        emb, s = _mock_pixel_features(img)
        # Ensure prompt cache file behavior works on mount in mock mode too
        if self._style_text_emb is None:
            cached = self._load_or_save_prompt_cache()
            if cached is not None:
                self._style_text_emb = cached
            else:
                protos = {
                    "photo": np.linspace(1.0, -1.0, 64, dtype=np.float32),
                    "2d": np.sin(np.arange(64, dtype=np.float32)),
                    "3d": np.cos(np.arange(64, dtype=np.float32)),
                }
                for k, v in protos.items():
                    protos[k] = v / float(np.linalg.norm(v))
                self._style_text_emb = self._load_or_save_prompt_cache(protos)

        scores = {
            "2d": round(0.45 + 0.35 * s["sat"] + 0.20 * (1.0 - s["std"]), 4),
            "photo": round(0.35 + 0.45 * s["std"] + 0.25 * (1.0 - s["sat"]), 4),
            "3d": round(0.30 + 0.50 * s["edge"] + 0.15 * s["lum"], 4),
        }
        best = max(scores.items(), key=lambda kv: kv[1])[0]
        return SigLIPResult(media=best, embedding=emb, style_scores=scores)

    # ---- Florence-2 Captioning ----

    def _ensure_florence(self) -> bool:
        if self._florence_model is not None:
            return True
        if self.is_mock:
            return False
        fl_dir = _resolve_model_path(self.model_dir, FLORENCE_MODEL_ID)
        if fl_dir is None:
            return False
        try:
            import torch  # type: ignore
            from transformers import AutoProcessor, Florence2ForConditionalGeneration  # type: ignore

            self._device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
            dev_lbl = self._device_label()
            t_load = time.monotonic()
            self._report_status(f"Loading Florence-2 captioner onto {dev_lbl}…", log=True)
            self._florence_processor = AutoProcessor.from_pretrained(
                str(fl_dir), local_files_only=True
            )
            dtype = torch.float16 if self._device.type == "cuda" else torch.float32
            self._florence_model = Florence2ForConditionalGeneration.from_pretrained(
                str(fl_dir),
                local_files_only=True,
                dtype=dtype,
            ).eval().to(self._device)
            self._report_status(
                f"Loaded Florence-2 on {dev_lbl} ({time.monotonic() - t_load:.1f}s)",
                log=True,
            )
            return True
        except Exception:
            try:
                import torch  # type: ignore
                from transformers import AutoModelForCausalLM, AutoProcessor  # type: ignore

                self._device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
                self._florence_processor = AutoProcessor.from_pretrained(
                    str(fl_dir), local_files_only=True, trust_remote_code=True
                )
                dtype = torch.float16 if self._device.type == "cuda" else torch.float32
                self._florence_model = AutoModelForCausalLM.from_pretrained(
                    str(fl_dir),
                    local_files_only=True,
                    trust_remote_code=True,
                    dtype=dtype,
                ).eval().to(self._device)
                return True
            except Exception:
                return False

    def caption_image(self, image: Image.Image, max_chars: int = 80) -> str:
        """Generate a short chapter caption with Florence-2 (<CAPTION>, 3 beams, <=30 new tokens)."""
        if not self.is_mock and self._ensure_florence():
            import torch  # type: ignore

            rgb = image.convert("RGB")
            inputs = self._florence_processor(text="<CAPTION>", images=rgb, return_tensors="pt")
            inputs = {
                k: (v.to(self._device, dtype=torch.float16) if self._device.type == "cuda" and v.is_floating_point() else v.to(self._device))
                for k, v in inputs.items()
            }
            with torch.inference_mode():
                gen_ids = self._florence_model.generate(
                    **inputs,
                    max_new_tokens=30,
                    num_beams=3,
                    do_sample=False,
                )
            text = self._florence_processor.batch_decode(gen_ids, skip_special_tokens=True)[0]
            text = text.replace("<CAPTION>", "").strip()
            return _truncate_words(text, max_chars)

        # Deterministic SFW fallback caption derived solely from pixel statistics
        _, s = _mock_pixel_features(image)
        tone = "bright" if s["lum"] >= 0.55 else ("dark" if s["lum"] <= 0.30 else "soft")
        if s["b"] >= s["r"] + 0.12 and s["b"] >= s["g"] + 0.05:
            hue = "blue"
        elif s["r"] >= s["b"] + 0.12 and s["r"] >= s["g"] + 0.05:
            hue = "red"
        elif s["g"] >= s["r"] + 0.08 and s["g"] >= s["b"] + 0.08:
            hue = "green"
        elif s["sat"] < 0.12:
            hue = "monochrome"
        else:
            hue = "colorful"
        subject = "geometric pattern" if s["edge"] > 0.16 else "scenic view"
        suffix = " at night" if s["lum"] < 0.25 else ""
        return _truncate_words(f"A {tone} {hue} {subject}{suffix}", max_chars)
