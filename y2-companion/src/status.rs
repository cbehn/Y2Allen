//! Unified Home Lab Status & Diagnostics JSON aggregation.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::probe::{probe_with_fallback, read_flat_toml, read_subwave_stations};
use crate::setup_server::query_ipv4_interfaces;
use crate::storage::{
    json_escape, json_get_bool, json_get_str, json_get_u64, StoragePaths, DATA_SCHEMA_VERSION,
    SETUP_SERVER_PORT,
};
use crate::time_gate;
use crate::travel;

/// Handle `y2-companion status [--full] [--probe]`.
pub fn cmd_status(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    let mut full = false;
    let mut probe = false;
    for arg in args {
        match arg.as_str() {
            "--full" => full = true,
            "--probe" => {
                full = true;
                probe = true;
            }
            "--help" | "-h" => {
                println!("Usage: y2-companion status [--full] [--probe]");
                return Ok(());
            }
            other => return Err(format!("unknown status option: {other}")),
        }
    }

    if !full {
        println!(
            "{{\"service\":\"y2-companion\",\"version\":\"{}\",\"data_schema_version\":{},\"data_root\":\"{}\",\"sd_root\":\"{}\",\"namespaces\":{{\"music\":\"{}\",\"gift\":\"{}\",\"podcasts\":\"{}\",\"vault\":\"{}\",\"staging\":\"{}\"}},\"setup_port\":{}}}",
            env!("CARGO_PKG_VERSION"),
            DATA_SCHEMA_VERSION,
            json_escape(&paths.data_root.display().to_string()),
            json_escape(&paths.sd_root.display().to_string()),
            json_escape(&paths.sd_music_dir().display().to_string()),
            json_escape(&paths.sd_gift_dir().display().to_string()),
            json_escape(&paths.sd_podcasts_dir().display().to_string()),
            json_escape(&paths.sd_gift_vault_dir().display().to_string()),
            json_escape(&paths.sd_staging_dir().display().to_string()),
            SETUP_SERVER_PORT
        );
        return Ok(());
    }

    println!("{}", build_full_status_json(paths, probe));
    Ok(())
}

