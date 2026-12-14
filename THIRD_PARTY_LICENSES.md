# Third-Party Notices & Licenses

Personal Booru is licensed under the MIT License (`LICENSE`). It builds on and integrates with the following open-source software and models:

## Bundled in Releases
- **Ruffle** (`app/ui/vendor/ruffle/`) — Flash Player emulator written in Rust/WebAssembly (https://github.com/ruffle-rs/ruffle). Dual-licensed under the MIT License and Apache License 2.0.
  > Copyright (c) Ruffle Contributors. Licensed under the MIT License or Apache License, Version 2.0.
- **Rust crate dependencies** — see `Cargo.toml` and `Cargo.lock`, including:
  - MIT / Apache-2.0 crates: `tauri`, `rusqlite` (with bundled SQLite, public domain), `argon2`, `chacha20poly1305`, `crypto_box` (X25519 + XSalsa20-Poly1305), `hmac`, `sha2`, `ureq`, `serde`, `flate2`, `parking_lot`, `zeroize`, `windows-sys`.
  - MPL-2.0 transitive crates (via Tauri / WebView tooling): `cssparser`, `selectors`, `option-ext`.

## Optional On-Demand Runtime Components (Downloaded by User — Not Redistributed)
- **WinFsp** — Windows File System Proxy (https://github.com/winfsp/winfsp). Licensed under GPLv3 with the FLOSS License Exception (compatible with MIT). Downloaded directly from official WinFsp GitHub Releases only when the user clicks *Install WinFsp*; never redistributed inside Personal Booru binaries.
- **FFmpeg (Gyan.dev Essentials Build)** — Multimedia framework (https://ffmpeg.org, source & build scripts at https://www.gyan.dev/ffmpeg/builds/). The downloaded `ffmpeg-release-essentials.zip` is licensed under **GPLv3** and fetched on demand only when the user clicks *Install FFmpeg*.
- **uv** — Standalone Python package/environment manager by Astral (https://github.com/astral-sh/uv). Dual-licensed under MIT and Apache-2.0.
- **PyTorch, timm, transformers, Pillow, OpenCV** — Installed into a user-private virtual environment only when the user opts into local AI tagging.
- **AI Tagging Models** (fetched from Hugging Face on first tag run):
  - **SmilingWolf WD-EVA02 Tagger v3** (`SmilingWolf/wd-eva02-large-tagger-v3`) — anime/illustration booru tagger (Apache-2.0).
  - **Google SigLIP 2** (`google/siglip2-so400m-patch14-384`) — vision-language embeddings (Apache-2.0).
  - **Florence-2** (`florence-community/Florence-2-base`) — optional vision-language caption/tag model (MIT).
