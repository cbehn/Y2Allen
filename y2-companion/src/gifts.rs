//! Hidden time-locked surprise drop vault engine (`y2-companion gifts` / `y2-gifts`).
//!
//! Manages drop manifests under `/data/gifts/drops/*.json`, separate mutable unlock
//! state in `/data/gifts/state.json` (so v1.1+ remote OTA revisions never clobber
//! `unlocked`/`seen` flags), obfuscated audio promotion from `/media/sd/.gift_vault/`
//! into `/media/sd/Gift/`, namespaced M3U8 playlists under `/media/sd/Gift/Playlists/`,
//! unlockable skins under `/data/gifts/vault_skins/` -> `<sd>/Skins/`, and spoiler-safe
//! CLI/IPC output that never leaks locked drop metadata.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::json::JsonValue;
use crate::logging::log_event;
use crate::storage::{
    ensure_dir_mode, json_escape, unix_now_secs, write_atomic, StoragePaths, DATA_SCHEMA_VERSION,
};
use crate::time_gate;
use crate::wakelock::{ActivityLease, SdWriteLease, SyncLock};

const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_DROPS: usize = 256;

/// Handle `y2-companion gifts <check|list|mark-seen|test|fetch>`.
pub fn cmd_gifts(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("check") => {
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--json" => {}
                    "--help" | "-h" => {
                        println!("Usage: y2-companion gifts check [--json]");
                        return Ok(());
                    }
                    other => return Err(format!("unknown gifts check option: {other}")),
                }
                i += 1;
            }
            let report = check_and_unlock(paths, true)?;
            println!("{}", report.to_json());
            Ok(())
        }
        Some("list") => {
            if matches!(args.get(1).map(String::as_str), Some("--help" | "-h")) {
                println!("Usage: y2-companion gifts list");
                return Ok(());
            }
            let report = list_unlocked(paths);
            println!("{}", report.to_json());
            Ok(())
        }
        Some("mark-seen") => {
            let Some(drop_id) = args.get(1).map(String::as_str) else {
                return Err("mark-seen requires a <drop_id>".to_string());
            };
            let report = mark_seen(paths, drop_id)?;
            println!("{}", report.to_json());
            Ok(())
        }
        Some("test") => cmd_test(paths, &args[1..]),
        Some("fetch") => {
            println!("y2-companion gifts fetch: scaffold ready (v1.1+ remote content pack)");
            Ok(())
        }
        Some("--help" | "-h") | None => {
            println!(
                "Usage: y2-companion gifts <check [--json]|list|mark-seen <drop_id>|test [--date YYYY-MM-DD[THH:MM:SS]] [--milestone ID] [--dry-run] [--json]|fetch>"
            );
            Ok(())
        }
        Some(other) => Err(format!("unknown gifts subcommand: {other}")),
    }
}

fn cmd_test(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    let mut date_arg: Option<&str> = None;
    let mut milestone_arg: Option<&str> = None;
    let mut dry_run = false;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dry-run" => dry_run = true,
            "--json" => json_out = true,
            "--date" => {
                i += 1;
                let Some(val) = args.get(i).map(String::as_str) else {
                    return Err("--date requires a YYYY-MM-DD value".to_string());
                };
                date_arg = Some(val);
            }
            "--milestone" => {
                i += 1;
                let Some(val) = args.get(i).map(String::as_str) else {
                    return Err("--milestone requires an id".to_string());
                };
                milestone_arg = Some(val);
            }
            "--help" | "-h" => {
                println!(
                    "Usage: y2-companion gifts test [--date YYYY-MM-DD[THH:MM:SS]] [--milestone ID] [--dry-run] [--json]"
                );
                return Ok(());
            }
            flag => return Err(format!("unknown gifts test option: {flag}")),
        }
        i += 1;
    }

    let _ = dry_run; // `gifts test` is always non-mutating.
    let tz = time_gate::read_timezone(paths);
    let posix_tz = time_gate::iana_to_posix_tz(&tz);
    let eval_epoch = match date_arg {
        Some(raw) => parse_iso8601_epoch(raw, posix_tz)?,
        None => unix_now_secs(),
    };
    let report = dry_run_evaluate(paths, eval_epoch, posix_tz, milestone_arg);

    if json_out {
        println!("{}", report.to_json(date_arg.unwrap_or("now"), &tz));
    } else {
        println!(
            "y2-companion gifts test: date={} tz={} dry_run=true drops_total={} would_unlock={} errors={}",
            date_arg.unwrap_or("now"),
            tz,
            report.total_drops,
            report.would_unlock.len(),
            report.validation_errors.len()
        );
        for d in &report.would_unlock {
            println!(
                "  UNLOCK {} (rev {}, kind={}): \"{}\" [vault_tracks={} open_tracks={} skin={} playlist={}]",
                d.drop_id,
                d.revision,
                d.kind,
                d.title,
                d.vault_tracks,
                d.open_tracks,
                if d.skin_id.is_empty() { "-" } else { &d.skin_id },
                if d.playlist_relpath.is_empty() { "-" } else { &d.playlist_relpath },
            );
        }
        for d in &report.still_locked {
            println!(
                "  LOCKED {} (rev {}, kind={}): unlock_at={} milestone={}",
                d.drop_id,
                d.revision,
                d.kind,
                if d.unlock_at.is_empty() {
                    "-"
                } else {
                    &d.unlock_at
                },
                if d.milestone.is_empty() {
                    "-"
                } else {
                    &d.milestone
                },
            );
        }
        for err in &report.validation_errors {
            println!("  ERROR  {err}");
        }
    }
    Ok(())
}

/// Additional playlist emitted from the same single-card drop (referencing indices into `tracks`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraPlaylist {
    pub name: String,
    pub track_indices: Vec<usize>,
}

/// Drop manifest schema stored at `/data/gifts/drops/<drop_id>.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropManifest {
    pub schema_version: u32,
    pub drop_id: String,
    pub revision: u32,
    pub kind: String, // "playlist" | "skin" | "chapter"
    pub title: String,
    pub subtitle: String,
    pub liner_note: String,
    pub banner_path: String,
    pub accent_hex: String,
    pub unlock_at: String,
    pub milestone: String,
    pub notify_on_revision: bool,
    pub playlist_name: String,
    pub tracks: Vec<DropTrack>,
    pub extra_playlists: Vec<ExtraPlaylist>,
    pub skin_id: String,
    pub skin_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropTrack {
    pub hide_until_unlock: bool,
    pub vault_file: String,
    pub public_relpath: String,
    pub artist: String,
    pub album: String,
    pub title: String,
    pub duration: u64,
    pub mbid: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DropState {
    unlocked: bool,
    unlocked_at_epoch: u64,
    seen: bool,
    seen_at_epoch: u64,
    applied_revision: u32,
    playlist_path: String,
    skin_promoted: bool,
}

#[derive(Debug, Clone, Default)]
struct VaultState {
    drops: BTreeMap<String, DropState>,
    promoted_vault: BTreeMap<String, String>,
}

/// Spoiler-safe representation of an **unlocked** drop returned to `y2-platform` / `Y2Reborn`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlockedDropView {
    pub drop_id: String,
    pub revision: u32,
    pub kind: String,
    pub title: String,
    pub subtitle: String,
    pub liner_note: String,
    pub banner_path: String,
    pub accent_hex: String,
    pub unlocked_at_epoch: u64,
    pub unlocked_label: String,
    pub seen: bool,
    pub track_count: usize,
    pub playlist_path: String,
    pub skin_id: String,
    pub skin_name: String,
}

impl UnlockedDropView {
    fn to_json(&self) -> String {
        format!(
            "{{\"drop_id\":\"{}\",\"revision\":{},\"kind\":\"{}\",\"title\":\"{}\",\"subtitle\":\"{}\",\"liner_note\":\"{}\",\"banner_path\":\"{}\",\"accent_hex\":\"{}\",\"unlocked_at_epoch\":{},\"unlocked_label\":\"{}\",\"seen\":{},\"track_count\":{},\"playlist_path\":\"{}\",\"skin_id\":\"{}\",\"skin_name\":\"{}\"}}",
            json_escape(&self.drop_id),
            self.revision,
            json_escape(&self.kind),
            json_escape(&self.title),
            json_escape(&self.subtitle),
            json_escape(&self.liner_note),
            json_escape(&self.banner_path),
            json_escape(&self.accent_hex),
            self.unlocked_at_epoch,
            json_escape(&self.unlocked_label),
            self.seen,
            self.track_count,
            json_escape(&self.playlist_path),
            json_escape(&self.skin_id),
            json_escape(&self.skin_name),
        )
    }
}

