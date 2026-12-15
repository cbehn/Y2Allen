//! Canonical storage paths, atomic file I/O, and zero-dependency helpers for Y2Allen.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Current `Y2DATA` (`/data`) schema version managed by `y2-companion`.
pub const DATA_SCHEMA_VERSION: u32 = 1;

/// Persistent user data partition mount point (preserved across `Y2ROOT` OTAs).
pub const DATA_ROOT: &str = "/data";

/// External microSD mount point (`ext4`).
pub const SD_ROOT: &str = "/media/sd";

/// Runtime state root (`tmpfs`).
pub const RUN_ROOT: &str = "/run/y2";

/// Navidrome-managed music library tree.
pub const SD_MUSIC_DIR: &str = "/media/sd/Music";

/// Day-1 open and unlocked gift tracks.
pub const SD_GIFT_DIR: &str = "/media/sd/Gift";

/// Audiobookshelf-managed podcasts tree (v1.1+).
pub const SD_PODCASTS_DIR: &str = "/media/sd/Podcasts";

/// Hidden, scanner-excluded & MTP-excluded locked gift vault.
pub const SD_GIFT_VAULT_DIR: &str = "/media/sd/.gift_vault";

/// Hidden, scanner-excluded & MTP-excluded atomic download staging directory.
pub const SD_STAGING_DIR: &str = "/media/sd/.staging";

/// Default local HTTP port for SSH key pairing and unified Home Lab Setup.
pub const SETUP_SERVER_PORT: u16 = 8421;

/// Resolved filesystem layout (overridable via env vars for tests and emulation).
#[derive(Debug, Clone)]
pub struct StoragePaths {
    pub data_root: PathBuf,
    pub sd_root: PathBuf,
    pub run_root: PathBuf,
}

impl Default for StoragePaths {
    fn default() -> Self {
        Self {
            data_root: PathBuf::from(DATA_ROOT),
            sd_root: PathBuf::from(SD_ROOT),
            run_root: PathBuf::from(RUN_ROOT),
        }
    }
}

