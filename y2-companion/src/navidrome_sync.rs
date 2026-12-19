//! Navidrome two-tier sync orchestrator, scrobble/star queues, playlist writer, and CLI entrypoints.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use crate::logging::log_event;
use crate::navidrome_budget::{
    compute_plan, load_gift_index, load_local_play_stats, matches_gift_entry, normalize_meta,
    GiftEntry, PlanFailureState, PlannedOpKind, StorageBudget, SyncMode, SyncPlan,
    MIN_BUFFER_BYTES,
};
use crate::navidrome_client::{ClientError, NavidromeClient, RemotePlaylist, RemoteTrack};
use crate::navidrome_config::{
    ensure_default_config_if_missing, format_bytes_human, is_in_quiet_hours,
    load_pending_gift_events, load_scrobble_queue, load_star_queue, sanitize_filename_component,
    save_pending_gift_events, save_scrobble_queue, save_star_queue, LastSyncSummary,
    LiveSyncProgress, NavidromeConfig, PendingGiftEvent, QueuedScrobble, QueuedStar, SyncState,
    SyncedPlaylistRecord, SyncedTrackRecord, TranscodeCodec,
};
use crate::probe::upsert_flat_toml;
use crate::storage::{
    is_pid_alive, json_escape, json_get_str, read_pid_file, stop_pid_file, unix_now_secs,
    write_atomic, write_pid_file, StoragePaths,
};
use crate::tailscale;
use crate::time_gate;
use crate::travel;
use crate::wakelock::{ActivityLease, SdWriteLease, SyncLock};

/// Handle `y2-companion sync navidrome [--dry-run|--allow-once|--enable-auto|--force-aggressive|--auto]`.
pub fn cmd_sync_navidrome(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    let mut dry_run = false;
    let mut mode = SyncMode::Normal;
    for arg in args {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "--allow-once" => mode = SyncMode::AllowOnce,
            "--enable-auto" => mode = SyncMode::EnableAuto,
            "--force-aggressive" => mode = SyncMode::ForceAggressive,
            "--auto" => mode = SyncMode::AutoWallCharge,
            "--help" | "-h" => {
                println!("Usage: y2-companion sync navidrome [--dry-run] [--allow-once|--enable-auto|--force-aggressive|--auto]");
                return Ok(());
            }
            other => return Err(format!("unknown sync navidrome option: {other}")),
        }
    }

    execute_sync(paths, mode, dry_run)
}

/// Handle `y2-companion navidrome <status|set|plan|start|cancel> ...` (used by `y2-platform` & UI).
pub fn cmd_navidrome(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    let action = args.first().map(String::as_str).unwrap_or("status");
    match action {
        "status" => {
            println!("{}", build_status_json(paths, None));
            Ok(())
        }
        "set" => {
            let key = args
                .get(1)
                .ok_or_else(|| "Usage: y2-companion navidrome set <key> <value>".to_string())?;
            let val = args
                .get(2)
                .ok_or_else(|| "Usage: y2-companion navidrome set <key> <value>".to_string())?;
            ensure_default_config_if_missing(paths)?;
            NavidromeConfig::update_key(paths, key, val)?;
            println!("{}", build_status_json(paths, None));
            Ok(())
        }
        "plan" => {
            let plan_json = run_plan_only(paths)?;
            println!("{plan_json}");
            Ok(())
        }
        "start" => {
            let mode_arg = args.get(1).map(String::as_str).unwrap_or("normal");
            let flag = match mode_arg {
                "normal" => None,
                "allow_once" | "--allow-once" => Some("--allow-once"),
                "enable_auto" | "--enable-auto" => Some("--enable-auto"),
                "force_aggressive" | "--force-aggressive" => Some("--force-aggressive"),
                other => return Err(format!("unknown navidrome start mode: {other}")),
            };
            start_background_sync(paths, flag)?;
            println!("{}", build_status_json(paths, None));
            Ok(())
        }
        "cancel" => {
            cancel_sync(paths);
            println!("{}", build_status_json(paths, None));
            Ok(())
        }
        "--help" | "-h" => {
            println!("Usage: y2-companion navidrome <status|set <k> <v>|plan|start [mode]|cancel>");
            Ok(())
        }
        other => Err(format!("unknown navidrome subcommand: {other}")),
    }
}

/// Called by `y2-companion event wall-charge` when Wi-Fi is online and Travel Mode is off.
pub fn run_auto_wall_charge(paths: &StoragePaths) -> Result<(), String> {
    let cfg = NavidromeConfig::load(paths);
    if !cfg.is_configured() || !cfg.auto_sync_on_charge {
        return Ok(());
    }
    let clock = time_gate::evaluate(paths, false);
    let now = unix_now_secs();
    if is_in_quiet_hours(&cfg.quiet_hours, now, &clock.timezone) {
        log_event(
            paths,
            "INFO",
            "navidrome",
            "wall-charge auto-sync deferred: inside quiet_hours window",
        );
        return Ok(());
    }
    match execute_sync(paths, SyncMode::AutoWallCharge, false) {
        Ok(()) => Ok(()),
        Err(err) => {
            log_event(
                paths,
                "WARN",
                "navidrome",
                &format!("wall-charge auto-sync skipped: {err}"),
            );
            Ok(())
        }
    }
}

fn start_background_sync(paths: &StoragePaths, mode_flag: Option<&str>) -> Result<(), String> {
    if let Some(pid) = read_pid_file(&paths.navidrome_sync_pid_file()) {
        if is_pid_alive(pid) {
            return Ok(());
        }
    }
    if travel::read_state(paths).travel_mode {
        return Err("Travel / Offline Mode is enabled".to_string());
    }
    let cfg = NavidromeConfig::load(paths);
    if !cfg.is_configured() {
        return Err("Navidrome is not configured — open Home Lab Setup (QR)".to_string());
    }
    let _ = fs::remove_file(navidrome_cancel_flag(paths));

    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/sbin/y2-companion"));
    let mut cmd = Command::new(exe);
    cmd.args(["sync", "navidrome"]);
    if let Some(flag) = mode_flag {
        cmd.arg(flag);
    }
    if let Ok(d) = std::env::var("Y2_DATA_ROOT") {
        cmd.env("Y2_DATA_ROOT", d);
    }
    if let Ok(s) = std::env::var("Y2_SD_ROOT") {
        cmd.env("Y2_SD_ROOT", s);
    }
    if let Ok(r) = std::env::var("Y2_RUN_ROOT") {
        cmd.env("Y2_RUN_ROOT", r);
    }

    let progress = LiveSyncProgress {
        state: "running".to_string(),
        phase: "starting".to_string(),
        message: "Connecting to Navidrome…".to_string(),
        ..Default::default()
    };
    progress.write(paths);

    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to spawn sync worker: {e}"))?;
    write_pid_file(&paths.navidrome_sync_pid_file(), child.id())?;
    Ok(())
}

fn cancel_sync(paths: &StoragePaths) {
    if let Ok(()) = fs::create_dir_all(&paths.run_root) {
        let _ = write_atomic(&navidrome_cancel_flag(paths), b"1\n", 0o644);
    }
    stop_pid_file(&paths.navidrome_sync_pid_file());
    cleanup_staging(&paths.sd_staging_dir());
    let progress = LiveSyncProgress {
        state: "cancelled".to_string(),
        phase: "cancelled".to_string(),
        message: "Sync cancelled — completed tracks kept".to_string(),
        ..Default::default()
    };
    progress.write(paths);
}

fn navidrome_cancel_flag(paths: &StoragePaths) -> PathBuf {
    paths.run_root.join("navidrome-cancel")
}

fn is_cancel_requested(paths: &StoragePaths) -> bool {
    navidrome_cancel_flag(paths).exists()
}

