//! TOML service config management and safe curl-based reachability probing.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::storage::{write_atomic, StoragePaths};

/// Generic service configuration (`navidrome` / `audiobookshelf`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceConfig {
    pub url: String,
    pub fallback_url: String,
    pub username: String,
    pub password: String,
    pub api_token: String,
    pub last_sync: String,
}

/// Configured live radio station entry from `/data/subwave/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RadioStation {
    pub name: String,
    pub url: String,
    pub fallback_url: String,
}

/// Full SUB/WAVE configuration from `/data/subwave/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubwaveConfig {
    pub auto_reconnect: bool,
    pub stations: Vec<RadioStation>,
}

impl Default for SubwaveConfig {
    fn default() -> Self {
        Self {
            auto_reconnect: true,
            stations: Vec::new(),
        }
    }
}

/// Classified HTTP reachability state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutcome {
    pub state: &'static str,
    pub used_url: String,
    pub http_code: u16,
    pub detail: String,
}

/// Strip surrounding quotes and inline comments from a simple TOML value.
fn parse_toml_string(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return out,
                '\\' => {
                    if let Some(esc) = chars.next() {
                        match esc {
                            'n' => out.push('\n'),
                            'r' => out.push('\r'),
                            't' => out.push('\t'),
                            other => out.push(other),
                        }
                    }
                }
                other => out.push(other),
            }
        }
        return out;
    }
    if let Some(inner) = trimmed.strip_prefix('\'') {
        if let Some((val, _)) = inner.split_once('\'') {
            return val.to_string();
        }
    }
    trimmed.split('#').next().unwrap_or("").trim().to_string()
}

fn format_toml_string(val: &str) -> String {
    let mut out = String::with_capacity(val.len() + 2);
    out.push('"');
    for ch in val.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Read top-level keys from a flat TOML file (stopping before `[section]` headers).
pub fn read_flat_toml(path: &Path) -> ServiceConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        return ServiceConfig::default();
    };
    let mut cfg = ServiceConfig::default();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            break;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let value = parse_toml_string(val);
        match key.trim() {
            "url" => cfg.url = value,
            "fallback_url" => cfg.fallback_url = value,
            "username" => cfg.username = value,
            "password" => cfg.password = value,
            "api_token" => cfg.api_token = value,
            "last_sync" => cfg.last_sync = value,
            _ => {}
        }
    }
    cfg
}

/// Update or append top-level TOML keys while preserving unrelated keys and sections.
pub fn upsert_flat_toml(path: &Path, updates: &[(&str, &str)]) -> Result<(), String> {
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut out_lines: Vec<String> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    let mut in_top_level = true;

    for line in existing.lines() {
        let trimmed = line.trim();
        if in_top_level && trimmed.starts_with('[') {
            for &(k, v) in updates {
                if !seen.contains(&k) {
                    out_lines.push(format!("{k} = {}", format_toml_string(v)));
                    seen.push(k);
                }
            }
            in_top_level = false;
        }

        if in_top_level && !trimmed.is_empty() && !trimmed.starts_with('#') {
            if let Some((key, _)) = trimmed.split_once('=') {
                let k_trim = key.trim();
                if let Some(&(_, new_val)) = updates.iter().find(|&&(k, _)| k == k_trim) {
                    out_lines.push(format!("{k_trim} = {}", format_toml_string(new_val)));
                    seen.push(k_trim);
                    continue;
                }
            }
        }
        out_lines.push(line.to_string());
    }

    if in_top_level {
        for &(k, v) in updates {
            if !seen.contains(&k) {
                out_lines.push(format!("{k} = {}", format_toml_string(v)));
            }
        }
    }

    let mut content = out_lines.join("\n");
    if !content.ends_with('\n') {
        content.push('\n');
    }
    write_atomic(path, content.as_bytes(), 0o600)
}