impl StoragePaths {
    /// Construct paths from environment overrides (`Y2_DATA_ROOT`, `Y2_SD_ROOT`, `Y2_RUN_ROOT`).
    pub fn from_env() -> Self {
        Self {
            data_root: env::var_os("Y2_DATA_ROOT")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(DATA_ROOT)),
            sd_root: env::var_os("Y2_SD_ROOT")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(SD_ROOT)),
            run_root: env::var_os("Y2_RUN_ROOT")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(RUN_ROOT)),
        }
    }

    pub fn y2allen_dir(&self) -> PathBuf {
        self.data_root.join("y2allen")
    }

    pub fn schema_file(&self) -> PathBuf {
        self.y2allen_dir().join("schema.json")
    }

    pub fn state_file(&self) -> PathBuf {
        self.y2allen_dir().join("state.json")
    }

    pub fn time_hwm_file(&self) -> PathBuf {
        self.y2allen_dir().join("time_hwm.json")
    }

    pub fn automation_state_file(&self) -> PathBuf {
        self.y2allen_dir().join("automation_state.json")
    }

    pub fn cron_dir(&self) -> PathBuf {
        self.data_root.join("cron")
    }

    pub fn cron_root_file(&self) -> PathBuf {
        self.cron_dir().join("root")
    }

    pub fn cron_update_file(&self) -> PathBuf {
        self.cron_dir().join("cron.update")
    }

    pub fn timezone_file(&self) -> PathBuf {
        self.data_root.join("system").join("timezone")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data_root.join("logs")
    }

    pub fn companion_log_file(&self) -> PathBuf {
        self.logs_dir().join("companion.log")
    }

    pub fn navidrome_config_file(&self) -> PathBuf {
        self.data_root.join("navidrome").join("config.toml")
    }

    pub fn subwave_config_file(&self) -> PathBuf {
        self.data_root.join("subwave").join("config.toml")
    }

    pub fn audiobookshelf_config_file(&self) -> PathBuf {
        self.data_root.join("audiobookshelf").join("config.toml")
    }

    pub fn gifts_dir(&self) -> PathBuf {
        self.data_root.join("gifts")
    }

    pub fn gifts_drops_dir(&self) -> PathBuf {
        self.gifts_dir().join("drops")
    }

    pub fn gifts_vault_skins_dir(&self) -> PathBuf {
        self.gifts_dir().join("vault_skins")
    }

    pub fn tailscale_dir(&self) -> PathBuf {
        self.data_root.join("tailscale")
    }

    pub fn boot_dir(&self) -> PathBuf {
        self.data_root.join("boot")
    }

    pub fn ssh_authorized_keys_dir(&self) -> PathBuf {
        self.data_root.join("ssh").join("authorized_keys.d")
    }

    pub fn ssh_authorized_keys_file(&self) -> PathBuf {
        self.ssh_authorized_keys_dir().join("authorized_keys")
    }

    pub fn activity_lock_file(&self) -> PathBuf {
        self.run_root.join("activity.lock")
    }

    pub fn sync_lock_file(&self) -> PathBuf {
        self.run_root.join("y2allen-sync.lock")
    }

    pub fn setup_session_file(&self) -> PathBuf {
        self.run_root.join("setup-session.json")
    }

    pub fn travel_mode_file(&self) -> PathBuf {
        self.run_root.join("travel-mode.json")
    }

    pub fn time_status_file(&self) -> PathBuf {
        self.run_root.join("time-status.json")
    }

    pub fn network_status_file(&self) -> PathBuf {
        self.run_root.join("network.json")
    }

    pub fn power_status_file(&self) -> PathBuf {
        self.run_root.join("power.json")
    }

    pub fn usb_transfer_file(&self) -> PathBuf {
        self.run_root.join("usb-transfer.json")
    }

    pub fn sd_music_dir(&self) -> PathBuf {
        if self.sd_root == Path::new(SD_ROOT) {
            PathBuf::from(SD_MUSIC_DIR)
        } else {
            self.sd_root.join("Music")
        }
    }

    pub fn sd_gift_dir(&self) -> PathBuf {
        if self.sd_root == Path::new(SD_ROOT) {
            PathBuf::from(SD_GIFT_DIR)
        } else {
            self.sd_root.join("Gift")
        }
    }

    pub fn sd_podcasts_dir(&self) -> PathBuf {
        if self.sd_root == Path::new(SD_ROOT) {
            PathBuf::from(SD_PODCASTS_DIR)
        } else {
            self.sd_root.join("Podcasts")
        }
    }

    pub fn sd_gift_vault_dir(&self) -> PathBuf {
        if self.sd_root == Path::new(SD_ROOT) {
            PathBuf::from(SD_GIFT_VAULT_DIR)
        } else {
            self.sd_root.join(".gift_vault")
        }
    }

    pub fn sd_staging_dir(&self) -> PathBuf {
        if self.sd_root == Path::new(SD_ROOT) {
            PathBuf::from(SD_STAGING_DIR)
        } else {
            self.sd_root.join(".staging")
        }
    }
}