pub fn compute_storage_budget(paths: &StoragePaths, cfg: &NavidromeConfig) -> StorageBudget {
    let sd_mounted = paths.sd_root.is_dir() && is_sd_mounted_or_test(paths);
    if !sd_mounted {
        return StorageBudget::compute(0, 0, 0, 0, 0, 0, 0, 0, cfg, false);
    }
    let (total_bytes, free_bytes) = df_bytes(&paths.sd_root).unwrap_or((0, 0));
    let music_bytes = dir_bytes(&paths.sd_music_dir());
    let gift_bytes =
        dir_bytes(&paths.sd_gift_dir()).saturating_add(dir_bytes(&paths.sd_gift_vault_dir()));
    let podcasts_bytes = dir_bytes(&paths.sd_podcasts_dir());
    let staging_bytes = dir_bytes(&paths.sd_staging_dir());
    let state = SyncState::load(paths).unwrap_or_default();
    let tier1_bytes: u64 = state
        .tracks
        .iter()
        .filter(|t| t.tier == "tier1")
        .map(|t| t.local_bytes)
        .sum();
    let tier2_bytes: u64 = state
        .tracks
        .iter()
        .filter(|t| t.tier == "tier2")
        .map(|t| t.local_bytes)
        .sum();

    StorageBudget::compute(
        total_bytes,
        free_bytes,
        gift_bytes,
        podcasts_bytes,
        music_bytes,
        staging_bytes,
        tier1_bytes,
        tier2_bytes,
        cfg,
        true,
    )
}

pub fn build_status_json(paths: &StoragePaths, plan_override: Option<&SyncPlan>) -> String {
    let cfg = NavidromeConfig::load(paths);
    let budget = compute_storage_budget(paths, &cfg);
    let mut progress = LiveSyncProgress::load(paths);
    let sync_pid_alive = read_pid_file(&paths.navidrome_sync_pid_file()).is_some_and(is_pid_alive);
    if progress.state == "running" && !sync_pid_alive {
        progress.state = "idle".to_string();
    }
    let last = LastSyncSummary::load(paths);
    let state = SyncState::load(paths).unwrap_or_default();
    let ts = tailscale::query_status(paths);

    let (
        plan_state,
        plan_msg,
        plan_add,
        plan_up,
        plan_down,
        plan_evict,
        plan_del,
        plan_dl,
        plan_forced,
        plan_overflow,
        plan_free,
        plan_gift_dedup,
        plan_active_prot,
    ) = if let Some(p) = plan_override {
        (
            p.failure_state.as_str(),
            p.message.as_str(),
            p.add_count,
            p.upgrade_count,
            p.downgrade_count,
            p.evict_count,
            p.delete_count,
            p.bytes_to_download,
            p.forced_can_fit,
            p.overflow_bytes,
            p.bytes_to_free,
            p.gift_dedup_count,
            p.active_protected_count,
        )
    } else {
        ("idle", "", 0, 0, 0, 0, 0, 0, false, 0, 0, 0, 0)
    };

    format!(
        "{{\"configured\":{},\"url\":\"{}\",\"username\":\"{}\",\"tailscale_connected\":{},\"auto_sync_on_charge\":{},\"auto_downgrade_evict\":{},\"scrobble_enabled\":{},\"star_sync_enabled\":{},\"tier1_percent\":{},\"tier2_quality\":\"{}\",\"tier2_quality_label\":\"{}\",\"tier2_est_hours\":{},\"tracked_count\":{},\"budget\":{{\"sd_mounted\":{},\"total_bytes\":{},\"free_bytes\":{},\"gift_bytes\":{},\"buffer_bytes\":{},\"podcasts_bytes\":{},\"music_pool_bytes\":{},\"tier1_target_bytes\":{},\"tier2_target_bytes\":{},\"current_music_bytes\":{},\"current_tier1_bytes\":{},\"current_tier2_bytes\":{}}},\"progress\":{},\"last_sync\":{},\"notice\":\"{}\",\"plan\":{{\"failure_state\":\"{}\",\"message\":\"{}\",\"add\":{},\"upgrade\":{},\"downgrade\":{},\"evict\":{},\"delete\":{},\"bytes_to_download\":{},\"forced_can_fit\":{},\"overflow_bytes\":{},\"bytes_to_free\":{},\"gift_dedup_count\":{},\"active_protected_count\":{}}}}}",
        cfg.is_configured(),
        json_escape(&cfg.url),
        json_escape(&cfg.username),
        ts.connected,
        cfg.auto_sync_on_charge,
        cfg.auto_downgrade_evict,
        cfg.scrobble_enabled,
        cfg.star_sync_enabled,
        cfg.tier1_percent,
        json_escape(cfg.tier2_quality.as_key()),
        json_escape(cfg.tier2_quality.label()),
        budget.tier2_est_hours,
        state.tracks.len(),
        budget.sd_mounted,
        budget.total_bytes,
        budget.free_bytes,
        budget.gift_bytes,
        budget.buffer_bytes,
        budget.podcasts_bytes,
        budget.music_pool_bytes,
        budget.tier1_target_bytes,
        budget.tier2_target_bytes,
        budget.current_music_bytes,
        budget.current_tier1_bytes,
        budget.current_tier2_bytes,
        progress.to_json(),
        last.to_json(),
        json_escape(&state.last_codec_fallback_notice),
        json_escape(plan_state),
        json_escape(plan_msg),
        plan_add,
        plan_up,
        plan_down,
        plan_evict,
        plan_del,
        plan_dl,
        plan_forced,
        plan_overflow,
        plan_free,
        plan_gift_dedup,
        plan_active_prot
    )
}

/// Pre-flight check used by the UI before executing a sync (`y2-companion navidrome plan`).
pub fn run_plan_only(paths: &StoragePaths) -> Result<String, String> {
    if travel::read_state(paths).travel_mode {
        return Ok(build_status_with_failure(
            paths,
            "server_unreachable",
            "Travel / Offline Mode is enabled",
            false,
        ));
    }
    let cfg = NavidromeConfig::load(paths);
    if !cfg.is_configured() {
        return Ok(build_status_with_failure(
            paths,
            "auth_proxy_blocked",
            "Navidrome is not configured — open Home Lab Setup (QR)",
            false,
        ));
    }
    let budget = compute_storage_budget(paths, &cfg);
    if !budget.sd_mounted {
        return Ok(build_status_with_failure(
            paths,
            "storage_low",
            "No SD card mounted at /media/sd",
            false,
        ));
    }
    if budget.free_bytes < MIN_BUFFER_BYTES {
        return Ok(build_status_with_failure(
            paths,
            "storage_low",
            &format!(
                "Sync paused — free space below {} floor",
                format_bytes_human(MIN_BUFFER_BYTES)
            ),
            false,
        ));
    }

    let ts = tailscale::query_status(paths);
    let mut client = NavidromeClient::new(&cfg, ts.connected);
    if let Err(err) = client.ping() {
        return Ok(build_status_with_failure(
            paths,
            err.failure_state(),
            err.message(),
            false,
        ));
    }
    let playlists = match client.fetch_playlists() {
        Ok(p) => p,
        Err(err) => {
            return Ok(build_status_with_failure(
                paths,
                err.failure_state(),
                err.message(),
                false,
            ));
        }
    };
    let (starred_songs, starred_albums) = match client.fetch_starred2() {
        Ok(s) => s,
        Err(err) => {
            return Ok(build_status_with_failure(
                paths,
                err.failure_state(),
                err.message(),
                false,
            ));
        }
    };
    let catalog = match client.fetch_catalog() {
        Ok(c) => c,
        Err(err) => {
            return Ok(build_status_with_failure(
                paths,
                err.failure_state(),
                err.message(),
                false,
            ));
        }
    };

    let state = SyncState::load(paths)?;
    let gift_entries = load_gift_index(paths);
    let local_plays = load_local_play_stats(paths);
    let active_path = query_active_playback_path();
    let codec = TranscodeCodec::from_quality(cfg.tier2_quality);
    let plan = compute_plan(
        paths,
        &cfg,
        &budget,
        &state,
        &catalog,
        &playlists,
        &starred_songs,
        &starred_albums,
        &gift_entries,
        &local_plays,
        active_path.as_deref(),
        codec,
        SyncMode::Normal,
    );
    Ok(build_status_json(paths, Some(&plan)))
}

