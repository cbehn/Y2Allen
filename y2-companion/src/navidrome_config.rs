//! Navidrome configuration, schema-versioned sync state, and offline queues.

use std::fs;
#[cfg(test)]
use std::fs::OpenOptions;
#[cfg(test)]
use std::io::Write;
#[cfg(test)]
use std::os::unix::fs::OpenOptionsExt;

use crate::json::JsonValue;
use crate::probe::{read_flat_toml, upsert_flat_toml};
use crate::storage::{json_escape, write_atomic, StoragePaths};
use crate::time_gate;

pub const SYNC_STATE_VERSION: u32 = 1;

/// Supported Tier 2 compressed audio quality presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier2Quality {
    Opus192,
    Opus160,
    Opus128,
    Aac256,
}

impl Tier2Quality {
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Opus192 => "opus_192",
            Self::Opus160 => "opus_160",
            Self::Opus128 => "opus_128",
            Self::Aac256 => "aac_256",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Opus192 => "Opus 192k",
            Self::Opus160 => "Opus 160k",
            Self::Opus128 => "Opus 128k",
            Self::Aac256 => "AAC 256k",
        }
    }

    pub fn max_bitrate(self) -> u32 {
        match self {
            Self::Opus192 => 192,
            Self::Opus160 => 160,
            Self::Opus128 => 128,
            Self::Aac256 => 256,
        }
    }

    pub fn bytes_per_sec(self) -> u64 {
        (self.max_bitrate() as u64 * 1000) / 8
    }

    pub fn from_str_lossy(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase().replace([' ', '-'], "_");
        match norm.as_str() {
            "opus_192" | "opus192" | "opus_192k" | "192" => Some(Self::Opus192),
            "opus_160" | "opus160" | "opus_160k" | "160" => Some(Self::Opus160),
            "opus_128" | "opus128" | "opus_128k" | "128" => Some(Self::Opus128),
            "aac_256" | "aac256" | "aac_256k" | "aac" | "256" => Some(Self::Aac256),
            _ => None,
        }
    }
}

/// Fallback transcode codecs when server lacks configured encoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscodeCodec {
    Opus(u32),
    Aac(u32),
    Mp3(u32),
}

impl TranscodeCodec {
    pub fn from_quality(q: Tier2Quality) -> Self {
        match q {
            Tier2Quality::Opus192 => Self::Opus(192),
            Tier2Quality::Opus160 => Self::Opus(160),
            Tier2Quality::Opus128 => Self::Opus(128),
            Tier2Quality::Aac256 => Self::Aac(256),
        }
    }

    pub fn subsonic_format(self) -> &'static str {
        match self {
            Self::Opus(_) => "opus",
            Self::Aac(_) => "aac",
            Self::Mp3(_) => "mp3",
        }
    }

    pub fn bitrate(self) -> u32 {
        match self {
            Self::Opus(b) | Self::Aac(b) | Self::Mp3(b) => b,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Opus(_) => "opus",
            Self::Aac(_) => "m4a",
            Self::Mp3(_) => "mp3",
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Opus(b) => format!("Opus {b}k"),
            Self::Aac(b) => format!("AAC {b}k"),
            Self::Mp3(b) => format!("MP3 {b}k"),
        }
    }
}

/// Complete `/data/navidrome/config.toml` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavidromeConfig {
    pub url: String,
    pub fallback_url: String,
    pub username: String,
    pub password: String,
    pub last_sync: String,
    pub auto_sync_on_charge: bool,
    pub auto_downgrade_evict: bool,
    pub scrobble_enabled: bool,
    pub star_sync_enabled: bool,
    pub tier1_percent: u8,
    pub tier2_quality: Tier2Quality,
    pub cooldown_hours: u64,
    pub quiet_hours: String,
    pub podcast_cap_percent: u8,
    pub pinned_playlists: Vec<String>,
    pub pinned_albums: Vec<String>,
    pub excluded_playlists: Vec<String>,
}

impl Default for NavidromeConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            fallback_url: String::new(),
            username: String::new(),
            password: String::new(),
            last_sync: String::new(),
            auto_sync_on_charge: true,
            auto_downgrade_evict: false,
            scrobble_enabled: true,
            star_sync_enabled: true,
            tier1_percent: 50,
            tier2_quality: Tier2Quality::Opus192,
            cooldown_hours: 12,
            quiet_hours: String::new(),
            podcast_cap_percent: 10,
            pinned_playlists: Vec::new(),
            pinned_albums: Vec::new(),
            excluded_playlists: Vec::new(),
        }
    }
}

