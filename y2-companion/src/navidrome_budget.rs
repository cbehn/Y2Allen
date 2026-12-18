//! `/media/sd` storage budget math, gift deduplication, priority ladder, and pre-flight planner.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::json::JsonValue;
use crate::navidrome_client::{RemotePlaylist, RemoteTrack};
use crate::navidrome_config::{
    sanitize_filename_component, NavidromeConfig, SyncState, SyncedTrackRecord, Tier2Quality,
    TranscodeCodec,
};
use crate::storage::StoragePaths;

pub const MIN_BUFFER_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB hard floor

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageBudget {
    pub sd_mounted: bool,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub gift_bytes: u64,
    pub buffer_bytes: u64,
    pub podcasts_bytes: u64,
    pub podcast_cap_bytes: u64,
    pub podcast_borrowed_bytes: u64,
    pub other_bytes: u64,
    pub music_pool_bytes: u64,
    pub tier1_target_bytes: u64,
    pub tier1_hwm_bytes: u64,
    pub tier2_target_bytes: u64,
    pub current_music_bytes: u64,
    pub current_tier1_bytes: u64,
    pub current_tier2_bytes: u64,
    pub tier2_est_hours: u64,
}

impl StorageBudget {
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        total_bytes: u64,
        free_bytes: u64,
        gift_bytes: u64,
        podcasts_bytes: u64,
        current_music_bytes: u64,
        staging_bytes: u64,
        current_tier1_bytes: u64,
        current_tier2_bytes: u64,
        cfg: &NavidromeConfig,
        sd_mounted: bool,
    ) -> Self {
        let used_bytes = total_bytes.saturating_sub(free_bytes);
        let known = current_music_bytes
            .saturating_add(gift_bytes)
            .saturating_add(podcasts_bytes)
            .saturating_add(staging_bytes);
        let other_bytes = used_bytes.saturating_sub(known);

        let buffer_bytes = (total_bytes / 10).max(MIN_BUFFER_BYTES).min(total_bytes);
        let podcast_cap_bytes = (total_bytes * cfg.podcast_cap_percent as u64) / 100;
        let podcast_borrowed_bytes = podcast_cap_bytes.saturating_sub(podcasts_bytes);

        let music_pool_bytes = total_bytes
            .saturating_sub(gift_bytes)
            .saturating_sub(buffer_bytes)
            .saturating_sub(podcasts_bytes)
            .saturating_sub(other_bytes);

        let tier1_pct = cfg.tier1_percent.clamp(20, 80) as u64;
        let tier1_target_bytes = (music_pool_bytes * tier1_pct) / 100;
        let tier1_hwm_bytes = tier1_target_bytes.saturating_add((music_pool_bytes * 5) / 100);
        let tier2_target_bytes = music_pool_bytes.saturating_sub(tier1_target_bytes);
        let tier2_est_hours = estimate_listening_hours(tier2_target_bytes, cfg.tier2_quality);

        Self {
            sd_mounted,
            total_bytes,
            free_bytes,
            gift_bytes,
            buffer_bytes,
            podcasts_bytes,
            podcast_cap_bytes,
            podcast_borrowed_bytes,
            other_bytes,
            music_pool_bytes,
            tier1_target_bytes,
            tier1_hwm_bytes,
            tier2_target_bytes,
            current_music_bytes,
            current_tier1_bytes,
            current_tier2_bytes,
            tier2_est_hours,
        }
    }
}

/// Estimate Tier 2 listening hours from target byte budget and codec bitrate.
pub fn estimate_listening_hours(tier2_bytes: u64, quality: Tier2Quality) -> u64 {
    let bytes_per_hour = quality.bytes_per_sec() * 3600;
    if bytes_per_hour == 0 {
        return 0;
    }
    tier2_bytes / bytes_per_hour
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GiftEntry {
    pub mbid: String,
    pub norm_artist: String,
    pub norm_album: String,
    pub norm_title: String,
    pub duration: u64,
    pub path: String,
}

/// Normalize metadata strings for Gift ↔ Navidrome deduplication.
pub fn normalize_meta(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = true;
    for ch in raw.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
}

pub fn load_gift_index(paths: &StoragePaths) -> Vec<GiftEntry> {
    let mut entries = Vec::new();
    let idx_file = paths.gift_index_file();
    if let Ok(raw) = fs::read_to_string(&idx_file) {
        if let Ok(JsonValue::Array(arr)) = JsonValue::parse(&raw) {
            for item in arr {
                entries.push(GiftEntry {
                    mbid: item.get_str("mbid").unwrap_or_default().to_string(),
                    norm_artist: normalize_meta(item.get_str("artist").unwrap_or_default()),
                    norm_album: normalize_meta(item.get_str("album").unwrap_or_default()),
                    norm_title: normalize_meta(item.get_str("title").unwrap_or_default()),
                    duration: item.get_u64("duration").unwrap_or(0),
                    path: item.get_str("path").unwrap_or_default().to_string(),
                });
            }
        }
    }
    for dir in [paths.sd_gift_dir(), paths.sd_gift_vault_dir()] {
        scan_gift_dir(&dir, &dir, &mut entries);
    }
    entries
}

fn scan_gift_dir(base: &Path, dir: &Path, out: &mut Vec<GiftEntry>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_gift_dir(base, &path, out);
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(
            ext.as_str(),
            "flac" | "mp3" | "opus" | "ogg" | "m4a" | "aac" | "wav" | "alac"
        ) {
            continue;
        }
        let rel = path.strip_prefix(base).unwrap_or(&path);
        let comps: Vec<String> = rel
            .components()
            .filter_map(|c| c.as_os_str().to_str().map(ToString::to_string))
            .collect();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let clean_title = strip_leading_track_num(stem);
        let (artist, album) = match comps.len() {
            n if n >= 3 => (comps[n - 3].as_str(), comps[n - 2].as_str()),
            2 => ("", comps[0].as_str()),
            _ => ("", ""),
        };
        out.push(GiftEntry {
            mbid: String::new(),
            norm_artist: normalize_meta(artist),
            norm_album: normalize_meta(album),
            norm_title: normalize_meta(clean_title),
            duration: 0,
            path: path.display().to_string(),
        });
    }
}