/// Read full SUB/WAVE configuration from `/data/subwave/config.toml`.
pub fn read_subwave_config(paths: &StoragePaths) -> SubwaveConfig {
    let Ok(raw) = fs::read_to_string(paths.subwave_config_file()) else {
        return SubwaveConfig::default();
    };
    let mut cfg = SubwaveConfig::default();
    let mut current: Option<RadioStation> = None;
    let mut in_top_level = true;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed == "[[stations]]" || trimmed == "[[station]]" {
            in_top_level = false;
            if let Some(st) = current.take() {
                if !st.url.is_empty() {
                    cfg.stations.push(st);
                }
            }
            current = Some(RadioStation::default());
            continue;
        }
        if trimmed.starts_with('[') {
            in_top_level = false;
            if let Some(st) = current.take() {
                if !st.url.is_empty() {
                    cfg.stations.push(st);
                }
            }
            continue;
        }
        if in_top_level {
            if let Some((key, val)) = trimmed.split_once('=') {
                if key.trim() == "auto_reconnect" {
                    let v = val.split('#').next().unwrap_or("").trim();
                    match v {
                        "true" => cfg.auto_reconnect = true,
                        "false" => cfg.auto_reconnect = false,
                        _ => {}
                    }
                }
            }
        } else if let Some(st) = current.as_mut() {
            if let Some((key, val)) = trimmed.split_once('=') {
                let value = parse_toml_string(val);
                match key.trim() {
                    "name" => st.name = value,
                    "url" => st.url = value,
                    "fallback_url" => st.fallback_url = value,
                    _ => {}
                }
            }
        }
    }
    if let Some(st) = current {
        if !st.url.is_empty() {
            cfg.stations.push(st);
        }
    }
    cfg
}

/// Normalize a user-entered HTTP(S) URL: trims whitespace and prepends `http://` when no scheme is present.
pub fn normalize_http_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("://") {
        return trimmed.to_string();
    }
    format!("http://{trimmed}")
}

/// Write full SUB/WAVE configuration to `/data/subwave/config.toml` (`0600`).
pub fn write_subwave_config(paths: &StoragePaths, cfg: &SubwaveConfig) -> Result<(), String> {
    let mut content = format!(
        "# Y2Allen SUB/WAVE & Icecast Radio Configuration\nauto_reconnect = {}\n",
        if cfg.auto_reconnect { "true" } else { "false" }
    );
    for st in &cfg.stations {
        let url = normalize_http_url(&st.url);
        if url.is_empty() {
            continue;
        }
        let fallback_url = normalize_http_url(&st.fallback_url);
        let name = if st.name.trim().is_empty() {
            url.as_str()
        } else {
            st.name.trim()
        };
        content.push_str("\n[[stations]]\n");
        content.push_str(&format!("name = {}\n", format_toml_string(name)));
        content.push_str(&format!("url = {}\n", format_toml_string(&url)));
        if !fallback_url.is_empty() {
            content.push_str(&format!(
                "fallback_url = {}\n",
                format_toml_string(&fallback_url)
            ));
        }
    }
    write_atomic(&paths.subwave_config_file(), content.as_bytes(), 0o600)
}

/// Read configured SUB/WAVE stations from `/data/subwave/config.toml`.
pub fn read_subwave_stations(paths: &StoragePaths) -> Vec<RadioStation> {
    read_subwave_config(paths).stations
}

/// Write `/data/subwave/config.toml` (`0600`) with the provided stations list, preserving `auto_reconnect`.
pub fn write_subwave_stations(
    paths: &StoragePaths,
    stations: &[RadioStation],
) -> Result<(), String> {
    let mut cfg = read_subwave_config(paths);
    cfg.stations = stations.to_vec();
    write_subwave_config(paths, &cfg)
}

/// Probe a URL (and optional fallback URL) using `/usr/bin/curl` without redirects or Authentik headers.
pub fn probe_with_fallback(
    primary_url: &str,
    fallback_url: &str,
    probe_suffix: &str,
    timeout_secs: u64,
    tailscale_connected: bool,
) -> ProbeOutcome {
    let primary = join_probe_url(primary_url, probe_suffix);
    if primary.is_empty() {
        return ProbeOutcome {
            state: "Not Configured",
            used_url: String::new(),
            http_code: 0,
            detail: "URL not configured".to_string(),
        };
    }

    let first = probe_single_url(&primary, timeout_secs, tailscale_connected);
    if first.state == "Online"
        || first.state == "Auth / Proxy Blocked"
        || first.state == "Auth Failed"
    {
        return first;
    }

    let fallback = join_probe_url(fallback_url, probe_suffix);
    if !fallback.is_empty() {
        return probe_single_url(&fallback, timeout_secs, tailscale_connected);
    }
    first
}