/// Spoiler-safe summary returned by `check`, `list`, and `mark-seen`.
#[derive(Debug, Clone)]
pub struct GiftsListReport {
    pub time_valid: bool,
    pub newly_unlocked: usize,
    pub drops: Vec<UnlockedDropView>,
}

impl GiftsListReport {
    pub fn unseen_count(&self) -> usize {
        self.drops.iter().filter(|d| !d.seen).count()
    }

    pub fn to_json(&self) -> String {
        let items: Vec<String> = self.drops.iter().map(UnlockedDropView::to_json).collect();
        format!(
            "{{\"time_valid\":{},\"newly_unlocked\":{},\"unlocked_count\":{},\"unseen_count\":{},\"drops\":[{}]}}",
            self.time_valid,
            self.newly_unlocked,
            self.drops.len(),
            self.unseen_count(),
            items.join(","),
        )
    }
}

struct DryRunEntry {
    drop_id: String,
    revision: u32,
    kind: String,
    title: String,
    unlock_at: String,
    milestone: String,
    vault_tracks: usize,
    open_tracks: usize,
    skin_id: String,
    playlist_relpath: String,
}

struct DryRunReport {
    total_drops: usize,
    eval_epoch: u64,
    would_unlock: Vec<DryRunEntry>,
    still_locked: Vec<DryRunEntry>,
    validation_errors: Vec<String>,
}

impl DryRunReport {
    fn to_json(&self, date_label: &str, tz: &str) -> String {
        let unlock_json: Vec<String> = self
            .would_unlock
            .iter()
            .map(|d| {
                format!(
                    "{{\"drop_id\":\"{}\",\"revision\":{},\"kind\":\"{}\",\"title\":\"{}\",\"vault_tracks\":{},\"open_tracks\":{},\"skin_id\":\"{}\",\"playlist\":\"{}\"}}",
                    json_escape(&d.drop_id),
                    d.revision,
                    json_escape(&d.kind),
                    json_escape(&d.title),
                    d.vault_tracks,
                    d.open_tracks,
                    json_escape(&d.skin_id),
                    json_escape(&d.playlist_relpath),
                )
            })
            .collect();
        let locked_json: Vec<String> = self
            .still_locked
            .iter()
            .map(|d| {
                format!(
                    "{{\"drop_id\":\"{}\",\"revision\":{},\"kind\":\"{}\",\"unlock_at\":\"{}\",\"milestone\":\"{}\"}}",
                    json_escape(&d.drop_id),
                    d.revision,
                    json_escape(&d.kind),
                    json_escape(&d.unlock_at),
                    json_escape(&d.milestone),
                )
            })
            .collect();
        let errs_json: Vec<String> = self
            .validation_errors
            .iter()
            .map(|e| format!("\"{}\"", json_escape(e)))
            .collect();
        format!(
            "{{\"dry_run\":true,\"date\":\"{}\",\"timezone\":\"{}\",\"eval_epoch\":{},\"total_drops\":{},\"would_unlock\":[{}],\"still_locked\":[{}],\"errors\":[{}]}}",
            json_escape(date_label),
            json_escape(tz),
            self.eval_epoch,
            self.total_drops,
            unlock_json.join(","),
            locked_json.join(","),
            errs_json.join(","),
        )
    }
}

/// Destination folder for promoted unlockable skins (`Y2_SKINS_DIR` or `<sd_root>/Skins`).
pub fn skins_dest_dir(paths: &StoragePaths) -> PathBuf {
    if let Some(over) = std::env::var_os("Y2_SKINS_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(over);
    }
    paths.sd_root.join("Skins")
}

/// Path to `/data/gifts/state.json`.
pub fn state_file(paths: &StoragePaths) -> PathBuf {
    paths.gifts_dir().join("state.json")
}

/// Evaluate clock validity, unlock any newly eligible drops, and return spoiler-safe unlocked drops.
pub fn check_and_unlock(
    paths: &StoragePaths,
    scan_on_change: bool,
) -> Result<GiftsListReport, String> {
    let gate = time_gate::evaluate(paths, false);
    let manifests = load_manifests(paths);
    let mut state = load_state(paths);
    let (total_plays, unique_songs) = load_play_milestone_counts(paths);

    let eligible: Vec<&DropManifest> = manifests
        .iter()
        .filter(|m| {
            is_due(
                m,
                gate.valid,
                gate.epoch,
                &gate.posix_tz,
                total_plays,
                unique_songs,
                None,
            )
        })
        .filter(|m| {
            let st = state.drops.get(&m.drop_id);
            match st {
                None => true,
                Some(existing) => !existing.unlocked || m.revision > existing.applied_revision,
            }
        })
        .collect();

    if eligible.is_empty() {
        let drops = build_unlocked_views(paths, &manifests, &state, &gate.posix_tz);
        return Ok(GiftsListReport {
            time_valid: gate.valid,
            newly_unlocked: 0,
            drops,
        });
    }

    // Hold activity wakelock, shared sync flock, and companion SD write window while promoting.
    let _activity = ActivityLease::acquire(paths, "GiftUnlock").ok();
    let Ok(_lock) = SyncLock::try_acquire(paths) else {
        let drops = build_unlocked_views(paths, &manifests, &state, &gate.posix_tz);
        return Ok(GiftsListReport {
            time_valid: gate.valid,
            newly_unlocked: 0,
            drops,
        });
    };
    let sd_ready = paths.sd_root.is_dir();
    let _sd_write = if sd_ready {
        SdWriteLease::acquire(120).ok()
    } else {
        None
    };

    let mut newly_unlocked = 0usize;
    let mut media_changed = false;
    let mut new_gift_entries: Vec<GiftIndexRecord> = Vec::new();
    let mut state_dirty = false;

    for m in eligible {
        let prev = state.drops.get(&m.drop_id).cloned().unwrap_or_default();
        let was_unlocked = prev.unlocked;
        let mut next = prev.clone();
        let mut ok_all = true;

        // 1. Promote vault-locked tracks into /media/sd/Gift/...
        let needs_sd = !m.tracks.is_empty() || !m.skin_id.is_empty();
        if needs_sd && !sd_ready {
            ok_all = false;
        }
        if sd_ready && !m.tracks.is_empty() {
            let playlist_name = effective_playlist_name(m);
            let mut playlist_entries: Vec<(String, String)> = Vec::new();
            for tr in &m.tracks {
                let mut target_rel = resolve_public_relpath(tr, &playlist_name)?;
                let mut target_abs = paths.sd_root.join(&target_rel);
                if tr.hide_until_unlock {
                    let src_rel = validate_relative_subpath(&tr.vault_file, "vault_file")?;
                    let vault_key = src_rel.display().to_string();
                    let src_abs = paths.sd_gift_vault_dir().join(&src_rel);
                    if src_abs.is_file() {
                        promote_file(&src_abs, &target_abs)?;
                        state
                            .promoted_vault
                            .insert(vault_key, target_rel.display().to_string());
                        media_changed = true;
                    } else if let Some(prev_rel) = state.promoted_vault.get(&vault_key) {
                        let prev_path = PathBuf::from(prev_rel);
                        let prev_abs = paths.sd_root.join(&prev_path);
                        if prev_abs.is_file() {
                            target_rel = prev_path;
                            target_abs = prev_abs;
                        } else if !target_abs.is_file() {
                            log_event(
                                paths,
                                "WARN",
                                "gifts",
                                &format!("drop={} missing vault media file", m.drop_id),
                            );
                            ok_all = false;
                            continue;
                        }
                    } else if !target_abs.is_file() {
                        // Missing from both vault and target: defer unlocking this drop so it can
                        // complete once the media file is present.
                        log_event(
                            paths,
                            "WARN",
                            "gifts",
                            &format!("drop={} missing vault media file", m.drop_id),
                        );
                        ok_all = false;
                        continue;
                    }
                }
                if ok_all {
                    new_gift_entries.push(GiftIndexRecord {
                        mbid: tr.mbid.clone(),
                        artist: tr.artist.clone(),
                        album: tr.album.clone(),
                        title: tr.title.clone(),
                        duration: tr.duration,
                        path: target_abs.display().to_string(),
                    });
                    let extinf = format_extinf(tr);
                    let m3u_loc = relative_from_gift_playlists(&target_rel);
                    playlist_entries.push((extinf, m3u_loc));
                }
            }
            if ok_all
                && matches!(m.kind.as_str(), "playlist" | "chapter")
                && !playlist_entries.is_empty()
            {
                let safe_name = sanitize_filename(&playlist_name);
                let pl_path = paths
                    .sd_gift_dir()
                    .join("Playlists")
                    .join(format!("{safe_name}.m3u8"));
                let mut content = String::from("#EXTM3U\n");
                for (extinf, loc) in &playlist_entries {
                    content.push_str(extinf);
                    content.push('\n');
                    content.push_str(loc);
                    content.push('\n');
                }
                write_atomic(&pl_path, content.as_bytes(), 0o644)?;
                next.playlist_path = pl_path.display().to_string();
                for extra in &m.extra_playlists {
                    let trimmed = extra.name.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let extra_entries: Vec<&(String, String)> = extra
                        .track_indices
                        .iter()
                        .filter_map(|&idx| playlist_entries.get(idx))
                        .collect();
                    if extra_entries.is_empty() {
                        continue;
                    }
                    let extra_safe = sanitize_filename(trimmed);
                    let extra_path = paths
                        .sd_gift_dir()
                        .join("Playlists")
                        .join(format!("{extra_safe}.m3u8"));
                    let mut extra_content = String::from("#EXTM3U\n");
                    for (extinf, loc) in extra_entries {
                        extra_content.push_str(extinf);
                        extra_content.push('\n');
                        extra_content.push_str(loc);
                        extra_content.push('\n');
                    }
                    write_atomic(&extra_path, extra_content.as_bytes(), 0o644)?;
                }
                media_changed = true;
            }
        }

        // 2. Promote unlockable skin folder into <sd>/Skins/<skin_id>/
        if ok_all && !m.skin_id.is_empty() {
            if !is_valid_skin_id(&m.skin_id) {
                log_event(
                    paths,
                    "WARN",
                    "gifts",
                    &format!("drop={} invalid skin id rejected", m.drop_id),
                );
                ok_all = false;
            } else {
                let src_skin = paths.gifts_vault_skins_dir().join(&m.skin_id);
                let dst_root = skins_dest_dir(paths);
                let dst_skin = dst_root.join(&m.skin_id);
                if src_skin.is_dir() {
                    if !dst_root.is_dir() {
                        ensure_dir_mode(&dst_root, 0o755)?;
                    }
                    promote_dir(&src_skin, &dst_skin)?;
                    next.skin_promoted = true;
                } else if dst_skin.is_dir() {
                    next.skin_promoted = true;
                } else {
                    log_event(
                        paths,
                        "WARN",
                        "gifts",
                        &format!("drop={} missing vault skin directory", m.drop_id),
                    );
                    ok_all = false;
                }
            }
        }

        if ok_all {
            if !was_unlocked {
                next.unlocked = true;
                next.unlocked_at_epoch = if gate.valid {
                    gate.epoch
                } else {
                    unix_now_secs()
                };
                next.seen = false;
                next.seen_at_epoch = 0;
                newly_unlocked += 1;
            } else if m.revision > prev.applied_revision && m.notify_on_revision {
                next.seen = false;
            }
            next.applied_revision = m.revision;
            state.drops.insert(m.drop_id.clone(), next);
            state_dirty = true;
            log_event(
                paths,
                "INFO",
                "gifts",
                &format!(
                    "drop={} rev={} unlocked (new={})",
                    m.drop_id, m.revision, !was_unlocked
                ),
            );
        }
    }

    if !new_gift_entries.is_empty() {
        let _ = merge_gift_index(paths, &new_gift_entries);
    }
    if state_dirty {
        save_state(paths, &state)?;
    }
    if scan_on_change && media_changed {
        trigger_reborn_scan();
    }

    let drops = build_unlocked_views(paths, &manifests, &state, &gate.posix_tz);
    Ok(GiftsListReport {
        time_valid: gate.valid,
        newly_unlocked,
        drops,
    })
}