/// Ensure a directory exists with the specified POSIX permissions.
pub fn ensure_dir_mode(path: &Path, mode: u32) -> Result<(), String> {
    fs::create_dir_all(path)
        .map_err(|e| format!("failed to create directory {}: {e}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| format!("failed to set mode {:o} on {}: {e}", mode, path.display()))
}

/// Atomically write `bytes` to `path` with POSIX `mode` via same-directory temp file + rename.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create parent {}: {e}", parent.display()))?;

    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let tmp_path = parent.join(format!(".{file_name}.{pid}.{nanos}.tmp"));

    let write_res = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp_path)
            .map_err(|e| format!("failed to open {}: {e}", tmp_path.display()))?;
        file.write_all(bytes)
            .map_err(|e| format!("failed to write {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("failed to sync {}: {e}", tmp_path.display()))?;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("failed to chmod {}: {e}", tmp_path.display()))?;
        fs::rename(&tmp_path, path).map_err(|e| {
            format!(
                "failed to rename {} -> {}: {e}",
                tmp_path.display(),
                path.display()
            )
        })?;
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

/// Current Unix timestamp in whole seconds.
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Escape a string for inclusion in a JSON string literal (without outer quotes).
pub fn json_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}

/// Extract a JSON string value by key from a flat or nested JSON object string.
pub fn json_get_str(json: &str, key: &str) -> Option<String> {
    let bytes = json.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            if let Some((parsed_key, next_idx)) = parse_json_string(json, i) {
                i = next_idx;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b':' {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if parsed_key == key && i < bytes.len() && bytes[i] == b'"' {
                        return parse_json_string(json, i).map(|(val, _)| val);
                    }
                    continue;
                }
            }
        }
        i += 1;
    }
    None
}

/// Extract a JSON boolean value by key.
pub fn json_get_bool(json: &str, key: &str) -> Option<bool> {
    let val = json_get_raw_value(json, key)?;
    if val.starts_with("true") {
        Some(true)
    } else if val.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

/// Extract a JSON u64 value by key (accepts integer or float, truncating float).
pub fn json_get_u64(json: &str, key: &str) -> Option<u64> {
    let val = json_get_raw_value(json, key)?;
    let token: String = val
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if token.is_empty() {
        return None;
    }
    if let Ok(n) = token.parse::<u64>() {
        return Some(n);
    }
    token
        .parse::<f64>()
        .ok()
        .filter(|v| *v >= 0.0)
        .map(|v| v as u64)
}

fn json_get_raw_value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let bytes = json.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            if let Some((parsed_key, next_idx)) = parse_json_string(json, i) {
                i = next_idx;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b':' {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if parsed_key == key {
                        return Some(&json[i..]);
                    }
                    continue;
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_json_string(input: &str, start_quote: usize) -> Option<(String, usize)> {
    let mut chars = input[start_quote..].char_indices();
    let (_, first) = chars.next()?;
    if first != '"' {
        return None;
    }
    let mut out = String::new();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, start_quote + idx + 1)),
            '\\' => {
                let (_, esc) = chars.next()?;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let mut hex = String::with_capacity(4);
                        for _ in 0..4 {
                            hex.push(chars.next()?.1);
                        }
                        if let Ok(code) = u32::from_str_radix(&hex, 16) {
                            if let Some(c) = char::from_u32(code) {
                                out.push(c);
                            }
                        }
                    }
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_helpers_roundtrip_escaped_strings_and_numbers() {
        let sample =
            r#"{"schema":1,"tls_ready":true,"source":"ntp","epoch":1796500000.5,"msg":"a\"b\nc"}"#;
        assert_eq!(json_get_u64(sample, "schema"), Some(1));
        assert_eq!(json_get_bool(sample, "tls_ready"), Some(true));
        assert_eq!(json_get_str(sample, "source").as_deref(), Some("ntp"));
        assert_eq!(json_get_u64(sample, "epoch"), Some(1_796_500_000));
        assert_eq!(json_get_str(sample, "msg").as_deref(), Some("a\"b\nc"));
    }

    #[test]
    fn write_atomic_sets_mode_and_contents() {
        let tmp = std::env::temp_dir().join(format!("y2allen-storage-test-{}", unix_now_secs()));
        let target = tmp.join("secret.toml");
        write_atomic(&target, b"hello=1\n", 0o600).expect("atomic write should succeed");
        let meta = fs::metadata(&target).expect("metadata should exist");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_to_string(&target).unwrap(), "hello=1\n");
        let _ = fs::remove_dir_all(&tmp);
    }
}