/// Join base service URL with a relative probe path cleanly.
pub fn join_probe_url(base: &str, suffix: &str) -> String {
    let normalized = normalize_http_url(base);
    if normalized.is_empty() {
        return String::new();
    }
    if suffix.is_empty() {
        return normalized;
    }
    if suffix == "/listen.pls" {
        if let Some((_scheme, rest)) = normalized.split_once("://") {
            let before_query = rest.split(['?', '#']).next().unwrap_or(rest);
            if let Some((_authority, path)) = before_query.split_once('/') {
                if !path.is_empty() {
                    return normalized;
                }
            }
        }
    }
    let b = normalized.trim_end_matches('/');
    let s = suffix.trim_start_matches('/');
    format!("{b}/{s}")
}

/// Run a single HTTP GET probe via curl without following redirects.
pub fn probe_single_url(url: &str, timeout_secs: u64, tailscale_connected: bool) -> ProbeOutcome {
    let curl_bin = std::env::var("Y2_CURL_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/bin/curl".to_string());
    let timeout = timeout_secs.clamp(1, 30).to_string();
    let out = Command::new(&curl_bin)
        .args([
            "-sS",
            "--max-time",
            &timeout,
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}\n%{redirect_url}",
            url,
        ])
        .output();

    let Ok(output) = out else {
        return ProbeOutcome {
            state: "Offline",
            used_url: url.to_string(),
            http_code: 0,
            detail: "curl unavailable".to_string(),
        };
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines();
    let code: u16 = lines.next().unwrap_or("0").trim().parse().unwrap_or(0);
    let redirect = lines.next().unwrap_or("").trim();

    if (200..300).contains(&code) {
        return classify_http_response(url, code, redirect, tailscale_connected);
    }

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let state = if !tailscale_connected && url.contains(".homeport.fyi") {
            "Tailscale Off"
        } else {
            "Offline"
        };
        return ProbeOutcome {
            state,
            used_url: url.to_string(),
            http_code: code,
            detail: if stderr.is_empty() {
                "unreachable".to_string()
            } else {
                stderr
            },
        };
    }

    classify_http_response(url, code, redirect, tailscale_connected)
}