/// Read-only query returning ONLY unlocked drops (never leaks locked drops).
pub fn list_unlocked(paths: &StoragePaths) -> GiftsListReport {
    let gate = time_gate::evaluate(paths, false);
    let manifests = load_manifests(paths);
    let state = load_state(paths);
    let drops = build_unlocked_views(paths, &manifests, &state, &gate.posix_tz);
    GiftsListReport {
        time_valid: gate.valid,
        newly_unlocked: 0,
        drops,
    }
}

/// Mark an already-unlocked drop as `seen = true` in `/data/gifts/state.json`.
pub fn mark_seen(paths: &StoragePaths, drop_id: &str) -> Result<GiftsListReport, String> {
    if !is_valid_drop_id(drop_id) {
        return Err("invalid drop_id".to_string());
    }
    let gate = time_gate::evaluate(paths, false);
    let manifests = load_manifests(paths);
    let mut state = load_state(paths);
    let Some(entry) = state.drops.get_mut(drop_id) else {
        return Err(format!("drop not unlocked: {drop_id}"));
    };
    if !entry.unlocked {
        return Err(format!("drop not unlocked: {drop_id}"));
    }
    if !entry.seen {
        entry.seen = true;
        entry.seen_at_epoch = if gate.valid {
            gate.epoch
        } else {
            unix_now_secs()
        };
        save_state(paths, &state)?;
    }
    let drops = build_unlocked_views(paths, &manifests, &state, &gate.posix_tz);
    Ok(GiftsListReport {
        time_valid: gate.valid,
        newly_unlocked: 0,
        drops,
    })
}

fn dry_run_evaluate(
    paths: &StoragePaths,
    eval_epoch: u64,
    posix_tz: &str,
    milestone: Option<&str>,
) -> DryRunReport {
    let manifests = load_manifests(paths);
    let (total_plays, unique_songs) = load_play_milestone_counts(paths);
    let mut would_unlock = Vec::new();
    let mut still_locked = Vec::new();
    let mut validation_errors = Vec::new();
    let mut vault_owners: BTreeMap<String, (u64, String)> = BTreeMap::new();

    for m in &manifests {
        let mut vault_tracks = 0usize;
        let mut open_tracks = 0usize;
        let pl_name = effective_playlist_name(m);
        let pl_rel = if matches!(m.kind.as_str(), "playlist" | "chapter") && !m.tracks.is_empty() {
            format!("Gift/Playlists/{}.m3u8", sanitize_filename(&pl_name))
        } else {
            String::new()
        };

        let drop_epoch = parse_iso8601_epoch(&m.unlock_at, posix_tz).ok();
        if !m.unlock_at.is_empty() && drop_epoch.is_none() {
            validation_errors.push(format!(
                "{}: invalid unlock_at '{}'",
                m.drop_id, m.unlock_at
            ));
        }

        for tr in &m.tracks {
            if let Err(err) = resolve_public_relpath(tr, &pl_name) {
                validation_errors.push(format!("{}: {err}", m.drop_id));
                continue;
            }
            if tr.hide_until_unlock {
                vault_tracks += 1;
                match validate_relative_subpath(&tr.vault_file, "vault_file") {
                    Ok(src_rel) => {
                        let key = src_rel.display().to_string();
                        if let Some(ep) = drop_epoch {
                            vault_owners
                                .entry(key.clone())
                                .and_modify(|e| {
                                    if ep < e.0 {
                                        *e = (ep, m.drop_id.clone());
                                    }
                                })
                                .or_insert((ep, m.drop_id.clone()));
                        }
                        let src_abs = paths.sd_gift_vault_dir().join(&src_rel);
                        let pub_abs = paths
                            .sd_root
                            .join(resolve_public_relpath(tr, &pl_name).unwrap_or_default());
                        if !src_abs.is_file() && !pub_abs.is_file() {
                            validation_errors.push(format!(
                                "{}: missing vault file '{}'",
                                m.drop_id, tr.vault_file
                            ));
                        }
                    }
                    Err(e) => validation_errors.push(format!("{}: {e}", m.drop_id)),
                }
            } else {
                open_tracks += 1;
                if let Ok(pub_rel) = resolve_public_relpath(tr, &pl_name) {
                    if !paths.sd_root.join(&pub_rel).is_file() {
                        validation_errors.push(format!(
                            "{}: missing open track '{}'",
                            m.drop_id,
                            pub_rel.display()
                        ));
                    }
                }
            }
        }
        if !m.skin_id.is_empty() {
            if !is_valid_skin_id(&m.skin_id) {
                validation_errors.push(format!("{}: invalid skin id '{}'", m.drop_id, m.skin_id));
            } else {
                let src_skin = paths.gifts_vault_skins_dir().join(&m.skin_id);
                let dst_skin = skins_dest_dir(paths).join(&m.skin_id);
                if !src_skin.is_dir() && !dst_skin.is_dir() {
                    validation_errors
                        .push(format!("{}: missing vault skin '{}'", m.drop_id, m.skin_id));
                }
            }
        }

        for extra in &m.extra_playlists {
            if extra.name.trim().is_empty() {
                validation_errors
                    .push(format!("{}: extra_playlists entry missing name", m.drop_id));
            }
            for &idx in &extra.track_indices {
                if idx >= m.tracks.len() {
                    validation_errors.push(format!(
                        "{}: extra_playlists '{}' index {} out of range (len={})",
                        m.drop_id,
                        extra.name,
                        idx,
                        m.tracks.len()
                    ));
                }
            }
        }
        let entry = DryRunEntry {
            drop_id: m.drop_id.clone(),
            revision: m.revision,
            kind: m.kind.clone(),
            title: m.title.clone(),
            unlock_at: m.unlock_at.clone(),
            milestone: m.milestone.clone(),
            vault_tracks,
            open_tracks,
            skin_id: m.skin_id.clone(),
            playlist_relpath: pl_rel,
        };
        if is_due(
            m,
            true,
            eval_epoch,
            posix_tz,
            total_plays,
            unique_songs,
            milestone,
        ) {
            would_unlock.push(entry);
        } else {
            still_locked.push(entry);
        }
    }

    DryRunReport {
        total_drops: manifests.len(),
        eval_epoch,
        would_unlock,
        still_locked,
        validation_errors,
    }
}

