//! Native Tailscale lifecycle, status inspection, and QR login orchestration.

use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::logging::log_event;
use crate::setup_server::query_ipv4_interfaces;
use crate::storage::{
    ensure_dir_mode, is_pid_alive, json_escape, json_get_object_slice, json_get_str,
    json_get_string_array, json_get_u64, read_pid_file, stop_pid_file, write_atomic,
    write_pid_file, StoragePaths,
};
use crate::travel;

const TAILSCALE_BIN: &str = "/usr/bin/tailscale";
const TAILSCALED_BIN: &str = "/usr/sbin/tailscaled";
const TAILSCALE_INIT: &str = "/etc/init.d/S56tailscaled";

/// Structured Tailscale status exported to `y2-platform` and `Y2Reborn`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TailscaleStatus {
    pub installed: bool,
    pub daemon_running: bool,
    pub enabled: bool,
    pub state: String,
    pub connected: bool,
    pub ip: String,
    pub hostname: String,
    pub tailnet: String,
    pub user: String,
    pub auth_url: String,
    pub message: String,
}

impl TailscaleStatus {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"installed\":{},\"daemon_running\":{},\"enabled\":{},\"state\":\"{}\",\"connected\":{},\"ip\":\"{}\",\"hostname\":\"{}\",\"tailnet\":\"{}\",\"user\":\"{}\",\"auth_url\":\"{}\",\"message\":\"{}\"}}",
            self.installed,
            self.daemon_running,
            self.enabled,
            json_escape(&self.state),
            self.connected,
            json_escape(&self.ip),
            json_escape(&self.hostname),
            json_escape(&self.tailnet),
            json_escape(&self.user),
            json_escape(&self.auth_url),
            json_escape(&self.message),
        )
    }
}

/// Handle `y2-companion tailscale <status|enable|disable|login|cancel|logout>`.
pub fn cmd_tailscale(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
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
            let st = disable(paths)?;
            println!("{}", st.to_json());
            Ok(())
        }
        Some("login") => {
            let st = start_login(paths)?;
            println!("{}", st.to_json());
            Ok(())
        }
        Some("cancel") => {
            stop_pid_file(&paths.tailscale_login_pid_file());
            let st = query_status(paths);
            println!("{}", st.to_json());
            Ok(())
        }
        Some("logout") => {
            let st = logout(paths)?;
            println!("{}", st.to_json());
            Ok(())
        }
        Some("--help" | "-h") => {
            println!("Usage: y2-companion tailscale <status|enable|disable|login|cancel|logout>");
            Ok(())
        }
        Some(other) => Err(format!("unknown tailscale subcommand: {other}")),
    }
}

/// Return whether Tailscale auto-start is enabled on `Y2DATA`.
pub fn is_enabled(paths: &StoragePaths) -> bool {
    fs::read_to_string(paths.tailscale_enabled_file())
        .ok()
        .is_some_and(|raw| raw.trim() == "1")
}

/// Set the persisted Tailscale enable flag (`0600`) under `/data/tailscale/enabled`.
pub fn set_enabled_flag(paths: &StoragePaths, enabled: bool) -> Result<(), String> {
    ensure_dir_mode(&paths.tailscale_dir(), 0o700)?;
    let val = if enabled { "1\n" } else { "0\n" };
    write_atomic(&paths.tailscale_enabled_file(), val.as_bytes(), 0o600)
}

/// Start `S56tailscaled` if Tailscale is enabled and Travel Mode is off.
pub fn ensure_running_if_enabled(paths: &StoragePaths) {
    if !is_enabled(paths) || travel::read_state(paths).travel_mode {
        return;
    }
    if !is_daemon_running(paths) && Path::new(TAILSCALE_INIT).is_file() {
        let _ = Command::new(TAILSCALE_INIT).arg("start").output();
    }
}

/// Stop `tailscaled` and any pending login subprocess (used by Travel Mode and disable).
pub fn stop_daemon(paths: &StoragePaths) {
    stop_pid_file(&paths.tailscale_login_pid_file());
    if Path::new(TAILSCALE_INIT).is_file() {
        let _ = Command::new(TAILSCALE_INIT).arg("stop").output();
    }
    stop_pid_file(&paths.tailscale_pid_file());
}

fn is_installed() -> bool {
    Path::new(TAILSCALE_BIN).exists() || Path::new(TAILSCALED_BIN).exists()
}

fn is_daemon_running(paths: &StoragePaths) -> bool {
    read_pid_file(&paths.tailscale_pid_file()).is_some_and(is_pid_alive)
        || paths.tailscale_socket_file().exists()
}

