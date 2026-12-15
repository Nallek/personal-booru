# Personal Booru

**A private, encrypted, offline-first media library and booru browser for Windows.**

Store images, videos, GIFs, manga series, and interactive Flash/HTML5 games inside single encrypted `.lfb` vault files — mounted strictly in RAM via WinFsp, with local GPU AI tagging, configurable thumbnail blurring, decoy vaults, and an opt-in multi-site feed browser.

[![Watch the 68s Demo Video](https://nallek.github.io/personal-booru-demo/poster.jpg)](https://nallek.github.io/personal-booru-demo/)

> **[▶ Watch the 68-second 1080p demo](https://nallek.github.io/personal-booru-demo/)** *(100% SFW showcase — single `.lfb` vault, open-blurred reveal, instant booru search, local GPU tagging, panic decoy switch, and locked blind-drop).*

---

## Highlights

- **Single-File Encrypted Vaults (`.lfb`)**
  - Authenticated encryption (`XChaCha20-Poly1305` + `Argon2id` KDF), zero plaintext temp files on disk, RAM-only WinFsp virtual drive while unlocked, and automatic lock on Windows session lock (`Win+L`).
  - **Sealed Blind Drop (Add Without Unlocking):** Drag and drop files or folders right onto the Quick Unlock password window — encrypts directly into the locked `.lfb` using its X25519 public key, with Copy/Move, optional subfolder, and encrypted pre-tags applied automatically on next unlock.
  - **Decoy Vaults & Instant Boss Key:** Optional alternate password opens an independent SFW themed decoy vault; configurable multi-tap/combo/hold hotkeys (default `2× Escape`) instantly lock or swap to the decoy in milliseconds.
- **Built for Large Media Libraries**
  - Handles multi-GB media, complex game/app bundles (`.swf` via bundled Ruffle WASM, `.html`, `.exe`), ordered **Manga / Image Series** with a built-in webtoon/paged reader, and animated hover thumbnails.
  - **Configurable NSFW Thumbnail Blur:** Vaults open blurred by default (`28px`, adjustable `2px`–`48px`), click any blurred thumbnail to unblur, reblur anytime from the sidebar or `Ctrl+B`, or auto-reblur after configurable inactivity.
  - **Animated Clip Editor:** Trim and splice multi-segment cuts on videos/GIFs with hardware NVENC / x264 encoding and automatic re-tagging.
- **Local AI Auto-Tagging (Optional, 100% Offline)**
  - Runs **WD-EVA02** + **SigLIP 2** locally on NVIDIA CUDA GPUs (or CPU) with resumable batching, perceptual duplicate detection, and video chaptering.
  - Pre-tag imports manually (`artist:`, `character:`, `series:`) — manual tags are preserved alongside AI tags.
- **Unified Multi-Site Browse Feeds (Opt-In)**
  - Zero network activity unless you explicitly enable live feeds.
  - One unified search language (`score:>50 order:score type:video rating:s -sketch pages:>20`) translated automatically across supported image boards and manga sites, plus one-click saving and batch Auto-Ingest.
- **Self-Contained Single-File Download & GitHub Auto-Update**
  - Download **one single `.exe`** (portable) or **one single installer** (`Setup.exe`). Optional heavy dependencies (WinFsp, FFmpeg, AI Tagger, Decoy Packs) install in-app with one click — no terminal needed.

---

## Download & Quick Start (Windows 10 / 11 x64)

Grab the latest release from **[GitHub Releases](https://github.com/Nallek/personal-booru/releases/latest)**:

- **`PersonalBooru-vX.Y.Z-win64-setup.exe`** — Standard Windows installer (Start Menu shortcut + `.lfb` double-click file association).
- **`PersonalBooru-vX.Y.Z-win64-portable.exe`** — Single-file portable app (no install required; embeds all helpers and worker scripts automatically).

### Windows SmartScreen & Verification
Because Personal Booru is a free, newly released open-source project without a paid EV code-signing certificate yet, Windows SmartScreen may show *"Windows protected your PC"* on early downloads (**More info → Run anyway**). Every release is built transparently by public [GitHub Actions workflows](.github/workflows/release.yml) and ships with `SHA256SUMS.txt` so you can verify the exact binary hash—or build directly from source below.

### Updates (Opt-In, Zero Telemetry)
Personal Booru makes **zero unsolicited network calls** by default (`auto_check_updates` is off). Whenever you want to check for a new version, open **Settings → Updates → Check for Updates** (or opt into automatic checks) to pull SHA-256 verified updates directly from GitHub Releases.

### First-Run Components (Handled In-App)
1. **WinFsp** *(required once)* — If not installed, Personal Booru shows a 1-click **Install WinFsp** banner on the Unlock screen that downloads and launches the official WinFsp installer.
2. **FFmpeg** *(optional, ~40 MB)* — 1-click install in **Settings → Components & One-Click Setup** for video tagging and the clip editor.
3. **AI Tagger** *(optional, ~2–4 GB)* — 1-click **Install (CUDA)** or **Install (CPU)** in **Settings → Components & One-Click Setup** (automatically sets up an isolated portable Python 3.12 environment via `uv`).
4. **Decoy Vault Packs** *(optional, ~15 MB each)* — 1-click download per theme in **Settings → Components & One-Click Setup**.

---

## Building from Source

### Requirements
- Windows 10/11 (x64)
- Rust stable toolchain + Visual Studio 2022 Build Tools (`Desktop development with C++`)
- [WinFsp](https://winfsp.dev/) installed (for mounting vaults)
- Node.js (optional, only for JS syntax checks)

### Build Commands (PowerShell)
```powershell
# Run all Rust tests
cargo test --workspace

# Build a self-contained single-file PersonalBooru.exe (embeds helpers + worker)
.\tools\build-release.ps1
```

The single-file portable executable is written to `dist\PersonalBooru-v<version>-win64-portable.exe`.

---

## Architecture Overview

| Crate / Path | Purpose |
|---|---|
| `crates/vault` | Encrypted `.lfb` container format, Argon2id KDF, XChaCha20-Poly1305 AEAD, X25519 sealed blind drops, DPAPI pubkey/dedup pinning, decoy trailer |
| `crates/vault-mount` | WinFsp virtual filesystem driver exposing decrypted vaults strictly in RAM |
| `crates/store` | SQLite WAL metadata, booru query parser, tag autocomplete, manga series, folders, similarity pairs |
| `crates/feeds` | Unified search query translator, multi-site parsers, post merger, library match index |
| `app/mount-host` | Isolated mount-host process (`lb-mount-host.exe`) guarding each unlocked vault |
| `app/add` | Blind-drop CLI (`lb-add.exe`), browser native messaging host, and background locked-vault tagger daemon (`lb-tagd.exe`) |
| `app/src-tauri` | Tauri 2 desktop backend, embedded runtime extractor (`runtime_pack.rs`), in-app installer (`setup_env.rs`), clip editor, GitHub auto-updater |
| `app/ui` | Zero-framework vanilla HTML/CSS/JS frontend + bundled Ruffle Flash emulator |
| `worker/lbtagger` | Local Python AI tagger, video frame streamer, chapterer, and perceptual hasher |

---

## Security

Please read [SECURITY.md](SECURITY.md) for the full threat model, cryptographic design, known limitations, and how to report vulnerabilities privately.

## License

MIT — see [LICENSE](LICENSE) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