fn strip_leading_track_num(stem: &str) -> &str {
    let trimmed = stem.trim();
    let digits_end = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    if digits_end > 0 && digits_end <= 3 {
        let rest = trimmed[digits_end..].trim_start_matches([' ', '-', '.', '_']);
        if !rest.is_empty() {
            return rest;
        }
    }
    trimmed
}

/// Check if a track matches a Protected Gift entry by MBID or normalized `artist + album + title` (`duration ±2s`).
pub fn matches_gift_entry(
    mbid: &str,
    artist: &str,
    album: &str,
    title: &str,
    duration: u64,
    gift_entries: &[GiftEntry],
) -> Option<String> {
    let na = normalize_meta(artist);
    let nalb = normalize_meta(album);
    let nt = normalize_meta(title);
    for g in gift_entries {
        if !mbid.is_empty() && !g.mbid.is_empty() && mbid.eq_ignore_ascii_case(&g.mbid) {
            return Some(g.path.clone());
        }
        if !nt.is_empty() && nt == g.norm_title {
            let artist_ok = g.norm_artist.is_empty() || g.norm_artist == na;
            let album_ok = g.norm_album.is_empty() || g.norm_album == nalb;
            let dur_ok = g.duration == 0 || duration == 0 || g.duration.abs_diff(duration) <= 2;
            if artist_ok && album_ok && dur_ok {
                return Some(g.path.clone());
            }
        }
    }
    None
}