impl NavidromeConfig {
    pub fn load(paths: &StoragePaths) -> Self {
        let path = paths.navidrome_config_file();
        let flat = read_flat_toml(&path);
        let mut cfg = Self {
            url: flat.url,
            fallback_url: flat.fallback_url,
            username: flat.username,
            password: flat.password,
            last_sync: flat.last_sync,
            ..Default::default()
        };
        let Ok(raw) = fs::read_to_string(&path) else {
            return cfg;
        };
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
                continue;
            }
            let Some((key, val)) = trimmed.split_once('=') else {
                continue;
            };
            let k = key.trim();
            let v = val.trim();
            match k {
                "auto_sync_on_charge" => {
                    if let Some(b) = parse_toml_bool(v) {
                        cfg.auto_sync_on_charge = b;
                    }
                }
                "auto_downgrade_evict" => {
                    if let Some(b) = parse_toml_bool(v) {
                        cfg.auto_downgrade_evict = b;
                    }
                }
                "scrobble_enabled" => {
                    if let Some(b) = parse_toml_bool(v) {
                        cfg.scrobble_enabled = b;
                    }
                }
                "star_sync_enabled" => {
                    if let Some(b) = parse_toml_bool(v) {
                        cfg.star_sync_enabled = b;
                    }
                }
                "tier1_percent" | "tier1_pct" => {
                    if let Some(n) = parse_toml_u64(v) {
                        cfg.tier1_percent = (n as u8).clamp(20, 80);
                    }
                }
                "tier2_quality" => {
                    if let Some(q) = Tier2Quality::from_str_lossy(&parse_toml_str(v)) {
                        cfg.tier2_quality = q;
                    }
                }
                "cooldown_hours" => {
                    if let Some(n) = parse_toml_u64(v) {
                        cfg.cooldown_hours = n.clamp(1, 168);
                    }
                }
                "quiet_hours" => {
                    cfg.quiet_hours = parse_toml_str(v);
                }
                "podcast_cap_percent" => {
                    if let Some(n) = parse_toml_u64(v) {
                        cfg.podcast_cap_percent = (n as u8).min(30);
                    }
                }
                "pinned_playlists" => {
                    cfg.pinned_playlists = parse_toml_string_list(v);
                }
                "pinned_albums" => {
                    cfg.pinned_albums = parse_toml_string_list(v);
                }
                "excluded_playlists" => {
                    cfg.excluded_playlists = parse_toml_string_list(v);
                }
                _ => {}
            }
        }
        cfg
    }

    pub fn is_configured(&self) -> bool {
        !self.url.trim().is_empty() && !self.username.trim().is_empty() && !self.password.is_empty()
    }

    pub fn update_key(paths: &StoragePaths, key: &str, value: &str) -> Result<(), String> {
        let mut cfg = Self::load(paths);
        match key {
            "auto_sync_on_charge" => {
                cfg.auto_sync_on_charge = parse_bool_arg(value)?;
                upsert_flat_toml(
                    &paths.navidrome_config_file(),
                    &[("auto_sync_on_charge", bool_str(cfg.auto_sync_on_charge))],
                )
            }
            "auto_downgrade_evict" => {
                cfg.auto_downgrade_evict = parse_bool_arg(value)?;
                upsert_flat_toml(
                    &paths.navidrome_config_file(),
                    &[("auto_downgrade_evict", bool_str(cfg.auto_downgrade_evict))],
                )
            }
            "scrobble_enabled" => {
                cfg.scrobble_enabled = parse_bool_arg(value)?;
                upsert_flat_toml(
                    &paths.navidrome_config_file(),
                    &[("scrobble_enabled", bool_str(cfg.scrobble_enabled))],
                )
            }
            "star_sync_enabled" => {
                cfg.star_sync_enabled = parse_bool_arg(value)?;
                upsert_flat_toml(
                    &paths.navidrome_config_file(),
                    &[("star_sync_enabled", bool_str(cfg.star_sync_enabled))],
                )
            }
            "tier1_percent" => {
                let pct: u8 = value
                    .trim_end_matches('%')
                    .parse()
                    .map_err(|_| format!("invalid tier1_percent: {value}"))?;
                let clamped = pct.clamp(20, 80);
                let s = clamped.to_string();
                upsert_flat_toml(&paths.navidrome_config_file(), &[("tier1_percent", &s)])
            }
            "tier2_quality" => {
                let q = Tier2Quality::from_str_lossy(value)
                    .ok_or_else(|| format!("invalid tier2_quality: {value}"))?;
                upsert_flat_toml(
                    &paths.navidrome_config_file(),
                    &[("tier2_quality", q.as_key())],
                )
            }
            "cooldown_hours" => {
                let h: u64 = value
                    .parse()
                    .map_err(|_| format!("invalid cooldown_hours: {value}"))?;
                let s = h.clamp(1, 168).to_string();
                upsert_flat_toml(&paths.navidrome_config_file(), &[("cooldown_hours", &s)])
            }
            "quiet_hours" => upsert_flat_toml(
                &paths.navidrome_config_file(),
                &[("quiet_hours", value.trim())],
            ),
            other => Err(format!("unknown navidrome setting: {other}")),
        }
    }
}

fn bool_str(b: bool) -> &'static str {
    if b {
        "true"
    } else {
        "false"
    }
}

fn parse_bool_arg(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Ok(true),
        "false" | "0" | "off" | "no" => Ok(false),
        _ => Err(format!("invalid boolean value: {raw}")),
    }
}

