//! Shared NTP/RTC time-validity gate, monotonic high-water mark, and timezone mapping.

use std::fs;

use crate::storage::{
    json_escape, json_get_bool, json_get_str, json_get_u64, unix_now_secs, write_atomic,
    StoragePaths,
};

/// Minimum valid wall-clock epoch (2026-12-01T00:00:00Z).
pub const MIN_VALID_EPOCH: u64 = 1_796_083_200;
/// Allowed small jitter before flagging backward clock regression (60 seconds).
pub const HWM_TOLERANCE_SECS: u64 = 60;

/// Evaluated clock and timezone status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeGateStatus {
    pub valid: bool,
    pub clock_sane: bool,
    pub tls_ready: bool,
    pub source: String,
    pub epoch: u64,
    pub hwm_epoch: u64,
    pub clock_regressed: bool,
    pub timezone: String,
    pub posix_tz: String,
}

impl TimeGateStatus {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"valid\":{},\"clock_sane\":{},\"tls_ready\":{},\"source\":\"{}\",\"epoch\":{},\"hwm_epoch\":{},\"clock_regressed\":{},\"timezone\":\"{}\",\"posix_tz\":\"{}\"}}",
            self.valid,
            self.clock_sane,
            self.tls_ready,
            json_escape(&self.source),
            self.epoch,
            self.hwm_epoch,
            self.clock_regressed,
            json_escape(&self.timezone),
            json_escape(&self.posix_tz),
        )
    }
}

/// Handle `y2-companion time-status [--json|--posix-tz]`.
pub fn cmd_time_status(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    let mut posix_only = false;
    for arg in args {
        match arg.as_str() {
            "--posix-tz" => posix_only = true,
            "--json" => {}
            "--help" | "-h" => {
                println!("Usage: y2-companion time-status [--json|--posix-tz]");
                return Ok(());
            }
            other => return Err(format!("unknown time-status option: {other}")),
        }
    }
    let status = evaluate(paths, false);
    if posix_only {
        println!("{}", status.posix_tz);
    } else {
        println!("{}", status.to_json());
    }
    Ok(())
}

/// Evaluate `<run>/time-status.json` against `MIN_VALID_EPOCH` and `<data>/y2allen/time_hwm.json`.
/// When `update_hwm` is true, advances the persisted monotonic high-water mark on valid NTP sync.
pub fn evaluate(paths: &StoragePaths, update_hwm: bool) -> TimeGateStatus {
    let raw_status = fs::read_to_string(paths.time_status_file()).unwrap_or_default();
    let clock_sane = json_get_bool(&raw_status, "clock_sane").unwrap_or(false);
    let tls_ready = json_get_bool(&raw_status, "tls_ready").unwrap_or(false);
    let source = json_get_str(&raw_status, "source").unwrap_or_else(|| "unknown".to_string());
    let epoch = json_get_u64(&raw_status, "epoch").unwrap_or_else(unix_now_secs);

    let hwm_path = paths.time_hwm_file();
    let mut hwm_epoch = fs::read_to_string(&hwm_path)
        .ok()
        .and_then(|s| json_get_u64(&s, "hwm_epoch"))
        .unwrap_or(0);

    if update_hwm && source == "ntp" && tls_ready && epoch >= MIN_VALID_EPOCH && epoch > hwm_epoch {
        hwm_epoch = epoch;
        let payload = format!("{{\"hwm_epoch\":{hwm_epoch},\"source\":\"ntp\"}}\n");
        let _ = write_atomic(&hwm_path, payload.as_bytes(), 0o600);
    }

    let clock_regressed = hwm_epoch > 0 && epoch.saturating_add(HWM_TOLERANCE_SECS) < hwm_epoch;
    let valid = clock_sane && tls_ready && epoch >= MIN_VALID_EPOCH && !clock_regressed;
    let timezone = read_timezone(paths);
    let posix_tz = iana_to_posix_tz(&timezone).to_string();

    TimeGateStatus {
        valid,
        clock_sane,
        tls_ready,
        source,
        epoch,
        hwm_epoch,
        clock_regressed,
        timezone,
        posix_tz,
    }
}

/// Read configured IANA timezone from `/data/system/timezone` (defaults to `"UTC"`).
pub fn read_timezone(paths: &StoragePaths) -> String {
    fs::read_to_string(paths.timezone_file())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "UTC".to_string())
}

