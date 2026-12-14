"""Downloads the three published Personal Booru models into %LOCALAPPDATA%\\LockedBooru\\models."""

from __future__ import annotations

import os
from pathlib import Path
from huggingface_hub import snapshot_download

MODELS = [
    (
        "SmilingWolf/wd-eva02-large-tagger-v3",
        ["model.safetensors", "config.json", "selected_tags.csv"],
    ),
    (
        "google/siglip2-so400m-patch14-384",
        [
            "*.safetensors",
            "*.json",
            "*.model",
            "*.txt",
        ],
    ),
    (
        "florence-community/Florence-2-base",
        [
            "*.safetensors",
            "*.json",
            "*.txt",
            "*.py",
        ],
    ),
]


def main() -> None:
    local = os.environ.get("LOCALAPPDATA")
    if not local:
        raise RuntimeError("LOCALAPPDATA is not set")
    root = Path(local) / "LockedBooru" / "models"
    root.mkdir(parents=True, exist_ok=True)

    for repo_id, patterns in MODELS:
        dst = root / repo_id.replace("/", "--")
        print(f"Downloading {repo_id} -> {dst}", flush=True)
        snapshot_download(
            repo_id=repo_id,
            local_dir=str(dst),
            allow_patterns=patterns,
        )
        print(f"OK {repo_id}", flush=True)


if __name__ == "__main__":
    main()
