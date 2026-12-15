//! Bounded rotating diagnostic logger under `/data/logs/` (20 MiB total cap).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use crate::storage::{ensure_dir_mode, unix_now_secs, StoragePaths};

/// Per-file rotation threshold for `companion.log` (2 MiB).
pub const COMPANION_LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Number of rotated archive files kept (`companion.log.1`..`.4`).
pub const COMPANION_LOG_BACKUPS: usize = 4;
/// Global cap across all Y2Allen-managed logs in `/data/logs/` (20 MiB).
pub const Y2ALLEN_LOGS_CAP_BYTES: u64 = 20 * 1024 * 1024;

/// Append one structured log line and enforce rotation and the 20 MiB cap.
pub fn log_event(paths: &StoragePaths, level: &str, subsystem: &str, message: &str) {
    let logs_dir = paths.logs_dir();
    if ensure_dir_mode(&logs_dir, 0o755).is_err() {
        return;
    }

    let log_file = paths.companion_log_file();
    if let Ok(meta) = fs::metadata(&log_file) {
        if meta.len() >= COMPANION_LOG_MAX_BYTES {
            let _ = rotate_companion_log(paths);
        }
    }

    let sanitized: String = message
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    let line = format!(
        "{} [{}] [{}] {}\n",
        unix_now_secs(),
        level,
        subsystem,
        sanitized
    );

    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o644)
        .open(&log_file)
    {
        let _ = file.write_all(line.as_bytes());
    }

    let _ = prune_to_cap(paths, Y2ALLEN_LOGS_CAP_BYTES);
}

/// Rotate `companion.log` -> `.1`..`.4` and prune Y2Allen logs to `cap_bytes`.
pub fn rotate_and_prune(paths: &StoragePaths) -> Result<u64, String> {
    ensure_dir_mode(&paths.logs_dir(), 0o755)?;
    let log_file = paths.companion_log_file();
    if fs::metadata(&log_file)
        .map(|m| m.len() >= COMPANION_LOG_MAX_BYTES)
        .unwrap_or(false)
    {
        rotate_companion_log(paths)?;
    }
    prune_to_cap(paths, Y2ALLEN_LOGS_CAP_BYTES)
}

/// Handle `y2-companion logs <rotate|status>` subcommands.
pub fn cmd_logs(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("rotate") => {
            let remaining = rotate_and_prune(paths)?;
            println!("{{\"rotated\":true,\"y2allen_log_bytes\":{remaining}}}");
            Ok(())
        }
        Some("status") | None => {
            let total = total_managed_bytes(paths);
            println!("{{\"y2allen_log_bytes\":{total},\"cap_bytes\":{Y2ALLEN_LOGS_CAP_BYTES}}}");
            Ok(())
        }
        Some("--help" | "-h") => {
            println!("Usage: y2-companion logs <rotate|status>");
            Ok(())
        }
        Some(other) => Err(format!("unknown logs subcommand: {other}")),
    }
}

fn rotate_companion_log(paths: &StoragePaths) -> Result<(), String> {
    let base = paths.companion_log_file();
    for idx in (1..=COMPANION_LOG_BACKUPS).rev() {
        let dst = PathBuf::from(format!("{}.{}", base.display(), idx));
        if idx == COMPANION_LOG_BACKUPS {
            let _ = fs::remove_file(&dst);
        } else {
            let src = PathBuf::from(format!("{}.{}", base.display(), idx));
            let next = PathBuf::from(format!("{}.{}", base.display(), idx + 1));
            if src.exists() {
                let _ = fs::rename(&src, &next);
            }
        }
    }
    if base.exists() {
        let first = PathBuf::from(format!("{}.1", base.display()));
        fs::rename(&base, &first)
            .map_err(|e| format!("failed to rotate {}: {e}", base.display()))?;
    }
    Ok(())
}

fn is_y2allen_managed_log(name: &str) -> bool {
    name.starts_with("companion.log")
        || name.starts_with("crond.log")
        || name.starts_with("tailscaled.log")
}

fn is_rotated_backup(name: &str) -> bool {
    name.rsplit('.')
        .next()
        .is_some_and(|ext| ext.chars().all(|c| c.is_ascii_digit()))
}

fn total_managed_bytes(paths: &StoragePaths) -> u64 {
    let Ok(entries) = fs::read_dir(paths.logs_dir()) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !is_y2allen_managed_log(&name) {
                return None;
            }
            e.metadata().ok().filter(|m| m.is_file()).map(|m| m.len())
        })
        .sum()
}

/// Prune Y2Allen-managed log files under `/data/logs/` to stay <= `cap_bytes`.
/// Never touches Y2Linux logs (`system.log*`, `recovery-*`).
pub fn prune_to_cap(paths: &StoragePaths, cap_bytes: u64) -> Result<u64, String> {
    let Ok(entries) = fs::read_dir(paths.logs_dir()) else {
        return Ok(0);
    };

    let mut files: Vec<(PathBuf, String, u64, std::time::SystemTime)> = Vec::new();
    let mut total: u64 = 0;

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_y2allen_managed_log(&name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        total = total.saturating_add(len);
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        files.push((entry.path(), name, len, modified));
    }

    if total <= cap_bytes {
        return Ok(total);
    }

    // Delete rotated backups oldest-first before touching active logs.
    files.sort_by(|a, b| {
        let a_rot = is_rotated_backup(&a.1);
        let b_rot = is_rotated_backup(&b.1);
        b_rot.cmp(&a_rot).then_with(|| a.3.cmp(&b.3))
    });

    for (path, name, len, _) in files {
        if total <= cap_bytes {
            break;
        }
        if is_rotated_backup(&name) {
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        } else if total > cap_bytes {
            if let Ok(file) = OpenOptions::new().write(true).truncate(true).open(&path) {
                drop(file);
                total = total.saturating_sub(len);
            }
        }
    }

    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root =
            std::env::temp_dir().join(format!("y2allen-log-test-{suffix}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        }
    }

    #[test]
    fn cap_prunes_y2allen_logs_without_touching_y2linux_system_logs() {
        let paths = temp_paths("cap");
        ensure_dir_mode(&paths.logs_dir(), 0o755).unwrap();
        let sys_log = paths.logs_dir().join("system.log");
        fs::write(&sys_log, vec![b'S'; 1024]).unwrap();
        fs::write(paths.logs_dir().join("companion.log.2"), vec![b'A'; 4096]).unwrap();
        fs::write(paths.logs_dir().join("companion.log.1"), vec![b'B'; 4096]).unwrap();
        fs::write(paths.companion_log_file(), vec![b'C'; 2048]).unwrap();

        let remaining = prune_to_cap(&paths, 3000).unwrap();
        assert!(remaining <= 3000);
        assert!(sys_log.exists(), "Y2Linux system.log must never be deleted");
        assert!(!paths.logs_dir().join("companion.log.2").exists());
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
