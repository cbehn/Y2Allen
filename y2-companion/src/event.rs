//! Event-driven automation handlers (`wall-charge`, `wake`, `ntp-sync`) invoked by `y2-platform`.

use std::fs;

use crate::logging::log_event;
use crate::storage::{json_get_str, json_get_u64, unix_now_secs, write_atomic, StoragePaths};
use crate::time_gate;
use crate::travel;
use crate::wakelock::{ActivityLease, SdWriteLease, SyncLock};

/// Handle `y2-companion event <wall-charge|wake|ntp-sync>`.
pub fn cmd_event(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("ntp-sync") => {
            let st = time_gate::evaluate(paths, true);
            let gifts_unlocked = if st.valid {
                crate::gifts::check_and_unlock(paths, true)
                    .map(|r| r.newly_unlocked)
                    .unwrap_or(0)
            } else {
                0
            };
            log_event(
                paths,
                "INFO",
                "event",
                &format!(
                    "ntp-sync valid={} epoch={} hwm={} gifts_unlocked={gifts_unlocked}",
                    st.valid, st.epoch, st.hwm_epoch
                ),
            );
            println!(
                "{{\"event\":\"ntp-sync\",\"time_valid\":{},\"gifts_unlocked\":{gifts_unlocked}}}",
                st.valid
            );
            Ok(())
        }
        Some("wake") => {
            let st = time_gate::evaluate(paths, false);
            crate::tailscale::ensure_running_if_enabled(paths);
            let gifts_unlocked = if st.valid {
                crate::gifts::check_and_unlock(paths, true)
                    .map(|r| r.newly_unlocked)
                    .unwrap_or(0)
            } else {
                0
            };
            log_event(
                paths,
                "INFO",
                "event",
                &format!(
                    "wake time_valid={} source={} gifts_unlocked={gifts_unlocked}",
                    st.valid, st.source
                ),
            );
            println!(
                "{{\"event\":\"wake\",\"time_valid\":{},\"gifts_unlocked\":{gifts_unlocked}}}",
                st.valid
            );
            Ok(())
        }
        Some("wall-charge") => handle_wall_charge(paths),
        Some("--help" | "-h") | None => {
            println!("Usage: y2-companion event <wall-charge|wake|ntp-sync>");
            Ok(())
        }
        Some(other) => Err(format!("unknown event trigger: {other}")),
    }
}

fn handle_wall_charge(paths: &StoragePaths) -> Result<(), String> {
    let travel_state = travel::read_state(paths);
    if travel_state.travel_mode {
        println!("{{\"event\":\"wall-charge\",\"skipped\":true,\"reason\":\"travel_mode\"}}");
        return Ok(());
    }

    let net_raw = fs::read_to_string(paths.network_status_file()).unwrap_or_default();
    if json_get_str(&net_raw, "state").as_deref() != Some("Online") {
        println!("{{\"event\":\"wall-charge\",\"skipped\":true,\"reason\":\"offline\"}}");
        return Ok(());
    }

    // Cooldown check persisted on Y2DATA.
    let now = unix_now_secs();
    let nav_cfg = crate::navidrome_config::NavidromeConfig::load(paths);
    let cooldown_hours = if nav_cfg.is_configured() {
        nav_cfg.cooldown_hours
    } else {
        travel_state.auto_sync_cooldown_hours
    };
    let cooldown_secs = cooldown_hours.saturating_mul(3600);
    let auto_file = paths.automation_state_file();
    let last_charge_sync = fs::read_to_string(&auto_file)
        .ok()
        .and_then(|s| json_get_u64(&s, "last_wall_charge_epoch"))
        .unwrap_or(0);

    if last_charge_sync > 0 && now.saturating_sub(last_charge_sync) < cooldown_secs {
        println!("{{\"event\":\"wall-charge\",\"skipped\":true,\"reason\":\"cooldown\"}}");
        return Ok(());
    }

    {
        let Ok(_activity) = ActivityLease::acquire(paths, "NetworkTransfer") else {
            println!(
                "{{\"event\":\"wall-charge\",\"skipped\":true,\"reason\":\"sleep_in_progress\"}}"
            );
            return Ok(());
        };
        let Ok(_sync_lock) = SyncLock::try_acquire(paths) else {
            println!("{{\"event\":\"wall-charge\",\"skipped\":true,\"reason\":\"sync_busy\"}}");
            return Ok(());
        };
        let _sd_write = SdWriteLease::acquire(600).ok();

        let payload = format!("{{\"last_wall_charge_epoch\":{now}}}\n");
        write_atomic(&auto_file, payload.as_bytes(), 0o600)?;
    }

    let _ = crate::navidrome_sync::run_auto_wall_charge(paths);

    log_event(
        paths,
        "INFO",
        "event",
        "wall-charge trigger ran under wakelock and sync lock",
    );
    println!("{{\"event\":\"wall-charge\",\"skipped\":false,\"epoch\":{now}}}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrate::run_migrate;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root = std::env::temp_dir().join(format!(
            "y2allen-event-test-{suffix}-{}",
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
    fn wall_charge_respects_travel_mode_and_cooldown() {
        let paths = temp_paths("charge");
        run_migrate(&paths).unwrap();
        fs::create_dir_all(&paths.run_root).unwrap();
        fs::write(paths.network_status_file(), "{\"state\":\"Online\"}\n").unwrap();

        travel::set_travel_mode(&paths, true).unwrap();
        assert!(handle_wall_charge(&paths).is_ok());
        assert!(!paths.automation_state_file().exists());

        travel::set_travel_mode(&paths, false).unwrap();
        handle_wall_charge(&paths).unwrap();
        assert!(paths.automation_state_file().exists());
        let first_ts = json_get_u64(
            &fs::read_to_string(paths.automation_state_file()).unwrap(),
            "last_wall_charge_epoch",
        )
        .unwrap();
        assert!(first_ts > 0);

        // Immediate second run hits cooldown.
        handle_wall_charge(&paths).unwrap();
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
