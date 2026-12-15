//! Persistent `Y2DATA` (`/data`) initialization and forward schema migrations.

use std::fs;

use crate::logging::{log_event, rotate_and_prune};
use crate::storage::{
    ensure_dir_mode, json_escape, json_get_bool, json_get_u64, unix_now_secs, write_atomic,
    StoragePaths, DATA_SCHEMA_VERSION,
};

const DEFAULT_CRONTAB: &str = "\
# Y2Allen user crontab (/data/cron/root)
# Toggle jobs safely via Settings -> Home Lab -> Cron Jobs or edit via SSH (`crontab -e`).
# Example:
# y2-label: Rotate companion logs
# y2-disabled: 0 4 * * * /usr/sbin/y2-companion logs rotate
";

/// Run `y2-companion migrate` idempotently on boot or after OTA updates.
pub fn cmd_migrate(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    if matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
        println!("Usage: y2-companion migrate");
        return Ok(());
    }
    let result = run_migrate(paths)?;
    println!(
        "{{\"migrated\":true,\"from_version\":{},\"to_version\":{},\"travel_mode\":{}}}",
        result.from_version, result.to_version, result.travel_mode
    );
    Ok(())
}

/// Result summary of a migration run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrateResult {
    pub from_version: u32,
    pub to_version: u32,
    pub travel_mode: bool,
}

/// Initialize required `Y2DATA` directories/files and apply forward schema migrations.
/// Never touches `/data/.y2data-schema` (owned by Y2Linux) and never fails if `/media/sd` is missing.
pub fn run_migrate(paths: &StoragePaths) -> Result<MigrateResult, String> {
    // Private 0700 directories for Y2Allen state and service configs.
    for dir in [
        paths.y2allen_dir(),
        paths.cron_dir(),
        paths.data_root.join("navidrome"),
        paths.data_root.join("audiobookshelf"),
        paths.data_root.join("subwave"),
        paths.gifts_dir(),
        paths.gifts_drops_dir(),
        paths.gifts_vault_skins_dir(),
        paths.tailscale_dir(),
        paths.ssh_dir(),
        paths.ssh_host_keys_dir(),
        paths.ssh_authorized_keys_dir(),
    ] {
        ensure_dir_mode(&dir, 0o700)?;
    }
    for dir in [
        paths.logs_dir(),
        paths.boot_dir(),
        paths.data_root.join("system"),
    ] {
        ensure_dir_mode(&dir, 0o755)?;
    }

    let cron_file = paths.cron_root_file();
    if !cron_file.exists() {
        write_atomic(&cron_file, DEFAULT_CRONTAB.as_bytes(), 0o600)?;
    }
    let _ = crate::navidrome_config::ensure_default_config_if_missing(paths);

    let state_file = paths.state_file();
    let travel_mode = if !state_file.exists() {
        let initial_state = format!(
            "{{\"schema_version\":{},\"travel_mode\":false,\"prior_wifi_enabled\":false,\"setup_port\":{},\"auto_sync_cooldown_hours\":12}}\n",
            DATA_SCHEMA_VERSION,
            crate::storage::SETUP_SERVER_PORT
        );
        write_atomic(&state_file, initial_state.as_bytes(), 0o600)?;
        false
    } else {
        let existing = fs::read_to_string(&state_file).unwrap_or_default();
        json_get_bool(&existing, "travel_mode").unwrap_or(false)
    };

    let schema_file = paths.schema_file();
    let from_version = if schema_file.exists() {
        let raw = fs::read_to_string(&schema_file)
            .map_err(|e| format!("failed to read {}: {e}", schema_file.display()))?;
        let ver = json_get_u64(&raw, "schema_version").unwrap_or(0) as u32;
        if ver > DATA_SCHEMA_VERSION {
            return Err(format!(
                "refusing schema downgrade: on-disk schema_version={ver} > binary DATA_SCHEMA_VERSION={DATA_SCHEMA_VERSION}"
            ));
        }
        ver
    } else {
        0
    };

    // Forward migrations from `from_version` -> `DATA_SCHEMA_VERSION`.
    // Future schema versions (2, 3, ...) add sequential `if current < N` blocks here.
    let schema_json = format!(
        "{{\"schema_version\":{},\"companion_version\":\"{}\",\"updated_epoch\":{}}}\n",
        DATA_SCHEMA_VERSION,
        json_escape(env!("CARGO_PKG_VERSION")),
        unix_now_secs()
    );
    write_atomic(&schema_file, schema_json.as_bytes(), 0o600)?;

    // Mirror travel mode into runtime tmpfs for daemon checks without hitting disk.
    if fs::create_dir_all(&paths.run_root).is_ok() {
        let runtime_travel = format!("{{\"travel_mode\":{travel_mode}}}\n");
        let _ = write_atomic(&paths.travel_mode_file(), runtime_travel.as_bytes(), 0o644);
    }

    let _ = rotate_and_prune(paths);
    log_event(
        paths,
        "INFO",
        "migrate",
        &format!(
            "schema_version={DATA_SCHEMA_VERSION} from={from_version} travel_mode={travel_mode}"
        ),
    );

    Ok(MigrateResult {
        from_version,
        to_version: DATA_SCHEMA_VERSION,
        travel_mode,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root = std::env::temp_dir().join(format!(
            "y2allen-migrate-test-{suffix}-{}",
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
    fn migrate_initializes_layout_and_preserves_y2linux_schema() {
        let paths = temp_paths("init");
        fs::create_dir_all(&paths.data_root).unwrap();
        let y2data_schema = paths.data_root.join(".y2data-schema");
        fs::write(&y2data_schema, "1\n").unwrap();

        let first = run_migrate(&paths).expect("first migrate");
        assert_eq!(first.from_version, 0);
        assert_eq!(first.to_version, DATA_SCHEMA_VERSION);
        assert!(!first.travel_mode);
        assert!(paths.cron_root_file().exists());
        assert!(paths.state_file().exists());
        assert_eq!(fs::read_to_string(&y2data_schema).unwrap(), "1\n");

        let second = run_migrate(&paths).expect("idempotent migrate");
        assert_eq!(second.from_version, DATA_SCHEMA_VERSION);
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn migrate_refuses_downgrade() {
        let paths = temp_paths("downgrade");
        ensure_dir_mode(&paths.y2allen_dir(), 0o700).unwrap();
        write_atomic(&paths.schema_file(), b"{\"schema_version\":999}\n", 0o600).unwrap();
        assert!(run_migrate(&paths).is_err());
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