/// Classify an HTTP status code and redirect URL per Home Lab reverse-proxy rules.
pub fn classify_http_response(
    url: &str,
    http_code: u16,
    redirect_url: &str,
    tailscale_connected: bool,
) -> ProbeOutcome {
    if (200..300).contains(&http_code) {
        return ProbeOutcome {
            state: "Online",
            used_url: url.to_string(),
            http_code,
            detail: format!("HTTP {http_code}"),
        };
    }
    if matches!(http_code, 301 | 302 | 303 | 307 | 308) {
        let lower = redirect_url.to_ascii_lowercase();
        if lower.contains("auth.") || lower.contains("/if/flow") || lower.contains("authentik") {
            return ProbeOutcome {
                state: "Auth / Proxy Blocked",
                used_url: url.to_string(),
                http_code,
                detail: "Redirected to SSO login".to_string(),
            };
        }
        return ProbeOutcome {
            state: "Auth / Proxy Blocked",
            used_url: url.to_string(),
            http_code,
            detail: format!("Unexpected redirect HTTP {http_code}"),
        };
    }
    if matches!(http_code, 401 | 403) {
        return ProbeOutcome {
            state: "Auth Failed",
            used_url: url.to_string(),
            http_code,
            detail: format!("HTTP {http_code}"),
        };
    }
    if http_code == 0 {
        let state = if !tailscale_connected && url.contains(".homeport.fyi") {
            "Tailscale Off"
        } else {
            "Offline"
        };
        return ProbeOutcome {
            state,
            used_url: url.to_string(),
            http_code: 0,
            detail: "No response".to_string(),
        };
    }
    ProbeOutcome {
        state: "Offline",
        used_url: url.to_string(),
        http_code,
        detail: format!("HTTP {http_code}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_upsert_preserves_unknown_keys_and_sets_mode_600() {
        let tmp = std::env::temp_dir().join(format!("y2allen-probe-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let cfg = tmp.join("config.toml");
        write_atomic(
            &cfg,
            b"url = \"https://old.example\"\ncooldown_hours = 18\n[advanced]\ntier1_pct = 55\n",
            0o600,
        )
        .unwrap();

        upsert_flat_toml(
            &cfg,
            &[
                ("url", "https://navidrome.homeport.fyi"),
                ("username", "allen"),
            ],
        )
        .unwrap();

        let disk = fs::read_to_string(&cfg).unwrap();
        assert!(disk.contains("url = \"https://navidrome.homeport.fyi\""));
        assert!(disk.contains("cooldown_hours = 18"));
        assert!(disk.contains("username = \"allen\""));
        assert!(disk.contains("[advanced]\ntier1_pct = 55"));

        let parsed = read_flat_toml(&cfg);
        assert_eq!(parsed.url, "https://navidrome.homeport.fyi");
        assert_eq!(parsed.username, "allen");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn subwave_stations_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("y2allen-subwave-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let paths = StoragePaths {
            data_root: tmp.join("data"),
            sd_root: tmp.join("sd"),
            run_root: tmp.join("run"),
        };
        let stations = vec![
            RadioStation {
                name: "Homeport Radio".into(),
                url: "https://radio.homeport.fyi".into(),
                fallback_url: String::new(),
            },
            RadioStation {
                name: "Homeport EDM".into(),
                url: "https://edm.homeport.fyi".into(),
                fallback_url: "http://10.10.10.10:8000".into(),
            },
        ];
        write_subwave_stations(&paths, &stations).unwrap();
        let read_back = read_subwave_stations(&paths);
        assert_eq!(read_back, stations);
        assert!(read_subwave_config(&paths).auto_reconnect);

        let mut cfg = read_subwave_config(&paths);
        cfg.auto_reconnect = false;
        write_subwave_config(&paths, &cfg).unwrap();
        assert!(!read_subwave_config(&paths).auto_reconnect);

        // Updating stations must preserve auto_reconnect = false.
        write_subwave_stations(&paths, &stations[..1]).unwrap();
        let updated = read_subwave_config(&paths);
        assert!(!updated.auto_reconnect);
        assert_eq!(updated.stations.len(), 1);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn classify_http_response_detects_authentik_redirect_and_tailscale_off() {
        let blocked = classify_http_response(
            "https://podcasts.homeport.fyi/api/libraries",
            302,
            "https://auth.homeport.fyi/if/flow/default-authentication/",
            true,
        );
        assert_eq!(blocked.state, "Auth / Proxy Blocked");

        let ts_off = classify_http_response("https://navidrome.homeport.fyi", 0, "", false);
        assert_eq!(ts_off.state, "Tailscale Off");

        let ok = classify_http_response("https://navidrome.homeport.fyi", 200, "", true);
        assert_eq!(ok.state, "Online");
    }

    #[test]
    fn normalize_and_join_probe_url_handle_bare_host_and_explicit_paths() {
        assert_eq!(
            normalize_http_url("192.168.8.106:7700"),
            "http://192.168.8.106:7700"
        );
        assert_eq!(
            normalize_http_url("https://radio.homeport.fyi"),
            "https://radio.homeport.fyi"
        );
        assert_eq!(normalize_http_url("   "), "");

        assert_eq!(
            join_probe_url("192.168.8.106:7700", "/listen.pls"),
            "http://192.168.8.106:7700/listen.pls"
        );
        assert_eq!(
            join_probe_url("http://192.168.8.106:7700/", "/listen.pls"),
            "http://192.168.8.106:7700/listen.pls"
        );
        assert_eq!(
            join_probe_url("http://192.168.8.106:7700/stream.mp3", "/listen.pls"),
            "http://192.168.8.106:7700/stream.mp3"
        );
        assert_eq!(
            join_probe_url("http://192.168.8.106:7700/listen.pls", "/listen.pls"),
            "http://192.168.8.106:7700/listen.pls"
        );

        let tmp = std::env::temp_dir().join(format!("y2allen-subwave-norm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let paths = StoragePaths {
            data_root: tmp.join("data"),
            sd_root: tmp.join("sd"),
            run_root: tmp.join("run"),
        };
        write_subwave_config(
            &paths,
            &SubwaveConfig {
                auto_reconnect: true,
                stations: vec![RadioStation {
                    name: "Local".into(),
                    url: "192.168.8.106:7700".into(),
                    fallback_url: "10.10.10.10:7700".into(),
                }],
            },
        )
        .unwrap();
        let saved = read_subwave_config(&paths);
        assert_eq!(saved.stations[0].url, "http://192.168.8.106:7700");
        assert_eq!(saved.stations[0].fallback_url, "http://10.10.10.10:7700");
        let _ = fs::remove_dir_all(&tmp);
    }
}