/// Return `(total_plays, unique_songs)` from Y2Reborn's `play-stats.json`.
fn load_play_milestone_counts(paths: &StoragePaths) -> (u64, u64) {
    let Ok(raw) = fs::read_to_string(paths.reborn_play_stats_file()) else {
        return (0, 0);
    };
    let Ok(JsonValue::Object(root)) = JsonValue::parse(&raw) else {
        return (0, 0);
    };
    if let Some(songs_obj) = root.get("songs").and_then(JsonValue::as_object) {
        let mut total = 0u64;
        let mut unique = 0u64;
        for stat in songs_obj.values() {
            let plays = stat.get_u64("plays").unwrap_or(0);
            if plays > 0 {
                total = total.saturating_add(plays);
                unique = unique.saturating_add(1);
            }
        }
        return (total, unique);
    }
    if let Some(JsonValue::Array(entries)) = root.get("tracks") {
        let mut total = 0u64;
        let mut unique = 0u64;
        for item in entries {
            let plays = item.get_u64("plays").unwrap_or(0);
            if plays > 0 {
                total = total.saturating_add(plays);
                unique = unique.saturating_add(1);
            }
        }
        return (total, unique);
    }
    let seq = root.get("seq").and_then(JsonValue::as_u64).unwrap_or(0);
    (seq, 0)
}

fn milestone_satisfied(
    milestone_expr: &str,
    total_plays: u64,
    unique_songs: u64,
    forced_milestone: Option<&str>,
) -> bool {
    let expr = milestone_expr.trim();
    if expr.is_empty() {
        return false;
    }
    if forced_milestone == Some(expr) {
        return true;
    }
    if let Some(rest) = expr.strip_prefix("plays:") {
        return rest
            .trim()
            .parse::<u64>()
            .is_ok_and(|need| need > 0 && total_plays >= need);
    }
    if let Some(rest) = expr.strip_prefix("unique_songs:") {
        return rest
            .trim()
            .parse::<u64>()
            .is_ok_and(|need| need > 0 && unique_songs >= need);
    }
    false
}

fn is_due(
    m: &DropManifest,
    time_valid: bool,
    now_epoch: u64,
    posix_tz: &str,
    total_plays: u64,
    unique_songs: u64,
    forced_milestone: Option<&str>,
) -> bool {
    if time_valid && !m.unlock_at.is_empty() {
        if let Ok(target) = parse_iso8601_epoch(&m.unlock_at, posix_tz) {
            if now_epoch >= target {
                return true;
            }
        }
    }
    if milestone_satisfied(&m.milestone, total_plays, unique_songs, forced_milestone) {
        return true;
    }
    false
}

fn load_manifests(paths: &StoragePaths) -> Vec<DropManifest> {
    let dir = paths.gifts_drops_dir();
    let Ok(rd) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();

    let mut out = Vec::new();
    for path in files.into_iter().take(MAX_DROPS) {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.len() > MAX_MANIFEST_BYTES {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        match parse_manifest(&raw) {
            Ok(m) => out.push(m),
            Err(err) => {
                log_event(
                    paths,
                    "WARN",
                    "gifts",
                    &format!(
                        "invalid manifest {}: {err}",
                        path.file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("unknown")
                    ),
                );
            }
        }
    }
    out.sort_by(|a, b| {
        a.unlock_at
            .cmp(&b.unlock_at)
            .then(a.drop_id.cmp(&b.drop_id))
    });
    out
}

/// Parse and validate one drop manifest JSON string.
pub fn parse_manifest(raw: &str) -> Result<DropManifest, String> {
    let val = JsonValue::parse(raw)?;
    let drop_id = val
        .get_str("drop_id")
        .ok_or("missing drop_id")?
        .trim()
        .to_string();
    if !is_valid_drop_id(&drop_id) {
        return Err(format!("invalid drop_id '{drop_id}'"));
    }
    let schema_version = val.get_u64("schema_version").unwrap_or(1) as u32;
    let revision = val.get_u64("revision").unwrap_or(1).max(1) as u32;
    let kind = val.get_str("kind").unwrap_or("chapter").to_lowercase();
    if !matches!(kind.as_str(), "playlist" | "skin" | "chapter") {
        return Err(format!("unsupported drop kind '{kind}'"));
    }
    let title = val
        .get_str("title")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("missing title")?
        .to_string();
    let subtitle = val.get_str("subtitle").unwrap_or("").trim().to_string();
    let liner_note = val.get_str("liner_note").unwrap_or("").to_string();
    let banner_path = val.get_str("banner_path").unwrap_or("").trim().to_string();
    let accent_hex = val.get_str("accent_hex").unwrap_or("").trim().to_string();
    let unlock_at = val.get_str("unlock_at").unwrap_or("").trim().to_string();
    let milestone = match val.get("milestone") {
        Some(JsonValue::String(s)) => s.trim().to_string(),
        Some(JsonValue::Object(map)) => map
            .get("id")
            .or_else(|| map.get("type"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        _ => String::new(),
    };
    let notify_on_revision = val.get_bool("notify_on_revision").unwrap_or(false);
    let playlist_name = val
        .get_str("playlist_name")
        .unwrap_or("")
        .trim()
        .to_string();

    let mut tracks = Vec::new();
    if let Some(arr) = val.get_array("tracks") {
        for item in arr {
            let hide_until_unlock = item.get_bool("hide_until_unlock").unwrap_or(false);
            let vault_file = item.get_str("vault_file").unwrap_or("").trim().to_string();
            let public_relpath = item
                .get_str("public_relpath")
                .unwrap_or("")
                .trim()
                .to_string();
            let artist = item.get_str("artist").unwrap_or("").trim().to_string();
            let album = item.get_str("album").unwrap_or("").trim().to_string();
            let tr_title = item.get_str("title").unwrap_or("").trim().to_string();
            let duration = item.get_u64("duration").unwrap_or(0);
            let mbid = item.get_str("mbid").unwrap_or("").trim().to_string();
            if hide_until_unlock && vault_file.is_empty() {
                return Err("hide_until_unlock track missing vault_file".to_string());
            }
            if !hide_until_unlock && public_relpath.is_empty() {
                return Err("open track missing public_relpath".to_string());
            }
            tracks.push(DropTrack {
                hide_until_unlock,
                vault_file,
                public_relpath,
                artist,
                album,
                title: tr_title,
                duration,
                mbid,
            });
        }
    }

    let mut extra_playlists = Vec::new();
    if let Some(arr) = val.get_array("extra_playlists") {
        for item in arr {
            let name = item.get_str("name").unwrap_or("").trim().to_string();
            let track_indices = item
                .get_array("track_indices")
                .map(|idxs| {
                    idxs.iter()
                        .filter_map(|v| v.as_u64().map(|n| n as usize))
                        .collect()
                })
                .unwrap_or_default();
            if !name.is_empty() {
                extra_playlists.push(ExtraPlaylist {
                    name,
                    track_indices,
                });
            }
        }
    }

    let (skin_id, skin_name) = if let Some(skin) = val.get("skin") {
        let id = skin.get_str("id").unwrap_or("").trim().to_string();
        let name = skin.get_str("name").unwrap_or("").trim().to_string();
        (id, name)
    } else {
        (String::new(), String::new())
    };

    Ok(DropManifest {
        schema_version,
        drop_id,
        revision,
        kind,
        title,
        subtitle,
        liner_note,
        banner_path,
        accent_hex,
        unlock_at,
        milestone,
        notify_on_revision,
        playlist_name,
        tracks,
        extra_playlists,
        skin_id,
        skin_name,
    })
}

fn load_state(paths: &StoragePaths) -> VaultState {
    let Ok(raw) = fs::read_to_string(state_file(paths)) else {
        return VaultState::default();
    };
    let Ok(val) = JsonValue::parse(&raw) else {
        return VaultState::default();
    };
    let mut drops = BTreeMap::new();
    if let Some(obj) = val.get("drops").and_then(JsonValue::as_object) {
        for (id, item) in obj {
            drops.insert(
                id.clone(),
                DropState {
                    unlocked: item.get_bool("unlocked").unwrap_or(false),
                    unlocked_at_epoch: item.get_u64("unlocked_at_epoch").unwrap_or(0),
                    seen: item.get_bool("seen").unwrap_or(false),
                    seen_at_epoch: item.get_u64("seen_at_epoch").unwrap_or(0),
                    applied_revision: item.get_u64("applied_revision").unwrap_or(0) as u32,
                    playlist_path: item.get_str("playlist_path").unwrap_or("").to_string(),
                    skin_promoted: item.get_bool("skin_promoted").unwrap_or(false),
                },
            );
        }
    }
    let mut promoted_vault = BTreeMap::new();
    if let Some(obj) = val.get("promoted_vault").and_then(JsonValue::as_object) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                promoted_vault.insert(k.clone(), s.to_string());
            }
        }
    }
    VaultState {
        drops,
        promoted_vault,
    }
}