/// Load local Y2Reborn play counts keyed by track file path (`songs` map in `play-stats.json`)
/// or normalized `artist|album|title` fallback.
pub fn load_local_play_stats(paths: &StoragePaths) -> BTreeMap<String, u64> {
    let mut map = BTreeMap::new();
    let Ok(raw) = fs::read_to_string(paths.reborn_play_stats_file()) else {
        return map;
    };
    let Ok(JsonValue::Object(root)) = JsonValue::parse(&raw) else {
        return map;
    };
    if let Some(songs_obj) = root.get("songs").and_then(JsonValue::as_object) {
        for (path, stat) in songs_obj {
            let count = stat.get_u64("plays").unwrap_or(0);
            if count > 0 && !path.is_empty() {
                *map.entry(path.clone()).or_insert(0) += count;
            }
        }
    }
    if let Some(JsonValue::Array(entries)) = root.get("tracks") {
        for item in entries {
            let count = item.get_u64("plays").unwrap_or(0);
            if count == 0 {
                continue;
            }
            let key = format!(
                "{}|{}|{}",
                normalize_meta(item.get_str("artist").unwrap_or_default()),
                normalize_meta(item.get_str("album").unwrap_or_default()),
                normalize_meta(item.get_str("title").unwrap_or_default()),
            );
            *map.entry(key).or_insert(0) += count;
        }
    }
    map
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    Normal,
    AllowOnce,
    EnableAuto,
    ForceAggressive,
    AutoWallCharge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanFailureState {
    None,
    ConfirmNeeded,
    QuotaFull,
    PinnedOverflow,
    StorageOverflow,
    StorageLow,
}

impl PlanFailureState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ConfirmNeeded => "confirm_needed",
            Self::QuotaFull => "quota_full",
            Self::PinnedOverflow => "pinned_overflow",
            Self::StorageOverflow => "storage_overflow",
            Self::StorageLow => "storage_low",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedOpKind {
    DownloadTier1,
    DownloadTier2,
    UpgradeToTier1,
    DowngradeToTier2,
    RefreshMetadata,
    Evict,
    DeleteRemoved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedOp {
    pub kind: PlannedOpKind,
    pub track_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track_num: u32,
    pub disc_num: u32,
    pub duration: u64,
    pub mbid: String,
    pub expected_bytes: u64,
    pub target_path: String,
    pub old_path: String,
    pub pinned: bool,
    pub starred: bool,
    pub play_count: u64,
    pub suffix: String,
}

#[derive(Debug, Clone)]
pub struct SyncPlan {
    pub failure_state: PlanFailureState,
    pub message: String,
    pub overflow_bytes: u64,
    pub forced_can_fit: bool,
    pub add_count: usize,
    pub upgrade_count: usize,
    pub downgrade_count: usize,
    pub evict_count: usize,
    pub delete_count: usize,
    pub gift_dedup_count: usize,
    pub active_protected_count: usize,
    pub bytes_to_download: u64,
    pub bytes_to_free: u64,
    pub ops: Vec<PlannedOp>,
    pub kept_records: Vec<SyncedTrackRecord>,
}

pub fn estimate_tier2_bytes(track: &RemoteTrack, codec: TranscodeCodec) -> u64 {
    let bps = (codec.bitrate() as u64 * 1000) / 8;
    let est = track.duration.max(30).saturating_mul(bps);
    if track.size > 0 {
        est.min(track.size)
    } else {
        est
    }
}

pub fn estimate_tier1_bytes(track: &RemoteTrack) -> u64 {
    if track.size > 0 {
        track.size
    } else {
        // Fallback ~900 kbps FLAC estimate if server omits byte size.
        track.duration.max(30).saturating_mul(112_500)
    }
}

pub fn target_track_path(sd_music_dir: &Path, track: &RemoteTrack, ext: &str) -> String {
    let artist = sanitize_filename_component(&track.artist, "Unknown Artist");
    let album = sanitize_filename_component(&track.album, "Unknown Album");
    let title = sanitize_filename_component(&track.title, &track.id);
    let prefix = if track.disc_number > 1 {
        format!("{}-{:02} ", track.disc_number, track.track)
    } else if track.track > 0 {
        format!("{:02} ", track.track)
    } else {
        String::new()
    };
    let clean_ext = ext.trim_start_matches('.');
    sd_music_dir
        .join(artist)
        .join(album)
        .join(format!("{prefix}{title}.{clean_ext}"))
        .display()
        .to_string()
}

/// Compute the deterministic two-tier sync plan without mutating any files.
#[allow(clippy::too_many_arguments)]
pub fn compute_plan(
    paths: &StoragePaths,
    cfg: &NavidromeConfig,
    budget: &StorageBudget,
    state: &SyncState,
    catalog: &[RemoteTrack],
    playlists: &[RemotePlaylist],
    starred_songs: &BTreeSet<String>,
    starred_albums: &BTreeSet<String>,
    gift_entries: &[GiftEntry],
    local_plays: &BTreeMap<String, u64>,
    active_playback_path: Option<&str>,
    tier2_codec: TranscodeCodec,
    mode: SyncMode,
) -> SyncPlan {
    let sd_music_dir = paths.sd_music_dir();
    if budget.sd_mounted && budget.free_bytes < MIN_BUFFER_BYTES {
        return SyncPlan {
            failure_state: PlanFailureState::StorageLow,
            message: format!(
                "Sync paused — free space below {} floor",
                crate::navidrome_config::format_bytes_human(MIN_BUFFER_BYTES)
            ),
            overflow_bytes: MIN_BUFFER_BYTES.saturating_sub(budget.free_bytes),
            forced_can_fit: false,
            add_count: 0,
            upgrade_count: 0,
            downgrade_count: 0,
            evict_count: 0,
            delete_count: 0,
            gift_dedup_count: 0,
            active_protected_count: 0,
            bytes_to_download: 0,
            bytes_to_free: 0,
            ops: Vec::new(),
            kept_records: state.tracks.clone(),
        };
    }

    let pinned_playlist_names: BTreeSet<String> = cfg
        .pinned_playlists
        .iter()
        .map(|s| normalize_meta(s))
        .collect();
    let pinned_album_names: BTreeSet<String> = cfg
        .pinned_albums
        .iter()
        .map(|s| normalize_meta(s))
        .collect();
    let excluded_playlist_names: BTreeSet<String> = cfg
        .excluded_playlists
        .iter()
        .map(|s| normalize_meta(s))
        .collect();

    let mut pinned_track_ids = BTreeSet::new();
    let mut playlist_track_ids = BTreeSet::new();
    for pl in playlists {
        let norm_name = normalize_meta(&pl.name);
        if excluded_playlist_names.contains(&norm_name) {
            continue;
        }
        let is_pinned = pinned_playlist_names.contains(&norm_name);
        for tid in &pl.track_ids {
            playlist_track_ids.insert(tid.clone());
            if is_pinned {
                pinned_track_ids.insert(tid.clone());
            }
        }
    }

    let existing_by_id: BTreeMap<&str, &SyncedTrackRecord> =
        state.tracks.iter().map(|r| (r.id.as_str(), r)).collect();
    let remote_by_id: BTreeMap<&str, &RemoteTrack> =
        catalog.iter().map(|t| (t.id.as_str(), t)).collect();

    let mut ops = Vec::new();
    let mut kept_records = Vec::new();
    let mut active_protected_count = 0usize;
    let mut protected_local_bytes = 0u64;
    let mut protected_tier1_bytes = 0u64;
    let mut protected_ids = BTreeSet::new();

    // 1. Server-side deletions (strictly inside /media/sd/Music/, never touching Gift or active playback).
    let mut delete_count = 0usize;
    let mut bytes_to_free = 0u64;
    for rec in &state.tracks {
        if rec.tier == "gift" {
            continue;
        }
        if !remote_by_id.contains_key(rec.id.as_str()) {
            if active_playback_path.is_some_and(|p| p == rec.local_path) {
                active_protected_count += 1;
                protected_ids.insert(rec.id.clone());
                protected_local_bytes += rec.local_bytes;
                if rec.tier == "tier1" {
                    protected_tier1_bytes += rec.local_bytes;
                }
                kept_records.push(rec.clone());
                continue;
            }
            if Path::new(&rec.local_path).starts_with(&sd_music_dir) {
                delete_count += 1;
                bytes_to_free = bytes_to_free.saturating_add(rec.local_bytes);
                ops.push(PlannedOp {
                    kind: PlannedOpKind::DeleteRemoved,
                    track_id: rec.id.clone(),
                    title: rec.title.clone(),
                    artist: rec.artist.clone(),
                    album: rec.album.clone(),
                    track_num: 0,
                    disc_num: 1,
                    duration: rec.duration,
                    mbid: rec.mbid.clone(),
                    expected_bytes: 0,
                    target_path: String::new(),
                    old_path: rec.local_path.clone(),
                    pinned: rec.pinned,
                    starred: rec.starred,
                    play_count: rec.play_count,
                    suffix: rec.suffix.clone(),
                });
            }
        }
    }

    // 2. Partition remote catalog into Gift-deduplicated vs syncable candidates with priority scores.
    struct Candidate<'a> {
        track: &'a RemoteTrack,
        pinned: bool,
        starred: bool,
        in_playlist: bool,
        combined_plays: u64,
        tier1_bytes: u64,
        tier2_bytes: u64,
        was_tier1: bool,
        was_tier2: bool,
        existing: Option<&'a SyncedTrackRecord>,
    }

    let mut gift_dedup_count = 0usize;
    let mut candidates: Vec<Candidate<'_>> = Vec::new();
    for tr in catalog {
        if matches_gift_entry(
            &tr.mbid,
            &tr.artist,
            &tr.album,
            &tr.title,
            tr.duration,
            gift_entries,
        )
        .is_some()
        {
            gift_dedup_count += 1;
            continue;
        }
        let existing = existing_by_id.get(tr.id.as_str()).copied();
        if let Some(rec) = existing {
            if active_playback_path.is_some_and(|p| p == rec.local_path) {
                active_protected_count += 1;
                protected_ids.insert(tr.id.clone());
                protected_local_bytes += rec.local_bytes;
                if rec.tier == "tier1" {
                    protected_tier1_bytes += rec.local_bytes;
                }
                kept_records.push(rec.clone());
                continue;
            }
        }

        let pinned = pinned_track_ids.contains(&tr.id)
            || pinned_album_names.contains(&normalize_meta(&tr.album));
        let starred =
            tr.starred || starred_songs.contains(&tr.id) || starred_albums.contains(&tr.album_id);
        let in_playlist = playlist_track_ids.contains(&tr.id);
        let local_key = format!(
            "{}|{}|{}",
            normalize_meta(&tr.artist),
            normalize_meta(&tr.album),
            normalize_meta(&tr.title)
        );
        let path_plays = existing
            .and_then(|r| local_plays.get(&r.local_path).copied())
            .unwrap_or(0);
        let meta_plays = local_plays.get(&local_key).copied().unwrap_or(0);
        let combined_plays = tr
            .play_count
            .saturating_add(path_plays)
            .saturating_add(meta_plays);

        let was_tier1 =
            existing.is_some_and(|r| r.tier == "tier1" && Path::new(&r.local_path).exists());
        let was_tier2 =
            existing.is_some_and(|r| r.tier == "tier2" && Path::new(&r.local_path).exists());

        candidates.push(Candidate {
            track: tr,
            pinned,
            starred,
            in_playlist,
            combined_plays,
            tier1_bytes: estimate_tier1_bytes(tr),
            tier2_bytes: estimate_tier2_bytes(tr, tier2_codec),
            was_tier1,
            was_tier2,
            existing,
        });
    }

    // Sort candidates in strict Tier 1 -> Tier 2 priority ladder order:
    // (1) Pinned, (2) Starred, (3) Play count + recency, (4) Other playlists, (5) Recently added, (6) Remaining.
    candidates.sort_by(|a, b| {
        let rank_a = priority_rank(
            a.pinned,
            a.starred,
            a.combined_plays,
            a.in_playlist,
            a.track.album_order,
        );
        let rank_b = priority_rank(
            b.pinned,
            b.starred,
            b.combined_plays,
            b.in_playlist,
            b.track.album_order,
        );
        rank_a
            .cmp(&rank_b)
            .then_with(|| a.track.id.cmp(&b.track.id))
    });

    // 3. Check pinned lossless overflow (Failure State 2) unless ForcedAggressive.
    let pinned_lossless_bytes: u64 = candidates
        .iter()
        .filter(|c| c.pinned)
        .map(|c| c.tier1_bytes)
        .sum();
    let pinned_compressed_bytes: u64 = candidates
        .iter()
        .filter(|c| c.pinned)
        .map(|c| c.tier2_bytes)
        .sum();

    if mode != SyncMode::ForceAggressive
        && pinned_lossless_bytes.saturating_add(protected_tier1_bytes) > budget.tier1_target_bytes
    {
        let overflow = pinned_lossless_bytes
            .saturating_add(protected_tier1_bytes)
            .saturating_sub(budget.tier1_target_bytes);
        let forced_can_fit = pinned_compressed_bytes.saturating_add(protected_local_bytes)
            <= budget.music_pool_bytes;
        return SyncPlan {
            failure_state: PlanFailureState::PinnedOverflow,
            message: format!(
                "Can't fit: Pinned playlists exceed lossless limit by {}",
                crate::navidrome_config::format_bytes_human(overflow)
            ),
            overflow_bytes: overflow,
            forced_can_fit,
            add_count: 0,
            upgrade_count: 0,
            downgrade_count: 0,
            evict_count: 0,
            delete_count,
            gift_dedup_count,
            active_protected_count,
            bytes_to_download: 0,
            bytes_to_free,
            ops: Vec::new(),
            kept_records: state.tracks.clone(),
        };
    }

    if mode == SyncMode::ForceAggressive
        && pinned_compressed_bytes.saturating_add(protected_local_bytes) > budget.music_pool_bytes
    {
        let overflow = pinned_compressed_bytes
            .saturating_add(protected_local_bytes)
            .saturating_sub(budget.music_pool_bytes);
        return SyncPlan {
            failure_state: PlanFailureState::StorageOverflow,
            message: format!(
                "Exceeds card capacity by {}",
                crate::navidrome_config::format_bytes_human(overflow)
            ),
            overflow_bytes: overflow,
            forced_can_fit: false,
            add_count: 0,
            upgrade_count: 0,
            downgrade_count: 0,
            evict_count: 0,
            delete_count,
            gift_dedup_count,
            active_protected_count,
            bytes_to_download: 0,
            bytes_to_free,
            ops: Vec::new(),
            kept_records: state.tracks.clone(),
        };
    }

    // 4. Assign desired tier (`Tier1`, `Tier2`, or `None`) honoring +5% HWM anti-thrashing.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AssignedTier {
        Tier1,
        Tier2,
        Evict,
    }

    let mut assigned = vec![AssignedTier::Evict; candidates.len()];
    let mut tier1_used = protected_tier1_bytes;

    // First pass: pinned tracks in Tier 1 (or Tier 2 in ForceAggressive if Tier 1 is full).
    for (idx, c) in candidates.iter().enumerate() {
        if !c.pinned {
            continue;
        }
        if tier1_used.saturating_add(c.tier1_bytes) <= budget.tier1_target_bytes {
            assigned[idx] = AssignedTier::Tier1;
            tier1_used = tier1_used.saturating_add(c.tier1_bytes);
        } else if mode == SyncMode::ForceAggressive {
            assigned[idx] = AssignedTier::Tier2;
        }
    }

    // Second pass: natural Tier 1 priority fill up to `tier1_target_bytes`.
    for (idx, c) in candidates.iter().enumerate() {
        if assigned[idx] != AssignedTier::Evict {
            continue;
        }
        if (c.starred || c.combined_plays > 0)
            && tier1_used.saturating_add(c.tier1_bytes) <= budget.tier1_target_bytes
        {
            assigned[idx] = AssignedTier::Tier1;
            tier1_used = tier1_used.saturating_add(c.tier1_bytes);
        }
    }

    // Third pass (High-Water Mark anti-thrashing): existing Tier 1 tracks stay Tier 1
    // unless total Tier 1 exceeds `tier1_target + 5%` (`tier1_hwm_bytes`).
    if mode != SyncMode::ForceAggressive {
        let mut hwm_used = tier1_used;
        for (idx, c) in candidates.iter().enumerate() {
            if assigned[idx] == AssignedTier::Evict && c.was_tier1 {
                hwm_used = hwm_used.saturating_add(c.tier1_bytes);
            }
        }
        if hwm_used <= budget.tier1_hwm_bytes {
            for (idx, c) in candidates.iter().enumerate() {
                if assigned[idx] == AssignedTier::Evict && c.was_tier1 {
                    assigned[idx] = AssignedTier::Tier1;
                    tier1_used = tier1_used.saturating_add(c.tier1_bytes);
                }
            }
        }
    }

    // Fourth pass: Tier 2 fills remaining Music Pool (`music_pool_bytes - tier1_used`).
    let mut total_music_used =
        tier1_used.saturating_add(protected_local_bytes.saturating_sub(protected_tier1_bytes));
    // Re-include Tier 2 pinned if ForceAggressive couldn't fit them in Tier 1.
    for (idx, c) in candidates.iter().enumerate() {
        if assigned[idx] == AssignedTier::Tier2 {
            total_music_used = total_music_used.saturating_add(c.tier2_bytes);
        }
    }
    for (idx, c) in candidates.iter().enumerate() {
        if assigned[idx] != AssignedTier::Evict {
            continue;
        }
        if total_music_used.saturating_add(c.tier2_bytes) <= budget.music_pool_bytes {
            assigned[idx] = AssignedTier::Tier2;
            total_music_used = total_music_used.saturating_add(c.tier2_bytes);
        }
    }

    // 5. Translate assignments into concrete PlannedOps & counts.
    let mut add_count = 0usize;
    let mut upgrade_count = 0usize;
    let mut downgrade_count = 0usize;
    let mut evict_count = 0usize;
    let mut bytes_to_download = 0u64;

    for (idx, c) in candidates.iter().enumerate() {
        let tr = c.track;
        match assigned[idx] {
            AssignedTier::Tier1 => {
                let target_path = target_track_path(&sd_music_dir, tr, &tr.suffix);
                if c.was_tier1 {
                    let rec = c.existing.unwrap();
                    if rec.local_path != target_path {
                        ops.push(PlannedOp {
                            kind: PlannedOpKind::RefreshMetadata,
                            track_id: tr.id.clone(),
                            title: tr.title.clone(),
                            artist: tr.artist.clone(),
                            album: tr.album.clone(),
                            track_num: tr.track,
                            disc_num: tr.disc_number,
                            duration: tr.duration,
                            mbid: tr.mbid.clone(),
                            expected_bytes: c.tier1_bytes,
                            target_path,
                            old_path: rec.local_path.clone(),
                            pinned: c.pinned,
                            starred: c.starred,
                            play_count: c.combined_plays,
                            suffix: tr.suffix.clone(),
                        });
                    } else {
                        let mut updated = rec.clone();
                        updated.pinned = c.pinned;
                        updated.starred = c.starred;
                        updated.play_count = c.combined_plays;
                        kept_records.push(updated);
                    }
                } else if c.was_tier2 {
                    let rec = c.existing.unwrap();
                    upgrade_count += 1;
                    bytes_to_download = bytes_to_download.saturating_add(c.tier1_bytes);
                    bytes_to_free = bytes_to_free.saturating_add(rec.local_bytes);
                    ops.push(PlannedOp {
                        kind: PlannedOpKind::UpgradeToTier1,
                        track_id: tr.id.clone(),
                        title: tr.title.clone(),
                        artist: tr.artist.clone(),
                        album: tr.album.clone(),
                        track_num: tr.track,
                        disc_num: tr.disc_number,
                        duration: tr.duration,
                        mbid: tr.mbid.clone(),
                        expected_bytes: c.tier1_bytes,
                        target_path,
                        old_path: rec.local_path.clone(),
                        pinned: c.pinned,
                        starred: c.starred,
                        play_count: c.combined_plays,
                        suffix: tr.suffix.clone(),
                    });
                } else {
                    add_count += 1;
                    bytes_to_download = bytes_to_download.saturating_add(c.tier1_bytes);
                    ops.push(PlannedOp {
                        kind: PlannedOpKind::DownloadTier1,
                        track_id: tr.id.clone(),
                        title: tr.title.clone(),
                        artist: tr.artist.clone(),
                        album: tr.album.clone(),
                        track_num: tr.track,
                        disc_num: tr.disc_number,
                        duration: tr.duration,
                        mbid: tr.mbid.clone(),
                        expected_bytes: c.tier1_bytes,
                        target_path,
                        old_path: String::new(),
                        pinned: c.pinned,
                        starred: c.starred,
                        play_count: c.combined_plays,
                        suffix: tr.suffix.clone(),
                    });
                }
            }
            AssignedTier::Tier2 => {
                let target_path = target_track_path(&sd_music_dir, tr, tier2_codec.extension());
                if c.was_tier2 {
                    let rec = c.existing.unwrap();
                    if rec.local_path != target_path {
                        ops.push(PlannedOp {
                            kind: PlannedOpKind::RefreshMetadata,
                            track_id: tr.id.clone(),
                            title: tr.title.clone(),
                            artist: tr.artist.clone(),
                            album: tr.album.clone(),
                            track_num: tr.track,
                            disc_num: tr.disc_number,
                            duration: tr.duration,
                            mbid: tr.mbid.clone(),
                            expected_bytes: c.tier2_bytes,
                            target_path,
                            old_path: rec.local_path.clone(),
                            pinned: c.pinned,
                            starred: c.starred,
                            play_count: c.combined_plays,
                            suffix: tier2_codec.extension().to_string(),
                        });
                    } else {
                        let mut updated = rec.clone();
                        updated.pinned = c.pinned;
                        updated.starred = c.starred;
                        updated.play_count = c.combined_plays;
                        kept_records.push(updated);
                    }
                } else if c.was_tier1 {
                    let rec = c.existing.unwrap();
                    downgrade_count += 1;
                    bytes_to_download = bytes_to_download.saturating_add(c.tier2_bytes);
                    bytes_to_free = bytes_to_free.saturating_add(rec.local_bytes);
                    ops.push(PlannedOp {
                        kind: PlannedOpKind::DowngradeToTier2,
                        track_id: tr.id.clone(),
                        title: tr.title.clone(),
                        artist: tr.artist.clone(),
                        album: tr.album.clone(),
                        track_num: tr.track,
                        disc_num: tr.disc_number,
                        duration: tr.duration,
                        mbid: tr.mbid.clone(),
                        expected_bytes: c.tier2_bytes,
                        target_path,
                        old_path: rec.local_path.clone(),
                        pinned: c.pinned,
                        starred: c.starred,
                        play_count: c.combined_plays,
                        suffix: tier2_codec.extension().to_string(),
                    });
                } else {
                    add_count += 1;
                    bytes_to_download = bytes_to_download.saturating_add(c.tier2_bytes);
                    ops.push(PlannedOp {
                        kind: PlannedOpKind::DownloadTier2,
                        track_id: tr.id.clone(),
                        title: tr.title.clone(),
                        artist: tr.artist.clone(),
                        album: tr.album.clone(),
                        track_num: tr.track,
                        disc_num: tr.disc_number,
                        duration: tr.duration,
                        mbid: tr.mbid.clone(),
                        expected_bytes: c.tier2_bytes,
                        target_path,
                        old_path: String::new(),
                        pinned: c.pinned,
                        starred: c.starred,
                        play_count: c.combined_plays,
                        suffix: tier2_codec.extension().to_string(),
                    });
                }
            }
            AssignedTier::Evict => {
                if c.was_tier1 || c.was_tier2 {
                    let rec = c.existing.unwrap();
                    if Path::new(&rec.local_path).starts_with(&sd_music_dir) {
                        evict_count += 1;
                        bytes_to_free = bytes_to_free.saturating_add(rec.local_bytes);
                        ops.push(PlannedOp {
                            kind: PlannedOpKind::Evict,
                            track_id: tr.id.clone(),
                            title: tr.title.clone(),
                            artist: tr.artist.clone(),
                            album: tr.album.clone(),
                            track_num: tr.track,
                            disc_num: tr.disc_number,
                            duration: tr.duration,
                            mbid: tr.mbid.clone(),
                            expected_bytes: 0,
                            target_path: String::new(),
                            old_path: rec.local_path.clone(),
                            pinned: false,
                            starred: c.starred,
                            play_count: c.combined_plays,
                            suffix: rec.suffix.clone(),
                        });
                    }
                }
            }
        }
    }

    // 6. Failure State 1 (`QuotaFull`) & Pre-Sync Confirmation gating.
    let needs_shrink = downgrade_count > 0 || evict_count > 0;
    let (failure_state, message) = if needs_shrink
        && !cfg.auto_downgrade_evict
        && matches!(mode, SyncMode::Normal | SyncMode::AutoWallCharge)
    {
        (
            PlanFailureState::QuotaFull,
            format!(
                "Storage full — needs {}. Downgrading {} & removing {} older tracks will make it fit. (Gift untouched.)",
                crate::navidrome_config::format_bytes_human(bytes_to_download),
                downgrade_count,
                evict_count
            ),
        )
    } else if needs_shrink && mode == SyncMode::Normal {
        (
            PlanFailureState::ConfirmNeeded,
            format!(
                "Add {}, upgrade {}, downgrade {}, remove {} — Proceed?",
                add_count,
                upgrade_count,
                downgrade_count,
                evict_count + delete_count
            ),
        )
    } else {
        (
            PlanFailureState::None,
            format!(
                "Ready: +{add_count} add, {upgrade_count} upgrade, {downgrade_count} downgrade, {} remove",
                evict_count + delete_count
            ),
        )
    };

    SyncPlan {
        failure_state,
        message,
        overflow_bytes: 0,
        forced_can_fit: true,
        add_count,
        upgrade_count,
        downgrade_count,
        evict_count,
        delete_count,
        gift_dedup_count,
        active_protected_count,
        bytes_to_download,
        bytes_to_free,
        ops,
        kept_records,
    }
}