/// Query full Tailscale status using `tailscale status --json` and local interface state.
pub fn query_status(paths: &StoragePaths) -> TailscaleStatus {
    let installed = is_installed();
    let enabled = is_enabled(paths);
    let daemon_running = is_daemon_running(paths);
    let travel_mode = travel::read_state(paths).travel_mode;

    let iface_ip = query_ipv4_interfaces()
        .into_iter()
        .find(|(iface, _)| iface == "tailscale0")
        .map(|(_, ip)| ip.to_string())
        .unwrap_or_default();

    let mut st = TailscaleStatus {
        installed,
        daemon_running,
        enabled,
        state: if !installed {
            "Not Installed".to_string()
        } else if travel_mode {
            "Travel Mode".to_string()
        } else if !daemon_running {
            "Stopped".to_string()
        } else {
            "Starting".to_string()
        },
        connected: !iface_ip.is_empty(),
        ip: iface_ip.clone(),
        ..TailscaleStatus::default()
    };

    if installed && daemon_running {
        let sock = paths.tailscale_socket_file();
        if let Ok(out) = Command::new(TAILSCALE_BIN)
            .args([&format!("--socket={}", sock.display()), "status", "--json"])
            .output()
        {
            if out.status.success() {
                let raw = String::from_utf8_lossy(&out.stdout);
                let parsed = parse_tailscale_status_json(&raw);
                st.state = if parsed.state.is_empty() {
                    st.state
                } else {
                    parsed.state
                };
                if !parsed.ip.is_empty() {
                    st.ip = parsed.ip;
                }
                st.connected = st.state == "Running" || !st.ip.is_empty();
                st.hostname = parsed.hostname;
                st.tailnet = parsed.tailnet;
                st.user = parsed.user;
                st.auth_url = parsed.auth_url;
            }
        }
    }

    st.message = match st.state.as_str() {
        "Not Installed" => "Tailscale binary not present".to_string(),
        "Travel Mode" => "Paused while Travel Mode is On".to_string(),
        "Stopped" => "Tailscale is Off".to_string(),
        "NeedsLogin" => "Sign in required".to_string(),
        "NeedsMachineAuth" => "Waiting for tailnet admin approval".to_string(),
        "Running" => {
            if st.ip.is_empty() {
                "Connected".to_string()
            } else {
                format!("Connected ({})", st.ip)
            }
        }
        other => other.to_string(),
    };
    st
}

/// Parse `tailscale status --json` output into `TailscaleStatus` fields.
pub fn parse_tailscale_status_json(raw: &str) -> TailscaleStatus {
    let state = json_get_str(raw, "BackendState").unwrap_or_default();
    let mut st = TailscaleStatus {
        connected: state == "Running",
        state,
        auth_url: json_get_str(raw, "AuthURL").unwrap_or_default(),
        ..Default::default()
    };

    let self_obj = json_get_object_slice(raw, "Self").unwrap_or(raw);
    let ips = json_get_string_array(self_obj, "TailscaleIPs");
    let fallback_ips = if ips.is_empty() {
        json_get_string_array(raw, "TailscaleIPs")
    } else {
        ips
    };
    if let Some(v4) = fallback_ips
        .into_iter()
        .find(|ip| ip.parse::<IpAddr>().is_ok_and(|addr| addr.is_ipv4()))
    {
        st.ip = v4;
    }

    if let Some(dns) = json_get_str(self_obj, "DNSName") {
        st.hostname = dns.trim_end_matches('.').to_string();
    }
    if let Some(tailnet_obj) = json_get_object_slice(raw, "CurrentTailnet") {
        st.tailnet = json_get_str(tailnet_obj, "Name").unwrap_or_default();
    }
    if let Some(user_obj) = json_get_object_slice(raw, "User") {
        let uid = json_get_u64(self_obj, "UserID");
        if let Some(id) = uid {
            if let Some(entry) = json_get_object_slice(user_obj, &id.to_string()) {
                st.user = json_get_str(entry, "LoginName").unwrap_or_default();
            }
        }
        if st.user.is_empty() {
            st.user = json_get_str(user_obj, "LoginName").unwrap_or_default();
        }
    }
    st.connected = st.state == "Running";
    st
}