fn parse_toml_str(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"') {
        if let Some((val, _)) = inner.split_once('"') {
            return val.to_string();
        }
    }
    if let Some(inner) = trimmed.strip_prefix('\'') {
        if let Some((val, _)) = inner.split_once('\'') {
            return val.to_string();
        }
    }
    trimmed.split('#').next().unwrap_or("").trim().to_string()
}

fn parse_toml_bool(raw: &str) -> Option<bool> {
    let clean = parse_toml_str(raw).to_ascii_lowercase();
    match clean.as_str() {
        "true" | "1" | "on" => Some(true),
        "false" | "0" | "off" => Some(false),
        _ => None,
    }
}

fn parse_toml_u64(raw: &str) -> Option<u64> {
    parse_toml_str(raw).parse::<u64>().ok()
}

fn parse_toml_string_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix('[')
        .and_then(|s| s.rsplit_once(']').map(|(a, _)| a))
    {
        return inner
            .split(',')
            .map(parse_toml_str)
            .filter(|s| !s.is_empty())
            .collect();
    }
    let single = parse_toml_str(trimmed);
    if single.is_empty() {
        Vec::new()
    } else {
        single
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect()
    }
}

/// Evaluate whether `epoch` (UTC) falls inside any configured `quiet_hours` window (`HH:MM-HH:MM,...`)
/// in the device's configured timezone (`/data/system/timezone`).
pub fn is_in_quiet_hours(quiet_hours: &str, epoch: u64, timezone: &str) -> bool {
    let windows = quiet_hours.trim();
    if windows.is_empty() || epoch == 0 {
        return false;
    }
    let posix_tz = time_gate::iana_to_posix_tz(timezone);
    let mins = local_minute_of_day(epoch, posix_tz);
    for part in windows.split(',') {
        let w = part.trim();
        let Some((start_s, end_s)) = w.split_once('-') else {
            continue;
        };
        let (Some(start), Some(end)) = (parse_hhmm(start_s), parse_hhmm(end_s)) else {
            continue;
        };
        if start <= end {
            if mins >= start && mins < end {
                return true;
            }
        } else if mins >= start || mins < end {
            return true;
        }
    }
    false
}

fn parse_hhmm(raw: &str) -> Option<u32> {
    let (h_s, m_s) = raw.trim().split_once(':')?;
    let h: u32 = h_s.parse().ok()?;
    let m: u32 = m_s.parse().ok()?;
    if h < 24 && m < 60 {
        Some(h * 60 + m)
    } else {
        None
    }
}

/// Convert UTC epoch seconds + POSIX TZ string (e.g. `PST8PDT,M3.2.0,M11.1.0`) to local minute of day `0..1440`.
pub fn local_minute_of_day(epoch: u64, posix_tz: &str) -> u32 {
    let offset_secs = posix_tz_offset_secs(epoch, posix_tz);
    let local = (epoch as i64 + offset_secs).rem_euclid(86_400);
    (local / 60) as u32
}

fn posix_tz_offset_secs(epoch: u64, posix_tz: &str) -> i64 {
    let (std_part, dst_part) = match posix_tz.split_once(',') {
        Some((s, rest)) => (s, Some(rest)),
        None => (posix_tz, None),
    };
    let std_west_secs = parse_std_offset_west(std_part).unwrap_or(0);
    // In POSIX TZ, positive offset means west of UTC (e.g. PST8 = UTC-8).
    let std_east_secs = -std_west_secs;
    let Some(dst_rules) = dst_part else {
        return std_east_secs;
    };
    let (start_rule, end_rule) = match dst_rules.split_once(',') {
        Some((a, b)) => (a, b),
        None => return std_east_secs,
    };
    let dst_east_secs = std_east_secs + 3600;
    let year = utc_year_from_epoch(epoch);
    let Some(dst_start_utc) = parse_m_rule_epoch(year, start_rule, std_east_secs) else {
        return std_east_secs;
    };
    let Some(dst_end_utc) = parse_m_rule_epoch(year, end_rule, dst_east_secs) else {
        return std_east_secs;
    };
    let e = epoch as i64;
    let in_dst = if dst_start_utc < dst_end_utc {
        e >= dst_start_utc && e < dst_end_utc
    } else {
        e >= dst_start_utc || e < dst_end_utc
    };
    if in_dst {
        dst_east_secs
    } else {
        std_east_secs
    }
}

fn parse_std_offset_west(std_part: &str) -> Option<i64> {
    let idx = std_part.find(|c: char| c.is_ascii_digit() || c == '+' || c == '-')?;
    let mut num_end = idx;
    for (off, ch) in std_part[idx..].char_indices() {
        if ch.is_ascii_digit() || ch == '+' || ch == '-' || ch == ':' {
            num_end = idx + off + ch.len_utf8();
        } else {
            break;
        }
    }
    let raw = &std_part[idx..num_end];
    let (sign, rest) = if let Some(r) = raw.strip_prefix('-') {
        (-1i64, r)
    } else if let Some(r) = raw.strip_prefix('+') {
        (1i64, r)
    } else {
        (1i64, raw)
    };
    let mut parts = rest.split(':');
    let hours: i64 = parts.next()?.parse().ok()?;
    let mins: i64 = parts.next().and_then(|m| m.parse().ok()).unwrap_or(0);
    Some(sign * (hours * 3600 + mins * 60))
}