fn build_status_with_failure(
    paths: &StoragePaths,
    failure_state: &str,
    message: &str,
    forced_can_fit: bool,
) -> String {
    let synthetic = SyncPlan {
        failure_state: match failure_state {
            "quota_full" => PlanFailureState::QuotaFull,
            "pinned_overflow" => PlanFailureState::PinnedOverflow,
            "storage_overflow" => PlanFailureState::StorageOverflow,
            "storage_low" => PlanFailureState::StorageLow,
            _ => PlanFailureState::None,
        },
        message: message.to_string(),
        overflow_bytes: 0,
        forced_can_fit,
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
        kept_records: Vec::new(),
    };
    let raw = build_status_json(paths, Some(&synthetic));
    if matches!(
        failure_state,
        "server_unreachable" | "auth_proxy_blocked" | "api_error" | "storage_low"
    ) {
        // Patch the synthetic plan failure_state string cleanly for client errors.
        return raw.replacen(
            &format!("\"failure_state\":\"{}\"", synthetic.failure_state.as_str()),
            &format!("\"failure_state\":\"{}\"", json_escape(failure_state)),
            1,
        );
    }
    raw
}

/// Full atomic sync execution (`y2-companion sync navidrome`).
pub fn execute_sync(paths: &StoragePaths, mode: SyncMode, dry_run: bool) -> Result<(), String> {
    if travel::read_state(paths).travel_mode {
        return finish_with_error(
            paths,
            mode,
            "server_unreachable",
            "Travel / Offline Mode is enabled",
            dry_run,
        );
    }
    let mut cfg = NavidromeConfig::load(paths);
    if !cfg.is_configured() {
        return finish_with_error(
            paths,
            mode,
            "auth_proxy_blocked",
            "Navidrome is not configured",
            dry_run,
        );
    }
    if mode == SyncMode::EnableAuto && !dry_run {
        if let Err(err) = NavidromeConfig::update_key(paths, "auto_downgrade_evict", "true") {
            return finish_with_error(paths, mode, "api_error", &err, dry_run);
        }
        cfg.auto_downgrade_evict = true;
    }

    let _activity = match ActivityLease::acquire(paths, "NetworkTransfer") {
        Ok(lease) => lease,
        Err(err) => return finish_with_error(paths, mode, "api_error", &err, dry_run),
    };
    let _sync_lock = match SyncLock::try_acquire(paths) {
        Ok(lock) => lock,
        Err(err) => return finish_with_error(paths, mode, "api_error", &err, dry_run),
    };
    let mut _sd_lease = if dry_run {
        None
    } else {
        match SdWriteLease::acquire(600) {
            Ok(lease) => Some(lease),
            Err(err) => return finish_with_error(paths, mode, "storage_low", &err, dry_run),
        }
    };
    let mut lease_acquired_at = Instant::now();

    let budget = compute_storage_budget(paths, &cfg);
    if !budget.sd_mounted {
        return finish_with_error(
            paths,
            mode,
            "storage_low",
            "No SD card mounted at /media/sd",
            dry_run,
        );
    }
    if budget.free_bytes < MIN_BUFFER_BYTES {
        return finish_with_error(
            paths,
            mode,
            "storage_low",
            &format!(
                "Sync paused — free space below {} floor",
                format_bytes_human(MIN_BUFFER_BYTES)
            ),
            dry_run,
        );
    }

    let write_prog = |phase: &str,
                      current: usize,
                      total: usize,
                      bytes_done: u64,
                      bytes_total: u64,
                      track: &str,
                      msg: &str| {
        if !dry_run {
            LiveSyncProgress {
                state: "running".to_string(),
                phase: phase.to_string(),
                current,
                total,
                bytes_done,
                bytes_total,
                current_track: track.to_string(),
                message: msg.to_string(),
            }
            .write(paths);
        }
    };

    write_prog("connecting", 0, 0, 0, 0, "", "Connecting to Navidrome…");

    let ts = tailscale::query_status(paths);
    let mut client = NavidromeClient::new(&cfg, ts.connected);
    if let Err(err) = client.ping() {
        return finish_with_error(paths, mode, err.failure_state(), err.message(), dry_run);
    }

    write_prog("catalog", 0, 0, 0, 0, "", "Loading playlists & library…");
    let playlists = match client.fetch_playlists() {
        Ok(p) => p,
        Err(err) => {
            return finish_with_error(paths, mode, err.failure_state(), err.message(), dry_run)
        }
    };
    let (mut starred_songs, starred_albums) = match client.fetch_starred2() {
        Ok(s) => s,
        Err(err) => {
            return finish_with_error(paths, mode, err.failure_state(), err.message(), dry_run)
        }
    };
    let catalog = match client.fetch_catalog() {
        Ok(c) => c,
        Err(err) => {
            return finish_with_error(paths, mode, err.failure_state(), err.message(), dry_run)
        }
    };

    let mut state = SyncState::load(paths)?;
    let gift_entries = load_gift_index(paths);

    // Flush offline queues BEFORE computing priorities so latest listening & stars feed into Tier 1!
    if !dry_run {
        write_prog("queues", 0, 0, 0, 0, "", "Syncing play history & stars…");
        flush_offline_queues(
            paths,
            &cfg,
            &client,
            &catalog,
            &gift_entries,
            &mut state,
            &mut starred_songs,
        );
    }

    // Re-evaluate budget & Tier 2 codec probe before planning.
    let mut tier2_codec = TranscodeCodec::from_quality(cfg.tier2_quality);
    let mut fallback_notice = String::new();
    if !dry_run {
        if let Some(sample_song) = catalog.first() {
            match client.probe_transcode(
                &sample_song.id,
                cfg.tier2_quality,
                &paths.sd_staging_dir(),
            ) {
                Ok((selected, notice)) => {
                    tier2_codec = selected;
                    if let Some(n) = notice {
                        fallback_notice = n;
                    }
                }
                Err(err) => {
                    // Only fail if we actually need Tier 2 transcoding; keep going for probe-free test or pure Tier 1.
                    log_event(
                        paths,
                        "WARN",
                        "navidrome",
                        &format!("transcode probe warning: {}", err.message()),
                    );
                }
            }
        }
    }

    let local_plays = load_local_play_stats(paths);
    let active_path = query_active_playback_path();
    let plan = compute_plan(
        paths,
        &cfg,
        &budget,
        &state,
        &catalog,
        &playlists,
        &starred_songs,
        &starred_albums,
        &gift_entries,
        &local_plays,
        active_path.as_deref(),
        tier2_codec,
        mode,
    );

    if matches!(
        plan.failure_state,
        PlanFailureState::QuotaFull
            | PlanFailureState::PinnedOverflow
            | PlanFailureState::StorageOverflow
            | PlanFailureState::StorageLow
    ) {
        return finish_with_error(
            paths,
            mode,
            plan.failure_state.as_str(),
            &plan.message,
            dry_run,
        );
    }

    if dry_run {
        println!("{}", build_status_json(paths, Some(&plan)));
        return Ok(());
    }

    // Execute evictions & server-side deletions first to free space before transfers.
    let sd_music_dir = paths.sd_music_dir();
    let mut final_tracks = plan.kept_records.clone();
    let mut evicted = 0usize;
    let mut deleted = 0usize;

    for op in &plan.ops {
        if matches!(op.kind, PlannedOpKind::Evict | PlannedOpKind::DeleteRemoved) {
            let old = Path::new(&op.old_path);
            if old.starts_with(&sd_music_dir) && old.exists() && fs::remove_file(old).is_ok() {
                prune_empty_parents(old, &sd_music_dir);
            }
            if op.kind == PlannedOpKind::Evict {
                evicted += 1;
            } else {
                deleted += 1;
            }
        }
    }

    let transfer_ops: Vec<_> = plan
        .ops
        .iter()
        .filter(|op| {
            matches!(
                op.kind,
                PlannedOpKind::DownloadTier1
                    | PlannedOpKind::DownloadTier2
                    | PlannedOpKind::UpgradeToTier1
                    | PlannedOpKind::DowngradeToTier2
                    | PlannedOpKind::RefreshMetadata
            )
        })
        .collect();

    let total_transfers = transfer_ops.len();
    let total_dl_bytes: u64 = transfer_ops.iter().map(|op| op.expected_bytes).sum();
    let mut done_bytes = 0u64;
    let mut added = 0usize;
    let mut upgraded = 0usize;
    let mut downgraded = 0usize;
    let mut skipped = 0usize;
    let mut interrupted_msg: Option<String> = None;
    let mut auth_abort: Option<(String, String)> = None;

    for (idx, op) in transfer_ops.iter().enumerate() {
        if is_cancel_requested(paths) {
            interrupted_msg = Some("Sync cancelled by user".to_string());
            break;
        }
        if lease_acquired_at.elapsed().as_secs() >= 400 {
            drop(_sd_lease.take());
            _sd_lease = SdWriteLease::acquire(600).ok();
            lease_acquired_at = Instant::now();
        }
        // Re-check 2 GiB safety floor before each download.
        if let Some((_, free_now)) = df_bytes(&paths.sd_root) {
            if free_now < MIN_BUFFER_BYTES {
                interrupted_msg = Some(format!(
                    "Sync paused — free space dropped below {} floor",
                    format_bytes_human(MIN_BUFFER_BYTES)
                ));
                break;
            }
        }

        write_prog(
            "transferring",
            idx + 1,
            total_transfers,
            done_bytes,
            total_dl_bytes,
            &format!("{} - {}", op.artist, op.title),
            &format!("Downloading {}/{total_transfers}: {}", idx + 1, op.title),
        );

        if op.kind == PlannedOpKind::RefreshMetadata {
            let old = Path::new(&op.old_path);
            let target = Path::new(&op.target_path);
            if old.starts_with(&sd_music_dir) && old.exists() {
                if let Some(parent) = target.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if fs::rename(old, target).is_ok() {
                    prune_empty_parents(old, &sd_music_dir);
                    let len = fs::metadata(target)
                        .map(|m| m.len())
                        .unwrap_or(op.expected_bytes);
                    final_tracks.push(SyncedTrackRecord {
                        id: op.track_id.clone(),
                        title: op.title.clone(),
                        artist: op.artist.clone(),
                        album: op.album.clone(),
                        duration: op.duration,
                        size: op.expected_bytes,
                        bit_rate: 0,
                        suffix: op.suffix.clone(),
                        local_path: op.target_path.clone(),
                        local_bytes: len,
                        tier: if op.suffix == "opus" || op.suffix == "m4a" || op.suffix == "mp3" {
                            "tier2".to_string()
                        } else {
                            "tier1".to_string()
                        },
                        pinned: op.pinned,
                        starred: op.starred,
                        play_count: op.play_count,
                        mbid: op.mbid.clone(),
                        updated_epoch: unix_now_secs(),
                    });
                }
            }
            continue;
        }

        let is_tier1 = matches!(
            op.kind,
            PlannedOpKind::DownloadTier1 | PlannedOpKind::UpgradeToTier1
        );
        let stage_name = format!(
            "{}_{}.{}",
            sanitize_filename_component(&op.track_id, "track"),
            if is_tier1 { "t1" } else { "t2" },
            op.suffix
        );
        let stage_path = paths.sd_staging_dir().join(&stage_name);

        let dl_res = if is_tier1 {
            client.download_lossless(&op.track_id, &stage_path, op.expected_bytes)
        } else {
            client.download_transcoded(&op.track_id, tier2_codec, &stage_path, op.duration)
        };

        match dl_res {
            Ok(actual_bytes) => {
                let target = Path::new(&op.target_path);
                if let Some(parent) = target.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if let Err(e) = fs::rename(&stage_path, target) {
                    let _ = fs::remove_file(&stage_path);
                    interrupted_msg = Some(format!("Failed moving track into place: {e}"));
                    break;
                }
                // Only delete replaced file AFTER new file is safely renamed into place!
                if !op.old_path.is_empty() && op.old_path != op.target_path {
                    let old = Path::new(&op.old_path);
                    if old.starts_with(&sd_music_dir) && old.exists() {
                        let _ = fs::remove_file(old);
                        prune_empty_parents(old, &sd_music_dir);
                    }
                }
                done_bytes = done_bytes.saturating_add(actual_bytes);
                match op.kind {
                    PlannedOpKind::DownloadTier1 | PlannedOpKind::DownloadTier2 => added += 1,
                    PlannedOpKind::UpgradeToTier1 => upgraded += 1,
                    PlannedOpKind::DowngradeToTier2 => downgraded += 1,
                    _ => {}
                }
                final_tracks.push(SyncedTrackRecord {
                    id: op.track_id.clone(),
                    title: op.title.clone(),
                    artist: op.artist.clone(),
                    album: op.album.clone(),
                    duration: op.duration,
                    size: op.expected_bytes,
                    bit_rate: if is_tier1 {
                        0
                    } else {
                        tier2_codec.bitrate() as u64
                    },
                    suffix: op.suffix.clone(),
                    local_path: op.target_path.clone(),
                    local_bytes: actual_bytes,
                    tier: if is_tier1 { "tier1" } else { "tier2" }.to_string(),
                    pinned: op.pinned,
                    starred: op.starred,
                    play_count: op.play_count,
                    mbid: op.mbid.clone(),
                    updated_epoch: unix_now_secs(),
                });
            }
            Err(ClientError::AuthFailed(m)) => {
                let _ = fs::remove_file(&stage_path);
                auth_abort = Some(("auth_proxy_blocked".to_string(), m));
                break;
            }
            Err(ClientError::AuthProxyBlocked(m)) => {
                let _ = fs::remove_file(&stage_path);
                auth_abort = Some(("auth_proxy_blocked".to_string(), m));
                break;
            }
            Err(ClientError::Interrupted(m)) | Err(ClientError::ServerUnreachable(m)) => {
                // Keep completed tracks; remove only incomplete staging temp file.
                let _ = fs::remove_file(&stage_path);
                if !op.old_path.is_empty() && Path::new(&op.old_path).exists() {
                    // Preserve existing file in state since upgrade/downgrade didn't finish.
                    if let Some(prev) = state.tracks.iter().find(|r| r.id == op.track_id) {
                        final_tracks.push(prev.clone());
                    }
                }
                interrupted_msg = Some(format!(
                    "Sync paused — {m}. Finished tracks were kept; will resume next sync."
                ));
                break;
            }
            Err(ClientError::ApiError(m)) => {
                // Non-fatal single-track transcode skip.
                let _ = fs::remove_file(&stage_path);
                skipped += 1;
                if !op.old_path.is_empty() && Path::new(&op.old_path).exists() {
                    if let Some(prev) = state.tracks.iter().find(|r| r.id == op.track_id) {
                        final_tracks.push(prev.clone());
                    }
                }
                log_event(
                    paths,
                    "WARN",
                    "navidrome",
                    &format!("skipped track '{}' ({}): {m}", op.title, op.track_id),
                );
            }
        }
    }

    // Preserve any un-processed existing tracks when interrupted early.
    if interrupted_msg.is_some() || auth_abort.is_some() {
        let recorded: BTreeSet<String> = final_tracks.iter().map(|t| t.id.clone()).collect();
        for rec in &state.tracks {
            if !recorded.contains(&rec.id) && Path::new(&rec.local_path).exists() {
                final_tracks.push(rec.clone());
            }
        }
    }

    cleanup_staging(&paths.sd_staging_dir());

    // Build Gift track lookup so playlists include linked Gift tracks without duplicating files!
    let mut id_to_path: BTreeMap<String, String> = final_tracks
        .iter()
        .map(|t| (t.id.clone(), t.local_path.clone()))
        .collect();
    for tr in &catalog {
        if !id_to_path.contains_key(&tr.id) {
            if let Some(gift_path) = matches_gift_entry(
                &tr.mbid,
                &tr.artist,
                &tr.album,
                &tr.title,
                tr.duration,
                &gift_entries,
            ) {
                id_to_path.insert(tr.id.clone(), gift_path);
            }
        }
    }

    write_prog(
        "playlists",
        total_transfers,
        total_transfers,
        done_bytes,
        total_dl_bytes,
        "",
        "Updating playlists & library…",
    );
    let excluded_pl: BTreeSet<String> = cfg
        .excluded_playlists
        .iter()
        .map(|s| normalize_meta(s))
        .collect();
    let synced_playlists = write_playlists_m3u8(
        paths,
        &playlists,
        &excluded_pl,
        &starred_songs,
        &id_to_path,
        cfg.star_sync_enabled,
    );

    state.tracks = final_tracks;
    state.playlists = synced_playlists;
    state.known_remote_stars = starred_songs.iter().cloned().collect();
    if !fallback_notice.is_empty() {
        state.last_codec_fallback_notice = fallback_notice.clone();
    }
    state.save(paths)?;

    let _ = fs::remove_file(navidrome_cancel_flag(paths));
    let _ = fs::remove_file(paths.navidrome_sync_pid_file());
    trigger_reborn_rescan();

    let now = unix_now_secs();
    let ts_label = format!("epoch:{now}");
    let _ = upsert_flat_toml(&paths.navidrome_config_file(), &[("last_sync", &ts_label)]);

    if let Some((fstate, msg)) = auth_abort {
        let summary = LastSyncSummary {
            timestamp: ts_label,
            epoch: now,
            mode: format!("{mode:?}"),
            ok: false,
            failure_state: fstate,
            message: msg.clone(),
            added,
            upgraded,
            downgraded,
            evicted,
            deleted,
            skipped,
            bytes_downloaded: done_bytes,
            notice: fallback_notice,
        };
        let _ = summary.save(paths);
        LiveSyncProgress {
            state: "error".to_string(),
            phase: "error".to_string(),
            current: total_transfers,
            total: total_transfers,
            bytes_done: done_bytes,
            bytes_total: total_dl_bytes,
            current_track: String::new(),
            message: msg.clone(),
        }
        .write(paths);
        return Err(msg);
    }

    if let Some(msg) = interrupted_msg {
        let summary = LastSyncSummary {
            timestamp: ts_label,
            epoch: now,
            mode: format!("{mode:?}"),
            ok: false,
            failure_state: "storage_low_or_interrupted".to_string(),
            message: msg.clone(),
            added,
            upgraded,
            downgraded,
            evicted,
            deleted,
            skipped,
            bytes_downloaded: done_bytes,
            notice: fallback_notice,
        };
        let _ = summary.save(paths);
        LiveSyncProgress {
            state: "error".to_string(),
            phase: "paused".to_string(),
            current: total_transfers,
            total: total_transfers,
            bytes_done: done_bytes,
            bytes_total: total_dl_bytes,
            current_track: String::new(),
            message: msg.clone(),
        }
        .write(paths);
        return Err(msg);
    }

    let summary_msg = if skipped > 0 {
        format!(
            "Added {added}, upgraded {upgraded}, downgraded {downgraded}, removed {} (Completed with {skipped} skipped track(s) — see Sync Log)",
            evicted + deleted
        )
    } else {
        format!(
            "Added {added}, upgraded {upgraded}, downgraded {downgraded}, removed {}",
            evicted + deleted
        )
    };
    let summary = LastSyncSummary {
        timestamp: ts_label,
        epoch: now,
        mode: format!("{mode:?}"),
        ok: true,
        failure_state: String::new(),
        message: summary_msg.clone(),
        added,
        upgraded,
        downgraded,
        evicted,
        deleted,
        skipped,
        bytes_downloaded: done_bytes,
        notice: fallback_notice,
    };
    summary.save(paths)?;

    LiveSyncProgress {
        state: "done".to_string(),
        phase: "done".to_string(),
        current: total_transfers,
        total: total_transfers,
        bytes_done: done_bytes,
        bytes_total: total_dl_bytes,
        current_track: String::new(),
        message: summary_msg.clone(),
    }
    .write(paths);

    log_event(paths, "INFO", "navidrome", &summary_msg);
    Ok(())
}