/// Build the complete Home Lab Status JSON payload for `y2-platform` and `Y2Reborn`.
pub fn build_full_status_json(paths: &StoragePaths, probe_services: bool) -> String {
    let travel_state = travel::read_state(paths);
    let clock = time_gate::evaluate(paths, false);

    let net_raw = fs::read_to_string(paths.network_status_file()).unwrap_or_default();
    let wifi_state = json_get_str(&net_raw, "state").unwrap_or_else(|| "Offline".to_string());
    let wifi_ssid = json_get_str(&net_raw, "ssid").unwrap_or_default();
    let wifi_ip = json_get_str(&net_raw, "ip").unwrap_or_default();

    let ifaces = query_ipv4_interfaces();
    let ts_ip = ifaces
        .iter()
        .find(|(iface, _)| iface == "tailscale0")
        .map(|(_, ip)| ip.to_string())
        .unwrap_or_default();
    let ts_installed =
        Path::new("/usr/bin/tailscale").exists() || Path::new("/usr/sbin/tailscaled").exists();
    let ts_connected = !ts_ip.is_empty();

    let power_raw = fs::read_to_string(paths.power_status_file()).unwrap_or_default();
    let battery_percent = json_get_u64(&power_raw, "percent")
        .or_else(|| json_get_u64(&power_raw, "soc"))
        .unwrap_or(0);
    let charging_state =
        json_get_str(&power_raw, "status").unwrap_or_else(|| "Unknown".to_string());
    let usb_mode = detect_usb_power_mode(paths);

    let storage = inspect_sd_storage(paths);

    let nav_cfg = read_flat_toml(&paths.navidrome_config_file());
    let abs_cfg = read_flat_toml(&paths.audiobookshelf_config_file());
    let stations = read_subwave_stations(paths);
    let first_station = stations.first().cloned().unwrap_or_default();

    let online = wifi_state == "Online" && !travel_state.travel_mode;
    let nav_state = classify_service_state(
        &nav_cfg.url,
        &nav_cfg.fallback_url,
        "/rest/ping.view?f=json&v=1.16.1&c=y2allen",
        probe_services && online,
        ts_connected,
        travel_state.travel_mode,
    );
    let abs_state = classify_service_state(
        &abs_cfg.url,
        &abs_cfg.fallback_url,
        "/api/libraries",
        probe_services && online,
        ts_connected,
        travel_state.travel_mode,
    );
    let subwave_state = classify_service_state(
        &first_station.url,
        &first_station.fallback_url,
        "/listen.pls",
        probe_services && online,
        ts_connected,
        travel_state.travel_mode,
    );

    format!(
        "{{\"wifi\":{{\"state\":\"{}\",\"ssid\":\"{}\",\"ip\":\"{}\"}},\"tailscale\":{{\"installed\":{},\"connected\":{},\"ip\":\"{}\"}},\"travel_mode\":{},\"power\":{{\"battery_percent\":{},\"charging_state\":\"{}\",\"usb_mode\":\"{}\"}},\"clock\":{},\"storage\":{},\"services\":{{\"navidrome\":{{\"configured\":{},\"url\":\"{}\",\"state\":\"{}\",\"last_sync\":\"{}\"}},\"audiobookshelf\":{{\"configured\":{},\"url\":\"{}\",\"state\":\"{}\",\"last_sync\":\"{}\"}},\"subwave\":{{\"configured\":{},\"url\":\"{}\",\"state\":\"{}\",\"station_count\":{}}}}}}}",
        json_escape(&wifi_state),
        json_escape(&wifi_ssid),
        json_escape(&wifi_ip),
        ts_installed,
        ts_connected,
        json_escape(&ts_ip),
        travel_state.travel_mode,
        battery_percent,
        json_escape(&charging_state),
        json_escape(&usb_mode),
        clock.to_json(),
        storage,
        !nav_cfg.url.is_empty(),
        json_escape(&nav_cfg.url),
        json_escape(nav_state),
        json_escape(&nav_cfg.last_sync),
        !abs_cfg.url.is_empty(),
        json_escape(&abs_cfg.url),
        json_escape(abs_state),
        json_escape(&abs_cfg.last_sync),
        !stations.is_empty(),
        json_escape(&first_station.url),
        json_escape(subwave_state),
        stations.len(),
    )
}

fn classify_service_state(
    url: &str,
    fallback_url: &str,
    suffix: &str,
    should_probe: bool,
    ts_connected: bool,
    travel_mode: bool,
) -> &'static str {
    if url.trim().is_empty() {
        return "Not Configured";
    }
    if travel_mode {
        return "Travel Mode";
    }
    if !should_probe {
        return "Not Checked";
    }
    probe_with_fallback(url, fallback_url, suffix, 3, ts_connected).state
}

fn detect_usb_power_mode(paths: &StoragePaths) -> String {
    let usb_raw = fs::read_to_string(paths.usb_transfer_file()).unwrap_or_default();
    let active_usb = json_get_bool(&usb_raw, "active").unwrap_or(false);
    let usb_state = json_get_str(&usb_raw, "state").unwrap_or_default();
    if active_usb || matches!(usb_state.as_str(), "Ready" | "Copying" | "Starting") {
        return "USB Computer".to_string();
    }
    let online = fs::read_to_string("/sys/class/power_supply/y2-usb-presence/online")
        .ok()
        .is_some_and(|v| v.trim() == "1");
    if online {
        let usb_type = fs::read_to_string("/sys/class/power_supply/y2-usb-presence/usb_type")
            .unwrap_or_default();
        if usb_type.contains("[SDP]") {
            return "USB Host".to_string();
        }
        return "Wall Charger".to_string();
    }
    "Battery".to_string()
}