fn save_state(paths: &StoragePaths, state: &VaultState) -> Result<(), String> {
    let entries: Vec<String> = state
        .drops
        .iter()
        .map(|(id, st)| {
            format!(
                "\"{}\":{{\"unlocked\":{},\"unlocked_at_epoch\":{},\"seen\":{},\"seen_at_epoch\":{},\"applied_revision\":{},\"playlist_path\":\"{}\",\"skin_promoted\":{}}}",
                json_escape(id),
                st.unlocked,
                st.unlocked_at_epoch,
                st.seen,
                st.seen_at_epoch,
                st.applied_revision,
                json_escape(&st.playlist_path),
                st.skin_promoted,
            )
        })
        .collect();
    let promoted: Vec<String> = state
        .promoted_vault
        .iter()
        .map(|(k, v)| format!("\"{}\":\"{}\"", json_escape(k), json_escape(v)))
        .collect();
    let payload = format!(
        "{{\"schema_version\":{},\"drops\":{{{}}},\"promoted_vault\":{{{}}}}}\n",
        DATA_SCHEMA_VERSION,
        entries.join(","),
        promoted.join(",")
    );
    write_atomic(&state_file(paths), payload.as_bytes(), 0o600)
}

fn build_unlocked_views(
    paths: &StoragePaths,
    manifests: &[DropManifest],
    state: &VaultState,
    posix_tz: &str,
) -> Vec<UnlockedDropView> {
    let mut out = Vec::new();
    for m in manifests {
        let Some(st) = state.drops.get(&m.drop_id) else {
            continue;
        };
        if !st.unlocked {
            continue;
        }
        let banner_resolved = resolve_banner_path(paths, &m.banner_path);
        let skin_name = if !m.skin_name.is_empty() {
            m.skin_name.clone()
        } else {
            m.skin_id.clone()
        };
        let unlocked_label = if st.unlocked_at_epoch > 0 {
            format_local_date(st.unlocked_at_epoch, posix_tz)
        } else {
            String::new()
        };
        out.push(UnlockedDropView {
            drop_id: m.drop_id.clone(),
            revision: m.revision,
            kind: m.kind.clone(),
            title: m.title.clone(),
            subtitle: m.subtitle.clone(),
            liner_note: m.liner_note.clone(),
            banner_path: banner_resolved,
            accent_hex: m.accent_hex.clone(),
            unlocked_at_epoch: st.unlocked_at_epoch,
            unlocked_label,
            seen: st.seen,
            track_count: m.tracks.len(),
            playlist_path: st.playlist_path.clone(),
            skin_id: m.skin_id.clone(),
            skin_name,
        });
    }
    // Newest unlocks first so newly revealed chapters appear at the top.
    out.sort_by(|a, b| {
        b.unlocked_at_epoch
            .cmp(&a.unlocked_at_epoch)
            .then_with(|| a.drop_id.cmp(&b.drop_id))
    });
    out
}