fn finish_with_error(
    paths: &StoragePaths,
    mode: SyncMode,
    failure_state: &str,
    message: &str,
    dry_run: bool,
) -> Result<(), String> {
    if !dry_run {
        let now = unix_now_secs();
        let summary = LastSyncSummary {
            timestamp: format!("epoch:{now}"),
            epoch: now,
            mode: format!("{mode:?}"),
            ok: false,
            failure_state: failure_state.to_string(),
            message: message.to_string(),
            ..Default::default()
        };
        let _ = summary.save(paths);
        LiveSyncProgress {
            state: "error".to_string(),
            phase: failure_state.to_string(),
            message: message.to_string(),
            ..Default::default()
        }
        .write(paths);
        let _ = fs::remove_file(paths.navidrome_sync_pid_file());
    }
    Err(message.to_string())
}

fn flush_offline_queues(
    paths: &StoragePaths,
    cfg: &NavidromeConfig,
    client: &NavidromeClient,
    catalog: &[RemoteTrack],
    gift_entries: &[GiftEntry],
    state: &mut SyncState,
    remote_stars: &mut BTreeSet<String>,
) {
    let mut pending_gift = load_pending_gift_events(paths);
    let mut still_pending_gift = Vec::new();

    // First try linking any previously unlinked Day-1 gift scrobbles/stars now that Package B may exist in catalog.
    for ev in pending_gift.drain(..) {
        if let Some(tr) = match_catalog_track(
            catalog,
            &ev.mbid,
            &ev.artist,
            &ev.album,
            &ev.title,
            ev.duration,
        ) {
            let res = if ev.kind == "star" {
                client.set_star(&tr.id, ev.starred)
            } else {
                client.scrobble(&tr.id, ev.epoch_ms)
            };
            if res.is_ok() {
                if ev.kind == "star" {
                    if ev.starred {
                        remote_stars.insert(tr.id.clone());
                    } else {
                        remote_stars.remove(&tr.id);
                    }
                }
                continue;
            }
        }
        still_pending_gift.push(ev);
    }

    // 1. Flush offline scrobble queue.
    if cfg.scrobble_enabled {
        let queue = load_scrobble_queue(paths);
        let mut remaining_scrobbles: Vec<QueuedScrobble> = Vec::new();
        for item in queue {
            let resolved_id = resolve_track_id(
                &item.track_id,
                &item.path,
                &item.mbid,
                &item.artist,
                &item.album,
                &item.title,
                item.duration,
                state,
                catalog,
            );
            if let Some(tid) = resolved_id {
                if client.scrobble(&tid, item.played_epoch_ms).is_err() {
                    remaining_scrobbles.push(item);
                }
            } else if is_gift_path(paths, &item.path)
                || matches_gift_entry(
                    &item.mbid,
                    &item.artist,
                    &item.album,
                    &item.title,
                    item.duration,
                    gift_entries,
                )
                .is_some()
            {
                still_pending_gift.push(PendingGiftEvent {
                    kind: "scrobble".to_string(),
                    starred: true,
                    path: item.path,
                    artist: item.artist,
                    album: item.album,
                    title: item.title,
                    duration: item.duration,
                    mbid: item.mbid,
                    epoch_ms: item.played_epoch_ms,
                });
            }
        }
        let _ = save_scrobble_queue(paths, &remaining_scrobbles);
    }

    // 2. Flush two-way star queue + Favorites.m3u8 local edits.
    if cfg.star_sync_enabled {
        let star_queue = load_star_queue(paths);
        let mut remaining_stars: Vec<QueuedStar> = Vec::new();
        for item in star_queue {
            let resolved_id = resolve_track_id(
                &item.track_id,
                &item.path,
                &item.mbid,
                &item.artist,
                &item.album,
                &item.title,
                item.duration,
                state,
                catalog,
            );
            if let Some(tid) = resolved_id {
                if client.set_star(&tid, item.starred).is_ok() {
                    if item.starred {
                        remote_stars.insert(tid);
                    } else {
                        remote_stars.remove(&tid);
                    }
                } else {
                    remaining_stars.push(item);
                }
            } else if is_gift_path(paths, &item.path)
                || matches_gift_entry(
                    &item.mbid,
                    &item.artist,
                    &item.album,
                    &item.title,
                    item.duration,
                    gift_entries,
                )
                .is_some()
            {
                still_pending_gift.push(PendingGiftEvent {
                    kind: "star".to_string(),
                    starred: item.starred,
                    path: item.path,
                    artist: item.artist,
                    album: item.album,
                    title: item.title,
                    duration: item.duration,
                    mbid: item.mbid,
                    epoch_ms: item.queued_epoch.saturating_mul(1000),
                });
            }
        }
        let _ = save_star_queue(paths, &remaining_stars);

        // Diff local Favorites.m3u8 (under /media/sd/Music/Playlists or /media/sd/Playlists)
        // against known_remote_stars from previous sync.
        let fav_candidates = [
            paths
                .sd_music_dir()
                .join("Playlists")
                .join("Favorites.m3u8"),
            paths.sd_root.join("Playlists").join("Favorites.m3u8"),
        ];
        if fav_candidates.iter().any(|p| p.exists()) {
            let mut local_fav_ids = BTreeSet::new();
            for fav_file in &fav_candidates {
                let Ok(raw) = fs::read_to_string(fav_file) else {
                    continue;
                };
                let Some(playlists_dir) = fav_file.parent() else {
                    continue;
                };
                for line in raw.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with('#') {
                        continue;
                    }
                    let abs = resolve_m3u_entry_path(playlists_dir, trimmed);
                    if let Some(rec) = state.tracks.iter().find(|r| r.local_path == abs) {
                        local_fav_ids.insert(rec.id.clone());
                    } else if is_gift_path(paths, &abs) {
                        if let Some(g) = gift_entries.iter().find(|g| g.path == abs) {
                            if let Some(tr) = catalog.iter().find(|tr| {
                                (!g.mbid.is_empty() && tr.mbid.eq_ignore_ascii_case(&g.mbid))
                                    || (normalize_meta(&tr.title) == g.norm_title
                                        && (g.norm_artist.is_empty()
                                            || normalize_meta(&tr.artist) == g.norm_artist))
                            }) {
                                local_fav_ids.insert(tr.id.clone());
                            }
                        }
                    }
                }
            }
            let prev_known: BTreeSet<String> = state.known_remote_stars.iter().cloned().collect();
            for tid in &local_fav_ids {
                if !prev_known.contains(tid) && client.set_star(tid, true).is_ok() {
                    remote_stars.insert(tid.clone());
                }
            }
            for tid in &prev_known {
                if !local_fav_ids.contains(tid) && client.set_star(tid, false).is_ok() {
                    remote_stars.remove(tid);
                }
            }
        }
    }

    let _ = save_pending_gift_events(paths, &still_pending_gift);
}