fn parse_m_rule_epoch(year: i64, rule: &str, current_east_offset: i64) -> Option<i64> {
    let body = rule.strip_prefix('M')?;
    let (mwd, hour_s) = match body.split_once('/') {
        Some((a, b)) => (a, b),
        None => (body, "2"),
    };
    let mut segs = mwd.split('.');
    let month: u32 = segs.next()?.parse().ok()?;
    let week: u32 = segs.next()?.parse().ok()?;
    let target_wday: u32 = segs.next()?.parse().ok()?; // 0 = Sun
    let switch_hour: i64 = hour_s.split(':').next()?.parse().ok()?;

    let days_in_m = days_in_month(year, month);
    let mut chosen_day = None;
    let mut count = 0u32;
    for d in 1..=days_in_m {
        let days = days_from_civil(year, month, d);
        let wday = ((days + 4).rem_euclid(7)) as u32; // 1970-01-01 was Thursday (4)
        if wday == target_wday {
            count += 1;
            if week == 5 || count == week {
                chosen_day = Some(days);
                if count == week {
                    break;
                }
            }
        }
    }
    let day_num = chosen_day?;
    Some(day_num * 86_400 + switch_hour * 3600 - current_east_offset)
}

fn utc_year_from_epoch(epoch: u64) -> i64 {
    let z = (epoch / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = mp + if mp < 10 { 3 } else { -9 };
    y + if m <= 2 { 1 } else { 0 }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let d = d as i64;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: u32) -> u32 {
    let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Synced local track record persisted in `/data/navidrome/sync_state.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedTrackRecord {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: u64,
    pub size: u64,
    pub bit_rate: u64,
    pub suffix: String,
    pub local_path: String,
    pub local_bytes: u64,
    pub tier: String, // "tier1" | "tier2" | "gift"
    pub pinned: bool,
    pub starred: bool,
    pub play_count: u64,
    pub mbid: String,
    pub updated_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedPlaylistRecord {
    pub id: String,
    pub name: String,
    pub track_ids: Vec<String>,
    pub file_path: String,
}

/// Schema-versioned `/data/navidrome/sync_state.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncState {
    pub version: u32,
    pub tracks: Vec<SyncedTrackRecord>,
    pub playlists: Vec<SyncedPlaylistRecord>,
    pub known_remote_stars: Vec<String>,
    pub last_codec_fallback_notice: String,
}

impl Default for SyncState {
    fn default() -> Self {
        Self {
            version: SYNC_STATE_VERSION,
            tracks: Vec::new(),
            playlists: Vec::new(),
            known_remote_stars: Vec::new(),
            last_codec_fallback_notice: String::new(),
        }
    }
}

impl SyncState {
    pub fn load(paths: &StoragePaths) -> Result<Self, String> {
        let path = paths.navidrome_state_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        let root = JsonValue::parse(&raw)?;
        let version = root.get_u64("version").unwrap_or(1) as u32;
        if version > SYNC_STATE_VERSION {
            return Err(format!(
                "refusing sync_state downgrade: on-disk version {version} > {SYNC_STATE_VERSION}"
            ));
        }

        let mut tracks = Vec::new();
        if let Some(arr) = root.get_array("tracks") {
            for item in arr {
                let id = item.get_str("id").unwrap_or_default().to_string();
                if id.is_empty() {
                    continue;
                }
                tracks.push(SyncedTrackRecord {
                    id,
                    title: item.get_str("title").unwrap_or_default().to_string(),
                    artist: item.get_str("artist").unwrap_or_default().to_string(),
                    album: item.get_str("album").unwrap_or_default().to_string(),
                    duration: item.get_u64("duration").unwrap_or(0),
                    size: item.get_u64("size").unwrap_or(0),
                    bit_rate: item.get_u64("bit_rate").unwrap_or(0),
                    suffix: item.get_str("suffix").unwrap_or_default().to_string(),
                    local_path: item.get_str("local_path").unwrap_or_default().to_string(),
                    local_bytes: item.get_u64("local_bytes").unwrap_or(0),
                    tier: item.get_str("tier").unwrap_or("tier2").to_string(),
                    pinned: item.get_bool("pinned").unwrap_or(false),
                    starred: item.get_bool("starred").unwrap_or(false),
                    play_count: item.get_u64("play_count").unwrap_or(0),
                    mbid: item.get_str("mbid").unwrap_or_default().to_string(),
                    updated_epoch: item.get_u64("updated_epoch").unwrap_or(0),
                });
            }
        }

        let mut playlists = Vec::new();
        if let Some(arr) = root.get_array("playlists") {
            for item in arr {
                let id = item.get_str("id").unwrap_or_default().to_string();
                let name = item.get_str("name").unwrap_or_default().to_string();
                let track_ids = item
                    .get_array("track_ids")
                    .map(|ids| {
                        ids.iter()
                            .filter_map(JsonValue::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let file_path = item.get_str("file_path").unwrap_or_default().to_string();
                playlists.push(SyncedPlaylistRecord {
                    id,
                    name,
                    track_ids,
                    file_path,
                });
            }
        }

        let known_remote_stars = root
            .get_array("known_remote_stars")
            .map(|arr| {
                arr.iter()
                    .filter_map(JsonValue::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let last_codec_fallback_notice = root
            .get_str("last_codec_fallback_notice")
            .unwrap_or_default()
            .to_string();

        Ok(Self {
            version: SYNC_STATE_VERSION,
            tracks,
            playlists,
            known_remote_stars,
            last_codec_fallback_notice,
        })
    }

    pub fn save(&self, paths: &StoragePaths) -> Result<(), String> {
        let mut out = String::from("{\n");
        out.push_str(&format!("  \"version\": {},\n", SYNC_STATE_VERSION));
        out.push_str(&format!(
            "  \"last_codec_fallback_notice\": \"{}\",\n",
            json_escape(&self.last_codec_fallback_notice)
        ));
        out.push_str("  \"known_remote_stars\": [");
        for (idx, s) in self.known_remote_stars.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&format!("\"{}\"", json_escape(s)));
        }
        out.push_str("],\n  \"tracks\": [\n");
        for (idx, t) in self.tracks.iter().enumerate() {
            if idx > 0 {
                out.push_str(",\n");
            }
            out.push_str(&format!(
                "    {{\"id\":\"{}\",\"title\":\"{}\",\"artist\":\"{}\",\"album\":\"{}\",\"duration\":{},\"size\":{},\"bit_rate\":{},\"suffix\":\"{}\",\"local_path\":\"{}\",\"local_bytes\":{},\"tier\":\"{}\",\"pinned\":{},\"starred\":{},\"play_count\":{},\"mbid\":\"{}\",\"updated_epoch\":{}}}",
                json_escape(&t.id),
                json_escape(&t.title),
                json_escape(&t.artist),
                json_escape(&t.album),
                t.duration,
                t.size,
                t.bit_rate,
                json_escape(&t.suffix),
                json_escape(&t.local_path),
                t.local_bytes,
                json_escape(&t.tier),
                t.pinned,
                t.starred,
                t.play_count,
                json_escape(&t.mbid),
                t.updated_epoch
            ));
        }
        out.push_str("\n  ],\n  \"playlists\": [\n");
        for (idx, p) in self.playlists.iter().enumerate() {
            if idx > 0 {
                out.push_str(",\n");
            }
            let ids: Vec<String> = p
                .track_ids
                .iter()
                .map(|id| format!("\"{}\"", json_escape(id)))
                .collect();
            out.push_str(&format!(
                "    {{\"id\":\"{}\",\"name\":\"{}\",\"file_path\":\"{}\",\"track_ids\":[{}]}}",
                json_escape(&p.id),
                json_escape(&p.name),
                json_escape(&p.file_path),
                ids.join(",")
            ));
        }
        out.push_str("\n  ]\n}\n");
        write_atomic(&paths.navidrome_state_file(), out.as_bytes(), 0o600)
    }
}

/// Summary of the most recent sync attempt, persisted at `/data/navidrome/last_sync.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LastSyncSummary {
    pub timestamp: String,
    pub epoch: u64,
    pub mode: String,
    pub ok: bool,
    pub failure_state: String,
    pub message: String,
    pub added: usize,
    pub upgraded: usize,
    pub downgraded: usize,
    pub evicted: usize,
    pub deleted: usize,
    pub skipped: usize,
    pub bytes_downloaded: u64,
    pub notice: String,
}

impl LastSyncSummary {
    pub fn load(paths: &StoragePaths) -> Self {
        let Ok(raw) = fs::read_to_string(paths.navidrome_last_sync_file()) else {
            return Self::default();
        };
        let Ok(v) = JsonValue::parse(&raw) else {
            return Self::default();
        };
        Self {
            timestamp: v.get_str("timestamp").unwrap_or_default().to_string(),
            epoch: v.get_u64("epoch").unwrap_or(0),
            mode: v.get_str("mode").unwrap_or_default().to_string(),
            ok: v.get_bool("ok").unwrap_or(false),
            failure_state: v.get_str("failure_state").unwrap_or_default().to_string(),
            message: v.get_str("message").unwrap_or_default().to_string(),
            added: v.get_u64("added").unwrap_or(0) as usize,
            upgraded: v.get_u64("upgraded").unwrap_or(0) as usize,
            downgraded: v.get_u64("downgraded").unwrap_or(0) as usize,
            evicted: v.get_u64("evicted").unwrap_or(0) as usize,
            deleted: v.get_u64("deleted").unwrap_or(0) as usize,
            skipped: v.get_u64("skipped").unwrap_or(0) as usize,
            bytes_downloaded: v.get_u64("bytes_downloaded").unwrap_or(0),
            notice: v.get_str("notice").unwrap_or_default().to_string(),
        }
    }

    pub fn to_json(&self) -> String {
        format!(
            "{{\"timestamp\":\"{}\",\"epoch\":{},\"mode\":\"{}\",\"ok\":{},\"failure_state\":\"{}\",\"message\":\"{}\",\"added\":{},\"upgraded\":{},\"downgraded\":{},\"evicted\":{},\"deleted\":{},\"skipped\":{},\"bytes_downloaded\":{},\"notice\":\"{}\"}}",
            json_escape(&self.timestamp),
            self.epoch,
            json_escape(&self.mode),
            self.ok,
            json_escape(&self.failure_state),
            json_escape(&self.message),
            self.added,
            self.upgraded,
            self.downgraded,
            self.evicted,
            self.deleted,
            self.skipped,
            self.bytes_downloaded,
            json_escape(&self.notice)
        )
    }

    pub fn save(&self, paths: &StoragePaths) -> Result<(), String> {
        let mut s = self.to_json();
        s.push('\n');
        write_atomic(&paths.navidrome_last_sync_file(), s.as_bytes(), 0o600)
    }
}

/// Live progress persisted at `/run/y2/navidrome-sync.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveSyncProgress {
    pub state: String,
    pub phase: String,
    pub current: usize,
    pub total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current_track: String,
    pub message: String,
}

impl LiveSyncProgress {
    pub fn load(paths: &StoragePaths) -> Self {
        let Ok(raw) = fs::read_to_string(paths.navidrome_progress_file()) else {
            return Self {
                state: "idle".to_string(),
                ..Default::default()
            };
        };
        let Ok(v) = JsonValue::parse(&raw) else {
            return Self {
                state: "idle".to_string(),
                ..Default::default()
            };
        };
        Self {
            state: v.get_str("state").unwrap_or("idle").to_string(),
            phase: v.get_str("phase").unwrap_or_default().to_string(),
            current: v.get_u64("current").unwrap_or(0) as usize,
            total: v.get_u64("total").unwrap_or(0) as usize,
            bytes_done: v.get_u64("bytes_done").unwrap_or(0),
            bytes_total: v.get_u64("bytes_total").unwrap_or(0),
            current_track: v.get_str("current_track").unwrap_or_default().to_string(),
            message: v.get_str("message").unwrap_or_default().to_string(),
        }
    }

    pub fn to_json(&self) -> String {
        format!(
            "{{\"state\":\"{}\",\"phase\":\"{}\",\"current\":{},\"total\":{},\"bytes_done\":{},\"bytes_total\":{},\"current_track\":\"{}\",\"message\":\"{}\"}}",
            json_escape(&self.state),
            json_escape(&self.phase),
            self.current,
            self.total,
            self.bytes_done,
            self.bytes_total,
            json_escape(&self.current_track),
            json_escape(&self.message)
        )
    }

    pub fn write(&self, paths: &StoragePaths) {
        if fs::create_dir_all(&paths.run_root).is_ok() {
            let mut s = self.to_json();
            s.push('\n');
            let _ = write_atomic(&paths.navidrome_progress_file(), s.as_bytes(), 0o644);
        }
    }
}

/// Offline play record in `/data/navidrome/scrobbles.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedScrobble {
    pub track_id: String,
    pub path: String,
    pub artist: String,
    pub album: String,
    pub title: String,
    pub duration: u64,
    pub mbid: String,
    pub played_epoch_ms: u64,
}

impl QueuedScrobble {
    pub fn to_json_line(&self) -> String {
        format!(
            "{{\"track_id\":\"{}\",\"path\":\"{}\",\"artist\":\"{}\",\"album\":\"{}\",\"title\":\"{}\",\"duration\":{},\"mbid\":\"{}\",\"played_epoch_ms\":{}}}",
            json_escape(&self.track_id),
            json_escape(&self.path),
            json_escape(&self.artist),
            json_escape(&self.album),
            json_escape(&self.title),
            self.duration,
            json_escape(&self.mbid),
            self.played_epoch_ms
        )
    }
}

pub fn load_scrobble_queue(paths: &StoragePaths) -> Vec<QueuedScrobble> {
    let Ok(raw) = fs::read_to_string(paths.navidrome_scrobble_queue_file()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = JsonValue::parse(trimmed) else {
            continue;
        };
        out.push(QueuedScrobble {
            track_id: v.get_str("track_id").unwrap_or_default().to_string(),
            path: v.get_str("path").unwrap_or_default().to_string(),
            artist: v.get_str("artist").unwrap_or_default().to_string(),
            album: v.get_str("album").unwrap_or_default().to_string(),
            title: v.get_str("title").unwrap_or_default().to_string(),
            duration: v.get_u64("duration").unwrap_or(0),
            mbid: v.get_str("mbid").unwrap_or_default().to_string(),
            played_epoch_ms: v.get_u64("played_epoch_ms").unwrap_or(0),
        });
    }
    out
}

pub fn save_scrobble_queue(paths: &StoragePaths, items: &[QueuedScrobble]) -> Result<(), String> {
    let mut content = String::new();
    for item in items {
        content.push_str(&item.to_json_line());
        content.push('\n');
    }
    write_atomic(
        &paths.navidrome_scrobble_queue_file(),
        content.as_bytes(),
        0o600,
    )
}

#[cfg(test)]
pub fn append_scrobble_queue(paths: &StoragePaths, item: &QueuedScrobble) -> Result<(), String> {
    let path = paths.navidrome_scrobble_queue_file();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    writeln!(file, "{}", item.to_json_line())
        .map_err(|e| format!("failed to append {}: {e}", path.display()))
}

/// Offline star/unstar mutation in `/data/navidrome/star_queue.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedStar {
    pub track_id: String,
    pub path: String,
    pub artist: String,
    pub album: String,
    pub title: String,
    pub duration: u64,
    pub mbid: String,
    pub starred: bool,
    pub queued_epoch: u64,
}

pub fn load_star_queue(paths: &StoragePaths) -> Vec<QueuedStar> {
    let Ok(raw) = fs::read_to_string(paths.navidrome_star_queue_file()) else {
        return Vec::new();
    };
    let Ok(JsonValue::Array(arr)) = JsonValue::parse(&raw) else {
        return Vec::new();
    };
    arr.into_iter()
        .map(|v| QueuedStar {
            track_id: v.get_str("track_id").unwrap_or_default().to_string(),
            path: v.get_str("path").unwrap_or_default().to_string(),
            artist: v.get_str("artist").unwrap_or_default().to_string(),
            album: v.get_str("album").unwrap_or_default().to_string(),
            title: v.get_str("title").unwrap_or_default().to_string(),
            duration: v.get_u64("duration").unwrap_or(0),
            mbid: v.get_str("mbid").unwrap_or_default().to_string(),
            starred: v.get_bool("starred").unwrap_or(true),
            queued_epoch: v.get_u64("queued_epoch").unwrap_or(0),
        })
        .collect()
}

pub fn save_star_queue(paths: &StoragePaths, items: &[QueuedStar]) -> Result<(), String> {
    let mut out = String::from("[\n");
    for (idx, q) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(",\n");
        }
        out.push_str(&format!(
            "  {{\"track_id\":\"{}\",\"path\":\"{}\",\"artist\":\"{}\",\"album\":\"{}\",\"title\":\"{}\",\"duration\":{},\"mbid\":\"{}\",\"starred\":{},\"queued_epoch\":{}}}",
            json_escape(&q.track_id),
            json_escape(&q.path),
            json_escape(&q.artist),
            json_escape(&q.album),
            json_escape(&q.title),
            q.duration,
            json_escape(&q.mbid),
            q.starred,
            q.queued_epoch
        ));
    }
    out.push_str("\n]\n");
    write_atomic(&paths.navidrome_star_queue_file(), out.as_bytes(), 0o600)
}