/// Map common IANA timezone IDs (or already-valid POSIX TZ strings) for BusyBox `crond`/libc.
pub fn iana_to_posix_tz(zone: &str) -> &str {
    match zone.trim() {
        "" | "UTC" | "Etc/UTC" | "GMT" => "UTC0",
        "America/Los_Angeles" | "US/Pacific" => "PST8PDT,M3.2.0,M11.1.0",
        "America/Denver" | "America/Boise" | "US/Mountain" => "MST7MDT,M3.2.0,M11.1.0",
        "America/Phoenix" | "US/Arizona" => "MST7",
        "America/Chicago" | "US/Central" => "CST6CDT,M3.2.0,M11.1.0",
        "America/New_York" | "America/Detroit" | "US/Eastern" => "EST5EDT,M3.2.0,M11.1.0",
        "America/Anchorage" | "US/Alaska" => "AKST9AKDT,M3.2.0,M11.1.0",
        "Pacific/Honolulu" | "US/Hawaii" => "HST10",
        "America/Toronto" | "America/Montreal" => "EST5EDT,M3.2.0,M11.1.0",
        "America/Vancouver" => "PST8PDT,M3.2.0,M11.1.0",
        "Europe/London" => "GMT0BST,M3.5.0/1,M10.5.0",
        "Europe/Dublin" => "IST-1GMT0,M10.5.0,M3.5.0/1",
        "Europe/Berlin" | "Europe/Zurich" | "Europe/Paris" | "Europe/Rome" | "Europe/Madrid" => {
            "CET-1CEST,M3.5.0,M10.5.0/3"
        }
        "Asia/Tokyo" => "JST-9",
        "Asia/Seoul" => "KST-9",
        "Asia/Shanghai" | "Asia/Hong_Kong" | "Asia/Singapore" => "CST-8",
        "Australia/Sydney" | "Australia/Melbourne" => "AEST-10AEDT,M10.1.0,M4.1.0/3",
        "Pacific/Auckland" => "NZST-12NZDT,M9.5.0,M4.1.0/3",
        other => {
            // Pass through if already a POSIX TZ string (e.g., "PST8PDT,M3.2.0,M11.1.0"),
            // otherwise fall back to UTC0 rather than emitting an unrecognized IANA path.
            if !other.contains('/') && other.chars().any(|c| c.is_ascii_digit()) {
                other
            } else {
                "UTC0"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root =
            std::env::temp_dir().join(format!("y2allen-time-test-{suffix}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        }
    }

    #[test]
    fn time_gate_enforces_min_epoch_and_monotonic_hwm() {
        let paths = temp_paths("hwm");
        fs::create_dir_all(&paths.run_root).unwrap();
        fs::create_dir_all(paths.timezone_file().parent().unwrap()).unwrap();
        fs::write(paths.timezone_file(), "America/Los_Angeles\n").unwrap();

        // Valid NTP sync post-Dec-2026 advances HWM.
        let ntp_ok = format!(
            "{{\"clock_sane\":true,\"tls_ready\":true,\"source\":\"ntp\",\"epoch\":{}}}",
            MIN_VALID_EPOCH + 100_000
        );
        fs::write(paths.time_status_file(), ntp_ok).unwrap();
        let st = evaluate(&paths, true);
        assert!(st.valid);
        assert!(!st.clock_regressed);
        assert_eq!(st.hwm_epoch, MIN_VALID_EPOCH + 100_000);
        assert_eq!(st.posix_tz, "PST8PDT,M3.2.0,M11.1.0");

        // Backward RTC jump below HWM - 60s fails the gate even if clock_sane=true.
        let jumped_back = format!(
            "{{\"clock_sane\":true,\"tls_ready\":true,\"source\":\"retained_rtc\",\"epoch\":{}}}",
            MIN_VALID_EPOCH + 10_000
        );
        fs::write(paths.time_status_file(), jumped_back).unwrap();
        let st2 = evaluate(&paths, false);
        assert!(!st2.valid);
        assert!(st2.clock_regressed);

        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn iana_timezone_maps_known_and_unknown_zones() {
        assert_eq!(
            iana_to_posix_tz("America/Los_Angeles"),
            "PST8PDT,M3.2.0,M11.1.0"
        );
        assert_eq!(iana_to_posix_tz("UTC"), "UTC0");
        assert_eq!(iana_to_posix_tz("Unknown/Place"), "UTC0");
        assert_eq!(
            iana_to_posix_tz("EST5EDT,M3.2.0,M11.1.0"),
            "EST5EDT,M3.2.0,M11.1.0"
        );
    }
}
