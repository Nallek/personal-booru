# Contributing to Personal Booru

Contributions, bug reports, and security reviews are welcome!

## Getting Started

1. Install Rust (stable), Visual Studio 2022 Build Tools (C++), and [WinFsp](https://winfsp.dev/).
2. Clone the repository and run the workspace test suite:
   ```powershell
   cargo test --workspace
   ```
3. Check UI JavaScript syntax after frontend edits:
   ```powershell
   node --check app\ui\app.js
   node --check app\ui\pages.js
   node --check app\ui\unlock\unlock.js
   ```
4. Build the single-file release executable locally:
   ```powershell
   .\tools\build-release.ps1
   ```

## Guidelines
- **Privacy first:** Never introduce telemetry, unsolicited outbound network calls, or plaintext temp-file leaks outside the mounted vault.
- **No flashing console windows on Windows:** Any child process spawned from Rust or Python must pass `CREATE_NO_WINDOW` (`0x08000000`).
- **Keep the UI responsive:** Never block the Win32/Tauri main thread — offload disk, SQLite, crypto, and network work to `spawn_blocking`.
- **Keep thumbnails clean:** Avoid stamping text pills or clutter overlays over media thumbnails.
- Include unit tests for new vault, store, feed parser, updater, or locked-drop behavior.
