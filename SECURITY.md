# Security Policy

## Architecture & Threat Model

Personal Booru is designed to keep your media library encrypted at rest inside single `.lfb` files and minimize plaintext artifacts on local disks.

### What Personal Booru Protects Against
- **Offline / At-Rest Inspection:** Every file, filename, SQLite index, thumbnail, and queued pre-tag manifest is encrypted inside the `.lfb` container using authenticated encryption (`XChaCha20-Poly1305`) derived from your password via `Argon2id`.
- **Disk Forensics During Normal Use:** Unlocked vaults mount through WinFsp in RAM (via `lb-mount-host.exe`) without extracting plaintext media to `%TEMP%`. Locking the vault or locking Windows (`Win+L`) tears down the virtual mount immediately.
- **Unauthenticated Blind-Drop Tampering:** Adding files to a locked vault uses X25519 public-key sealed boxes (`LockedVault::add_drop`) with Windows DPAPI-pinned vault public keys (`KeySwapped` detection) and keyed deduplication tags.
- **Casual Shoulder-Surfing:** Configurable heavy NSFW thumbnail blur (enabled by default, vaults always open blurred, optional inactivity auto-reblur), plus optional alternate-password decoy vaults and instant boss-key lock/switch hotkeys.
- **Zero Unsolicited Network Traffic:** Live Browse feeds and Auto-Update checks are **off by default** and make zero outbound connections unless you explicitly trigger or enable them.

### What Personal Booru Does *Not* Protect Against
- **Compromised Host / Active Malware:** Any privileged process or keylogger running on your unlocked Windows account can read RAM, capture screenshots, or intercept your password while the vault is unlocked.
- **Memory Forensics / Hibernation:** While unlocked, decrypted data and keys exist in process memory (keys are zeroized on lock, though OS paging/hibernation is outside the app's control).
- **Weak Passwords:** Vault security depends directly on the strength of your vault password.
- **Audit Status:** This project has **not** yet undergone a formal third-party cryptographic security audit. Use strong backups for irreplaceable data.

## Reporting a Vulnerability

Please **do not** open a public GitHub Issue for security vulnerabilities.
Instead, use GitHub's **Private Vulnerability Reporting** ("Report a vulnerability" in the repository's **Security** tab) and include:
- A clear description of the issue and affected component (`vault`, `vault-mount`, `updater`, `ui`, etc.)
- Steps to reproduce or proof of concept
- Affected version (`vX.Y.Z`)

We will acknowledge reports promptly and coordinate a fix before public disclosure.
