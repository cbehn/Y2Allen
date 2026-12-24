//! Time-locked surprise drop authoring, validation, and simulation workbench for AlexSim.
//!
//! Mirrors `y2-companion/src/gifts.rs` and `time_gate.rs` semantics strictly in memory:
//! - Never moves, renames, or deletes real `.gift_vault/` files on disk during simulation.
//! - Only writes manifest JSON files when the user explicitly saves or creates a drop.
//! - Strictly separates the designer inspector DTO (shows locked + unlocked drops and
//!   materials) from `unlocked_drops()` (spoiler-free view sent to `reborn-ui`).

use crate::png;
use flate2::{write::ZlibEncoder, Compression};
use reborn_core::platform::UnlockedDrop;
use reborn_core::playlist::{Playlist, PlaylistEntry};
use reborn_core::Track;
use reborn_skins as skins;
use reborn_ui::skin::SkinInfo;
use reborn_ui::unlocked::reveal_buttons;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Minimum valid wall-clock epoch mirrored from `y2-companion/src/time_gate.rs` (2026-12-01T00:00:00Z).
pub const MIN_VALID_EPOCH: u64 = 1_796_083_200;
const MAX_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_DROPS: usize = 256;
const MAX_BANNER_W: u32 = 480;
const MAX_BANNER_H: u32 = 360;
const MAX_BANNER_BYTES: u64 = 4 * 1024 * 1024;
const WATCH_POLL_MS: u64 = 250;
pub const DEFAULT_CLOCK_DATETIME: &str = "2026-12-20T12:00:00";
pub const DEFAULT_TIMEZONE: &str = "America/Los_Angeles";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum MilestoneField {
    Id(String),
    Obj {
        #[serde(default)]
        id: String,
        #[serde(default, rename = "type")]
        kind: String,
    },
}