#[allow(clippy::too_many_arguments)]
fn resolve_track_id(
    track_id: &str,
    path: &str,
    mbid: &str,
    artist: &str,
    album: &str,
    title: &str,
    duration: u64,
    state: &SyncState,
    catalog: &[RemoteTrack],
) -> Option<String> {
    if !track_id.is_empty() && catalog.iter().any(|t| t.id == track_id) {
        return Some(track_id.to_string());
    }
    if !path.is_empty() {
        if let Some(rec) = state.tracks.iter().find(|r| r.local_path == path) {
            return Some(rec.id.clone());
        }
    }
    match_catalog_track(catalog, mbid, artist, album, title, duration).map(|t| t.id.clone())
}

fn match_catalog_track<'a>(
    catalog: &'a [RemoteTrack],
    mbid: &str,
    artist: &str,
    album: &str,
    title: &str,
    duration: u64,
) -> Option<&'a RemoteTrack> {
    if !mbid.is_empty() {
        if let Some(t) = catalog.iter().find(|t| t.mbid.eq_ignore_ascii_case(mbid)) {
            return Some(t);
        }
    }
    let na = normalize_meta(artist);
    let nalb = normalize_meta(album);
    let nt = normalize_meta(title);
    if nt.is_empty() {
        return None;
    }
    catalog.iter().find(|t| {
        normalize_meta(&t.title) == nt
            && (na.is_empty() || normalize_meta(&t.artist) == na)
            && (nalb.is_empty() || normalize_meta(&t.album) == nalb)
            && (duration == 0 || t.duration == 0 || t.duration.abs_diff(duration) <= 2)
    })
}

