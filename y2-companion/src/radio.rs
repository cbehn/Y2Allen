//! SUB/WAVE live radio configuration CLI (`y2-companion radio status|set`).

use crate::probe::{read_subwave_config, write_subwave_config};
use crate::storage::{json_escape, StoragePaths};
use crate::tailscale;

/// Render the SUB/WAVE radio status JSON payload.
pub fn status_json(paths: &StoragePaths, tailscale_connected: bool) -> String {
    let cfg = read_subwave_config(paths);
    let mut stations_json = String::from("[");
    for (idx, st) in cfg.stations.iter().enumerate() {
        if idx > 0 {
            stations_json.push(',');
        }
        stations_json.push_str(&format!(
            "{{\"name\":\"{}\",\"url\":\"{}\",\"fallback_url\":\"{}\"}}",
            json_escape(&st.name),
            json_escape(&st.url),
            json_escape(&st.fallback_url),
        ));
    }
    stations_json.push(']');
    format!(
        "{{\"auto_reconnect\":{},\"tailscale_connected\":{},\"stations\":{}}}",
        cfg.auto_reconnect, tailscale_connected, stations_json
    )
}

fn parse_bool(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        other => Err(format!("invalid boolean value: {other}")),
    }
}

/// Apply a `radio set <key> <value>` mutation to `/data/subwave/config.toml`.
pub fn set_setting(paths: &StoragePaths, key: &str, value: &str) -> Result<(), String> {
    match key {
        "auto_reconnect" => {
            let mut cfg = read_subwave_config(paths);
            cfg.auto_reconnect = parse_bool(value)?;
            write_subwave_config(paths, &cfg)
        }
        other => Err(format!("unknown radio setting: {other}")),
    }
}

/// Handle `y2-companion radio <status|set auto_reconnect <on|off|true|false>>`.
pub fn cmd_radio(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    let action = args.first().map(String::as_str).unwrap_or("status");
    match action {
        "status" => {
            let ts = tailscale::query_status(paths);
            println!("{}", status_json(paths, ts.connected));
            Ok(())
        }
        "set" => {
            let key = args.get(1).ok_or_else(|| {
                "usage: y2-companion radio set auto_reconnect <on|off>".to_string()
            })?;
            let val = args.get(2).ok_or_else(|| {
                "usage: y2-companion radio set auto_reconnect <on|off>".to_string()
            })?;
            set_setting(paths, key, val)?;
            let ts = tailscale::query_status(paths);
            println!("{}", status_json(paths, ts.connected));
            Ok(())
        }
        "--help" | "-h" => {
            println!("Usage: y2-companion radio <status|set auto_reconnect <on|off|true|false>>");
            Ok(())
        }
        other => Err(format!("unknown radio action: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::{write_subwave_stations, RadioStation};
    use std::fs;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root = std::env::temp_dir().join(format!(
            "y2allen-radio-test-{suffix}-{}",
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
    fn radio_status_and_toggle_auto_reconnect() {
        let paths = temp_paths("toggle");
        write_subwave_stations(
            &paths,
            &[RadioStation {
                name: "Homeport Radio".into(),
                url: "https://radio.homeport.fyi".into(),
                fallback_url: String::new(),
            }],
        )
        .unwrap();

        let initial = status_json(&paths, true);
        assert!(initial.contains("\"auto_reconnect\":true"));
        assert!(initial.contains("\"tailscale_connected\":true"));
        assert!(initial.contains("\"name\":\"Homeport Radio\""));
        assert!(initial.contains("\"url\":\"https://radio.homeport.fyi\""));

        set_setting(&paths, "auto_reconnect", "off").unwrap();
        let after_off = status_json(&paths, false);
        assert!(after_off.contains("\"auto_reconnect\":false"));
        assert!(after_off.contains("\"tailscale_connected\":false"));

        set_setting(&paths, "auto_reconnect", "true").unwrap();
        let after_on = status_json(&paths, false);
        assert!(after_on.contains("\"auto_reconnect\":true"));

        assert!(set_setting(&paths, "auto_reconnect", "maybe").is_err());
        assert!(set_setting(&paths, "bogus", "on").is_err());
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
