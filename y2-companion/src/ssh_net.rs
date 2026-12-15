//! Toggleable key-only network SSH (`dropbear` over Tailscale/Wi-Fi) and idle auto-off.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::logging::log_event;
use crate::setup_server::query_ipv4_interfaces;
use crate::storage::{
    ensure_dir_mode, is_pid_alive, json_escape, json_get_bool, json_get_u64, read_pid_file,
    stop_pid_file, unix_now_secs, write_atomic, write_pid_file, StoragePaths,
};
use crate::travel;
use crate::wakelock::ActivityLease;

const DROPBEAR_BIN: &str = "/usr/sbin/dropbear";
const DROPBEARKEY_BIN: &str = "/usr/bin/dropbearkey";
const DEFAULT_AUTO_OFF_MINUTES: u64 = 30;
const WATCH_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Persisted configuration for network SSH (`/data/ssh/net_config.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshNetConfig {
    pub auto_off_enabled: bool,
    pub auto_off_minutes: u64,
}

impl Default for SshNetConfig {
    fn default() -> Self {
        Self {
            auto_off_enabled: true,
            auto_off_minutes: DEFAULT_AUTO_OFF_MINUTES,
        }
    }
}

/// Live status of toggleable network SSH exported to `y2-platform` and `Y2Reborn`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshNetStatus {
    pub running: bool,
    pub tailscale_ip: String,
    pub lan_ip: String,
    pub authorized_keys: usize,
    pub active_sessions: usize,
    pub auto_off_enabled: bool,
    pub auto_off_minutes: u64,
    pub idle_remaining_secs: u64,
    pub host_fingerprint: String,
    pub message: String,
}

impl SshNetStatus {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"running\":{},\"tailscale_ip\":\"{}\",\"lan_ip\":\"{}\",\"authorized_keys\":{},\"active_sessions\":{},\"auto_off_enabled\":{},\"auto_off_minutes\":{},\"idle_remaining_secs\":{},\"host_fingerprint\":\"{}\",\"message\":\"{}\"}}",
            self.running,
            json_escape(&self.tailscale_ip),
            json_escape(&self.lan_ip),
            self.authorized_keys,
            self.active_sessions,
            self.auto_off_enabled,
            self.auto_off_minutes,
            self.idle_remaining_secs,
            json_escape(&self.host_fingerprint),
            json_escape(&self.message),
        )
    }
}

/// Handle `y2-companion ssh <status|enable|disable|auto-off|clear-keys|watch> [value]`.
pub fn cmd_ssh(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("status") | None => {
            println!("{}", query_status(paths).to_json());
            Ok(())
        }
        Some("enable") => {
            let st = enable(paths)?;
            println!("{}", st.to_json());
            Ok(())
        }
        Some("disable") => {
            let st = disable(paths);
            println!("{}", st.to_json());
            Ok(())
        }
        Some("auto-off") => {
            let val = args
                .get(1)
                .map(String::as_str)
                .ok_or_else(|| "Usage: y2-companion ssh auto-off <on|off|15|30|60>".to_string())?;
            let st = set_auto_off(paths, val)?;
            println!("{}", st.to_json());
            Ok(())
        }
        Some("clear-keys") => {
            let st = clear_keys(paths)?;
            println!("{}", st.to_json());
            Ok(())
        }
        Some("watch") => watch_loop(paths),
        Some("--help" | "-h") => {
            println!("Usage: y2-companion ssh <status|enable|disable|auto-off|clear-keys>");
            Ok(())
        }
        Some(other) => Err(format!("unknown ssh subcommand: {other}")),
    }
}

/// Read persisted network SSH configuration from `/data/ssh/net_config.json`.
pub fn read_config(paths: &StoragePaths) -> SshNetConfig {
    let Ok(raw) = fs::read_to_string(paths.ssh_net_config_file()) else {
        return SshNetConfig::default();
    };
    SshNetConfig {
        auto_off_enabled: json_get_bool(&raw, "auto_off_enabled").unwrap_or(true),
        auto_off_minutes: json_get_u64(&raw, "auto_off_minutes")
            .unwrap_or(DEFAULT_AUTO_OFF_MINUTES)
            .clamp(5, 240),
    }
}

fn write_config(paths: &StoragePaths, cfg: &SshNetConfig) -> Result<(), String> {
    ensure_dir_mode(&paths.ssh_dir(), 0o700)?;
    let payload = format!(
        "{{\"auto_off_enabled\":{},\"auto_off_minutes\":{}}}\n",
        cfg.auto_off_enabled, cfg.auto_off_minutes
    );
    write_atomic(&paths.ssh_net_config_file(), payload.as_bytes(), 0o600)
}

/// Count valid non-empty OpenSSH public key lines in `authorized_keys`.
pub fn count_authorized_keys(paths: &StoragePaths) -> usize {
    let Ok(raw) = fs::read_to_string(paths.ssh_authorized_keys_file()) else {
        return 0;
    };
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .count()
}

/// Extract host key fingerprint via `dropbearkey -y -f <key>` if present on `Y2DATA`.
pub fn host_key_fingerprint(paths: &StoragePaths) -> String {
    if !Path::new(DROPBEARKEY_BIN).exists() {
        return String::new();
    }
    let dir = paths.ssh_host_keys_dir();
    for name in [
        "dropbear_ed25519_host_key",
        "dropbear_ecdsa_host_key",
        "dropbear_rsa_host_key",
    ] {
        let key_path = dir.join(name);
        if !key_path.is_file() {
            continue;
        }
        if let Ok(out) = Command::new(DROPBEARKEY_BIN)
            .args(["-y", "-f", &key_path.display().to_string()])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(fp) = parse_dropbearkey_fingerprint(&text) {
                    return fp;
                }
            }
        }
    }
    String::new()
}

/// Parse the `Fingerprint: ...` line emitted by `dropbearkey -y`.
pub fn parse_dropbearkey_fingerprint(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Fingerprint:") {
            let fp = rest.trim();
            if !fp.is_empty() {
                return Some(fp.to_string());
            }
        }
    }
    None
}

/// Query full network SSH status (safe and read-only).
pub fn query_status(paths: &StoragePaths) -> SshNetStatus {
    let cfg = read_config(paths);
    let keys = count_authorized_keys(paths);
    let pid = read_pid_file(&paths.ssh_net_pid_file()).filter(|&p| is_pid_alive(p));
    let running = pid.is_some();
    let active_sessions = pid.map(count_child_sessions).unwrap_or(0);

    let ifaces = query_ipv4_interfaces();
    let tailscale_ip = ifaces
        .iter()
        .find(|(iface, _)| iface == "tailscale0")
        .map(|(_, ip)| ip.to_string())
        .unwrap_or_default();
    let lan_ip = ifaces
        .iter()
        .find(|(iface, _)| iface == "wlan0")
        .map(|(_, ip)| ip.to_string())
        .unwrap_or_default();

    let idle_remaining_secs = if running && cfg.auto_off_enabled && active_sessions == 0 {
        let idle_since = read_idle_since_epoch(paths).unwrap_or_else(unix_now_secs);
        compute_idle_remaining_secs(unix_now_secs(), idle_since, cfg.auto_off_minutes)
    } else if running && cfg.auto_off_enabled {
        cfg.auto_off_minutes.saturating_mul(60)
    } else {
        0
    };

    let host_fingerprint = host_key_fingerprint(paths);
    let message = if !running {
        if keys == 0 {
            "Off · No authorized keys".to_string()
        } else {
            format!("Off · {keys} key(s) saved")
        }
    } else if active_sessions > 0 {
        format!("On · {active_sessions} active session(s)")
    } else if cfg.auto_off_enabled {
        let mins = idle_remaining_secs.div_ceil(60);
        format!("On · Idle auto-off in {mins}m")
    } else {
        "On · Auto-off disabled".to_string()
    };

    SshNetStatus {
        running,
        tailscale_ip,
        lan_ip,
        authorized_keys: keys,
        active_sessions,
        auto_off_enabled: cfg.auto_off_enabled,
        auto_off_minutes: cfg.auto_off_minutes,
        idle_remaining_secs,
        host_fingerprint,
        message,
    }
}

/// Enable key-only network `dropbear` bound strictly to `tailscale0` and/or `wlan0` IPv4s.
pub fn enable(paths: &StoragePaths) -> Result<SshNetStatus, String> {
    if travel::read_state(paths).travel_mode {
        return Err("Disable Travel Mode before enabling SSH".to_string());
    }
    if !Path::new(DROPBEAR_BIN).exists() {
        return Err("dropbear binary is missing".to_string());
    }

    let ifaces = query_ipv4_interfaces();
    let bind_ips: Vec<String> = ifaces
        .into_iter()
        .filter(|(iface, _)| iface == "tailscale0" || iface == "wlan0")
        .map(|(_, ip)| format!("{ip}:22"))
        .collect();
    if bind_ips.is_empty() {
        return Err("Connect Wi-Fi or Tailscale before enabling SSH".to_string());
    }

    ensure_dir_mode(&paths.ssh_dir(), 0o700)?;
    ensure_dir_mode(&paths.ssh_host_keys_dir(), 0o700)?;
    ensure_dir_mode(&paths.ssh_authorized_keys_dir(), 0o700)?;
    fs::create_dir_all(&paths.run_root)
        .map_err(|e| format!("failed to create {}: {e}", paths.run_root.display()))?;

    stop_pid_file(&paths.ssh_net_watch_pid_file());
    stop_pid_file(&paths.ssh_net_pid_file());

    let mut args: Vec<String> = vec![
        "-F".to_string(),
        "-R".to_string(),
        "-s".to_string(),
        "-g".to_string(),
        "-j".to_string(),
        "-k".to_string(),
        "-K".to_string(),
        "10".to_string(),
        "-I".to_string(),
        "600".to_string(),
    ];
    for addr in &bind_ips {
        args.push("-p".to_string());
        args.push(addr.clone());
    }

    let mut child = Command::new(DROPBEAR_BIN)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to start dropbear: {e}"))?;

    thread::sleep(Duration::from_millis(150));
    if let Ok(Some(status)) = child.try_wait() {
        return Err(format!("dropbear exited immediately ({status})"));
    }

    write_pid_file(&paths.ssh_net_pid_file(), child.id())?;
    let now = unix_now_secs();
    write_runtime_state(paths, now, 0);
    spawn_watch_daemon(paths);

    log_event(
        paths,
        "INFO",
        "ssh",
        &format!("enabled network dropbear on {}", bind_ips.join(", ")),
    );
    Ok(query_status(paths))
}

/// Disable network `dropbear` and its idle watcher (leaves USB-only `usb0` SSH untouched).
pub fn disable(paths: &StoragePaths) -> SshNetStatus {
    stop_pid_file(&paths.ssh_net_watch_pid_file());
    stop_pid_file(&paths.ssh_net_pid_file());
    let _ = fs::remove_file(paths.ssh_net_state_file());
    log_event(paths, "INFO", "ssh", "disabled network dropbear");
    query_status(paths)
}

/// Update `auto_off_enabled` / `auto_off_minutes` (`on`, `off`, `15`, `30`, `60`).
pub fn set_auto_off(paths: &StoragePaths, value: &str) -> Result<SshNetStatus, String> {
    let mut cfg = read_config(paths);
    match value {
        "on" => cfg.auto_off_enabled = true,
        "off" => cfg.auto_off_enabled = false,
        other => {
            let mins: u64 = other
                .parse()
                .map_err(|_| format!("invalid auto-off value: {other}"))?;
            if !(5..=240).contains(&mins) {
                return Err("auto-off minutes must be between 5 and 240".to_string());
            }
            cfg.auto_off_enabled = true;
            cfg.auto_off_minutes = mins;
        }
    }
    write_config(paths, &cfg)?;
    if read_pid_file(&paths.ssh_net_pid_file()).is_some_and(is_pid_alive) {
        write_runtime_state(paths, unix_now_secs(), 0);
    }
    log_event(
        paths,
        "INFO",
        "ssh",
        &format!(
            "updated auto-off enabled={} minutes={}",
            cfg.auto_off_enabled, cfg.auto_off_minutes
        ),
    );
    Ok(query_status(paths))
}

/// Remove all entries from `/data/ssh/authorized_keys.d/authorized_keys`.
pub fn clear_keys(paths: &StoragePaths) -> Result<SshNetStatus, String> {
    ensure_dir_mode(&paths.ssh_authorized_keys_dir(), 0o700)?;
    write_atomic(&paths.ssh_authorized_keys_file(), b"", 0o600)?;
    log_event(paths, "INFO", "ssh", "cleared authorized SSH keys");
    Ok(query_status(paths))
}

fn spawn_watch_daemon(paths: &StoragePaths) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if let Ok(child) = Command::new(exe)
        .args(["ssh", "watch"])
        .env("Y2_DATA_ROOT", &paths.data_root)
        .env("Y2_SD_ROOT", &paths.sd_root)
        .env("Y2_RUN_ROOT", &paths.run_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        let _ = write_pid_file(&paths.ssh_net_watch_pid_file(), child.id());
    }
}

fn watch_loop(paths: &StoragePaths) -> Result<(), String> {
    let mut idle_since = read_idle_since_epoch(paths).unwrap_or_else(unix_now_secs);
    let mut lease: Option<ActivityLease> = None;
    let mut last_sessions = usize::MAX;

    loop {
        let Some(master_pid) =
            read_pid_file(&paths.ssh_net_pid_file()).filter(|&p| is_pid_alive(p))
        else {
            drop(lease);
            let _ = fs::remove_file(paths.ssh_net_state_file());
            let _ = fs::remove_file(paths.ssh_net_watch_pid_file());
            return Ok(());
        };

        let sessions = count_child_sessions(master_pid);
        let now = unix_now_secs();
        if sessions > 0 {
            if lease.is_none() {
                lease = ActivityLease::acquire(paths, "NetworkTransfer").ok();
            }
            idle_since = now;
        } else {
            if lease.is_some() {
                drop(lease.take());
            }
            if last_sessions > 0 && last_sessions != usize::MAX {
                idle_since = now;
            }
        }

        // Refresh idle_since if an external command (e.g. auto-off config change) bumped it.
        if let Some(stored) = read_idle_since_epoch(paths) {
            if stored > idle_since {
                idle_since = stored;
            }
        }

        if sessions != last_sessions {
            write_runtime_state(paths, idle_since, sessions);
            last_sessions = sessions;
        }

        let cfg = read_config(paths);
        if sessions == 0 && cfg.auto_off_enabled {
            let remaining = compute_idle_remaining_secs(now, idle_since, cfg.auto_off_minutes);
            if remaining == 0 {
                log_event(
                    paths,
                    "INFO",
                    "ssh",
                    &format!("auto-off after {}m idle", cfg.auto_off_minutes),
                );
                stop_pid_file(&paths.ssh_net_pid_file());
                let _ = fs::remove_file(paths.ssh_net_state_file());
                let _ = fs::remove_file(paths.ssh_net_watch_pid_file());
                return Ok(());
            }
        }

        thread::sleep(WATCH_POLL_INTERVAL);
    }
}

fn write_runtime_state(paths: &StoragePaths, idle_since_epoch: u64, active_sessions: usize) {
    if fs::create_dir_all(&paths.run_root).is_ok() {
        let payload = format!(
            "{{\"idle_since_epoch\":{idle_since_epoch},\"active_sessions\":{active_sessions}}}\n"
        );
        let _ = write_atomic(&paths.ssh_net_state_file(), payload.as_bytes(), 0o644);
    }
}

fn read_idle_since_epoch(paths: &StoragePaths) -> Option<u64> {
    let raw = fs::read_to_string(paths.ssh_net_state_file()).ok()?;
    json_get_u64(&raw, "idle_since_epoch")
}

/// Compute remaining idle seconds before auto-off triggers.
pub fn compute_idle_remaining_secs(
    now_epoch: u64,
    idle_since_epoch: u64,
    auto_off_minutes: u64,
) -> u64 {
    let limit = auto_off_minutes.saturating_mul(60);
    let elapsed = now_epoch.saturating_sub(idle_since_epoch);
    limit.saturating_sub(elapsed)
}

/// Parse `(state_char, ppid)` from a Linux `/proc/<pid>/stat` line.
pub fn parse_proc_stat_ppid(stat_line: &str) -> Option<(char, u32)> {
    let after_comm = stat_line.rfind(") ")?;
    let rest = stat_line.get(after_comm + 2..)?;
    let mut parts = rest.split_whitespace();
    let state = parts.next()?.chars().next()?;
    let ppid: u32 = parts.next()?.parse().ok()?;
    Some((state, ppid))
}

fn count_child_sessions(master_pid: u32) -> usize {
    let Ok(entries) = fs::read_dir("/proc") else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if pid == master_pid {
            continue;
        }
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        if let Some((state, ppid)) = parse_proc_stat_ppid(&stat) {
            if ppid == master_pid && state != 'Z' {
                count += 1;
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root =
            std::env::temp_dir().join(format!("y2allen-ssh-test-{suffix}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        }
    }

    #[test]
    fn config_roundtrip_and_auto_off_bounds() {
        let paths = temp_paths("cfg");
        assert_eq!(read_config(&paths), SshNetConfig::default());

        let st = set_auto_off(&paths, "60").unwrap();
        assert!(st.auto_off_enabled);
        assert_eq!(st.auto_off_minutes, 60);

        let st = set_auto_off(&paths, "off").unwrap();
        assert!(!st.auto_off_enabled);
        assert_eq!(st.auto_off_minutes, 60);

        assert!(set_auto_off(&paths, "2").is_err());
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn key_counting_and_clear_keys() {
        let paths = temp_paths("keys");
        ensure_dir_mode(&paths.ssh_authorized_keys_dir(), 0o700).unwrap();
        write_atomic(
            &paths.ssh_authorized_keys_file(),
            b"# comment\nssh-ed25519 AAAA1111 user1\n\nssh-rsa AAAA2222 user2\n",
            0o600,
        )
        .unwrap();
        assert_eq!(count_authorized_keys(&paths), 2);

        let st = clear_keys(&paths).unwrap();
        assert_eq!(st.authorized_keys, 0);
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn parses_proc_stat_ppid_and_dropbearkey_fingerprint() {
        let line = "412 (dropbear (child)) S 301 301 301 0 -1 4194304 120 0 0 0";
        assert_eq!(parse_proc_stat_ppid(line), Some(('S', 301)));

        let dk_out = "Public key portion is:\nssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITest\nFingerprint: sha256!! abcDEF123456\n";
        assert_eq!(
            parse_dropbearkey_fingerprint(dk_out).as_deref(),
            Some("sha256!! abcDEF123456")
        );
    }

    #[test]
    fn idle_remaining_calculation_clamps_at_zero() {
        assert_eq!(compute_idle_remaining_secs(1000, 1000, 30), 1800);
        assert_eq!(compute_idle_remaining_secs(2000, 1000, 30), 800);
        assert_eq!(compute_idle_remaining_secs(3000, 1000, 30), 0);
    }
}
