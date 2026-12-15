# Y2Allen — Custom Innioasis Y2 OS & Companion

Custom firmware, companion daemon, and curation tooling for the **Innioasis Y2** built on forks of [`SchulzCode/Y2Linux`](https://github.com/SchulzCode/Y2Linux) and [`SchulzCode/Y2Reborn`](https://github.com/SchulzCode/Y2Reborn).

## Three-Layer Separation

- **Layer 1 (Public OS & Tooling — committed here):** `br2-external/`, `y2-companion/`, `docker/`, `scripts/`, `docs/`. Zero private credentials or personal media.
- **Layer 2 (Private Device Config Pack — `.gitignore`d under `private/`):** Pre-seeded Wi-Fi credentials, service configs, custom skins, boot splash, and private planning docs deployed to `Y2DATA` (`/data`).
- **Layer 3 (Curated Media & Vault — `.gitignore`d under `media-staging/` & `curation/private/`):** Staged music, vault manifests, and listening history exports.

## Quick Start (Docker-Only Dev & Build)

1. **Bootstrap upstream forks (`upstream/Y2Linux`, `upstream/Y2Reborn`, optionally `--locked` from `forks.lock.json`):**
   ```sh
   ./scripts/bootstrap-forks.sh
   ```
2. **Test `y2-companion` (fmt, clippy, native tests, ARMv7 cross-build + `qemu-arm`):**
   ```sh
   ./scripts/test-companion.sh
   ```
3. **Run baseline Buildroot + kernel build (`BOOTIMG.img` + `Y2ROOT.img`):**
   ```sh
   ./scripts/build-baseline.sh
   ```
4. **Verify live GitHub Releases OTA flow inside Docker emulation (`y2-update-core`):**
   ```sh
   ./scripts/test-ota-e2e.sh
   ```
5. **Prepare a first-install SPFT/mtkclient package (with your SSH public key in `Y2DATA.img`) & flash on macOS:**
   ```sh
   ./scripts/package-first-install.sh
   ./scripts/flash-y2-mac.sh --inspect
   ./scripts/flash-y2-mac.sh --flash-first-install
   ```

## GitHub Actions CI & Release Pipeline

- **`.github/workflows/ci.yml`** runs on `main`, `release/**`, and pull requests: validates shell scripts, `forks.lock.json`, formatting, clippy, unit tests, and ARMv7 cross-build + `qemu-arm` execution for `y2-companion`.
- **`.github/workflows/warm-base-cache.yml`** runs on `main` (on base-input changes, every 5 days, and `workflow_dispatch`): keeps `make-4.4.1`, `y2-prepare`, `y2-br2-dl`, `y2-kernel`, `y2-br2-base`, and `ccache` warm on `main` so every new `release/<M.m.p>` branch inherits them instead of rebuilding Buildroot from scratch.
- **`.github/workflows/release-build.yml`** runs on **`release/<M.m.p>`** pushes (e.g., `release/0.1.0`) and `workflow_dispatch`: pins fork commits from [forks.lock.json](forks.lock.json), auto-increments the 4th build digit (`0.1.0.0`, `0.1.0.1`, ...), builds `BOOTIMG.img`, `RECOVERY.img`, and `Y2ROOT.img`, verifies `check_elf.py` and `debugfs` invariants, signs `manifest.sig` + `releases.json`/`releases.sig` using write-only GitHub Actions Secrets, verifies with ARMv7 `y2-update-core`, and publishes the GitHub Release (`0.1.0.0`). See [docs/CI_AND_RELEASE_NOTES.md](docs/CI_AND_RELEASE_NOTES.md) for CI hardening notes and incident postmortems.
- **Manual / Local Fallback Signing & Publishing:** You can also sign and publish locally from `~/.config/y2allen/keys/` via [publish-ota.sh](scripts/publish-ota.sh):
  ```sh
  ./scripts/publish-ota.sh --tag 0.1.0.0 --publish --yes
  ```

## OTA Key Custody

Ed25519 signing keys are stored locally under `~/.config/y2allen/keys/` (`0700` directory, `0600` files) and in write-only GitHub Actions Secrets (`Y2_OTA_RELEASE_KEY_B64`, `Y2_OTA_DEV_KEY_B64`, `Y2_GIFT_PACK_KEY_B64`) scoped strictly away from `pull_request` workflows. See [docs/OTA_KEYS.md](docs/OTA_KEYS.md) for public key IDs and verification details.
