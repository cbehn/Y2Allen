# CI & Release Pipeline Notes

## `release/0.1.3` Pipeline Failure — Root Cause & Resolution (2026-12-15)

The initial `release/0.1.3` (`0.1.3.0`) workflow runs failed in two jobs (`Warm Build Caches` and `Check Companion & Scripts` / `CI`) before reaching the image build stage.

### 1. Third-Party `packages.microsoft.com` APT 403 (`Warm Build Caches`)

- **Symptom:** `sudo apt-get update` failed with exit code `100`:
  `Err:6 https://packages.microsoft.com/ubuntu/24.04/prod noble InRelease — 403 Forbidden`
- **Root Cause:** GitHub-hosted `ubuntu-24.04` runners preinstall third-party APT repository lists (including `packages.microsoft.com`) in `/etc/apt/sources.list.d/`. None of our CI or release jobs install packages from Microsoft's repository, so any regional CDN/rate-limit `403` from Microsoft breaks standard Ubuntu package installation across every job.
- **Permanent Fix:** Every job that calls `apt-get update` in [.github/workflows/ci.yml](../.github/workflows/ci.yml) and [.github/workflows/release-build.yml](../.github/workflows/release-build.yml) (`preflight`, `prepare`, `build`, `sign`, and `verify-live-ota`) now removes non-`ubuntu.sources` entries from `/etc/apt/sources.list.d/` (falling back to removing any file referencing `packages.microsoft.com`) and passes `-o Acquire::Retries=3` before running `apt-get update`/`install`.

### 2. Host-Dependent Unit Test (`Check Companion & Scripts` / `CI`)

- **Symptom:** `tailscale::tests::login_refusal_propagates_error_and_writes_companion_log` panicked on `ubuntu-24.04` runners with:
  `unexpected err: Tailscale is not installed in this image`
- **Root Cause:** Without `Travel Mode` set in the temp `StoragePaths`, `start_login()` called `has_uplink_network()`, which runs `/sbin/ip -4 addr show`. In the minimal Debian `y2-dev` container (`iproute2` absent), `has_uplink_network()` returned `false` (`"Connect Wi-Fi before signing in to Tailscale"`). On `ubuntu-24.04` runners, `/sbin/ip` exists and detects `eth0`, advancing `start_login()` to `start_daemon()` where `/usr/bin/tailscale` is absent.
- **Permanent Fix:** Seeded `travel_mode: true` in `<temp_data>/y2allen/state.json` inside `login_refusal_propagates_error_and_writes_companion_log` (`y2-companion/src/tailscale.rs`) so the test is hermetic across containers, macOS hosts, CI runners, and live Y2 devices.

## Guardrails for Future Releases

- Keep all `y2-companion` unit tests independent of host `/sbin/ip`, `/usr/bin/tailscale`, `/etc/init.d/*`, or network interfaces.
- Keep `apt-get` steps isolated to `ubuntu.sources` so third-party runner repositories cannot break release builds.
- `Verify ARM ELF ABI and Y2ROOT contents` in `.github/workflows/release-build.yml` checks `/etc/init.d/S56tailscaled` and `TS_DEBUG_FIREWALL_MODE=nftables` in `rootfs.ext4` so cached Buildroot runs cannot regress Tailscale startup without `iptables`.

## Cross-Release Base Caching (`warm-base-cache.yml`)

- **Why `release/0.1.X` previously rebuilt everything (~35 min):** GitHub Actions scopes `actions/cache` by branch — a branch can only read caches from itself or the default branch (`main`). Because `release-build.yml` only ran on `release/**`, sibling branches like `release/0.1.3` could not read `y2-br2-base`, `y2-kernel`, `y2-prepare`, or `make-4.4.1` saved by `release/0.1.2`.
- **Solution:** [.github/workflows/warm-base-cache.yml](../.github/workflows/warm-base-cache.yml) runs on `main` (on relevant path pushes, every 5 days to prevent 7-day cache eviction, and via `workflow_dispatch`). Its fast `check` job (~20s, `lookup-only: true`) skips building whenever all five base cache keys already exist on `main`, and only runs the heavy `warm` job when a base input actually changed or was evicted. Every future `release/0.1.X` branch automatically inherits these caches from `main` and resumes via `--resume buildroot` (~4–6 min instead of ~35 min).