fn is_gift_path(paths: &StoragePaths, raw_path: &str) -> bool {
    let p = Path::new(raw_path);
    p.starts_with(paths.sd_gift_dir()) || p.starts_with(paths.sd_gift_vault_dir())
}

fn resolve_m3u_entry_path(playlists_dir: &Path, entry: &str) -> String {
    let p = Path::new(entry);
    if p.is_absolute() {
        return entry.to_string();
    }
    let mut joined = playlists_dir.to_path_buf();
    for comp in p.components() {
        match comp {
            std::path::Component::ParentDir => {
                joined.pop();
            }
            std::path::Component::Normal(seg) => {
                joined.push(seg);
            }
            _ => {}
        }
    }
    joined.display().to_string()
}

fn format_m3u_relative(playlists_dir: &Path, sd_root: &Path, target: &str) -> String {
    let target_p = Path::new(target);
    if let Ok(rel) = target_p.strip_prefix(sd_root) {
        if playlists_dir == sd_root.join("Playlists") {
            return format!("../{}", rel.display());
        }
        if let Ok(music_rel) = target_p.strip_prefix(sd_root.join("Music")) {
            return format!("../{}", music_rel.display());
        }
        return format!("../../{}", rel.display());
    }
    target.to_string()
}

fn write_playlists_m3u8(
    paths: &StoragePaths,
    playlists: &[RemotePlaylist],
    excluded_norm: &BTreeSet<String>,
    starred_songs: &BTreeSet<String>,
    id_to_path: &BTreeMap<String, String>,
    write_favorites: bool,
) -> Vec<SyncedPlaylistRecord> {
    let playlists_dir = paths.sd_music_dir().join("Playlists");
    if fs::create_dir_all(&playlists_dir).is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for pl in playlists {
        if excluded_norm.contains(&normalize_meta(&pl.name)) {
            continue;
        }
        let mut lines = vec!["#EXTM3U".to_string()];
        let mut kept_ids = Vec::new();
        for tid in &pl.track_ids {
            if let Some(abs_path) = id_to_path.get(tid) {
                lines.push(format_m3u_relative(
                    &playlists_dir,
                    &paths.sd_root,
                    abs_path,
                ));
                kept_ids.push(tid.clone());
            }
        }
        if kept_ids.is_empty() {
            continue;
        }
        let fname = format!("{}.m3u8", sanitize_filename_component(&pl.name, &pl.id));
        let file_path = playlists_dir.join(fname);
        let content = format!("{}\n", lines.join("\n"));
        if write_atomic(&file_path, content.as_bytes(), 0o644).is_ok() {
            out.push(SyncedPlaylistRecord {
                id: pl.id.clone(),
                name: pl.name.clone(),
                track_ids: kept_ids,
                file_path: file_path.display().to_string(),
            });
        }
    }

    if write_favorites {
        let mut lines = vec!["#EXTM3U".to_string()];
        for tid in starred_songs {
            if let Some(abs_path) = id_to_path.get(tid) {
                lines.push(format_m3u_relative(
                    &playlists_dir,
                    &paths.sd_root,
                    abs_path,
                ));
            }
        }
        let fav_path = playlists_dir.join("Favorites.m3u8");
        let content = format!("{}\n", lines.join("\n"));
        let _ = write_atomic(&fav_path, content.as_bytes(), 0o644);

        let root_playlists_dir = paths.sd_root.join("Playlists");
        let root_fav_path = root_playlists_dir.join("Favorites.m3u8");
        if root_fav_path.exists() {
            let mut root_lines = vec!["#EXTM3U".to_string()];
            for tid in starred_songs {
                if let Some(abs_path) = id_to_path.get(tid) {
                    root_lines.push(format_m3u_relative(
                        &root_playlists_dir,
                        &paths.sd_root,
                        abs_path,
                    ));
                }
            }
            let root_content = format!("{}\n", root_lines.join("\n"));
            let _ = write_atomic(&root_fav_path, root_content.as_bytes(), 0o644);
        }
    }

    out
}