fn priority_rank(
    pinned: bool,
    starred: bool,
    plays: u64,
    in_playlist: bool,
    album_order: usize,
) -> (u8, u64, usize) {
    if pinned {
        (0, u64::MAX - plays, album_order)
    } else if starred {
        (1, u64::MAX - plays, album_order)
    } else if plays > 0 {
        (2, u64::MAX - plays, album_order)
    } else if in_playlist {
        (3, u64::MAX, album_order)
    } else {
        (4, u64::MAX, album_order)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_track(
        id: &str,
        title: &str,
        album: &str,
        size: u64,
        dur: u64,
        plays: u64,
        starred: bool,
    ) -> RemoteTrack {
        RemoteTrack {
            id: id.into(),
            title: title.into(),
            artist: "Artist".into(),
            album: album.into(),
            album_id: format!("alb-{album}"),
            track: 1,
            disc_number: 1,
            duration: dur,
            size,
            bit_rate: 900,
            suffix: "flac".into(),
            play_count: plays,
            played: String::new(),
            created: String::new(),
            starred,
            mbid: String::new(),
            path: String::new(),
            album_order: 0,
        }
    }

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root = std::env::temp_dir().join(format!(
            "y2allen-budget-test-{suffix}-{}",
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
    fn budget_formula_borrows_unused_podcast_space_and_computes_hours() {
        let cfg = NavidromeConfig {
            tier1_percent: 50,
            tier2_quality: Tier2Quality::Opus192,
            podcast_cap_percent: 10,
            ..Default::default()
        };
        let total = 128 * 1024 * 1024 * 1024u64; // 128 GiB
        let gift = 10 * 1024 * 1024 * 1024u64; // 10 GiB
        let podcasts = 2 * 1024 * 1024 * 1024u64; // 2 GiB (out of 12.8 GiB cap)
        let free = total - gift - podcasts;
        let b = StorageBudget::compute(total, free, gift, podcasts, 0, 0, 0, 0, &cfg, true);

        let expected_buf = total / 10; // 12.8 GiB (> 2 GiB floor)
        assert_eq!(b.buffer_bytes, expected_buf);
        let expected_pool = total - gift - expected_buf - podcasts;
        assert_eq!(b.music_pool_bytes, expected_pool);
        assert_eq!(b.tier1_target_bytes, expected_pool / 2);
        assert_eq!(b.tier2_target_bytes, expected_pool - expected_pool / 2);
        // 192 kbps = 24,000 B/s = 86,400,000 B/hr
        assert_eq!(b.tier2_est_hours, b.tier2_target_bytes / (24_000 * 3600));
    }

    #[test]
    fn hwm_prevents_thrashing_and_active_track_is_protected() {
        let paths = temp_paths("hwm");
        fs::create_dir_all(paths.sd_music_dir().join("Artist/Album")).unwrap();
        let existing_file = paths.sd_music_dir().join("Artist/Album/01 Track1.flac");
        fs::write(&existing_file, vec![0u8; 100]).unwrap();
        let active_file = paths.sd_music_dir().join("Artist/Album/01 Active.flac");
        fs::write(&active_file, vec![0u8; 100]).unwrap();

        let cfg = NavidromeConfig {
            tier1_percent: 50,
            auto_downgrade_evict: true,
            ..Default::default()
        };
        // Pool = 1000 bytes, tier1_target = 500, tier1_hwm = 550.
        let mut budget = StorageBudget::compute(
            MIN_BUFFER_BYTES + 1000,
            MIN_BUFFER_BYTES + 800,
            0,
            0,
            200,
            0,
            200,
            0,
            &cfg,
            true,
        );
        budget.music_pool_bytes = 1000;
        budget.tier1_target_bytes = 500;
        budget.tier1_hwm_bytes = 550;
        budget.tier2_target_bytes = 500;

        // Starred t0 (50 B) + active (50 B) = 100 B; existing Tier 1 t1 (430 B) makes 530 B:
        // slips below 500 B target, but stays <= 550 B HWM -> stays Tier 1 (zero thrashing).
        let state = SyncState {
            version: 1,
            tracks: vec![
                SyncedTrackRecord {
                    id: "t1".into(),
                    title: "Track1".into(),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    duration: 100,
                    size: 430,
                    bit_rate: 900,
                    suffix: "flac".into(),
                    local_path: existing_file.display().to_string(),
                    local_bytes: 430,
                    tier: "tier1".into(),
                    pinned: false,
                    starred: false,
                    play_count: 0,
                    mbid: String::new(),
                    updated_epoch: 0,
                },
                SyncedTrackRecord {
                    id: "removed-active".into(),
                    title: "Active".into(),
                    artist: "Artist".into(),
                    album: "Album".into(),
                    duration: 100,
                    size: 50,
                    bit_rate: 900,
                    suffix: "flac".into(),
                    local_path: active_file.display().to_string(),
                    local_bytes: 50,
                    tier: "tier1".into(),
                    pinned: false,
                    starred: false,
                    play_count: 0,
                    mbid: String::new(),
                    updated_epoch: 0,
                },
            ],
            ..Default::default()
        };
        let catalog = vec![
            mk_track("t0", "Starred0", "Album", 50, 100, 10, true),
            mk_track("t1", "Track1", "Album", 430, 100, 0, false),
        ];
        let plan = compute_plan(
            &paths,
            &cfg,
            &budget,
            &state,
            &catalog,
            &[],
            &BTreeSet::new(),
            &BTreeSet::new(),
            &[],
            &BTreeMap::new(),
            Some(active_file.to_str().unwrap()),
            TranscodeCodec::Opus(192),
            SyncMode::Normal,
        );
        assert_eq!(plan.downgrade_count, 0, "HWM should prevent downgrade");
        assert_eq!(
            plan.delete_count, 0,
            "active playback track must not be deleted"
        );
        assert_eq!(plan.active_protected_count, 1);

        // When HWM IS exceeded (50 + 50 + 480 = 580 > 550), t1 downgrades cleanly.
        let catalog_over_hwm = vec![
            mk_track("t0", "Starred0", "Album", 50, 100, 10, true),
            mk_track("t1", "Track1", "Album", 480, 100, 0, false),
        ];
        let over_plan = compute_plan(
            &paths,
            &cfg,
            &budget,
            &state,
            &catalog_over_hwm,
            &[],
            &BTreeSet::new(),
            &BTreeSet::new(),
            &[],
            &BTreeMap::new(),
            Some(active_file.to_str().unwrap()),
            TranscodeCodec::Opus(192),
            SyncMode::Normal,
        );
        assert_eq!(over_plan.downgrade_count, 1);

        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn gift_dedup_quota_full_and_pinned_overflow_states() {
        let paths = temp_paths("states");
        fs::create_dir_all(paths.sd_music_dir()).unwrap();
        let existing_tier1 = paths.sd_music_dir().join("old.flac");
        fs::write(&existing_tier1, b"flac").unwrap();

        let cfg = NavidromeConfig {
            pinned_playlists: vec!["Lossless Favs".into()],
            auto_downgrade_evict: false,
            tier1_percent: 50,
            ..Default::default()
        };
        let mut budget = StorageBudget::compute(
            MIN_BUFFER_BYTES + 10_000_000,
            MIN_BUFFER_BYTES + 10_000_000,
            0,
            0,
            0,
            0,
            0,
            0,
            &cfg,
            true,
        );
        budget.music_pool_bytes = 10_000_000;
        budget.tier1_target_bytes = 5_000_000;
        budget.tier1_hwm_bytes = 5_500_000;
        budget.tier2_target_bytes = 5_000_000;

        let gift_entries = vec![GiftEntry {
            mbid: "mb-gift-1".into(),
            norm_artist: "artist".into(),
            norm_album: "gift".into(),
            norm_title: "secret song".into(),
            duration: 180,
            path: "/media/sd/.gift_vault/uuid.flac".into(),
        }];

        // Pinned playlist exceeds 5 MB Tier 1 limit -> PinnedOverflow
        let mut t_pin = mk_track("p1", "Huge", "Alb", 8_000_000, 60, 0, false);
        t_pin.mbid = "".into();
        let mut t_gift = mk_track("g1", "Secret Song", "Gift", 4_000_000, 181, 0, false);
        t_gift.mbid = "mb-gift-1".into();

        let playlists = vec![RemotePlaylist {
            id: "pl1".into(),
            name: "Lossless Favs".into(),
            track_ids: vec!["p1".into()],
        }];

        let overflow_plan = compute_plan(
            &paths,
            &cfg,
            &budget,
            &SyncState::default(),
            &[t_pin.clone(), t_gift.clone()],
            &playlists,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &gift_entries,
            &BTreeMap::new(),
            None,
            TranscodeCodec::Opus(192),
            SyncMode::Normal,
        );
        assert_eq!(
            overflow_plan.failure_state,
            PlanFailureState::PinnedOverflow
        );
        assert!(overflow_plan.forced_can_fit);

        // With ForceAggressive, pinned track fits as Tier 2 and Gift track is still deduplicated/untouched
        let forced_plan = compute_plan(
            &paths,
            &cfg,
            &budget,
            &SyncState::default(),
            &[t_pin, t_gift],
            &playlists,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &gift_entries,
            &BTreeMap::new(),
            None,
            TranscodeCodec::Opus(192),
            SyncMode::ForceAggressive,
        );
        assert_eq!(forced_plan.failure_state, PlanFailureState::None);
        assert_eq!(forced_plan.gift_dedup_count, 1);
        assert_eq!(forced_plan.add_count, 1);

        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn local_play_stats_reads_reborn_songs_map_and_boosts_tier1() {
        let paths = temp_paths("playstats");
        let track_path = paths.sd_music_dir().join("Artist/Album/01 Hit.flac");
        fs::create_dir_all(track_path.parent().unwrap()).unwrap();
        fs::write(&track_path, vec![0u8; 200]).unwrap();
        fs::create_dir_all(paths.reborn_play_stats_file().parent().unwrap()).unwrap();
        fs::write(
            paths.reborn_play_stats_file(),
            format!(
                "{{\"seq\":12,\"songs\":{{\"{}\":{{\"plays\":7,\"last\":12}}}}}}\n",
                track_path.display()
            ),
        )
        .unwrap();

        let local_plays = load_local_play_stats(&paths);
        assert_eq!(
            local_plays
                .get(track_path.to_string_lossy().as_ref())
                .copied(),
            Some(7)
        );

        let cfg = NavidromeConfig {
            tier1_percent: 50,
            auto_downgrade_evict: true,
            ..Default::default()
        };
        let mut budget = StorageBudget::compute(
            MIN_BUFFER_BYTES + 400,
            MIN_BUFFER_BYTES + 200,
            0,
            0,
            200,
            0,
            0,
            200,
            &cfg,
            true,
        );
        budget.music_pool_bytes = 400;
        budget.tier1_target_bytes = 200;
        budget.tier1_hwm_bytes = 220;
        budget.tier2_target_bytes = 200;

        let state = SyncState {
            version: 1,
            tracks: vec![SyncedTrackRecord {
                id: "t1".into(),
                title: "Hit".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                duration: 180,
                size: 200,
                bit_rate: 900,
                suffix: "flac".into(),
                local_path: track_path.display().to_string(),
                local_bytes: 50,
                tier: "tier2".into(),
                pinned: false,
                starred: false,
                play_count: 0,
                mbid: String::new(),
                updated_epoch: 0,
            }],
            ..Default::default()
        };

        let catalog = vec![mk_track("t1", "Hit", "Album", 200, 180, 0, false)];
        let plan = compute_plan(
            &paths,
            &cfg,
            &budget,
            &state,
            &catalog,
            &[],
            &BTreeSet::new(),
            &BTreeSet::new(),
            &[],
            &local_plays,
            None,
            TranscodeCodec::Opus(192),
            SyncMode::Normal,
        );
        assert_eq!(
            plan.upgrade_count, 1,
            "local play-stats should promote Tier 2 track into Tier 1"
        );
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