fn inspect_sd_storage(paths: &StoragePaths) -> String {
    if !paths.sd_root.is_dir() || !is_sd_mounted_or_test(paths) {
        return "{\"sd_mounted\":false,\"total_bytes\":0,\"free_bytes\":0,\"music_bytes\":0,\"gift_bytes\":0,\"podcasts_bytes\":0,\"vault_bytes\":0,\"staging_bytes\":0,\"other_bytes\":0}".to_string();
    }

    let (total_bytes, free_bytes) = df_bytes(&paths.sd_root).unwrap_or((0, 0));
    let music_bytes = dir_bytes(&paths.sd_music_dir());
    let gift_bytes = dir_bytes(&paths.sd_gift_dir());
    let podcasts_bytes = dir_bytes(&paths.sd_podcasts_dir());
    let vault_bytes = dir_bytes(&paths.sd_gift_vault_dir());
    let staging_bytes = dir_bytes(&paths.sd_staging_dir());
    let used_bytes = total_bytes.saturating_sub(free_bytes);
    let known = music_bytes
        .saturating_add(gift_bytes)
        .saturating_add(podcasts_bytes)
        .saturating_add(vault_bytes)
        .saturating_add(staging_bytes);
    let other_bytes = used_bytes.saturating_sub(known);

    format!(
        "{{\"sd_mounted\":true,\"total_bytes\":{total_bytes},\"free_bytes\":{free_bytes},\"music_bytes\":{music_bytes},\"gift_bytes\":{gift_bytes},\"podcasts_bytes\":{podcasts_bytes},\"vault_bytes\":{vault_bytes},\"staging_bytes\":{staging_bytes},\"other_bytes\":{other_bytes}}}"
    )
}

fn is_sd_mounted_or_test(paths: &StoragePaths) -> bool {
    if paths.sd_root != Path::new(crate::storage::SD_ROOT) {
        return true;
    }
    fs::read_to_string("/proc/self/mountinfo")
        .map(|m| m.contains(" /media/sd "))
        .unwrap_or(false)
}

fn df_bytes(path: &Path) -> Option<(u64, u64)> {
    let out = Command::new("df").arg("-kP").arg(path).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let data_line = text.lines().nth(1)?;
    let cols: Vec<&str> = data_line.split_whitespace().collect();
    if cols.len() < 4 {
        return None;
    }
    let total_kb: u64 = cols[1].parse().ok()?;
    let avail_kb: u64 = cols[3].parse().ok()?;
    Some((total_kb.saturating_mul(1024), avail_kb.saturating_mul(1024)))
}

fn dir_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut sum: u64 = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.path().symlink_metadata() else {
            continue;
        };
        if meta.file_type().is_dir() {
            sum = sum.saturating_add(dir_bytes(&entry.path()));
        } else if meta.file_type().is_file() {
            sum = sum.saturating_add(meta.len());
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_status_reports_sd_namespaces_and_unconfigured_services() {
        let root = std::env::temp_dir().join(format!("y2allen-status-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let paths = StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        };
        fs::create_dir_all(paths.sd_music_dir()).unwrap();
        fs::create_dir_all(paths.sd_gift_vault_dir()).unwrap();
        fs::write(paths.sd_music_dir().join("track.flac"), vec![0u8; 2048]).unwrap();
        fs::write(
            paths.sd_gift_vault_dir().join("secret.flac"),
            vec![0u8; 1024],
        )
        .unwrap();

        let json = build_full_status_json(&paths, false);
        assert!(json.contains("\"sd_mounted\":true"));
        assert!(json.contains("\"music_bytes\":2048"));
        assert!(json.contains("\"vault_bytes\":1024"));
        assert!(json.contains("\"state\":\"Not Configured\""));
        let _ = fs::remove_dir_all(&root);
    }
}