fn resolve_banner_path(paths: &StoragePaths, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let candidate = if Path::new(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else if let Ok(rel) = validate_relative_subpath(trimmed, "banner_path") {
        paths.gifts_dir().join(rel)
    } else {
        return String::new();
    };
    if candidate.is_file() && candidate.starts_with(paths.gifts_dir()) {
        candidate.display().to_string()
    } else {
        String::new()
    }
}

fn effective_playlist_name(m: &DropManifest) -> String {
    if !m.playlist_name.is_empty() {
        m.playlist_name.clone()
    } else {
        m.title.clone()
    }
}

fn resolve_public_relpath(tr: &DropTrack, playlist_name: &str) -> Result<PathBuf, String> {
    if !tr.public_relpath.is_empty() {
        return validate_relative_subpath(&tr.public_relpath, "public_relpath");
    }
    let src_name = Path::new(&tr.vault_file)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("track missing filename")?;
    let safe_dir = sanitize_filename(playlist_name);
    let safe_file = if !tr.title.is_empty() {
        let ext = Path::new(src_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("flac");
        format!("{}.{}", sanitize_filename(&tr.title), ext)
    } else {
        sanitize_filename(src_name)
    };
    Ok(PathBuf::from("Gift").join(safe_dir).join(safe_file))
}

fn relative_from_gift_playlists(target_rel: &Path) -> String {
    let s = target_rel.display().to_string();
    if let Some(under_gift) = s.strip_prefix("Gift/") {
        format!("../{under_gift}")
    } else {
        format!("../../{s}")
    }
}

fn format_extinf(tr: &DropTrack) -> String {
    let label = match (tr.artist.is_empty(), tr.title.is_empty()) {
        (false, false) => format!("{} - {}", tr.artist, tr.title),
        (true, false) => tr.title.clone(),
        _ => Path::new(&tr.public_relpath)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Track")
            .to_string(),
    };
    format!("#EXTINF:{},{label}", tr.duration)
}

fn is_valid_drop_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn is_valid_skin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
}

fn validate_relative_subpath(raw: &str, field: &str) -> Result<PathBuf, String> {
    if raw.is_empty() {
        return Err(format!("empty {field}"));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(format!("{field} must be relative"));
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err(format!("{field} escapes allowed directory")),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(format!("empty {field}"));
    }
    Ok(out)
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || r#"\/:*?"<>|"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    let clipped: String = trimmed.chars().take(80).collect();
    if clipped.is_empty() {
        "Drop".to_string()
    } else {
        clipped
    }
}

fn promote_file(src: &Path, dst: &Path) -> Result<(), String> {
    let parent = dst
        .parent()
        .ok_or_else(|| format!("target has no parent: {}", dst.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    match fs::rename(src, dst) {
        Ok(()) => {
            if let Ok(d) = File::open(parent) {
                let _ = d.sync_all();
            }
            Ok(())
        }
        Err(e) if e.raw_os_error() == Some(18) /* EXDEV */ => {
            copy_file_atomic(src, dst)?;
            fs::remove_file(src)
                .map_err(|rm| format!("failed to remove promoted source {}: {rm}", src.display()))
        }
        Err(e) => Err(format!(
            "failed to promote {} -> {}: {e}",
            src.display(),
            dst.display()
        )),
    }
}

fn copy_file_atomic(src: &Path, dst: &Path) -> Result<(), String> {
    let parent = dst
        .parent()
        .ok_or_else(|| format!("target has no parent: {}", dst.display()))?;
    let name = dst.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let tmp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut input =
        File::open(src).map_err(|e| format!("failed to open {}: {e}", src.display()))?;
    let mut output =
        File::create(&tmp).map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
    let res = io::copy(&mut input, &mut output)
        .and_then(|_| output.sync_all())
        .map_err(|e| format!("failed to copy {} -> {}: {e}", src.display(), tmp.display()));
    drop(output);
    if let Err(err) = res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    fs::rename(&tmp, dst).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!(
            "failed to rename {} -> {}: {e}",
            tmp.display(),
            dst.display()
        )
    })?;
    if let Ok(d) = File::open(parent) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn promote_dir(src: &Path, dst: &Path) -> Result<(), String> {
    let parent = dst
        .parent()
        .ok_or_else(|| format!("skin destination has no parent: {}", dst.display()))?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    let stage = parent.join(format!(
        ".{}.promote.{}",
        dst.file_name().and_then(|n| n.to_str()).unwrap_or("skin"),
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&stage);
    copy_dir_recursive(src, &stage)?;
    if dst.exists() {
        let backup = parent.join(format!(
            ".{}.old.{}",
            dst.file_name().and_then(|n| n.to_str()).unwrap_or("skin"),
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&backup);
        fs::rename(dst, &backup)
            .map_err(|e| format!("failed to stage existing skin {}: {e}", dst.display()))?;
        if let Err(e) = fs::rename(&stage, dst) {
            let _ = fs::rename(&backup, dst);
            let _ = fs::remove_dir_all(&stage);
            return Err(format!("failed to install skin {}: {e}", dst.display()));
        }
        let _ = fs::remove_dir_all(&backup);
    } else {
        fs::rename(&stage, dst).map_err(|e| {
            let _ = fs::remove_dir_all(&stage);
            format!("failed to install skin {}: {e}", dst.display())
        })?;
    }
    let _ = fs::remove_dir_all(src);
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    ensure_dir_mode(dst, 0o755)?;
    let entries =
        fs::read_dir(src).map_err(|e| format!("failed to read {}: {e}", src.display()))?;
    for entry in entries.flatten() {
        let file_type = entry
            .file_type()
            .map_err(|e| format!("failed to stat {}: {e}", entry.path().display()))?;
        let target = dst.join(entry.file_name());
        if file_type.is_symlink() {
            // Never follow or copy symlinks out of a vault skin folder.
            continue;
        }
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if file_type.is_file() {
            copy_file_atomic(&entry.path(), &target)?;
        }
    }
    Ok(())
}

struct GiftIndexRecord {
    mbid: String,
    artist: String,
    album: String,
    title: String,
    duration: u64,
    path: String,
}

fn merge_gift_index(paths: &StoragePaths, additions: &[GiftIndexRecord]) -> Result<(), String> {
    let idx_path = paths.gift_index_file();
    let mut existing_raw: Vec<String> = Vec::new();
    let mut seen_paths: BTreeSet<String> = BTreeSet::new();
    if let Ok(raw) = fs::read_to_string(&idx_path) {
        if let Ok(JsonValue::Array(arr)) = JsonValue::parse(&raw) {
            for item in arr {
                let path = item.get_str("path").unwrap_or("").to_string();
                if !path.is_empty() {
                    seen_paths.insert(path.clone());
                }
                existing_raw.push(format!(
                    "{{\"mbid\":\"{}\",\"artist\":\"{}\",\"album\":\"{}\",\"title\":\"{}\",\"duration\":{},\"path\":\"{}\"}}",
                    json_escape(item.get_str("mbid").unwrap_or("")),
                    json_escape(item.get_str("artist").unwrap_or("")),
                    json_escape(item.get_str("album").unwrap_or("")),
                    json_escape(item.get_str("title").unwrap_or("")),
                    item.get_u64("duration").unwrap_or(0),
                    json_escape(&path),
                ));
            }
        }
    }
    for rec in additions {
        if seen_paths.contains(&rec.path) {
            continue;
        }
        seen_paths.insert(rec.path.clone());
        existing_raw.push(format!(
            "{{\"mbid\":\"{}\",\"artist\":\"{}\",\"album\":\"{}\",\"title\":\"{}\",\"duration\":{},\"path\":\"{}\"}}",
            json_escape(&rec.mbid),
            json_escape(&rec.artist),
            json_escape(&rec.album),
            json_escape(&rec.title),
            rec.duration,
            json_escape(&rec.path),
        ));
    }
    let body = format!("[{}]\n", existing_raw.join(","));
    write_atomic(&idx_path, body.as_bytes(), 0o600)
}

fn trigger_reborn_scan() {
    let rebornctl = std::env::var("Y2_REBORNCTL_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/bin/rebornctl".to_string());
    if Path::new(&rebornctl).is_file() && Path::new("/run/reborn/control.sock").exists() {
        let _ = Command::new(rebornctl).arg("scan").output();
    }
}

// ------------------------------------------------------------ civil/POSIX TZ math

/// Parse `YYYY-MM-DD`, `YYYY-MM-DDTHH:MM:SS`, `YYYY-MM-DDTHH:MM:SSZ`, or
/// `YYYY-MM-DDTHH:MM:SS±HH:MM` into Unix epoch seconds.
pub fn parse_iso8601_epoch(input: &str, posix_tz: &str) -> Result<u64, String> {
    let s = input.trim();
    if s.len() < 10 {
        return Err(format!("invalid ISO-8601 date '{s}'"));
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' {
        return Err(format!("invalid ISO-8601 date '{s}'"));
    }
    let year: i32 = s[0..4]
        .parse()
        .map_err(|_| format!("invalid year in '{s}'"))?;
    let month: u32 = s[5..7]
        .parse()
        .map_err(|_| format!("invalid month in '{s}'"))?;
    let day: u32 = s[8..10]
        .parse()
        .map_err(|_| format!("invalid day in '{s}'"))?;
    validate_ymd(year, month, day)?;

    let (hour, min, sec, rest) = if s.len() == 10 {
        (0u32, 0u32, 0u32, "")
    } else if matches!(b[10], b'T' | b't' | b' ') && s.len() >= 19 {
        if b[13] != b':' || b[16] != b':' {
            return Err(format!("invalid ISO-8601 time '{s}'"));
        }
        let h: u32 = s[11..13].parse().map_err(|_| "invalid hour")?;
        let m: u32 = s[14..16].parse().map_err(|_| "invalid minute")?;
        let sec: u32 = s[17..19].parse().map_err(|_| "invalid second")?;
        if h > 23 || m > 59 || sec > 59 {
            return Err(format!("out-of-range time in '{s}'"));
        }
        (h, m, sec, &s[19..])
    } else {
        return Err(format!("invalid ISO-8601 datetime '{s}'"));
    };

    let days = days_from_civil(year, month, day);
    let wall_secs = days * 86_400 + i64::from(hour) * 3_600 + i64::from(min) * 60 + i64::from(sec);

    let utc_secs = if rest.is_empty() {
        local_wall_to_utc(wall_secs, posix_tz)
    } else if rest == "Z" || rest == "z" {
        wall_secs
    } else if rest.starts_with('+') || rest.starts_with('-') {
        let sign = if rest.starts_with('+') { 1i64 } else { -1i64 };
        let off = &rest[1..];
        let (oh, om) = if let Some((h, m)) = off.split_once(':') {
            (
                h.parse::<i64>().map_err(|_| "invalid tz offset hour")?,
                m.parse::<i64>().map_err(|_| "invalid tz offset minute")?,
            )
        } else if off.len() == 4 {
            (
                off[0..2]
                    .parse::<i64>()
                    .map_err(|_| "invalid tz offset hour")?,
                off[2..4]
                    .parse::<i64>()
                    .map_err(|_| "invalid tz offset minute")?,
            )
        } else {
            return Err(format!("invalid timezone offset in '{s}'"));
        };
        if oh > 23 || om > 59 {
            return Err(format!("out-of-range timezone offset in '{s}'"));
        }
        wall_secs - sign * (oh * 3_600 + om * 60)
    } else {
        return Err(format!("unexpected trailing timezone '{rest}' in '{s}'"));
    };

    if utc_secs < 0 {
        return Err(format!("date before Unix epoch: '{s}'"));
    }
    Ok(utc_secs as u64)
}

/// Format Unix epoch seconds as `YYYY-MM-DD` in the given POSIX timezone.
pub fn format_local_date(epoch: u64, posix_tz: &str) -> String {
    let offset = utc_to_local_offset(epoch as i64, posix_tz);
    let local = (epoch as i64).saturating_add(offset);
    let days = local.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn validate_ymd(year: i32, month: u32, day: u32) -> Result<(), String> {
    if !(1970..=2999).contains(&year) || !(1..=12).contains(&month) {
        return Err(format!("out-of-range date {year:04}-{month:02}-{day:02}"));
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day {
        return Err(format!("out-of-range date {year:04}-{month:02}-{day:02}"));
    }
    Ok(())
}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    ((y + i64::from(m <= 2)) as i32, m as u32, d as u32)
}

#[derive(Clone, Copy)]
struct DstRule {
    month: u32,
    week: u32,
    dow: u32, // 0 = Sunday .. 6 = Saturday
    hour: u32,
}

#[derive(Clone, Copy)]
struct PosixTz {
    /// Offset east of UTC in seconds (note POSIX sign is inverted: PST8 => -28800).
    std_offset: i64,
    dst: Option<(i64, DstRule, DstRule)>,
}

fn parse_posix_tz(spec: &str) -> PosixTz {
    let parts: Vec<&str> = spec.trim().split(',').collect();
    let head = parts[0];
    let bytes = head.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        i += 1;
    }
    let off_start = i;
    while i < bytes.len() && (bytes[i].is_ascii_digit() || matches!(bytes[i], b'+' | b'-' | b':')) {
        i += 1;
    }
    let std_hours = parse_posix_offset_secs(&head[off_start..i]).unwrap_or(0);
    // POSIX specifies hours WEST of UTC, so negate to get offset east of UTC.
    let std_offset = -std_hours;
    if parts.len() == 3 && i < bytes.len() {
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        let dst_offset = if j < bytes.len() {
            parse_posix_offset_secs(&head[j..])
                .map(|v| -v)
                .unwrap_or(std_offset + 3_600)
        } else {
            std_offset + 3_600
        };
        if let (Some(start), Some(end)) = (parse_m_rule(parts[1]), parse_m_rule(parts[2])) {
            return PosixTz {
                std_offset,
                dst: Some((dst_offset, start, end)),
            };
        }
    }
    PosixTz {
        std_offset,
        dst: None,
    }
}

fn parse_posix_offset_secs(s: &str) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') {
        (-1i64, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (1i64, r)
    } else {
        (1i64, s)
    };
    let mut it = rest.split(':');
    let h: i64 = it.next()?.parse().ok()?;
    let m: i64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let sec: i64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    Some(sign * (h * 3_600 + m * 60 + sec))
}

fn parse_m_rule(s: &str) -> Option<DstRule> {
    let rest = s.strip_prefix('M')?;
    let (date_part, hour) = match rest.split_once('/') {
        Some((d, t)) => {
            let h = t.split(':').next()?.parse::<u32>().ok()?;
            (d, h)
        }
        None => (rest, 2),
    };
    let mut it = date_part.split('.');
    let month: u32 = it.next()?.parse().ok()?;
    let week: u32 = it.next()?.parse().ok()?;
    let dow: u32 = it.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=5).contains(&week) || dow > 6 {
        return None;
    }
    Some(DstRule {
        month,
        week,
        dow,
        hour,
    })
}

fn rule_utc_transition(year: i32, rule: DstRule, pre_offset: i64) -> i64 {
    let first_days = days_from_civil(year, rule.month, 1);
    // 1970-01-01 was Thursday (4).
    let first_dow = (first_days + 4).rem_euclid(7) as u32;
    let first_match_day = 1 + ((rule.dow + 7 - first_dow) % 7);
    let mut day = first_match_day + (rule.week - 1) * 7;
    let max_day = days_in_month(year, rule.month);
    if day > max_day {
        day -= 7;
    }
    let wall = days_from_civil(year, rule.month, day) * 86_400 + i64::from(rule.hour) * 3_600;
    wall - pre_offset
}

fn utc_to_local_offset(utc_secs: i64, posix_tz: &str) -> i64 {
    let tz = parse_posix_tz(posix_tz);
    let Some((dst_offset, start, end)) = tz.dst else {
        return tz.std_offset;
    };
    let (year, _, _) = civil_from_days(utc_secs.div_euclid(86_400));
    let start_utc = rule_utc_transition(year, start, tz.std_offset);
    let end_utc = rule_utc_transition(year, end, dst_offset);
    let in_dst = if start_utc < end_utc {
        utc_secs >= start_utc && utc_secs < end_utc
    } else {
        // Southern hemisphere (e.g., Sydney): DST spans New Year.
        utc_secs >= start_utc || utc_secs < end_utc
    };
    if in_dst {
        dst_offset
    } else {
        tz.std_offset
    }
}

fn local_wall_to_utc(wall_secs: i64, posix_tz: &str) -> i64 {
    let tz = parse_posix_tz(posix_tz);
    let guess = wall_secs - tz.std_offset;
    let offset = utc_to_local_offset(guess, posix_tz);
    wall_secs - offset
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root = std::env::temp_dir().join(format!(
            "y2allen-gifts-test-{suffix}-{}-{}",
            std::process::id(),
            unix_now_secs()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("data/gifts/drops")).unwrap();
        fs::create_dir_all(root.join("data/gifts/vault_skins")).unwrap();
        fs::create_dir_all(root.join("data/system")).unwrap();
        fs::create_dir_all(root.join("sd/.gift_vault")).unwrap();
        fs::create_dir_all(root.join("sd/Gift")).unwrap();
        fs::create_dir_all(root.join("run")).unwrap();
        fs::write(root.join("data/system/timezone"), "America/Los_Angeles\n").unwrap();
        StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        }
    }

    fn set_clock(paths: &StoragePaths, epoch: u64, valid: bool) {
        let payload = format!(
            "{{\"clock_sane\":{valid},\"tls_ready\":{valid},\"source\":\"ntp\",\"epoch\":{epoch}}}\n"
        );
        fs::write(paths.time_status_file(), payload).unwrap();
    }

    #[test]
    fn iso8601_and_pst_pdt_transitions_match_expected_utc() {
        let la = "PST8PDT,M3.2.0,M11.1.0";
        // 2026-12-25 00:00:00 PST (-08:00) == 2026-12-25 08:00:00 UTC.
        let xmas_pst = parse_iso8601_epoch("2026-12-25", la).unwrap();
        let xmas_utc = parse_iso8601_epoch("2026-12-25T08:00:00Z", la).unwrap();
        assert_eq!(xmas_pst, xmas_utc);
        assert_eq!(format_local_date(xmas_pst, la), "2026-12-25");
        assert_eq!(format_local_date(xmas_pst - 1, la), "2026-12-24");

        // 2027-07-04 00:00:00 PDT (-07:00) == 2027-07-04 07:00:00 UTC.
        let jul_pdt = parse_iso8601_epoch("2027-07-04", la).unwrap();
        let jul_utc = parse_iso8601_epoch("2027-07-04T07:00:00Z", la).unwrap();
        assert_eq!(jul_pdt, jul_utc);

        // Explicit offset parsing.
        assert_eq!(
            parse_iso8601_epoch("2026-12-25T00:00:00-08:00", "UTC0").unwrap(),
            xmas_utc
        );
    }

    #[test]
    fn locked_drops_never_leak_and_unlock_promotes_vault_playlist_and_skin() {
        let paths = temp_paths("unlock");
        let la = "PST8PDT,M3.2.0,M11.1.0";
        let secret_uuid = "a1b2c3d4-e5f6-7890-abcd-ef0123456789.flac";
        fs::write(paths.sd_gift_vault_dir().join(secret_uuid), b"FAKEFLAC").unwrap();
        fs::create_dir_all(paths.sd_gift_dir().join("Open")).unwrap();
        fs::write(paths.sd_gift_dir().join("Open/02 Open.flac"), b"OPEN").unwrap();

        let skin_src = paths.gifts_vault_skins_dir().join("gta-vi-neon");
        fs::create_dir_all(&skin_src).unwrap();
        fs::write(
            skin_src.join("skin.json"),
            b"{\"format\":1,\"name\":\"GTA VI\"}",
        )
        .unwrap();

        let manifest = r##"{
            "schema_version": 1,
            "drop_id": "ch01-xmas",
            "revision": 1,
            "kind": "chapter",
            "title": "Vice City Dawn",
            "subtitle": "Chapter 01",
            "liner_note": "Merry Christmas!",
            "accent_hex": "#FF5EA8",
            "unlock_at": "2026-12-25",
            "tracks": [
                {
                    "hide_until_unlock": true,
                    "vault_file": "a1b2c3d4-e5f6-7890-abcd-ef0123456789.flac",
                    "public_relpath": "Gift/Vice City Dawn/01 Secret Intro.flac",
                    "artist": "Allen Radio",
                    "title": "Secret Intro",
                    "duration": 42
                },
                {
                    "hide_until_unlock": false,
                    "public_relpath": "Gift/Open/02 Open.flac",
                    "artist": "Open Artist",
                    "title": "Open Song",
                    "duration": 180
                }
            ],
            "skin": {"id": "gta-vi-neon", "name": "GTA VI Neon"}
        }"##;
        fs::write(paths.gifts_drops_dir().join("ch01-xmas.json"), manifest).unwrap();

        // 1. Before unlock date (and even with invalid clock): zero spoilers in check/list!
        let before = parse_iso8601_epoch("2026-12-24T23:59:59", la).unwrap();
        set_clock(&paths, before, true);
        let pre = check_and_unlock(&paths, false).unwrap();
        assert_eq!(pre.drops.len(), 0);
        assert_eq!(pre.newly_unlocked, 0);
        let pre_json = pre.to_json();
        assert!(!pre_json.contains("Vice City Dawn"));
        assert!(!pre_json.contains("ch01-xmas"));
        assert!(paths.sd_gift_vault_dir().join(secret_uuid).is_file());
        assert!(!paths.sd_root.join("Skins/gta-vi-neon").exists());

        // 2. Dry-run for future date reports unlock without mutating vault!
        let dry = dry_run_evaluate(
            &paths,
            parse_iso8601_epoch("2026-12-25", la).unwrap(),
            la,
            None,
        );
        assert_eq!(dry.would_unlock.len(), 1);
        assert!(dry.validation_errors.is_empty());
        assert!(paths.sd_gift_vault_dir().join(secret_uuid).is_file());
        assert!(!state_file(&paths).exists());

        // 3. Invalid clock after unlock date must NOT misfire!
        let after = parse_iso8601_epoch("2026-12-25T00:00:01", la).unwrap();
        set_clock(&paths, after, false);
        let invalid = check_and_unlock(&paths, false).unwrap();
        assert!(!invalid.time_valid);
        assert_eq!(invalid.drops.len(), 0);
        assert!(paths.sd_gift_vault_dir().join(secret_uuid).is_file());

        // 4. Valid clock past local midnight unlocks, promotes track + skin + M3U8 + gift_index!
        set_clock(&paths, after, true);
        let unlocked = check_and_unlock(&paths, false).unwrap();
        assert!(unlocked.time_valid);
        assert_eq!(unlocked.newly_unlocked, 1);
        assert_eq!(unlocked.unseen_count(), 1);
        assert_eq!(unlocked.drops.len(), 1);
        assert!(!paths.sd_gift_vault_dir().join(secret_uuid).exists());
        assert!(paths
            .sd_root
            .join("Gift/Vice City Dawn/01 Secret Intro.flac")
            .is_file());
        let pl = paths.sd_root.join("Gift/Playlists/Vice City Dawn.m3u8");
        assert!(pl.is_file());
        let pl_text = fs::read_to_string(&pl).unwrap();
        assert!(pl_text.contains("../Vice City Dawn/01 Secret Intro.flac"));
        assert!(pl_text.contains("../Open/02 Open.flac"));
        assert!(paths.sd_root.join("Skins/gta-vi-neon/skin.json").is_file());
        assert!(!skin_src.exists());
        assert!(fs::read_to_string(paths.gift_index_file())
            .unwrap()
            .contains("01 Secret Intro.flac"));

        // 5. mark-seen sets seen=true and persists across re-checks!
        let seen = mark_seen(&paths, "ch01-xmas").unwrap();
        assert_eq!(seen.unseen_count(), 0);
        assert!(list_unlocked(&paths).drops[0].seen);

        // 6. Revision bump without notify_on_revision updates liner_note without resetting seen.
        let rev2 = manifest
            .replace("\"revision\": 1", "\"revision\": 2")
            .replace("Merry Christmas!", "Updated liner note!");
        fs::write(paths.gifts_drops_dir().join("ch01-xmas.json"), rev2).unwrap();
        let after_rev = check_and_unlock(&paths, false).unwrap();
        assert_eq!(after_rev.unseen_count(), 0);
        assert_eq!(after_rev.drops[0].revision, 2);
        assert_eq!(after_rev.drops[0].liner_note, "Updated liner note!");

        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn shared_vault_track_unlocks_with_earliest_drop_cleanly() {
        let paths = temp_paths("shared");
        let uuid = "shared-track.flac";
        fs::write(paths.sd_gift_vault_dir().join(uuid), b"SHARED").unwrap();
        let m1 = r#"{"drop_id":"d1","title":"First","unlock_at":"2026-12-25","kind":"playlist","tracks":[{"hide_until_unlock":true,"vault_file":"shared-track.flac","public_relpath":"Gift/Shared/track.flac","title":"Shared"}]}"#;
        let m2 = r#"{"drop_id":"d2","title":"Second","unlock_at":"2027-01-01","kind":"playlist","tracks":[{"hide_until_unlock":true,"vault_file":"shared-track.flac","public_relpath":"Gift/Second/track.flac","title":"Shared"}]}"#;
        fs::write(paths.gifts_drops_dir().join("d1.json"), m1).unwrap();
        fs::write(paths.gifts_drops_dir().join("d2.json"), m2).unwrap();

        set_clock(
            &paths,
            parse_iso8601_epoch("2026-12-26", "UTC0").unwrap(),
            true,
        );
        assert_eq!(check_and_unlock(&paths, false).unwrap().drops.len(), 1);
        assert!(paths.sd_root.join("Gift/Shared/track.flac").is_file());

        // Second drop resolves to d1's promoted path even though its manifest named a different one.
        set_clock(
            &paths,
            parse_iso8601_epoch("2027-01-02", "UTC0").unwrap(),
            true,
        );
        assert_eq!(check_and_unlock(&paths, false).unwrap().drops.len(), 2);
        let pl2 = fs::read_to_string(paths.sd_root.join("Gift/Playlists/Second.m3u8")).unwrap();
        assert!(pl2.contains("../Shared/track.flac"));
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn path_traversal_in_manifest_is_rejected() {
        assert!(validate_relative_subpath("../escape.flac", "vault_file").is_err());
        assert!(validate_relative_subpath("/etc/passwd", "public_relpath").is_err());
        assert!(!is_valid_drop_id("../bad"));
        assert!(!is_valid_skin_id(".hidden"));
    }

    #[test]
    fn plays_milestone_unlocks_even_with_invalid_clock() {
        let paths = temp_paths("milestone_plays");
        let uuid = "m1-track.flac";
        fs::write(paths.sd_gift_vault_dir().join(uuid), b"FAKE").unwrap();
        let manifest = r#"{"drop_id":"ms-5","title":"Five Plays","kind":"playlist","milestone":"plays:5","tracks":[{"hide_until_unlock":true,"vault_file":"m1-track.flac","public_relpath":"Gift/Five/01.flac","title":"One"}]}"#;
        fs::write(paths.gifts_drops_dir().join("ms-5.json"), manifest).unwrap();

        // Clock is invalid (e.g. offline before NTP sync)
        set_clock(
            &paths,
            parse_iso8601_epoch("2026-12-23", "UTC0").unwrap(),
            false,
        );
        fs::create_dir_all(paths.reborn_play_stats_file().parent().unwrap()).unwrap();

        // 0 plays -> still locked
        let r0 = check_and_unlock(&paths, false).unwrap();
        assert!(!r0.time_valid);
        assert_eq!(r0.drops.len(), 0);

        // 4 plays -> still locked
        fs::write(
            paths.reborn_play_stats_file(),
            r#"{"seq":4,"songs":{"/a.flac":{"plays":2,"last":2},"/b.flac":{"plays":2,"last":4}}}"#,
        )
        .unwrap();
        let r4 = check_and_unlock(&paths, false).unwrap();
        assert_eq!(r4.drops.len(), 0);

        // 5 plays -> unlocks offline!
        fs::write(
            paths.reborn_play_stats_file(),
            r#"{"seq":5,"songs":{"/a.flac":{"plays":3,"last":5},"/b.flac":{"plays":2,"last":4}}}"#,
        )
        .unwrap();
        let r5 = check_and_unlock(&paths, false).unwrap();
        assert_eq!(r5.newly_unlocked, 1);
        assert_eq!(r5.drops.len(), 1);
        assert!(paths.sd_root.join("Gift/Five/01.flac").is_file());
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn extra_playlists_emits_multiple_m3u8_from_single_drop() {
        let paths = temp_paths("extra_pl");
        fs::write(paths.sd_gift_vault_dir().join("t0.flac"), b"A").unwrap();
        fs::write(paths.sd_gift_vault_dir().join("t1.flac"), b"B").unwrap();
        let manifest = r#"{
            "drop_id": "combo",
            "title": "Combo Drop",
            "kind": "playlist",
            "unlock_at": "2026-12-25T07:00:00",
            "playlist_name": "Combo Drop",
            "tracks": [
                {"hide_until_unlock": true, "vault_file": "t0.flac", "public_relpath": "Gift/P1/01.flac", "artist": "A", "title": "One", "duration": 100},
                {"hide_until_unlock": true, "vault_file": "t1.flac", "public_relpath": "Gift/P2/02.flac", "artist": "B", "title": "Two", "duration": 120}
            ],
            "extra_playlists": [
                {"name": "Part One", "track_indices": [0]},
                {"name": "Part Two", "track_indices": [1]}
            ]
        }"#;
        fs::write(paths.gifts_drops_dir().join("combo.json"), manifest).unwrap();
        set_clock(
            &paths,
            parse_iso8601_epoch("2026-12-25T16:00:00", "UTC0").unwrap(),
            true,
        );
        let res = check_and_unlock(&paths, false).unwrap();
        assert_eq!(res.drops.len(), 1);
        let main_pl =
            fs::read_to_string(paths.sd_root.join("Gift/Playlists/Combo Drop.m3u8")).unwrap();
        let p1 = fs::read_to_string(paths.sd_root.join("Gift/Playlists/Part One.m3u8")).unwrap();
        let p2 = fs::read_to_string(paths.sd_root.join("Gift/Playlists/Part Two.m3u8")).unwrap();
        assert!(main_pl.contains("../P1/01.flac") && main_pl.contains("../P2/02.flac"));
        assert!(p1.contains("../P1/01.flac") && !p1.contains("../P2/02.flac"));
        assert!(p2.contains("../P2/02.flac") && !p2.contains("../P1/01.flac"));
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