fn parse_active_playback_path(raw: &str) -> Option<String> {
    json_get_str(raw, "track_path")
        .or_else(|| json_get_str(raw, "path"))
        .filter(|p| !p.is_empty())
}

fn query_active_playback_path() -> Option<String> {
    let rebornctl = std::env::var("Y2_REBORNCTL_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/bin/rebornctl".to_string());
    if !Path::new(&rebornctl).is_file() || !Path::new("/run/reborn/control.sock").exists() {
        return None;
    }
    let out = Command::new(rebornctl)
        .args(["status", "--json"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_active_playback_path(&text)
}

fn trigger_reborn_rescan() {
    let rebornctl = std::env::var("Y2_REBORNCTL_BIN")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/bin/rebornctl".to_string());
    if Path::new(&rebornctl).is_file() && Path::new("/run/reborn/control.sock").exists() {
        let _ = Command::new(rebornctl).arg("scan").output();
    }
}

fn cleanup_staging(staging_dir: &Path) {
    if let Ok(rd) = fs::read_dir(staging_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let _ = fs::remove_dir_all(p);
            } else {
                let _ = fs::remove_file(p);
            }
        }
    }
}

fn prune_empty_parents(file_path: &Path, stop_at: &Path) {
    let mut cur = file_path.parent();
    while let Some(dir) = cur {
        if dir == stop_at || !dir.starts_with(stop_at) {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

fn is_sd_mounted_or_test(paths: &StoragePaths) -> bool {
    if paths.sd_root != Path::new(crate::storage::SD_ROOT) {
        return true;
    }
    fs::read_to_string("/proc/self/mountinfo")
        .map(|m| m.contains(" /media/sd "))
        .unwrap_or(false)
}

fn df_bytes(path: &Path) -> Option<(u64, u64)> {
    if let (Ok(tot), Ok(free)) = (
        std::env::var("Y2_TEST_SD_TOTAL_BYTES"),
        std::env::var("Y2_TEST_SD_FREE_BYTES"),
    ) {
        if let (Ok(t), Ok(f)) = (tot.parse::<u64>(), free.parse::<u64>()) {
            return Some((t, f));
        }
    }
    let out = Command::new("df").arg("-kP").arg(path).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let data_line = text.lines().nth(1)?;
    let cols: Vec<&str> = data_line.split_whitespace().collect();
    if cols.len() < 4 {
        return None;
    }
    let total_kb: u64 = cols[1].parse().ok()?;
    let avail_kb: u64 = cols[3].parse().ok()?;
    Some((total_kb.saturating_mul(1024), avail_kb.saturating_mul(1024)))
}

fn dir_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut sum: u64 = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.path().symlink_metadata() else {
            continue;
        };
        if meta.file_type().is_dir() {
            sum = sum.saturating_add(dir_bytes(&entry.path()));
        } else if meta.file_type().is_file() {
            sum = sum.saturating_add(meta.len());
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navidrome_config::append_scrobble_queue;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root = std::env::temp_dir().join(format!(
            "y2allen-navsync-test-{suffix}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        }
    }

    fn write_fake_curl(dir: &Path, log_path: &Path, opus_bytes_path: &Path) -> PathBuf {
        let fake = dir.join("fake-curl.sh");
        let script = format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             echo \"$*\" >> \"{}\"\n\
             out_file=\"\"\n\
             url=\"\"\n\
             while [[ $# -gt 0 ]]; do\n\
               case \"$1\" in\n\
                 -o) out_file=\"$2\"; shift 2 ;;\n\
                 -C|-w|--max-redirs|--max-time) shift 2 ;;\n\
                 -sS|-f) shift ;;\n\
                 *) url=\"$1\"; shift ;;\n\
               esac\n\
             done\n\
             if [[ \"$url\" == *\"ping.view\"* ]]; then\n\
               printf '{{\"subsonic-response\":{{\"status\":\"ok\",\"version\":\"1.16.1\"}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
             elif [[ \"$url\" == *\"getPlaylists.view\"* ]]; then\n\
               printf '{{\"subsonic-response\":{{\"status\":\"ok\",\"playlists\":{{\"playlist\":[{{\"id\":\"pl1\",\"name\":\"Chill\"}}]}}}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
             elif [[ \"$url\" == *\"getPlaylist.view\"* ]]; then\n\
               printf '{{\"subsonic-response\":{{\"status\":\"ok\",\"playlist\":{{\"id\":\"pl1\",\"name\":\"Chill\",\"entry\":[{{\"id\":\"tr1\"}},{{\"id\":\"tr-gift\"}}]}}}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
             elif [[ \"$url\" == *\"getStarred2.view\"* ]]; then\n\
               printf '{{\"subsonic-response\":{{\"status\":\"ok\",\"starred2\":{{\"song\":[{{\"id\":\"tr1\"}}]}}}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
             elif [[ \"$url\" == *\"getAlbumList2.view\"* ]]; then\n\
               printf '{{\"subsonic-response\":{{\"status\":\"ok\",\"albumList2\":{{\"album\":[{{\"id\":\"alb1\",\"name\":\"Album One\",\"artist\":\"Artist One\"}}]}}}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
             elif [[ \"$url\" == *\"getAlbum.view\"* ]]; then\n\
               printf '{{\"subsonic-response\":{{\"status\":\"ok\",\"album\":{{\"id\":\"alb1\",\"name\":\"Album One\",\"artist\":\"Artist One\",\"song\":[{{\"id\":\"tr1\",\"title\":\"Starred Track\",\"artist\":\"Artist One\",\"album\":\"Album One\",\"track\":1,\"duration\":120,\"size\":12,\"suffix\":\"flac\",\"playCount\":3,\"starred\":\"2026-12-01T00:00:00Z\"}},{{\"id\":\"tr2\",\"title\":\"Tier Two Track\",\"artist\":\"Artist One\",\"album\":\"Album One\",\"track\":2,\"duration\":120,\"size\":5000000,\"suffix\":\"flac\",\"playCount\":0}},{{\"id\":\"tr-gift\",\"title\":\"Gift Song\",\"artist\":\"Santa\",\"album\":\"Xmas\",\"track\":3,\"duration\":180,\"size\":1000,\"suffix\":\"flac\",\"musicBrainzId\":\"mb-gift\"}}]}}}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
             elif [[ \"$url\" == *\"scrobble.view\"* || \"$url\" == *\"star.view\"* || \"$url\" == *\"unstar.view\"* ]]; then\n\
               printf '{{\"subsonic-response\":{{\"status\":\"ok\"}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
             elif [[ \"$url\" == *\"download.view\"* ]]; then\n\
               printf 'FLACDATA1234' > \"$out_file\"\n\
               printf '200'\n\
             elif [[ \"$url\" == *\"stream.view\"* ]]; then\n\
               if [[ \"$url\" == *\"format=opus\"* ]]; then\n\
                 printf 'BADHTML' > \"$out_file\"\n\
                 exit 22\n\
               fi\n\
               cp \"{}\" \"$out_file\"\n\
               printf '200'\n\
             fi\n",
            log_path.display(),
            opus_bytes_path.display()
        );
        fs::write(&fake, script).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        fake
    }

    #[test]
    fn full_sync_flushes_queues_dedups_gifts_handles_codec_fallback_and_writes_playlists() {
        let _guard = ENV_LOCK.lock().unwrap();
        let paths = temp_paths("e2e");
        fs::create_dir_all(paths.sd_music_dir()).unwrap();
        fs::create_dir_all(paths.sd_gift_dir()).unwrap();
        fs::create_dir_all(paths.sd_staging_dir()).unwrap();
        fs::create_dir_all(&paths.run_root).unwrap();

        // Seed gift track that also exists in Navidrome catalog (must NOT be duplicated to /media/sd/Music).
        let gift_file = paths.sd_gift_dir().join("Santa/Xmas/01 Gift Song.flac");
        fs::create_dir_all(gift_file.parent().unwrap()).unwrap();
        fs::write(&gift_file, b"GIFT_FLAC").unwrap();
        write_atomic(
            &paths.gift_index_file(),
            format!(
                "[{{\"mbid\":\"mb-gift\",\"artist\":\"Santa\",\"album\":\"Xmas\",\"title\":\"Gift Song\",\"duration\":180,\"path\":\"{}\"}}]\n",
                gift_file.display()
            )
            .as_bytes(),
            0o600,
        )
        .unwrap();

        // Seed a queued offline scrobble and an unlinked gift scrobble.
        append_scrobble_queue(
            &paths,
            &QueuedScrobble {
                track_id: "tr1".into(),
                path: String::new(),
                artist: "Artist One".into(),
                album: "Album One".into(),
                title: "Starred Track".into(),
                duration: 120,
                mbid: String::new(),
                played_epoch_ms: 1_797_300_000_000,
            },
        )
        .unwrap();
        append_scrobble_queue(
            &paths,
            &QueuedScrobble {
                track_id: String::new(),
                path: paths
                    .sd_gift_dir()
                    .join("Future/Album/Unimported.flac")
                    .display()
                    .to_string(),
                artist: "Future".into(),
                album: "Album".into(),
                title: "Unimported".into(),
                duration: 200,
                mbid: String::new(),
                played_epoch_ms: 1_797_300_001_000,
            },
        )
        .unwrap();

        let config_toml = "\
url = \"https://navidrome.homeport.fyi\"\n\
username = \"allen\"\n\
password = \"secret\"\n\
tier1_percent = 50\n\
tier2_quality = \"opus_192\"\n\
auto_downgrade_evict = true\n";
        write_atomic(
            &paths.navidrome_config_file(),
            config_toml.as_bytes(),
            0o600,
        )
        .unwrap();

        let fake_aac = paths.data_root.join("fake.m4a");
        fs::write(&fake_aac, b"\x00\x00\x00\x18ftypM4A \x00\x00\x00\x00").unwrap();
        let curl_log = paths.data_root.join("curl.log");
        let fake_curl = write_fake_curl(&paths.data_root, &curl_log, &fake_aac);

        std::env::set_var("Y2_CURL_BIN", &fake_curl);
        std::env::set_var(
            "Y2_TEST_SD_TOTAL_BYTES",
            (20 * 1024 * 1024 * 1024u64).to_string(),
        );
        std::env::set_var(
            "Y2_TEST_SD_FREE_BYTES",
            (18 * 1024 * 1024 * 1024u64).to_string(),
        );

        execute_sync(&paths, SyncMode::Normal, false).expect("sync should succeed");

        std::env::remove_var("Y2_CURL_BIN");
        std::env::remove_var("Y2_TEST_SD_TOTAL_BYTES");
        std::env::remove_var("Y2_TEST_SD_FREE_BYTES");

        // Verify Tier 1 FLAC downloaded, Tier 2 fell back from Opus -> AAC (.m4a), Gift was not duplicated.
        let t1_file = paths
            .sd_music_dir()
            .join("Artist One/Album One/01 Starred Track.flac");
        let t2_file = paths
            .sd_music_dir()
            .join("Artist One/Album One/02 Tier Two Track.m4a");
        assert!(t1_file.exists(), "Tier 1 file should exist");
        assert!(t2_file.exists(), "Tier 2 fallback AAC file should exist");
        assert!(
            !paths.sd_music_dir().join("Santa").exists(),
            "Gift track must not be duplicated into /media/sd/Music"
        );

        // Verify playlist includes both synced Tier 1 track and relative Gift track.
        let chill = fs::read_to_string(paths.sd_music_dir().join("Playlists/Chill.m3u8")).unwrap();
        assert!(chill.contains("../Artist One/Album One/01 Starred Track.flac"));
        assert!(chill.contains("../../Gift/Santa/Xmas/01 Gift Song.flac"));

        // Verify scrobble queue flushed `tr1`, kept unlinked gift event in pending_gift_queue.json.
        assert!(load_scrobble_queue(&paths).is_empty());
        let pending_gift = load_pending_gift_events(&paths);
        assert_eq!(pending_gift.len(), 1);
        assert_eq!(pending_gift[0].title, "Unimported");

        // Verify codec fallback notice recorded in sync_state.json and last_sync.json.
        let summary = LastSyncSummary::load(&paths);
        assert!(summary.ok);
        assert_eq!(summary.added, 2);
        assert!(summary.notice.contains("AAC 256k"));
        assert!(fs::read_to_string(&curl_log)
            .unwrap()
            .contains("scrobble.view"));

        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn active_playback_status_and_sd_root_favorites_m3u8_are_supported() {
        let status = r#"{"healthy":true,"playback":{"state":"Playing","track_id":42,"track_path":"/media/sd/Music/Artist/Album/01 Song.flac"}}"#;
        assert_eq!(
            parse_active_playback_path(status).as_deref(),
            Some("/media/sd/Music/Artist/Album/01 Song.flac")
        );
        assert_eq!(
            parse_active_playback_path(r#"{"playback":{"track_path":null}}"#),
            None
        );

        let paths = temp_paths("favroot");
        let root_pl = paths.sd_root.join("Playlists");
        fs::create_dir_all(&root_pl).unwrap();
        let track_abs = paths.sd_music_dir().join("Artist/Album/01 Song.flac");
        fs::create_dir_all(track_abs.parent().unwrap()).unwrap();
        fs::write(&track_abs, b"flac").unwrap();
        write_atomic(
            &root_pl.join("Favorites.m3u8"),
            b"#EXTM3U\n../Music/Artist/Album/01 Song.flac\n",
            0o644,
        )
        .unwrap();

        let resolved = resolve_m3u_entry_path(&root_pl, "../Music/Artist/Album/01 Song.flac");
        assert_eq!(resolved, track_abs.display().to_string());

        let mut starred = BTreeSet::new();
        starred.insert("tr1".to_string());
        let mut id_to_path = BTreeMap::new();
        id_to_path.insert("tr1".to_string(), track_abs.display().to_string());
        write_playlists_m3u8(&paths, &[], &BTreeSet::new(), &starred, &id_to_path, true);

        let music_fav =
            fs::read_to_string(paths.sd_music_dir().join("Playlists/Favorites.m3u8")).unwrap();
        let root_fav = fs::read_to_string(root_pl.join("Favorites.m3u8")).unwrap();
        assert!(music_fav.contains("../Artist/Album/01 Song.flac"));
        assert!(root_fav.contains("../Music/Artist/Album/01 Song.flac"));

        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
