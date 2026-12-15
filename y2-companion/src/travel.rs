//! 1-Click Travel / Offline Mode persisted state (`Y2DATA`) and runtime mirror.

use std::fs;

use crate::logging::log_event;
use crate::storage::{
    json_get_bool, json_get_u64, write_atomic, StoragePaths, DATA_SCHEMA_VERSION, SETUP_SERVER_PORT,
};

/// Travel/Offline mode state stored in `/data/y2allen/state.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TravelState {
    pub travel_mode: bool,
    pub prior_wifi_enabled: bool,
    pub prior_tailscale_enabled: bool,
    pub auto_sync_cooldown_hours: u64,
}

impl Default for TravelState {
    fn default() -> Self {
        Self {
            travel_mode: false,
            prior_wifi_enabled: false,
            prior_tailscale_enabled: false,
            auto_sync_cooldown_hours: 12,
        }
    }
}

impl TravelState {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"travel_mode\":{},\"prior_wifi_enabled\":{},\"prior_tailscale_enabled\":{},\"auto_sync_cooldown_hours\":{}}}",
            self.travel_mode,
            self.prior_wifi_enabled,
            self.prior_tailscale_enabled,
            self.auto_sync_cooldown_hours
        )
    }
}

/// Handle `y2-companion travel <status|on|off>`.
pub fn cmd_travel(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("status") | None => {
            let state = read_state(paths);
            println!("{}", state.to_json());
            Ok(())
        }
        Some("on") => {
            let state = set_travel_mode(paths, true)?;
            println!("{}", state.to_json());
            Ok(())
        }
        Some("off") => {
            let state = set_travel_mode(paths, false)?;
            println!("{}", state.to_json());
            Ok(())
        }
        Some("--help" | "-h") => {
            println!("Usage: y2-companion travel <status|on|off>");
            Ok(())
        }
        Some(other) => Err(format!("unknown travel subcommand: {other}")),
    }
}

/// Read persisted state from `<data>/y2allen/state.json`.
pub fn read_state(paths: &StoragePaths) -> TravelState {
    let Ok(raw) = fs::read_to_string(paths.state_file()) else {
        return TravelState::default();
    };
    TravelState {
        travel_mode: json_get_bool(&raw, "travel_mode").unwrap_or(false),
        prior_wifi_enabled: json_get_bool(&raw, "prior_wifi_enabled").unwrap_or(false),
        prior_tailscale_enabled: json_get_bool(&raw, "prior_tailscale_enabled").unwrap_or(false),
        auto_sync_cooldown_hours: json_get_u64(&raw, "auto_sync_cooldown_hours")
            .unwrap_or(12)
            .clamp(1, 168),
    }
}

/// Toggle Travel/Offline Mode on or off and mirror to `<run>/travel-mode.json`.
pub fn set_travel_mode(paths: &StoragePaths, enabled: bool) -> Result<TravelState, String> {
    let mut state = read_state(paths);
    let wifi_enabled_path = paths.data_root.join("network").join("enabled");
    if enabled && !state.travel_mode {
        state.prior_wifi_enabled = fs::read_to_string(&wifi_enabled_path)
            .ok()
            .is_some_and(|v| v.trim() == "1");
        state.prior_tailscale_enabled = crate::tailscale::is_enabled(paths);
    }
    state.travel_mode = enabled;

    let payload = format!(
        "{{\"schema_version\":{},\"travel_mode\":{},\"prior_wifi_enabled\":{},\"prior_tailscale_enabled\":{},\"setup_port\":{},\"auto_sync_cooldown_hours\":{}}}\n",
        DATA_SCHEMA_VERSION,
        state.travel_mode,
        state.prior_wifi_enabled,
        state.prior_tailscale_enabled,
        SETUP_SERVER_PORT,
        state.auto_sync_cooldown_hours
    );
    write_atomic(&paths.state_file(), payload.as_bytes(), 0o600)?;

    if fs::create_dir_all(&paths.run_root).is_ok() {
        let rt_payload = format!("{{\"travel_mode\":{}}}\n", state.travel_mode);
        let _ = write_atomic(&paths.travel_mode_file(), rt_payload.as_bytes(), 0o644);
    }

    if enabled {
        crate::tailscale::stop_daemon(paths);
        if crate::storage::read_pid_file(&paths.ssh_net_pid_file()).is_some() {
            crate::ssh_net::disable(paths);
        }
    } else if state.prior_tailscale_enabled {
        crate::tailscale::ensure_running_if_enabled(paths);
    }

    log_event(
        paths,
        "INFO",
        "travel",
        &format!(
            "travel_mode={} prior_wifi_enabled={}",
            state.travel_mode, state.prior_wifi_enabled
        ),
    );

    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root = std::env::temp_dir().join(format!(
            "y2allen-travel-test-{suffix}-{}",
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
    fn travel_mode_persists_prior_wifi_and_mirrors_runtime() {
        let paths = temp_paths("toggle");
        fs::create_dir_all(paths.data_root.join("network")).unwrap();
        fs::write(paths.data_root.join("network").join("enabled"), "1\n").unwrap();

        let on = set_travel_mode(&paths, true).unwrap();
        assert!(on.travel_mode);
        assert!(on.prior_wifi_enabled);
        assert!(fs::read_to_string(paths.travel_mode_file())
            .unwrap()
            .contains("true"));

        let off = set_travel_mode(&paths, false).unwrap();
        assert!(!off.travel_mode);
        assert!(off.prior_wifi_enabled);
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