/// Pending scrobble/star on an unlinked Day-1 gift track waiting for Navidrome Package B import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingGiftEvent {
    pub kind: String, // "scrobble" | "star"
    pub starred: bool,
    pub path: String,
    pub artist: String,
    pub album: String,
    pub title: String,
    pub duration: u64,
    pub mbid: String,
    pub epoch_ms: u64,
}

pub fn load_pending_gift_events(paths: &StoragePaths) -> Vec<PendingGiftEvent> {
    let Ok(raw) = fs::read_to_string(paths.navidrome_pending_gift_file()) else {
        return Vec::new();
    };
    let Ok(JsonValue::Array(arr)) = JsonValue::parse(&raw) else {
        return Vec::new();
    };
    arr.into_iter()
        .map(|v| PendingGiftEvent {
            kind: v.get_str("kind").unwrap_or("scrobble").to_string(),
            starred: v.get_bool("starred").unwrap_or(true),
            path: v.get_str("path").unwrap_or_default().to_string(),
            artist: v.get_str("artist").unwrap_or_default().to_string(),
            album: v.get_str("album").unwrap_or_default().to_string(),
            title: v.get_str("title").unwrap_or_default().to_string(),
            duration: v.get_u64("duration").unwrap_or(0),
            mbid: v.get_str("mbid").unwrap_or_default().to_string(),
            epoch_ms: v.get_u64("epoch_ms").unwrap_or(0),
        })
        .collect()
}

