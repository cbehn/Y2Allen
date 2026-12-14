# Y2Allen Ed25519 Signing Keys

> **CRITICAL:** Private keys (`*.key`) live **strictly outside** all git repositories under `~/.config/y2allen/keys/` (`0700` directory, `0600` files) and are stored as write-only GitHub Actions Secrets (`Y2_OTA_RELEASE_KEY_B64`, `Y2_OTA_DEV_KEY_B64`, `Y2_GIFT_PACK_KEY_B64`) used exclusively on `release/**` pushes and `workflow_dispatch` (never `pull_request`). Keep an offline / password-manager backup of all three `.key` files.

## Registered Public Keys

| Key ID | Purpose | GitHub Secret | Ed25519 Public Key (Hex) |
|---|---|---|---|
| `y2allen-development-20261213` | `development` (`allow_downgrade: true`, `minimum_sequence: 1`) | `Y2_OTA_DEV_KEY_B64` | `e46f30029e0cac9a16dd757814134b05f3df957ae31daca4fd9c15ca254d9af2` |
| `y2allen-release-20261213` | `release` (`allow_downgrade: false`, `minimum_sequence: 22700`) | `Y2_OTA_RELEASE_KEY_B64` | `8c25ae65fd4552c07405b0b1a50b304d6a6293670cc381fc6ea996012b099b8b` |
| `y2allen-gift-pack-20261213` | `gift-pack` (v1.1+ remote content packs) | `Y2_GIFT_PACK_KEY_B64` | `5048f7f68bebf33385469a541ad21d7c6da46f1212122c0b0442454e5e0e9970` |

## OTA Feed Configuration

- **GitHub Repository:** `cbehn/Y2Allen` (public, serving GitHub Releases)
- **Channel Config (`tools/update/channel.json` in `cbehn/Y2Linux` `y2allen`):**
  - `manifest_url`: `https://github.com/cbehn/Y2Allen/releases/latest/download/manifest.json`
  - `index_url`: `https://github.com/cbehn/Y2Allen/releases/latest/download/releases.json`
  - `release_url`: `https://github.com/cbehn/Y2Allen/releases/download/{tag}/manifest.json`
- **Trust Registry (`tools/update/trust.json` in `cbehn/Y2Linux` `y2allen`):** Contains only `y2allen-development-20261213` and `y2allen-release-20261213` (upstream SchulzCode keys removed).

## Release Publishing Flow (`0.0.0.0` Version Format)

1. Cut and push a `release/<M.m.p>` branch (e.g., `release/0.1.0`):
   - `.github/workflows/release-build.yml` auto-increments the 4th build number (`0.1.0.0`, `0.1.0.1`, ...), builds `BOOTIMG.img`, `RECOVERY.img`, and `Y2ROOT.img`, verifies ELF closure and `debugfs` invariants, signs `manifest.sig` and `releases.json`/`releases.sig` using `Y2_OTA_RELEASE_KEY_B64`, verifies everything with ARMv7 `y2-update-core` (`check`, `check-index`, tamper rejection), and publishes the GitHub Release tagged `0.1.0.0`.
2. **Local Manual Fallback:** You can also build, sign, and publish locally via `./scripts/publish-ota.sh --tag 0.1.0.0 --publish --yes` (pass `--dev` to sign with `ota-dev.key`).