impl MilestoneField {
    pub fn as_id(&self) -> &str {
        match self {
            Self::Id(s) => s.trim(),
            Self::Obj { id, kind } => {
                if !id.trim().is_empty() {
                    id.trim()
                } else {
                    kind.trim()
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DropTrackRaw {
    #[serde(default)]
    pub hide_until_unlock: bool,
    #[serde(default)]
    pub vault_file: String,
    #[serde(default)]
    pub public_relpath: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub duration: u64,
    #[serde(default)]
    pub mbid: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DropSkinRaw {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtraPlaylistRaw {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub track_indices: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DropManifestRaw {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub drop_id: String,
    #[serde(default = "default_revision")]
    pub revision: u32,
    #[serde(default = "default_kind")]
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub liner_note: String,
    #[serde(default)]
    pub banner_path: String,
    #[serde(default)]
    pub accent_hex: String,
    #[serde(default)]
    pub unlock_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<MilestoneField>,
    #[serde(default)]
    pub notify_on_revision: bool,
    #[serde(default)]
    pub playlist_name: String,
    #[serde(default)]
    pub tracks: Vec<DropTrackRaw>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_playlists: Vec<ExtraPlaylistRaw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skin: Option<DropSkinRaw>,
}

fn default_schema_version() -> u32 {
    1
}

fn default_revision() -> u32 {
    1
}

fn default_kind() -> String {
    "chapter".to_owned()
}

impl DropManifestRaw {
    pub fn milestone_id(&self) -> String {
        self.milestone
            .as_ref()
            .map(|m| m.as_id().to_owned())
            .unwrap_or_default()
    }

    pub fn skin_id(&self) -> String {
        self.skin
            .as_ref()
            .map(|s| s.id.trim().to_owned())
            .unwrap_or_default()
    }

    pub fn skin_name(&self) -> String {
        self.skin
            .as_ref()
            .map(|s| {
                let n = s.name.trim();
                if !n.is_empty() {
                    n.to_owned()
                } else {
                    s.id.trim().to_owned()
                }
            })
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SimDropState {
    unlocked: bool,
    unlocked_at_epoch: u64,
    seen: bool,
    seen_at_epoch: u64,
    applied_revision: u32,
    playlist_path: String,
}

#[derive(Debug, Clone)]
struct LoadedDrop {
    manifest: DropManifestRaw,
    raw_json: String,
    source_file: Option<PathBuf>,
    synthetic_banner: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GiftsWorkspaceDirs {
    root: PathBuf,
    gifts_dir: PathBuf,
    sd_dir: PathBuf,
    skins_dest_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WatchFingerprint {
    entries: BTreeMap<String, (bool, u64, u128)>,
}

impl WatchFingerprint {
    fn capture(dirs: &[PathBuf]) -> WatchFingerprint {
        let mut entries = BTreeMap::new();
        for dir in dirs {
            if dir.is_dir() {
                let prefix = dir.display().to_string();
                let _ = walk_dir(dir, dir, &prefix, &mut entries);
            }
        }
        Self { entries }
    }
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    prefix: &str,
    out: &mut BTreeMap<String, (bool, u64, u128)>,
) -> Result<(), String> {
    let rd = fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == ".DS_Store" || name_str.starts_with("._") {
            continue;
        }
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy();
        let key = format!("{prefix}::{rel}");
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        if meta.is_dir() {
            out.insert(key, (true, 0, mtime_ns));
            let _ = walk_dir(root, &path, prefix, out);
        } else {
            let target_meta = fs::metadata(&path).unwrap_or(meta);
            let target_ns = target_meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(mtime_ns);
            out.insert(key, (false, target_meta.len(), target_ns));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct BannerInfoDto {
    pub path_configured: String,
    pub resolved_path: String,
    pub source: String,
    pub exists: bool,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    pub valid: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrackMaterialDto {
    pub index: usize,
    pub hide_until_unlock: bool,
    pub vault_file: String,
    pub public_relpath: String,
    pub resolved_relpath: String,
    pub source_exists: bool,
    pub public_exists: bool,
    pub file_size: u64,
    pub artist: String,
    pub album: String,
    pub title: String,
    pub duration: u64,
    pub mbid: String,
    pub shared_with: Vec<String>,
    pub earliest_drop_id: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinMaterialDto {
    pub skin_id: String,
    pub skin_name: String,
    pub source: String,
    pub dir: String,
    pub exists: bool,
    pub manifest_valid: bool,
    pub problem: Option<String>,
    pub swatch: Vec<u32>,
    pub layouts: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DropWorkbenchDto {
    pub drop_id: String,
    pub schema_version: u32,
    pub revision: u32,
    pub kind: String,
    pub title: String,
    pub subtitle: String,
    pub liner_note: String,
    pub accent_hex: String,
    pub accent_rgba: u32,
    pub unlock_at: String,
    pub milestone: String,
    pub notify_on_revision: bool,
    pub playlist_name: String,
    pub source_file: Option<String>,
    pub raw_json: String,
    pub status: String,
    pub due_now: bool,
    pub eval_reason: String,
    pub target_epoch: Option<u64>,
    pub target_local_label: String,
    pub unlocked_at_epoch: u64,
    pub unlocked_label: String,
    pub applied_revision: u32,
    pub playlist_relpath: String,
    pub playlist_abs_path: String,
    pub m3u8_preview: String,
    pub banner: BannerInfoDto,
    pub tracks: Vec<TrackMaterialDto>,
    pub skin: SkinMaterialDto,
    pub reveal_buttons: Vec<String>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClockPresetDto {
    pub id: String,
    pub label: String,
    pub datetime: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BootSplashDto {
    pub active: bool,
    pub path: Option<String>,
    pub source: String,
    pub width: u32,
    pub height: u32,
    pub progress: f32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GiftsSummaryDto {
    pub total: usize,
    pub locked: usize,
    pub unlocked: usize,
    pub unseen: usize,
    pub errors: usize,
    pub warnings: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnlockWorkbenchDto {
    pub rev: u32,
    pub mode: String,
    pub workspace_path: Option<String>,
    pub gifts_dir: Option<String>,
    pub sd_dir: Option<String>,
    pub skins_dest_dir: Option<String>,
    pub watching: bool,
    pub reload_count: u64,
    pub last_reload_unix_ms: Option<u64>,
    pub last_error: Option<String>,
    pub parse_errors: Vec<String>,
    pub clock_datetime: String,
    pub clock_epoch: u64,
    pub timezone: String,
    pub posix_tz: String,
    pub time_valid: bool,
    pub effective_time_valid: bool,
    pub time_gate_reason: String,
    pub milestone: String,
    pub selected_drop_id: Option<String>,
    pub presets: Vec<ClockPresetDto>,
    pub available_milestones: Vec<String>,
    pub summary: GiftsSummaryDto,
    pub boot_splash: BootSplashDto,
    pub drops: Vec<DropWorkbenchDto>,
}

#[derive(Debug, Clone)]
pub struct BootSplashState {
    pub active: bool,
    pub path: Option<String>,
    pub source: String,
    pub rgba: Option<(u32, u32, Vec<u8>)>,
    pub progress: f32,
    pub error: Option<String>,
    pub image_rev: u32,
}

impl Default for BootSplashState {
    fn default() -> Self {
        Self {
            active: false,
            path: None,
            source: "none".into(),
            rgba: None,
            progress: 0.0,
            error: None,
            image_rev: 0,
        }
    }
}

pub struct GiftsSim {
    mode_workspace: Option<GiftsWorkspaceDirs>,
    drops: Vec<LoadedDrop>,
    parse_errors: Vec<String>,
    states: BTreeMap<String, SimDropState>,
    clock_datetime: String,
    timezone: String,
    time_valid: bool,
    milestone: String,
    selected_drop_id: Option<String>,
    watch_sig: Option<WatchFingerprint>,
    last_watch_check: Instant,
    reload_count: u64,
    last_reload_unix_ms: Option<u64>,
    last_error: Option<String>,
    pub rev: u32,
    pub boot_splash: BootSplashState,
}

impl Default for GiftsSim {
    fn default() -> Self {
        Self::new()
    }
}

impl GiftsSim {
    pub fn new() -> Self {
        let mut sim = Self {
            mode_workspace: None,
            drops: demo_drops(),
            parse_errors: Vec::new(),
            states: BTreeMap::new(),
            clock_datetime: DEFAULT_CLOCK_DATETIME.to_owned(),
            timezone: DEFAULT_TIMEZONE.to_owned(),
            time_valid: true,
            milestone: String::new(),
            selected_drop_id: None,
            watch_sig: None,
            last_watch_check: Instant::now(),
            reload_count: 0,
            last_reload_unix_ms: None,
            last_error: None,
            rev: 1,
            boot_splash: BootSplashState::default(),
        };
        sim.selected_drop_id = sim.drops.first().map(|d| d.manifest.drop_id.clone());
        sim
    }

    pub fn has_boot_splash(&self) -> bool {
        self.boot_splash.active && self.boot_splash.rgba.is_some()
    }

    pub fn clock_epoch(&self) -> u64 {
        let posix_tz = iana_to_posix_tz(&self.timezone);
        parse_iso8601_epoch(&self.clock_datetime, posix_tz)
            .unwrap_or(MIN_VALID_EPOCH + 19 * 86_400)
    }

    pub fn effective_time_valid(&self) -> (bool, String) {
        if !self.time_valid {
            return (false, "Clock invalid (NTP/RTC gate disabled)".into());
        }
        let posix_tz = iana_to_posix_tz(&self.timezone);
        match parse_iso8601_epoch(&self.clock_datetime, posix_tz) {
            Ok(ep) if ep >= MIN_VALID_EPOCH => (true, "Valid (>= 2026-12-01 UTC)".into()),
            Ok(_) => (
                false,
                "Before MIN_VALID_EPOCH (2026-12-01T00:00:00Z)".into(),
            ),
            Err(e) => (false, format!("Invalid clock timestamp: {e}")),
        }
    }

    pub fn use_demo(&mut self) {
        self.mode_workspace = None;
        self.drops = demo_drops();
        self.parse_errors.clear();
        self.states.clear();
        self.watch_sig = None;
        self.reload_count = 0;
        self.last_reload_unix_ms = None;
        self.last_error = None;
        self.selected_drop_id = self.drops.first().map(|d| d.manifest.drop_id.clone());
        self.bump_rev();
    }

    pub fn load_workspace(&mut self, root: &Path) -> Result<usize, String> {
        if !root.is_dir() {
            let err = format!("Not a directory: {}", root.display());
            self.last_error = Some(err.clone());
            self.bump_rev();
            return Err(err);
        }
        let dirs = resolve_workspace_dirs(root);
        self.mode_workspace = Some(dirs.clone());
        self.states.clear();
        self.reload_count = 0;
        self.last_reload_unix_ms = None;
        self.last_error = None;
        let count = self.reload_workspace_internal(false)?;
        Ok(count)
    }

    pub fn rescan_workspace(&mut self) -> Result<usize, String> {
        if self.mode_workspace.is_some() {
            self.reload_workspace_internal(true)
        } else {
            self.bump_rev();
            Ok(self.drops.len())
        }
    }

    fn reload_workspace_internal(&mut self, is_hot_reload: bool) -> Result<usize, String> {
        let Some(dirs) = self.mode_workspace.clone() else {
            return Ok(self.drops.len());
        };
        let mut loaded = Vec::new();
        let mut parse_errors = Vec::new();
        let drops_dir = dirs.gifts_dir.join("drops");
        if drops_dir.is_dir() {
            let mut files: Vec<PathBuf> = fs::read_dir(&drops_dir)
                .map_err(|e| format!("read {}: {e}", drops_dir.display()))?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("json"))
                .collect();
            files.sort();
            for path in files.into_iter().take(MAX_DROPS) {
                let fname = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("manifest.json");
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                if meta.len() > MAX_MANIFEST_BYTES {
                    parse_errors.push(format!("{fname}: exceeds 256 KiB manifest limit"));
                    continue;
                }
                let raw = match fs::read_to_string(&path) {
                    Ok(s) => s,
                    Err(e) => {
                        parse_errors.push(format!("{fname}: {e}"));
                        continue;
                    }
                };
                match parse_manifest_json(&raw) {
                    Ok(manifest) => loaded.push(LoadedDrop {
                        manifest,
                        raw_json: raw,
                        source_file: Some(path),
                        synthetic_banner: false,
                    }),
                    Err(e) => parse_errors.push(format!("{fname}: {e}")),
                }
            }
        } else {
            parse_errors.push(format!(
                "No drops/ folder found under {}",
                dirs.gifts_dir.display()
            ));
        }

        loaded.sort_by(|a, b| {
            a.manifest
                .unlock_at
                .cmp(&b.manifest.unlock_at)
                .then_with(|| a.manifest.drop_id.cmp(&b.manifest.drop_id))
        });

        self.drops = loaded;
        self.parse_errors = parse_errors;
        let watch_dirs = self.watch_roots(&dirs);
        self.watch_sig = Some(WatchFingerprint::capture(&watch_dirs));
        if is_hot_reload {
            self.reload_count += 1;
            self.last_reload_unix_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_millis() as u64);
        }
        if let Some(sel) = &self.selected_drop_id {
            if !self.drops.iter().any(|d| d.manifest.drop_id == *sel) {
                self.selected_drop_id = self.drops.first().map(|d| d.manifest.drop_id.clone());
            }
        } else {
            self.selected_drop_id = self.drops.first().map(|d| d.manifest.drop_id.clone());
        }
        self.last_error = None;
        self.bump_rev();
        Ok(self.drops.len())
    }

    fn watch_roots(&self, dirs: &GiftsWorkspaceDirs) -> Vec<PathBuf> {
        let mut out = vec![dirs.gifts_dir.clone()];
        if dirs.sd_dir.is_dir() && !dirs.sd_dir.starts_with(&dirs.gifts_dir) {
            out.push(dirs.sd_dir.clone());
        }
        out
    }

    /// Poll workspace folder every 250ms for manifest/banner/vault/skin edits.
    pub fn check_hot_reload(&mut self) -> bool {
        let Some(dirs) = self.mode_workspace.clone() else {
            return false;
        };
        if self.last_watch_check.elapsed() < std::time::Duration::from_millis(WATCH_POLL_MS) {
            return false;
        }
        self.last_watch_check = Instant::now();
        let next = WatchFingerprint::capture(&self.watch_roots(&dirs));
        if self.watch_sig.as_ref() != Some(&next) {
            let _ = self.reload_workspace_internal(true);
            return true;
        }
        false
    }

    pub fn set_clock(
        &mut self,
        datetime: Option<String>,
        timezone: Option<String>,
        time_valid: Option<bool>,
    ) -> Result<(), String> {
        if let Some(tz) = timezone {
            let trimmed = tz.trim();
            if !trimmed.is_empty() {
                self.timezone = trimmed.to_owned();
            }
        }
        if let Some(dt) = datetime {
            let normalized = normalize_datetime_input(&dt);
            let posix_tz = iana_to_posix_tz(&self.timezone);
            parse_iso8601_epoch(&normalized, posix_tz)?;
            self.clock_datetime = normalized;
        }
        if let Some(valid) = time_valid {
            self.time_valid = valid;
        }
        self.bump_rev();
        Ok(())
    }

    pub fn set_milestone(&mut self, milestone: String) {
        self.milestone = milestone.trim().to_owned();
        self.bump_rev();
    }

    pub fn select_drop(&mut self, drop_id: &str) {
        if self.drops.iter().any(|d| d.manifest.drop_id == drop_id) {
            self.selected_drop_id = Some(drop_id.to_owned());
            self.bump_rev();
        }
    }

    /// Evaluate the current simulated clock against all drop manifests (non-mutating on disk).
    /// Returns `(newly_unlocked, first_unseen_id, effective_time_valid)`.
    pub fn evaluate_unlocks(&mut self) -> (usize, Option<String>, bool) {
        let (time_ok, _) = self.effective_time_valid();
        let posix_tz = iana_to_posix_tz(&self.timezone).to_owned();
        let now_epoch = parse_iso8601_epoch(&self.clock_datetime, &posix_tz)
            .unwrap_or(MIN_VALID_EPOCH);
        let ms_opt = (!self.milestone.is_empty()).then_some(self.milestone.as_str());

        let mut newly_unlocked = 0usize;
        for d in &self.drops {
            let m = &d.manifest;
            let due_by_date = time_ok
                && !m.unlock_at.trim().is_empty()
                && parse_iso8601_epoch(&m.unlock_at, &posix_tz).is_ok_and(|t| now_epoch >= t);
            let ms_id = m.milestone_id();
            let due_by_ms = ms_opt.is_some_and(|ms| !ms_id.is_empty() && ms_id == ms);
            if !due_by_date && !due_by_ms {
                continue;
            }
            let prev = self.states.get(&m.drop_id).cloned().unwrap_or_default();
            let needs_apply = !prev.unlocked || m.revision > prev.applied_revision;
            if !needs_apply {
                continue;
            }
            let mut next = prev.clone();
            if !prev.unlocked {
                next.unlocked = true;
                next.unlocked_at_epoch = now_epoch;
                next.seen = false;
                next.seen_at_epoch = 0;
                newly_unlocked += 1;
            } else if m.revision > prev.applied_revision && m.notify_on_revision {
                next.seen = false;
            }
            next.applied_revision = m.revision;
            next.playlist_path = computed_playlist_abs_path(m);
            self.states.insert(m.drop_id.clone(), next);
        }
        self.bump_rev();
        let first_unseen = self.unlocked_drops().into_iter().find(|d| !d.seen).map(|d| d.drop_id);
        (newly_unlocked, first_unseen, time_ok)
    }

    pub fn force_unlock(&mut self, drop_id: &str, seen: bool) -> Result<(), String> {
        let Some(d) = self.drops.iter().find(|d| d.manifest.drop_id == drop_id) else {
            return Err(format!("Unknown drop '{drop_id}'"));
        };
        let now_epoch = self.clock_epoch();
        let m = &d.manifest;
        let prev = self.states.get(drop_id).cloned().unwrap_or_default();
        let next = SimDropState {
            unlocked: true,
            unlocked_at_epoch: if prev.unlocked_at_epoch > 0 {
                prev.unlocked_at_epoch
            } else {
                now_epoch
            },
            seen,
            seen_at_epoch: if seen { now_epoch } else { 0 },
            applied_revision: m.revision,
            playlist_path: computed_playlist_abs_path(m),
        };
        self.states.insert(drop_id.to_owned(), next);
        self.selected_drop_id = Some(drop_id.to_owned());
        self.bump_rev();
        Ok(())
    }

    pub fn mark_seen(&mut self, drop_id: &str) -> Result<(), String> {
        let now_epoch = self.clock_epoch();
        let Some(st) = self.states.get_mut(drop_id) else {
            return Err(format!("Drop not unlocked: {drop_id}"));
        };
        if !st.unlocked {
            return Err(format!("Drop not unlocked: {drop_id}"));
        }
        st.seen = true;
        st.seen_at_epoch = now_epoch;
        self.bump_rev();
        Ok(())
    }

    pub fn relock_drop(&mut self, drop_id: &str) {
        self.states.remove(drop_id);
        self.bump_rev();
    }

    pub fn reset_states(&mut self) {
        self.states.clear();
        self.bump_rev();
    }

    pub fn save_manifest(&mut self, drop_id: &str, json: &str) -> Result<String, String> {
        let parsed = parse_manifest_json(json)?;
        let pretty = serde_json::to_string_pretty(&parsed)
            .map_err(|e| format!("Failed to format JSON: {e}"))?;
        let new_id = parsed.drop_id.clone();

        if let Some(dirs) = self.mode_workspace.clone() {
            let drops_dir = dirs.gifts_dir.join("drops");
            fs::create_dir_all(&drops_dir)
                .map_err(|e| format!("create {}: {e}", drops_dir.display()))?;
            let existing = self
                .drops
                .iter()
                .find(|d| d.manifest.drop_id == drop_id)
                .and_then(|d| d.source_file.clone());
            let target = match existing {
                Some(path) if new_id == drop_id => path,
                _ => drops_dir.join(format!("{new_id}.json")),
            };
            if !target.starts_with(&drops_dir) {
                return Err("Manifest path escapes drops/ directory".into());
            }
            write_atomic(&target, format!("{pretty}\n").as_bytes())?;
            self.selected_drop_id = Some(new_id.clone());
            self.reload_workspace_internal(false)?;
        } else {
            if let Some(slot) = self.drops.iter_mut().find(|d| d.manifest.drop_id == drop_id) {
                slot.manifest = parsed;
                slot.raw_json = pretty;
            } else {
                self.drops.push(LoadedDrop {
                    manifest: parsed,
                    raw_json: pretty,
                    source_file: None,
                    synthetic_banner: true,
                });
            }
            self.drops.sort_by(|a, b| {
                a.manifest
                    .unlock_at
                    .cmp(&b.manifest.unlock_at)
                    .then_with(|| a.manifest.drop_id.cmp(&b.manifest.drop_id))
            });
            self.selected_drop_id = Some(new_id.clone());
            self.bump_rev();
        }
        Ok(new_id)
    }

    pub fn create_drop(
        &mut self,
        drop_id: &str,
        kind: &str,
        title: &str,
        unlock_at: &str,
    ) -> Result<String, String> {
        let id = drop_id.trim();
        if !is_valid_drop_id(id) {
            return Err(format!("Invalid drop_id '{id}' (use alphanumeric, -, _, .)"));
        }
        if self.drops.iter().any(|d| d.manifest.drop_id == id) {
            return Err(format!("Drop '{id}' already exists"));
        }
        let kind_norm = match kind.trim().to_ascii_lowercase().as_str() {
            "playlist" => "playlist",
            "skin" => "skin",
            _ => "chapter",
        }
        .to_owned();
        let title_clean = title.trim();
        if title_clean.is_empty() {
            return Err("Title cannot be empty".into());
        }
        let unlock_norm = if unlock_at.trim().is_empty() {
            "2027-02-14T00:00:00".to_owned()
        } else {
            normalize_datetime_input(unlock_at)
        };
        let manifest = DropManifestRaw {
            schema_version: 1,
            drop_id: id.to_owned(),
            revision: 1,
            kind: kind_norm.clone(),
            title: title_clean.to_owned(),
            subtitle: "New Chapter".into(),
            liner_note: "Write your personal note here. Use Prev/Next on the player to scroll long notes.".into(),
            banner_path: String::new(),
            accent_hex: "#FF5EA8".into(),
            unlock_at: unlock_norm,
            milestone: None,
            notify_on_revision: false,
            playlist_name: if kind_norm == "skin" {
                String::new()
            } else {
                title_clean.to_owned()
            },
            tracks: Vec::new(),
            extra_playlists: Vec::new(),
            skin: if kind_norm == "skin" || kind_norm == "chapter" {
                Some(DropSkinRaw {
                    id: String::new(),
                    name: String::new(),
                })
            } else {
                None
            },
        };
        let json = serde_json::to_string_pretty(&manifest)
            .map_err(|e| format!("serialize error: {e}"))?;
        self.save_manifest(id, &json)
    }

    /// Spoiler-safe unlocked drops sent to `AppModel.platform.homelab.gifts.drops`.
    /// Locked drops NEVER appear here.
    pub fn unlocked_drops(&self) -> Vec<UnlockedDrop> {
        let posix_tz = iana_to_posix_tz(&self.timezone);
        let mut out = Vec::new();
        for d in &self.drops {
            let m = &d.manifest;
            let Some(st) = self.states.get(&m.drop_id) else {
                continue;
            };
            if !st.unlocked {
                continue;
            }
            let banner_path = if d.synthetic_banner {
                format!("synthetic:{}", m.drop_id)
            } else {
                self.resolve_banner_file(&m.banner_path)
                    .map(|p| p.display().to_string())
                    .unwrap_or_default()
            };
            let unlocked_label = if st.unlocked_at_epoch > 0 {
                format_local_date(st.unlocked_at_epoch, posix_tz)
            } else {
                String::new()
            };
            out.push(UnlockedDrop {
                drop_id: m.drop_id.clone(),
                revision: m.revision,
                kind: m.kind.clone(),
                title: m.title.clone(),
                subtitle: m.subtitle.clone(),
                liner_note: m.liner_note.clone(),
                banner_path,
                accent_hex: m.accent_hex.clone(),
                unlocked_at_epoch: st.unlocked_at_epoch,
                unlocked_label,
                seen: st.seen,
                track_count: m.tracks.len(),
                playlist_path: st.playlist_path.clone(),
                skin_id: m.skin_id(),
                skin_name: m.skin_name(),
            });
        }
        out.sort_by(|a, b| {
            b.unlocked_at_epoch
                .cmp(&a.unlocked_at_epoch)
                .then_with(|| a.drop_id.cmp(&b.drop_id))
        });
        out
    }

    /// Build simulated playlists and placeholder `Track` objects for all currently unlocked drops.
    pub fn simulated_playlists_and_tracks(&self, next_track_id: i64) -> (Vec<Playlist>, Vec<Track>) {
        let mut playlists = Vec::new();
        let mut tracks = Vec::new();
        let mut id = next_track_id;

        for d in &self.drops {
            let m = &d.manifest;
            let Some(st) = self.states.get(&m.drop_id) else {
                continue;
            };
            if !st.unlocked || st.playlist_path.is_empty() || m.tracks.is_empty() {
                continue;
            }
            let pl_name = effective_playlist_name(m);
            let mut entries = Vec::new();
            for (idx, tr) in m.tracks.iter().enumerate() {
                let Ok(rel) = resolve_public_relpath(tr, &pl_name) else {
                    continue;
                };
                let abs = PathBuf::from("/media/sd").join(&rel);
                let loc = relative_from_gift_playlists(&rel);
                entries.push(PlaylistEntry {
                    location: loc,
                    ..Default::default()
                });
                let title = if !tr.title.is_empty() {
                    tr.title.clone()
                } else {
                    abs.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Gift Track")
                        .to_owned()
                };
                let artist = if !tr.artist.is_empty() {
                    tr.artist.clone()
                } else {
                    "Surprise Drop".to_owned()
                };
                let album = if !tr.album.is_empty() {
                    tr.album.clone()
                } else {
                    pl_name.clone()
                };
                let ext = abs
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("flac")
                    .to_ascii_lowercase();
                tracks.push(Track {
                    id,
                    source_id: "uuid:CARD".into(),
                    path: abs,
                    filename: format!("{title}.{ext}"),
                    size: 24_000_000,
                    mtime: st.unlocked_at_epoch as i64,
                    title,
                    artist: artist.clone(),
                    album,
                    album_artist: artist,
                    track: idx as u32 + 1,
                    disc: 1,
                    duration_ms: tr.duration.saturating_mul(1000).max(180_000),
                    codec: ext,
                    sample_rate: 44_100,
                    channels: 2,
                    bitrate: 1_024_000,
                    artwork: true,
                    online: true,
                    ..Default::default()
                });
                id += 1;
            }
            if !entries.is_empty() {
                playlists.push(Playlist {
                    path: PathBuf::from(&st.playlist_path),
                    name: pl_name,
                    entries: entries.clone(),
                    stamp: (1, 1),
                    ..Default::default()
                });
                for extra in &m.extra_playlists {
                    let trimmed = extra.name.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let extra_entries: Vec<PlaylistEntry> = extra
                        .track_indices
                        .iter()
                        .filter_map(|&idx| entries.get(idx).cloned())
                        .collect();
                    if extra_entries.is_empty() {
                        continue;
                    }
                    let extra_path = PathBuf::from("/media/sd/Gift/Playlists")
                        .join(format!("{}.m3u8", sanitize_filename(trimmed)));
                    playlists.push(Playlist {
                        path: extra_path,
                        name: trimmed.to_owned(),
                        entries: extra_entries,
                        stamp: (1, 1),
                        ..Default::default()
                    });
                }
            }
        }
        (playlists, tracks)
    }

    /// Resolve a skin folder for `Effect::GiftsApplySkin(skin_id)` inside workspace vault/dest dirs.
    pub fn resolve_skin_dir(&self, skin_id: &str) -> Option<(PathBuf, String)> {
        if !is_valid_skin_id(skin_id) {
            return None;
        }
        if let Some(dirs) = &self.mode_workspace {
            let vault_dir = dirs.gifts_dir.join("vault_skins").join(skin_id);
            if vault_dir.is_dir() {
                return Some((vault_dir, "vault_skins".into()));
            }
            let dest_dir = dirs.skins_dest_dir.join(skin_id);
            if dest_dir.is_dir() {
                return Some((dest_dir, "dest_skins".into()));
            }
        }
        None
    }

    pub fn banner_rgba_for_drop(&self, drop_id: &str) -> Option<(u32, u32, Vec<u8>)> {
        let d = self.drops.iter().find(|d| d.manifest.drop_id == drop_id)?;
        if let Some(path) = self.resolve_banner_file(&d.manifest.banner_path) {
            if let Ok(decoded) = png::decode_image(&path, MAX_BANNER_W, MAX_BANNER_H) {
                return Some(decoded);
            }
        }
        if d.synthetic_banner {
            let accent = parse_accent_rgba(&d.manifest.accent_hex);
            return Some(generate_demo_banner(
                &d.manifest.drop_id,
                accent,
                MAX_BANNER_W,
                MAX_BANNER_H,
            ));
        }
        None
    }

    pub fn banner_png_bytes_for_drop(&self, drop_id: &str) -> Option<Vec<u8>> {
        let d = self.drops.iter().find(|d| d.manifest.drop_id == drop_id)?;
        if let Some(path) = self.resolve_banner_file(&d.manifest.banner_path) {
            if let Ok(bytes) = fs::read(&path) {
                return Some(bytes);
            }
        }
        if d.synthetic_banner {
            let accent = parse_accent_rgba(&d.manifest.accent_hex);
            let (w, h, rgba) = generate_demo_banner(
                &d.manifest.drop_id,
                accent,
                MAX_BANNER_W,
                MAX_BANNER_H,
            );
            return encode_rgba_png(w, h, &rgba).ok();
        }
        None
    }

    pub fn set_boot_splash_file(&mut self, path: &Path, raw_label: String, progress: f32) -> Result<(), String> {
        let next_rev = self.boot_splash.image_rev.wrapping_add(1);
        match png::decode_image(path, MAX_BANNER_W, MAX_BANNER_H) {
            Ok((w, h, rgba)) => {
                self.boot_splash = BootSplashState {
                    active: true,
                    path: Some(raw_label),
                    source: "file".into(),
                    rgba: Some((w, h, rgba)),
                    progress: progress.clamp(0.0, 1.0),
                    error: None,
                    image_rev: next_rev,
                };
                self.bump_rev();
                Ok(())
            }
            Err(err) => {
                self.boot_splash = BootSplashState {
                    active: false,
                    path: Some(raw_label),
                    source: "none".into(),
                    rgba: None,
                    progress: progress.clamp(0.0, 1.0),
                    error: Some(err.clone()),
                    image_rev: next_rev,
                };
                self.bump_rev();
                Err(err)
            }
        }
    }

    pub fn set_boot_splash_error(&mut self, raw_label: String, err: String) {
        let next_rev = self.boot_splash.image_rev.wrapping_add(1);
        self.boot_splash = BootSplashState {
            active: false,
            path: Some(raw_label),
            source: "none".into(),
            rgba: None,
            progress: self.boot_splash.progress,
            error: Some(err),
            image_rev: next_rev,
        };
        self.bump_rev();
    }

    pub fn set_boot_splash_demo(&mut self, progress: f32) {
        let rgba = generate_demo_splash(MAX_BANNER_W, MAX_BANNER_H);
        let next_rev = self.boot_splash.image_rev.wrapping_add(1);
        self.boot_splash = BootSplashState {
            active: true,
            path: None,
            source: "demo".into(),
            rgba: Some(rgba),
            progress: progress.clamp(0.0, 1.0),
            error: None,
            image_rev: next_rev,
        };
        self.bump_rev();
    }

    /// Update dissolve progress (`0.0` splash -> `1.0` UI).
    ///
    /// Returns `true` when the workbench DTO should refresh (when `active` flips
    /// on or progress reaches an endpoint `0.0` / `1.0`), avoiding full DTO
    /// rebuilds on every 60 Hz animation frame.
    pub fn set_boot_splash_progress(&mut self, progress: f32) -> bool {
        let clamped = progress.clamp(0.0, 1.0);
        let prev = self.boot_splash.progress;
        self.boot_splash.progress = clamped;
        let activated = if self.boot_splash.rgba.is_some() && !self.boot_splash.active {
            self.boot_splash.active = true;
            true
        } else {
            false
        };
        let endpoint = (clamped == 0.0 || clamped == 1.0) && clamped != prev;
        if activated || endpoint {
            self.bump_rev();
            return true;
        }
        false
    }

    pub fn clear_boot_splash(&mut self) {
        if self.boot_splash.active {
            self.boot_splash.active = false;
            self.bump_rev();
        }
    }

    fn resolve_banner_file(&self, raw: &str) -> Option<PathBuf> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let dirs = self.mode_workspace.as_ref()?;
        let candidate = if Path::new(trimmed).is_absolute() {
            PathBuf::from(trimmed)
        } else {
            let rel = validate_relative_subpath(trimmed, "banner_path").ok()?;
            dirs.gifts_dir.join(rel)
        };
        if candidate.is_file() && candidate.starts_with(&dirs.gifts_dir) {
            Some(candidate)
        } else {
            None
        }
    }

    fn bump_rev(&mut self) {
        self.rev = self.rev.wrapping_add(1);
    }

    pub fn workbench_dto(&self, shipped_skins: &[SkinInfo]) -> UnlockWorkbenchDto {
        let posix_tz = iana_to_posix_tz(&self.timezone).to_owned();
        let clock_epoch = parse_iso8601_epoch(&self.clock_datetime, &posix_tz)
            .unwrap_or(MIN_VALID_EPOCH);
        let (eff_time_valid, time_gate_reason) = self.effective_time_valid();
        let ms_opt = (!self.milestone.is_empty()).then_some(self.milestone.as_str());

        // Pre-pass: track shared `vault_file` usage and earliest unlock timestamp.
        let mut vault_users: BTreeMap<String, Vec<(Option<u64>, String)>> = BTreeMap::new();
        let mut milestones_set: BTreeSet<String> = BTreeSet::new();
        for d in &self.drops {
            let m = &d.manifest;
            let ms = m.milestone_id();
            if !ms.is_empty() {
                milestones_set.insert(ms);
            }
            let ep = if m.unlock_at.trim().is_empty() {
                None
            } else {
                parse_iso8601_epoch(&m.unlock_at, &posix_tz).ok()
            };
            for tr in &m.tracks {
                if tr.hide_until_unlock {
                    if let Ok(rel) = validate_relative_subpath(&tr.vault_file, "vault_file") {
                        vault_users
                            .entry(rel.display().to_string())
                            .or_default()
                            .push((ep, m.drop_id.clone()));
                    }
                }
            }
        }

        let mut drops_out = Vec::with_capacity(self.drops.len());
        let mut unlocked_count = 0usize;
        let mut unseen_count = 0usize;
        let mut error_total = self.parse_errors.len();
        let mut warning_total = 0usize;

        for d in &self.drops {
            let m = &d.manifest;
            let st = self.states.get(&m.drop_id);
            let is_unlocked = st.is_some_and(|s| s.unlocked);
            let is_seen = st.is_some_and(|s| s.seen);
            if is_unlocked {
                unlocked_count += 1;
                if !is_seen {
                    unseen_count += 1;
                }
            }
            let status = if !is_unlocked {
                "locked"
            } else if is_seen {
                "unlocked_seen"
            } else {
                "unlocked_unseen"
            }
            .to_owned();

            let mut errors = Vec::new();
            let mut warnings = Vec::new();

            let target_epoch = if m.unlock_at.trim().is_empty() {
                None
            } else {
                match parse_iso8601_epoch(&m.unlock_at, &posix_tz) {
                    Ok(ep) => Some(ep),
                    Err(e) => {
                        errors.push(format!("Invalid unlock_at '{}': {e}", m.unlock_at));
                        None
                    }
                }
            };
            let target_local_label = target_epoch
                .map(|ep| format_local_datetime(ep, &posix_tz))
                .unwrap_or_default();

            let ms_id = m.milestone_id();
            let due_by_date = target_epoch.is_some_and(|t| clock_epoch >= t);
            let due_by_ms = ms_opt.is_some_and(|ms| !ms_id.is_empty() && ms_id == ms);
            let due_now = (eff_time_valid && due_by_date) || due_by_ms;
            let eval_reason = if due_by_ms {
                "milestone_match"
            } else if !eff_time_valid {
                "time_invalid"
            } else if !m.unlock_at.trim().is_empty() && target_epoch.is_none() {
                "invalid_date"
            } else if due_by_date {
                "date_due"
            } else {
                "future_locked"
            }
            .to_owned();

            let pl_name = effective_playlist_name(m);
            let has_playlist =
                matches!(m.kind.as_str(), "playlist" | "chapter") && !m.tracks.is_empty();
            let pl_relpath = if has_playlist {
                format!("Gift/Playlists/{}.m3u8", sanitize_filename(&pl_name))
            } else {
                String::new()
            };
            let pl_abs_path = if has_playlist {
                format!("/media/sd/{pl_relpath}")
            } else {
                String::new()
            };

            let mut m3u8_lines = vec!["#EXTM3U".to_owned()];
            let mut tracks_out = Vec::with_capacity(m.tracks.len());
            for (idx, tr) in m.tracks.iter().enumerate() {
                let mut tr_err: Option<String> = None;
                let resolved_rel = match resolve_public_relpath(tr, &pl_name) {
                    Ok(p) => p,
                    Err(e) => {
                        errors.push(format!("Track #{}: {e}", idx + 1));
                        tr_err = Some(e);
                        PathBuf::new()
                    }
                };
                let mut source_exists = false;
                let mut public_exists = false;
                let mut file_size = 0u64;
                let mut shared_with = Vec::new();
                let mut earliest_drop_id = None;

                if tr.hide_until_unlock {
                    match validate_relative_subpath(&tr.vault_file, "vault_file") {
                        Ok(src_rel) => {
                            let key = src_rel.display().to_string();
                            if let Some(users) = vault_users.get(&key) {
                                if users.len() > 1 {
                                    for (_, oid) in users {
                                        if oid != &m.drop_id {
                                            shared_with.push(oid.clone());
                                        }
                                    }
                                    earliest_drop_id = users
                                        .iter()
                                        .min_by_key(|(ep, id)| (ep.unwrap_or(u64::MAX), id.as_str()))
                                        .map(|(_, id)| id.clone());
                                    if !shared_with.is_empty() {
                                        warnings.push(format!(
                                            "Track #{} vault file '{}' is shared with {} (earliest: {})",
                                            idx + 1,
                                            tr.vault_file,
                                            shared_with.join(", "),
                                            earliest_drop_id.as_deref().unwrap_or("?")
                                        ));
                                    }
                                }
                            }
                            if let Some(dirs) = &self.mode_workspace {
                                let src_abs = dirs.sd_dir.join(".gift_vault").join(&src_rel);
                                if src_abs.is_file() {
                                    source_exists = true;
                                    file_size = fs::metadata(&src_abs).map(|x| x.len()).unwrap_or(0);
                                }
                                if !resolved_rel.as_os_str().is_empty() {
                                    let pub_abs = dirs.sd_dir.join(&resolved_rel);
                                    if pub_abs.is_file() {
                                        public_exists = true;
                                        if file_size == 0 {
                                            file_size =
                                                fs::metadata(&pub_abs).map(|x| x.len()).unwrap_or(0);
                                        }
                                    }
                                }
                                if !source_exists && !public_exists {
                                    let msg = format!("Missing vault file '{}'", tr.vault_file);
                                    errors.push(format!("Track #{}: {msg}", idx + 1));
                                    tr_err = Some(msg);
                                }
                            } else {
                                // Demo mode: pretend media exists for clean simulation preview.
                                source_exists = true;
                                file_size = 24_000_000 + (idx as u64 * 2_400_000);
                            }
                        }
                        Err(e) => {
                            errors.push(format!("Track #{}: {e}", idx + 1));
                            tr_err = Some(e);
                        }
                    }
                } else if let Some(dirs) = &self.mode_workspace {
                    if !resolved_rel.as_os_str().is_empty() {
                        let pub_abs = dirs.sd_dir.join(&resolved_rel);
                        if pub_abs.is_file() {
                            public_exists = true;
                            file_size = fs::metadata(&pub_abs).map(|x| x.len()).unwrap_or(0);
                        } else {
                            let msg = format!("Missing open track '{}'", resolved_rel.display());
                            errors.push(format!("Track #{}: {msg}", idx + 1));
                            tr_err = Some(msg);
                        }
                    }
                } else {
                    public_exists = true;
                    file_size = 22_000_000 + (idx as u64 * 1_800_000);
                }

                if !resolved_rel.as_os_str().is_empty() && has_playlist {
                    m3u8_lines.push(format_extinf(tr));
                    m3u8_lines.push(relative_from_gift_playlists(&resolved_rel));
                }

                tracks_out.push(TrackMaterialDto {
                    index: idx,
                    hide_until_unlock: tr.hide_until_unlock,
                    vault_file: tr.vault_file.clone(),
                    public_relpath: tr.public_relpath.clone(),
                    resolved_relpath: resolved_rel.display().to_string(),
                    source_exists,
                    public_exists,
                    file_size,
                    artist: tr.artist.clone(),
                    album: tr.album.clone(),
                    title: tr.title.clone(),
                    duration: tr.duration,
                    mbid: tr.mbid.clone(),
                    shared_with,
                    earliest_drop_id,
                    error: tr_err,
                });
            }

            let m3u8_preview = if has_playlist {
                m3u8_lines.join("\n")
            } else {
                String::new()
            };

            let banner = self.inspect_banner(d, &mut errors, &mut warnings);
            let skin = self.inspect_skin(m, shipped_skins, &mut errors, &mut warnings);

            if m.accent_hex.trim().is_empty() {
                warnings.push("No accent_hex set (defaults to #FF5EA8)".into());
            } else if parse_accent_hex(&m.accent_hex).is_none() {
                warnings.push(format!(
                    "Invalid accent_hex '{}' (expected #RRGGBB; defaults to #FF5EA8)",
                    m.accent_hex
                ));
            }
            if m.liner_note.trim().is_empty() {
                warnings.push("No liner_note configured".into());
            }

            let mock_drop = UnlockedDrop {
                drop_id: m.drop_id.clone(),
                revision: m.revision,
                kind: m.kind.clone(),
                title: m.title.clone(),
                subtitle: m.subtitle.clone(),
                liner_note: m.liner_note.clone(),
                banner_path: String::new(),
                accent_hex: m.accent_hex.clone(),
                unlocked_at_epoch: st.map_or(clock_epoch, |s| s.unlocked_at_epoch),
                unlocked_label: String::new(),
                seen: is_seen,
                track_count: m.tracks.len(),
                playlist_path: pl_abs_path.clone(),
                skin_id: m.skin_id(),
                skin_name: m.skin_name(),
            };
            let btns: Vec<String> = reveal_buttons(&mock_drop)
                .into_iter()
                .map(|(label, _)| label.to_owned())
                .collect();

            error_total += errors.len();
            warning_total += warnings.len();

            drops_out.push(DropWorkbenchDto {
                drop_id: m.drop_id.clone(),
                schema_version: m.schema_version,
                revision: m.revision,
                kind: m.kind.clone(),
                title: m.title.clone(),
                subtitle: m.subtitle.clone(),
                liner_note: m.liner_note.clone(),
                accent_hex: if m.accent_hex.trim().is_empty() {
                    "#FF5EA8".into()
                } else {
                    m.accent_hex.clone()
                },
                accent_rgba: parse_accent_rgba(&m.accent_hex),
                unlock_at: m.unlock_at.clone(),
                milestone: ms_id,
                notify_on_revision: m.notify_on_revision,
                playlist_name: pl_name,
                source_file: d.source_file.as_ref().map(|p| p.display().to_string()),
                raw_json: d.raw_json.clone(),
                status,
                due_now,
                eval_reason,
                target_epoch,
                target_local_label,
                unlocked_at_epoch: st.map_or(0, |s| s.unlocked_at_epoch),
                unlocked_label: st
                    .filter(|s| s.unlocked_at_epoch > 0)
                    .map(|s| format_local_date(s.unlocked_at_epoch, &posix_tz))
                    .unwrap_or_default(),
                applied_revision: st.map_or(0, |s| s.applied_revision),
                playlist_relpath: pl_relpath,
                playlist_abs_path: pl_abs_path,
                m3u8_preview,
                banner,
                tracks: tracks_out,
                skin,
                reveal_buttons: btns,
                errors,
                warnings,
            });
        }

        let presets = self.build_presets();
        let boot_splash = BootSplashDto {
            active: self.boot_splash.active,
            path: self.boot_splash.path.clone(),
            source: self.boot_splash.source.clone(),
            width: self.boot_splash.rgba.as_ref().map_or(0, |(w, _, _)| *w),
            height: self.boot_splash.rgba.as_ref().map_or(0, |(_, h, _)| *h),
            progress: self.boot_splash.progress,
            error: self.boot_splash.error.clone(),
        };

        UnlockWorkbenchDto {
            rev: self.rev,
            mode: if self.mode_workspace.is_some() {
                "workspace"
            } else {
                "demo"
            }
            .into(),
            workspace_path: self
                .mode_workspace
                .as_ref()
                .map(|w| w.root.display().to_string()),
            gifts_dir: self
                .mode_workspace
                .as_ref()
                .map(|w| w.gifts_dir.display().to_string()),
            sd_dir: self
                .mode_workspace
                .as_ref()
                .map(|w| w.sd_dir.display().to_string()),
            skins_dest_dir: self
                .mode_workspace
                .as_ref()
                .map(|w| w.skins_dest_dir.display().to_string()),
            watching: self.mode_workspace.is_some(),
            reload_count: self.reload_count,
            last_reload_unix_ms: self.last_reload_unix_ms,
            last_error: self.last_error.clone(),
            parse_errors: self.parse_errors.clone(),
            clock_datetime: self.clock_datetime.clone(),
            clock_epoch,
            timezone: self.timezone.clone(),
            posix_tz,
            time_valid: self.time_valid,
            effective_time_valid: eff_time_valid,
            time_gate_reason,
            milestone: self.milestone.clone(),
            selected_drop_id: self.selected_drop_id.clone(),
            presets,
            available_milestones: milestones_set.into_iter().collect(),
            summary: GiftsSummaryDto {
                total: drops_out.len(),
                locked: drops_out.len().saturating_sub(unlocked_count),
                unlocked: unlocked_count,
                unseen: unseen_count,
                errors: error_total,
                warnings: warning_total,
            },
            boot_splash,
            drops: drops_out,
        }
    }

    fn inspect_banner(
        &self,
        d: &LoadedDrop,
        errors: &mut Vec<String>,
        warnings: &mut Vec<String>,
    ) -> BannerInfoDto {
        let configured = d.manifest.banner_path.trim().to_owned();
        if d.synthetic_banner && configured.is_empty() {
            return BannerInfoDto {
                path_configured: "(built-in demo)".into(),
                resolved_path: format!("synthetic:{}", d.manifest.drop_id),
                source: "synthetic_demo".into(),
                exists: true,
                width: MAX_BANNER_W,
                height: MAX_BANNER_H,
                bytes: 0,
                valid: true,
                error: None,
            };
        }
        if configured.is_empty() {
            warnings.push("No banner_path set (reveal uses procedural Vice-night backdrop)".into());
            return BannerInfoDto {
                path_configured: String::new(),
                resolved_path: String::new(),
                source: "none".into(),
                exists: false,
                width: 0,
                height: 0,
                bytes: 0,
                valid: true,
                error: None,
            };
        }
        let Some(dirs) = &self.mode_workspace else {
            return BannerInfoDto {
                path_configured: configured,
                resolved_path: String::new(),
                source: "none".into(),
                exists: false,
                width: 0,
                height: 0,
                bytes: 0,
                valid: true,
                error: None,
            };
        };
        let candidate = if Path::new(&configured).is_absolute() {
            PathBuf::from(&configured)
        } else {
            match validate_relative_subpath(&configured, "banner_path") {
                Ok(rel) => dirs.gifts_dir.join(rel),
                Err(e) => {
                    errors.push(format!("Banner: {e}"));
                    return BannerInfoDto {
                        path_configured: configured,
                        resolved_path: String::new(),
                        source: "file".into(),
                        exists: false,
                        width: 0,
                        height: 0,
                        bytes: 0,
                        valid: false,
                        error: Some(e),
                    };
                }
            }
        };
        if !candidate.starts_with(&dirs.gifts_dir) {
            let msg = "banner_path escapes gifts directory".to_owned();
            errors.push(format!("Banner: {msg}"));
            return BannerInfoDto {
                path_configured: configured,
                resolved_path: candidate.display().to_string(),
                source: "file".into(),
                exists: false,
                width: 0,
                height: 0,
                bytes: 0,
                valid: false,
                error: Some(msg),
            };
        }
        if !candidate.is_file() {
            let msg = format!("Missing banner PNG '{}'", configured);
            errors.push(format!("Banner: {msg}"));
            return BannerInfoDto {
                path_configured: configured,
                resolved_path: candidate.display().to_string(),
                source: "file".into(),
                exists: false,
                width: 0,
                height: 0,
                bytes: 0,
                valid: false,
                error: Some(msg),
            };
        }
        let bytes = fs::metadata(&candidate).map(|m| m.len()).unwrap_or(0);
        if bytes > MAX_BANNER_BYTES {
            let msg = format!("Banner is {bytes} bytes (limit 4 MiB)");
            errors.push(format!("Banner: {msg}"));
            return BannerInfoDto {
                path_configured: configured,
                resolved_path: candidate.display().to_string(),
                source: "file".into(),
                exists: true,
                width: 0,
                height: 0,
                bytes,
                valid: false,
                error: Some(msg),
            };
        }
        match png::decode_image(&candidate, MAX_BANNER_W, MAX_BANNER_H) {
            Ok((w, h, _)) => BannerInfoDto {
                path_configured: configured,
                resolved_path: candidate.display().to_string(),
                source: "file".into(),
                exists: true,
                width: w,
                height: h,
                bytes,
                valid: true,
                error: None,
            },
            Err(e) => {
                errors.push(format!("Banner decode failed: {e}"));
                BannerInfoDto {
                    path_configured: configured,
                    resolved_path: candidate.display().to_string(),
                    source: "file".into(),
                    exists: true,
                    width: 0,
                    height: 0,
                    bytes,
                    valid: false,
                    error: Some(e),
                }
            }
        }
    }

    fn inspect_skin(
        &self,
        m: &DropManifestRaw,
        shipped_skins: &[SkinInfo],
        errors: &mut Vec<String>,
        warnings: &mut Vec<String>,
    ) -> SkinMaterialDto {
        let skin_id = m.skin_id();
        let skin_name = m.skin_name();
        if skin_id.is_empty() {
            return SkinMaterialDto {
                skin_id,
                skin_name,
                source: "none".into(),
                dir: String::new(),
                exists: false,
                manifest_valid: false,
                problem: None,
                swatch: Vec::new(),
                layouts: Vec::new(),
                warnings: Vec::new(),
            };
        }
        if !is_valid_skin_id(&skin_id) {
            let msg = format!("Invalid skin id '{skin_id}'");
            errors.push(msg.clone());
            return SkinMaterialDto {
                skin_id,
                skin_name,
                source: "missing".into(),
                dir: String::new(),
                exists: false,
                manifest_valid: false,
                problem: Some(msg),
                swatch: Vec::new(),
                layouts: Vec::new(),
                warnings: Vec::new(),
            };
        }
        if let Some((dir, source)) = self.resolve_skin_dir(&skin_id) {
            let mut swatch = Vec::new();
            if let Some(parent) = dir.parent() {
                if let Some(info) = skins::scan(&[parent.to_path_buf()])
                    .into_iter()
                    .find(|s| s.dir == dir)
                {
                    if let Some((a, b)) = info.swatch {
                        swatch = vec![a, b];
                    }
                }
            }
            match skins::load(&dir, &skin_id, &|p, mw, mh| png::decode_image(p, mw, mh)) {
                Ok(loaded) => {
                    for w in &loaded.warnings {
                        warnings.push(format!("Skin '{skin_id}': {w}"));
                    }
                    SkinMaterialDto {
                        skin_id,
                        skin_name: if skin_name.is_empty() {
                            loaded.name.clone()
                        } else {
                            skin_name
                        },
                        source,
                        dir: dir.display().to_string(),
                        exists: true,
                        manifest_valid: true,
                        problem: None,
                        swatch,
                        layouts: loaded.layout_names().into_iter().map(str::to_owned).collect(),
                        warnings: loaded.warnings.clone(),
                    }
                }
                Err(e) => {
                    errors.push(format!("Skin '{skin_id}': {e}"));
                    SkinMaterialDto {
                        skin_id,
                        skin_name,
                        source,
                        dir: dir.display().to_string(),
                        exists: true,
                        manifest_valid: false,
                        problem: Some(e),
                        swatch,
                        layouts: Vec::new(),
                        warnings: Vec::new(),
                    }
                }
            }
        } else if let Some(info) = shipped_skins.iter().find(|s| s.id == skin_id) {
            let swatch = info
                .swatch
                .map(|(a, b)| vec![a, b])
                .unwrap_or_default();
            if let Some(prob) = &info.problem {
                errors.push(format!("Skin '{skin_id}': {prob}"));
            }
            SkinMaterialDto {
                skin_id,
                skin_name: if skin_name.is_empty() {
                    info.name.clone()
                } else {
                    skin_name
                },
                source: "shipped".into(),
                dir: info.dir.display().to_string(),
                exists: true,
                manifest_valid: info.problem.is_none(),
                problem: info.problem.clone(),
                swatch,
                layouts: Vec::new(),
                warnings: Vec::new(),
            }
        } else {
            let msg = format!("Missing vault skin '{skin_id}'");
            errors.push(msg.clone());
            SkinMaterialDto {
                skin_id,
                skin_name,
                source: "missing".into(),
                dir: String::new(),
                exists: false,
                manifest_valid: false,
                problem: Some(msg),
                swatch: Vec::new(),
                layouts: Vec::new(),
                warnings: Vec::new(),
            }
        }
    }

    fn build_presets(&self) -> Vec<ClockPresetDto> {
        let posix_tz = iana_to_posix_tz(&self.timezone);
        let mut presets = vec![ClockPresetDto {
            id: "pre-gate".into(),
            label: "Pre-Gate (Nov 2026)".into(),
            datetime: "2026-11-25T12:00:00".into(),
            description: "Tests MIN_VALID_EPOCH refusal".into(),
        }];
        let mut dated: Vec<(u64, String, String)> = self
            .drops
            .iter()
            .filter_map(|d| {
                let raw = d.manifest.unlock_at.trim();
                if raw.is_empty() {
                    return None;
                }
                let ep = parse_iso8601_epoch(raw, posix_tz).ok()?;
                Some((ep, d.manifest.drop_id.clone(), d.manifest.title.clone()))
            })
            .collect();
        dated.sort_by_key(|(ep, _, _)| *ep);

        if let Some((first_ep, first_id, _)) = dated.first() {
            let before = first_ep.saturating_sub(60);
            presets.push(ClockPresetDto {
                id: "before-first".into(),
                label: "1 min before 1st drop".into(),
                datetime: format_local_datetime(before, posix_tz),
                description: format!("Just before {first_id}"),
            });
        }
        for (ep, id, title) in dated.iter().take(4) {
            presets.push(ClockPresetDto {
                id: format!("drop-{id}"),
                label: format_local_date(*ep, posix_tz),
                datetime: format_local_datetime(*ep, posix_tz),
                description: title.clone(),
            });
        }
        if let Some((last_ep, _, _)) = dated.last() {
            let after = last_ep.saturating_add(3600);
            presets.push(ClockPresetDto {
                id: "after-all".into(),
                label: "All Drops Due".into(),
                datetime: format_local_datetime(after, posix_tz),
                description: "1 hour past final scheduled drop".into(),
            });
        }
        presets
    }
}

fn resolve_workspace_dirs(root: &Path) -> GiftsWorkspaceDirs {
    if root.join("data/gifts/drops").is_dir() {
        let sd = if root.join("sd").is_dir() {
            root.join("sd")
        } else if root.join("media/sd").is_dir() {
            root.join("media/sd")
        } else {
            root.join("sd")
        };
        let skins_dest = if root.join("skins").is_dir() {
            root.join("skins")
        } else {
            sd.join("Skins")
        };
        return GiftsWorkspaceDirs {
            root: root.to_path_buf(),
            gifts_dir: root.join("data/gifts"),
            sd_dir: sd,
            skins_dest_dir: skins_dest,
        };
    }
    if root.join("gifts/drops").is_dir() {
        let sd = if root.join("sd").is_dir() {
            root.join("sd")
        } else if root.join("media/sd").is_dir() {
            root.join("media/sd")
        } else {
            root.join("sd")
        };
        let skins_dest = if root.join("skins").is_dir() {
            root.join("skins")
        } else {
            sd.join("Skins")
        };
        return GiftsWorkspaceDirs {
            root: root.to_path_buf(),
            gifts_dir: root.join("gifts"),
            sd_dir: sd,
            skins_dest_dir: skins_dest,
        };
    }
    let sd = if root.join("sd").is_dir() {
        root.join("sd")
    } else if let Some(parent) = root.parent() {
        if parent.join("sd").is_dir() {
            parent.join("sd")
        } else {
            root.join("sd")
        }
    } else {
        root.join("sd")
    };
    let skins_dest = sd.join("Skins");
    GiftsWorkspaceDirs {
        root: root.to_path_buf(),
        gifts_dir: root.to_path_buf(),
        sd_dir: sd,
        skins_dest_dir: skins_dest,
    }
}

fn demo_drops() -> Vec<LoadedDrop> {
    let items = vec![
        DropManifestRaw {
            schema_version: 1,
            drop_id: "ch01-midnight-mix".into(),
            revision: 1,
            kind: "chapter".into(),
            title: "Midnight Mix".into(),
            subtitle: "Chapter 01 · Winter Solstice".into(),
            liner_note: "Welcome to the first surprise chapter!\nPress Open Playlist to jump straight into the promoted tracks, or Apply Skin to switch into the unlocked theme.\nUse Prev / Next on the wheel to scroll longer liner notes like this one."
                .into(),
            banner_path: String::new(),
            accent_hex: "#FF5EA8".into(),
            unlock_at: "2026-12-25T00:00:00".into(),
            milestone: None,
            notify_on_revision: false,
            playlist_name: "Midnight Mix".into(),
            tracks: vec![
                DropTrackRaw {
                    hide_until_unlock: true,
                    vault_file: "01a7e9b2-midnight.flac".into(),
                    public_relpath: String::new(),
                    artist: "Northark".into(),
                    album: "Night Drive".into(),
                    title: "Neon Skyline".into(),
                    duration: 214,
                    mbid: "01a7e9b2-0000-4000-8000-000000000001".into(),
                },
                DropTrackRaw {
                    hide_until_unlock: false,
                    vault_file: String::new(),
                    public_relpath: "Gift/Shared/Coastal Fog.flac".into(),
                    artist: "Quiet Harbour".into(),
                    album: "Low Tide".into(),
                    title: "Coastal Fog".into(),
                    duration: 186,
                    mbid: "01a7e9b2-0000-4000-8000-000000000002".into(),
                },
            ],
            extra_playlists: Vec::new(),
            skin: Some(DropSkinRaw {
                id: "vice-city-night".into(),
                name: "Vice City Night".into(),
            }),
        },
        DropManifestRaw {
            schema_version: 1,
            drop_id: "ch02-winter-warmth".into(),
            revision: 1,
            kind: "playlist".into(),
            title: "Winter Warmth".into(),
            subtitle: "Chapter 02 · Late Night Tapes".into(),
            liner_note: "A quiet stack of songs for cold mornings and warm mugs.\nLine two tests wrapping across the 432px card frame cleanly.\nLine three keeps going so you can confirm the bottom hint.\nLine four reveals the scroll indicator.\nLine five scrolls cleanly with NextTrack / PreviousTrack!"
                .into(),
            banner_path: String::new(),
            accent_hex: "#47E4FF".into(),
            unlock_at: "2027-01-15T09:00:00".into(),
            milestone: None,
            notify_on_revision: true,
            playlist_name: "Winter Warmth".into(),
            tracks: vec![
                DropTrackRaw {
                    hide_until_unlock: true,
                    vault_file: "02b8f4c1-embers.flac".into(),
                    public_relpath: String::new(),
                    artist: "Marlowe".into(),
                    album: "Slow Light".into(),
                    title: "Embers".into(),
                    duration: 242,
                    mbid: String::new(),
                },
                DropTrackRaw {
                    hide_until_unlock: true,
                    vault_file: "01a7e9b2-midnight.flac".into(),
                    public_relpath: String::new(),
                    artist: "Northark".into(),
                    album: "Night Drive".into(),
                    title: "Neon Skyline".into(),
                    duration: 214,
                    mbid: "01a7e9b2-0000-4000-8000-000000000001".into(),
                },
                DropTrackRaw {
                    hide_until_unlock: false,
                    vault_file: String::new(),
                    public_relpath: "Gift/Winter/Cedar Rain.flac".into(),
                    artist: "Verdant".into(),
                    album: "Halcyon Days".into(),
                    title: "Cedar Rain".into(),
                    duration: 198,
                    mbid: String::new(),
                },
            ],
            extra_playlists: Vec::new(),
            skin: None,
        },
        DropManifestRaw {
            schema_version: 1,
            drop_id: "ch03-spring-theme".into(),
            revision: 1,
            kind: "skin".into(),
            title: "Gilded Grove".into(),
            subtitle: "Bonus Unlock · Theme Drop".into(),
            liner_note: "A standalone skin drop triggered either by date or by the 'first_flight' milestone. Notice only Apply Skin and Dismiss appear."
                .into(),
            banner_path: String::new(),
            accent_hex: "#FFB84D".into(),
            unlock_at: "2027-03-20T12:00:00".into(),
            milestone: Some(MilestoneField::Id("first_flight".into())),
            notify_on_revision: false,
            playlist_name: String::new(),
            tracks: Vec::new(),
            extra_playlists: Vec::new(),
            skin: Some(DropSkinRaw {
                id: "vice-city-day".into(),
                name: "Vice City Day".into(),
            }),
        },
        DropManifestRaw {
            schema_version: 1,
            drop_id: "ch04-locked-future".into(),
            revision: 1,
            kind: "chapter".into(),
            title: "One Year Later".into(),
            subtitle: "Chapter 04 · Spoiler Guard Demo".into(),
            liner_note: "This drop intentionally stays locked on earlier dates to verify that locked chapters NEVER appear in the player's Home or Unlocked menus."
                .into(),
            banner_path: String::new(),
            accent_hex: "#A78BFA".into(),
            unlock_at: "2027-12-25T00:00:00".into(),
            milestone: None,
            notify_on_revision: false,
            playlist_name: "One Year Later".into(),
            tracks: Vec::new(),
            extra_playlists: Vec::new(),
            skin: None,
        },
    ];

    items
        .into_iter()
        .map(|manifest| {
            let raw_json = serde_json::to_string_pretty(&manifest).unwrap_or_default();
            LoadedDrop {
                manifest,
                raw_json,
                source_file: None,
                synthetic_banner: true,
            }
        })
        .collect()
}

/// Parse and validate one drop manifest JSON string using `y2-companion/src/gifts.rs` rules.
pub fn parse_manifest_json(raw: &str) -> Result<DropManifestRaw, String> {
    let mut parsed: DropManifestRaw =
        serde_json::from_str(raw).map_err(|e| format!("JSON parse error: {e}"))?;
    parsed.drop_id = parsed.drop_id.trim().to_owned();
    if !is_valid_drop_id(&parsed.drop_id) {
        return Err(format!("invalid drop_id '{}'", parsed.drop_id));
    }
    parsed.revision = parsed.revision.max(1);
    parsed.kind = parsed.kind.trim().to_ascii_lowercase();
    if !matches!(parsed.kind.as_str(), "playlist" | "skin" | "chapter") {
        return Err(format!("unsupported drop kind '{}'", parsed.kind));
    }
    parsed.title = parsed.title.trim().to_owned();
    if parsed.title.is_empty() {
        return Err("missing title".into());
    }
    for tr in &parsed.tracks {
        if tr.hide_until_unlock && tr.vault_file.trim().is_empty() {
            return Err("hide_until_unlock track missing vault_file".into());
        }
        if !tr.hide_until_unlock && tr.public_relpath.trim().is_empty() {
            return Err("open track missing public_relpath".into());
        }
    }
    Ok(parsed)
}

fn is_due(m: &DropManifestRaw, now_epoch: u64, posix_tz: &str, milestone: Option<&str>) -> bool {
    if !m.unlock_at.trim().is_empty() {
        if let Ok(target) = parse_iso8601_epoch(&m.unlock_at, posix_tz) {
            if now_epoch >= target {
                return true;
            }
        }
    }
    let ms_id = m.milestone_id();
    if let Some(ms) = milestone {
        if !ms_id.is_empty() && ms_id == ms {
            return true;
        }
    }
    false
}

fn effective_playlist_name(m: &DropManifestRaw) -> String {
    if !m.playlist_name.trim().is_empty() {
        m.playlist_name.trim().to_owned()
    } else {
        m.title.clone()
    }
}

fn computed_playlist_abs_path(m: &DropManifestRaw) -> String {
    if matches!(m.kind.as_str(), "playlist" | "chapter") && !m.tracks.is_empty() {
        let name = effective_playlist_name(m);
        format!("/media/sd/Gift/Playlists/{}.m3u8", sanitize_filename(&name))
    } else {
        String::new()
    }
}

fn resolve_public_relpath(tr: &DropTrackRaw, playlist_name: &str) -> Result<PathBuf, String> {
    if !tr.public_relpath.trim().is_empty() {
        return validate_relative_subpath(tr.public_relpath.trim(), "public_relpath");
    }
    let src_name = Path::new(tr.vault_file.trim())
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("track missing filename")?;
    let safe_dir = sanitize_filename(playlist_name);
    let safe_file = if !tr.title.trim().is_empty() {
        let ext = Path::new(src_name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("flac");
        format!("{}.{}", sanitize_filename(tr.title.trim()), ext)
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

fn format_extinf(tr: &DropTrackRaw) -> String {
    let label = match (tr.artist.trim().is_empty(), tr.title.trim().is_empty()) {
        (false, false) => format!("{} - {}", tr.artist.trim(), tr.title.trim()),
        (true, false) => tr.title.trim().to_owned(),
        _ => Path::new(tr.public_relpath.trim())
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Track")
            .to_owned(),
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
        "Drop".to_owned()
    } else {
        clipped
    }
}

fn parse_accent_hex(hex: &str) -> Option<u32> {
    let stripped = hex.trim().trim_start_matches('#');
    if stripped.len() == 6 {
        u32::from_str_radix(stripped, 16)
            .ok()
            .map(|rgb| (rgb << 8) | 0xFF)
    } else {
        None
    }
}

fn parse_accent_rgba(hex: &str) -> u32 {
    parse_accent_hex(hex).unwrap_or(0xFF5E_A8FF)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("target has no parent")?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("manifest.json");
    let tmp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("rename {}: {e}", path.display())
    })
}

fn normalize_datetime_input(raw: &str) -> String {
    let s = raw.trim().replace(' ', "T");
    // HTML <input type="datetime-local"> emits `YYYY-MM-DDTHH:MM` without seconds.
    if s.len() == 16 && s.as_bytes().get(10) == Some(&b'T') {
        format!("{s}:00")
    } else {
        s
    }
}

// ------------------------------------------------ synthetic banner & PNG encoder

fn generate_demo_banner(seed_key: &str, accent_rgba: u32, w: u32, h: u32) -> (u32, u32, Vec<u8>) {
    let ar = ((accent_rgba >> 24) & 0xFF) as f32;
    let ag = ((accent_rgba >> 16) & 0xFF) as f32;
    let ab = ((accent_rgba >> 8) & 0xFF) as f32;
    let hash: u32 = seed_key
        .bytes()
        .fold(0x811C_9DC5u32, |acc, b| acc.wrapping_mul(0x0100_0193) ^ u32::from(b));
    let sun_cx = 0.28 + ((hash % 44) as f32) / 100.0;
    let sun_cy = 0.34;
    let sun_r = 0.21;

    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let v = y as f32 / (h as f32 - 1.0);
        let horizon = (1.0 - ((v - 0.50).abs() * 3.4)).clamp(0.0, 1.0).powf(2.0);
        let grid_line = if v > 0.50 {
            let depth = (v - 0.50) / 0.50;
            let row = ((1.0 / (depth + 0.08)) * 1.4).fract();
            if row < 0.07 { 0.24 * depth } else { 0.0 }
        } else {
            0.0
        };
        for x in 0..w {
            let u = x as f32 / (w as f32 - 1.0);
            let mut r = 14.0 + 36.0 * (1.0 - v);
            let mut g = 8.0 + 16.0 * (1.0 - v);
            let mut b = 30.0 + 52.0 * v;

            // Glowing horizon mist tinted by accent + cyan
            r += ar * horizon * 0.42;
            g += ag * horizon * 0.28 + 180.0 * horizon * 0.14;
            b += ab * horizon * 0.42 + 255.0 * horizon * 0.20;

            // Stylized sunset disk with retro horizontal cutouts
            let dx = (u - sun_cx) * (w as f32 / h as f32);
            let dy = v - sun_cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist < sun_r && v < 0.50 {
                let sun_t = ((v - (sun_cy - sun_r)) / (sun_r * 2.0)).clamp(0.0, 1.0);
                let cut = v > 0.30 && (((v - 0.30) * 52.0).fract() < (0.14 + (v - 0.30) * 1.9));
                if !cut {
                    let edge = ((sun_r - dist) / 0.012).clamp(0.0, 1.0);
                    let sr = 255.0 * (1.0 - sun_t * 0.1) + ar * 0.15;
                    let sg = 215.0 * (1.0 - sun_t * 0.65) + ag * 0.25;
                    let sb = 135.0 * (1.0 - sun_t * 0.4) + ab * 0.55;
                    r = r * (1.0 - edge) + sr * edge;
                    g = g * (1.0 - edge) + sg * edge;
                    b = b * (1.0 - edge) + sb * edge;
                }
            }

            // Perspective neon floor grid
            if grid_line > 0.0 {
                r += 71.0 * grid_line * 0.8 + ar * grid_line * 0.4;
                g += 228.0 * grid_line * 0.7;
                b += 255.0 * grid_line;
            }
            if v > 0.50 {
                let depth = (v - 0.50) / 0.50;
                let col_phase = ((u - 0.5) / (depth + 0.16) * 2.2).abs().fract();
                if col_phase < 0.035 {
                    let gl = 0.20 * depth;
                    r += ar * gl * 0.7;
                    g += 200.0 * gl * 0.4;
                    b += 255.0 * gl * 0.8;
                }
            }

            let idx = ((y * w + x) * 4) as usize;
            rgba[idx] = r.clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = g.clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = b.clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = 255;
        }
    }
    (w, h, rgba)
}

fn generate_demo_splash(w: u32, h: u32) -> (u32, u32, Vec<u8>) {
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let v = y as f32 / (h as f32 - 1.0);
        for x in 0..w {
            let u = x as f32 / (w as f32 - 1.0);
            let dx = (u - 0.5) * 1.4;
            let dy = v - 0.5;
            let dist = (dx * dx + dy * dy).sqrt();
            let halo = (1.0 - dist * 1.8).clamp(0.0, 1.0).powf(2.2);
            let ring = (1.0 - ((dist - 0.24).abs() / 0.012)).clamp(0.0, 1.0);
            let r = 12.0 + halo * 52.0 + ring * 255.0;
            let g = 18.0 + halo * 124.0 + ring * 188.0;
            let b = 34.0 + halo * 190.0 + ring * 240.0;
            let idx = ((y * w + x) * 4) as usize;
            rgba[idx] = r.clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = g.clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = b.clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = 255;
        }
    }
    (w, h, rgba)
}

fn encode_rgba_png(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if rgba.len() != (w as usize) * (h as usize) * 4 {
        return Err("RGBA buffer size mismatch".into());
    }
    let mut raw = Vec::with_capacity((h as usize) * (1 + (w as usize) * 4));
    let stride = (w as usize) * 4;
    for y in 0..h as usize {
        raw.push(0); // filter = None
        raw.extend_from_slice(&rgba[y * stride..(y + 1) * stride]);
    }
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&raw).map_err(|e| e.to_string())?;
    let idat = enc.finish().map_err(|e| e.to_string())?;

    let mut out = Vec::with_capacity(64 + idat.len());
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // RGBA
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    write_png_chunk(&mut out, b"IDAT", &idat);
    write_png_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = !0u32;
    for &b in kind.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    out.extend_from_slice(&(!crc).to_be_bytes());
}

// ------------------------------------------------ civil / POSIX DST math (parity)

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
            if !other.contains('/') && other.chars().any(|c| c.is_ascii_digit()) {
                other
            } else {
                "UTC0"
            }
        }
    }
}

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
    } else if matches!(b[10], b'T' | b't' | b' ') && s.len() == 16 && b[13] == b':' {
        let h: u32 = s[11..13].parse().map_err(|_| "invalid hour")?;
        let m: u32 = s[14..16].parse().map_err(|_| "invalid minute")?;
        if h > 23 || m > 59 {
            return Err(format!("out-of-range time in '{s}'"));
        }
        (h, m, 0, "")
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

pub fn format_local_date(epoch: u64, posix_tz: &str) -> String {
    let offset = utc_to_local_offset(epoch as i64, posix_tz);
    let local = (epoch as i64).saturating_add(offset);
    let days = local.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn format_local_datetime(epoch: u64, posix_tz: &str) -> String {
    let offset = utc_to_local_offset(epoch as i64, posix_tz);
    let local = (epoch as i64).saturating_add(offset);
    let days = local.div_euclid(86_400);
    let sod = local.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = sod / 3_600;
    let mm = (sod % 3_600) / 60;
    let ss = sod % 60;
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}")
}

fn validate_ymd(year: i32, month: u32, day: u32) -> Result<(), String> {
    if !(1970..=2999).contains(&year) || !(1..=12).contains(&month) {
        return Err(format!("out-of-range date {year:04}-{month:02}-{day:02}"));
    }
    if day == 0 || day > days_in_month(year, month) {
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

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = i64::from(y) - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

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
    dow: u32,
    hour: u32,
}

#[derive(Clone, Copy)]
struct PosixTz {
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