fn wait_for_socket(sock: &Path, timeout: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if sock.exists() {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    sock.exists()
}

fn has_uplink_network(paths: &StoragePaths) -> bool {
    let net_raw = fs::read_to_string(paths.network_status_file()).unwrap_or_default();
    if json_get_str(&net_raw, "state").as_deref() == Some("Online") {
        return true;
    }
    query_ipv4_interfaces()
        .into_iter()
        .any(|(iface, _)| iface != "tailscale0")
}

fn start_daemon(paths: &StoragePaths) -> Result<(), String> {
    if !is_installed() {
        return Err("Tailscale is not installed in this image".to_string());
    }
    if !Path::new(TAILSCALE_INIT).is_file() {
        return Err("S56tailscaled init script is missing".to_string());
    }
    let out = Command::new(TAILSCALE_INIT)
        .arg("start")
        .output()
        .map_err(|e| format!("failed to start tailscaled: {e}"))?;
    if !out.status.success() {
        return Err("failed to start tailscaled service".to_string());
    }
    let sock = paths.tailscale_socket_file();
    if !wait_for_socket(&sock, Duration::from_secs(4)) {
        return Err("tailscaled socket did not become ready".to_string());
    }
    Ok(())
}

fn enable(paths: &StoragePaths) -> Result<TailscaleStatus, String> {
    if travel::read_state(paths).travel_mode {
        return Err("Disable Travel Mode before enabling Tailscale".to_string());
    }
    set_enabled_flag(paths, true)?;
    start_daemon(paths)?;
    let sock = paths.tailscale_socket_file();
    let _ = Command::new(TAILSCALE_BIN)
        .args([
            &format!("--socket={}", sock.display()),
            "up",
            "--accept-dns=false",
            "--timeout=3s",
        ])
        .output();
    log_event(paths, "INFO", "tailscale", "enabled tailscaled");
    Ok(query_status(paths))
}

fn disable(paths: &StoragePaths) -> Result<TailscaleStatus, String> {
    set_enabled_flag(paths, false)?;
    stop_pid_file(&paths.tailscale_login_pid_file());
    let sock = paths.tailscale_socket_file();
    if sock.exists() && Path::new(TAILSCALE_BIN).exists() {
        let _ = Command::new(TAILSCALE_BIN)
            .args([&format!("--socket={}", sock.display()), "down"])
            .output();
    }
    stop_daemon(paths);
    log_event(paths, "INFO", "tailscale", "disabled tailscaled");
    Ok(query_status(paths))
}

fn start_login(paths: &StoragePaths) -> Result<TailscaleStatus, String> {
    if travel::read_state(paths).travel_mode {
        return Err("Disable Travel Mode before signing in".to_string());
    }
    if !has_uplink_network(paths) {
        return Err("Connect Wi-Fi before signing in to Tailscale".to_string());
    }
    set_enabled_flag(paths, true)?;
    start_daemon(paths)?;

    let current = query_status(paths);
    if current.connected && current.state == "Running" {
        return Ok(current);
    }

    stop_pid_file(&paths.tailscale_login_pid_file());
    let sock = paths.tailscale_socket_file();
    let child = Command::new(TAILSCALE_BIN)
        .args([
            &format!("--socket={}", sock.display()),
            "up",
            "--accept-dns=false",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to launch tailscale up: {e}"))?;
    let _ = write_pid_file(&paths.tailscale_login_pid_file(), child.id());
    log_event(paths, "INFO", "tailscale", "started interactive QR login");

    let started = Instant::now();
    let mut latest = query_status(paths);
    while started.elapsed() < Duration::from_secs(6) {
        if !latest.auth_url.is_empty() || latest.connected {
            break;
        }
        thread::sleep(Duration::from_millis(250));
        latest = query_status(paths);
    }
    Ok(latest)
}

fn logout(paths: &StoragePaths) -> Result<TailscaleStatus, String> {
    stop_pid_file(&paths.tailscale_login_pid_file());
    let sock = paths.tailscale_socket_file();
    if sock.exists() && Path::new(TAILSCALE_BIN).exists() {
        let _ = Command::new(TAILSCALE_BIN)
            .args([&format!("--socket={}", sock.display()), "logout"])
            .output();
    }
    set_enabled_flag(paths, false)?;
    stop_daemon(paths);
    log_event(paths, "INFO", "tailscale", "logged out and stopped daemon");
    Ok(query_status(paths))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root = std::env::temp_dir().join(format!(
            "y2allen-tailscale-test-{suffix}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        }
    }

    #[test]
    fn parses_needs_login_with_auth_url() {
        let sample = r#"{
            "BackendState": "NeedsLogin",
            "AuthURL": "https://login.tailscale.com/a/1234567890",
            "TailscaleIPs": null,
            "Self": {"DNSName": "y2allen.ts.net.", "UserID": 0}
        }"#;
        let parsed = parse_tailscale_status_json(sample);
        assert_eq!(parsed.state, "NeedsLogin");
        assert_eq!(parsed.auth_url, "https://login.tailscale.com/a/1234567890");
        assert!(!parsed.connected);
        assert!(parsed.ip.is_empty());
    }

    #[test]
    fn parses_running_state_with_ip_hostname_tailnet_and_user() {
        let sample = r#"{
            "BackendState": "Running",
            "AuthURL": "",
            "TailscaleIPs": ["100.95.89.12", "fd7a:115c:a1e0::12"],
            "Self": {
                "DNSName": "y2allen.tail-scale.ts.net.",
                "TailscaleIPs": ["100.95.89.12", "fd7a:115c:a1e0::12"],
                "UserID": 42
            },
            "CurrentTailnet": {
                "Name": "allen.github",
                "MagicDNSSuffix": "tail-scale.ts.net"
            },
            "User": {
                "42": {"ID": 42, "LoginName": "allen@example.com"}
            }
        }"#;
        let parsed = parse_tailscale_status_json(sample);
        assert_eq!(parsed.state, "Running");
        assert!(parsed.connected);
        assert_eq!(parsed.ip, "100.95.89.12");
        assert_eq!(parsed.hostname, "y2allen.tail-scale.ts.net");
        assert_eq!(parsed.tailnet, "allen.github");
        assert_eq!(parsed.user, "allen@example.com");
    }

    #[test]
    fn persisted_enabled_flag_roundtrips() {
        let paths = temp_paths("flag");
        assert!(!is_enabled(&paths));
        set_enabled_flag(&paths, true).unwrap();
        assert!(is_enabled(&paths));
        set_enabled_flag(&paths, false).unwrap();
        assert!(!is_enabled(&paths));
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
