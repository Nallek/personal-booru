# Changelog

## v0.7.0 (Open-Source Single-File Release)
- **True Single-File Portable Executable (`PersonalBooru.exe`)**: Release builds now gzip-embed `lb-mount-host.exe`, `lb-add.exe`, `lb-tagd.exe`, `worker/lbtagger/*.py`, and `requirements.txt` right inside the main binary and extract them automatically on first run.
- **Windows NSIS Installer (`PersonalBooru-Setup.exe`)**: Registers Start Menu shortcut and `.lfb` file double-click association automatically.
- **One-Click In-App Environment Setup**:
  - Automatic first-run WinFsp check & 1-click official installer banner on Unlock / Quick Unlock.
  - **Settings → Components & One-Click Setup** card for FFmpeg, isolated portable Python 3.12 + PyTorch AI Tagger (CUDA / CPU via `uv`), optional Decoy Vault Packs, and `.lfb` file association toggle.
- **GitHub Releases Auto-Update**: Default update manifest points to official GitHub Releases `latest.json` (still strictly opt-in / zero unsolicited traffic), and updating the single-file binary updates all embedded helpers and Python worker scripts together.
- **Open-Source Readiness**: Added `LICENSE` (MIT), `README.md`, `SECURITY.md`, `CONTRIBUTING.md`, `THIRD_PARTY_LICENSES.md`, and GitHub Actions CI + Release workflows.

## v0.6.5
- Locked-vault drag-and-drop & configuration popup directly on the compact Quick Unlock (`.lfb`) and Unlock windows (Copy/Move, encrypted pre-tags applied automatically on next unlock, optional subfolder, live progress).

## v0.6.4
- Heavy NSFW thumbnail blur enabled by default (one-time migration for existing vaults to `28px`), vaults always open blurred, click any blurred thumbnail to unblur, sidebar **Reblur** button + `Ctrl+B` hotkey, and configurable inactivity auto-reblur timer.

## v0.6.3
- Configurable NSFW thumbnail blur (strength slider, live preview, optional Sensitive rating blur, optional hover-reveal).

## v0.6.2
- Item-anchored scroll restoration across tabs & live imports, vivid animated thumbnail borders, full mounted path copy in File Details, and resilient import status bar cleanup.

## v0.6.1
- Fixed `ffmpeg` 4 KB stderr pipe deadlock with per-video watchdog, moved all remaining blocking Tauri commands off the UI thread, eliminated idle WebView2 CPU/GPU burn, and added self-contained Auto-Update subsystem.

## v0.6.0
- Unified Browse search query translator across 10 engines, Pre-Tag on Import with autocomplete, and lock-free concurrent SQLite WAL reader during heavy imports.