pub fn save_pending_gift_events(
    paths: &StoragePaths,
    items: &[PendingGiftEvent],
) -> Result<(), String> {
    let mut out = String::from("[\n");
    for (idx, q) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(",\n");
        }
        out.push_str(&format!(
            "  {{\"kind\":\"{}\",\"starred\":{},\"path\":\"{}\",\"artist\":\"{}\",\"album\":\"{}\",\"title\":\"{}\",\"duration\":{},\"mbid\":\"{}\",\"epoch_ms\":{}}}",
            json_escape(&q.kind),
            q.starred,
            json_escape(&q.path),
            json_escape(&q.artist),
            json_escape(&q.album),
            json_escape(&q.title),
            q.duration,
            json_escape(&q.mbid),
            q.epoch_ms
        ));
    }
    out.push_str("\n]\n");
    write_atomic(&paths.navidrome_pending_gift_file(), out.as_bytes(), 0o600)
}

pub fn ensure_default_config_if_missing(paths: &StoragePaths) -> Result<(), String> {
    let path = paths.navidrome_config_file();
    if path.exists() {
        return Ok(());
    }
    let content = "\
url = \"\"
fallback_url = \"\"
username = \"\"
password = \"\"
auto_sync_on_charge = true
auto_downgrade_evict = false
scrobble_enabled = true
star_sync_enabled = true
tier1_percent = 50
tier2_quality = \"opus_192\"
cooldown_hours = 12
quiet_hours = \"\"
podcast_cap_percent = 10

[advanced]
pinned_playlists = []
pinned_albums = []
excluded_playlists = []
";
    write_atomic(&path, content.as_bytes(), 0o600)
}

pub fn format_bytes_human(bytes: u64) -> String {
    const GIB: f64 = (1024 * 1024 * 1024) as f64;
    const MIB: f64 = (1024 * 1024) as f64;
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / GIB)
    } else if bytes >= 1024 * 1024 {
        format!("{:.0} MB", bytes as f64 / MIB)
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub fn is_valid_path_segment(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".."
}

pub fn sanitize_filename_component(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => out.push('_'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    let trimmed = out.trim().trim_matches('.');
    if !is_valid_path_segment(trimmed) {
        fallback.to_string()
    } else {
        trimmed.chars().take(96).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root = std::env::temp_dir().join(format!(
            "y2allen-navcfg-test-{suffix}-{}",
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
    fn config_roundtrip_preserves_unknown_and_updates_settings() {
        let paths = temp_paths("cfg");
        write_atomic(
            &paths.navidrome_config_file(),
            b"url = \"https://navidrome.homeport.fyi\"\nusername = \"allen\"\npassword = \"secret\"\npinned_playlists = [\"Lossless Mix\", \"Favorites\"]\n",
            0o600,
        )
        .unwrap();

        NavidromeConfig::update_key(&paths, "tier1_percent", "70").unwrap();
        NavidromeConfig::update_key(&paths, "tier2_quality", "opus_128").unwrap();
        NavidromeConfig::update_key(&paths, "auto_downgrade_evict", "true").unwrap();

        let cfg = NavidromeConfig::load(&paths);
        assert!(cfg.is_configured());
        assert_eq!(cfg.tier1_percent, 70);
        assert_eq!(cfg.tier2_quality, Tier2Quality::Opus128);
        assert!(cfg.auto_downgrade_evict);
        assert_eq!(
            cfg.pinned_playlists,
            vec!["Lossless Mix".to_string(), "Favorites".to_string()]
        );
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn sync_state_roundtrip_and_downgrade_refusal() {
        let paths = temp_paths("state");
        let st = SyncState {
            version: 1,
            tracks: vec![SyncedTrackRecord {
                id: "tr-1".into(),
                title: "Song \"A\"".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                duration: 210,
                size: 30_000_000,
                bit_rate: 900,
                suffix: "flac".into(),
                local_path: "/media/sd/Music/Artist/Album/01 Song A.flac".into(),
                local_bytes: 30_000_000,
                tier: "tier1".into(),
                pinned: true,
                starred: true,
                play_count: 5,
                mbid: "mb-1".into(),
                updated_epoch: 1_796_500_000,
            }],
            playlists: vec![SyncedPlaylistRecord {
                id: "pl-1".into(),
                name: "Road Trip".into(),
                track_ids: vec!["tr-1".into()],
                file_path: "/media/sd/Music/Playlists/Road Trip.m3u8".into(),
            }],
            known_remote_stars: vec!["tr-1".into()],
            last_codec_fallback_notice: String::new(),
        };
        st.save(&paths).unwrap();
        let loaded = SyncState::load(&paths).unwrap();
        assert_eq!(loaded, st);

        write_atomic(&paths.navidrome_state_file(), b"{\"version\":999}\n", 0o600).unwrap();
        assert!(SyncState::load(&paths).is_err());
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn quiet_hours_respects_timezone_and_dst() {
        // 2026-12-15T10:30:00Z = 02:30 PST (UTC-8 in America/Los_Angeles)
        let epoch_0230_pst = 1_797_330_600u64;
        assert!(is_in_quiet_hours(
            "00:45-01:15,02:00-03:00",
            epoch_0230_pst,
            "America/Los_Angeles"
        ));
        assert!(!is_in_quiet_hours(
            "03:15-04:00",
            epoch_0230_pst,
            "America/Los_Angeles"
        ));
        // Overnight wrap window 23:00-02:45
        assert!(is_in_quiet_hours(
            "23:00-02:45",
            epoch_0230_pst,
            "America/Los_Angeles"
        ));
    }
}
