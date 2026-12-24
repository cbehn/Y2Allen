use crate::covers::CoverCache;
use crate::fixtures;
use crate::gifts_sim::{GiftsSim, UnlockWorkbenchDto};
use crate::png;
use reborn_core::playlist::{Playlist, PlaylistEdit, PlaylistEntry};
use reborn_core::platform::{ChargingState, LowBattery, UsbTransfer};
use reborn_core::queue::{album_shuffle, shuffle_from};
use reborn_core::{
    books, Action, AlbumView, AppModel, AudioOutput, Effect, NormalizedInput, PhysicalControl,
    PlatformTask, PlaybackState, PlaylistRequest, RadioRequest, RadioStation, RepeatMode, Screen,
    ShuffleMode, SleepChoice, Track,
};
use reborn_platform::input::{ActionRouter, InputEvent, WheelCadence};
use reborn_ui::skin::{SkinInfo, MANIFEST};
use reborn_ui::theme::REBORN_LIGHT;
use reborn_ui::{art_key, Levels, Ui, WifiStatus};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reborn_skins as skins;

const LONG_PRESS_MS: u64 = 650;
const REPEAT_START_MS: u64 = 400;
const REPEAT_RATE_MS: u64 = 90;
const RESTART_SONG_AFTER_MS: u64 = 3_000;
const WATCH_POLL_MS: u64 = 250;

#[cfg(not(test))]
#[derive(Deserialize)]
struct BundleCatalogDto {
    #[serde(default)]
    tracks: Vec<BundleTrackDto>,
    #[serde(default)]
    playlists: Vec<BundlePlaylistDto>,
}

#[cfg(not(test))]
#[derive(Deserialize)]
struct BundleTrackDto {
    id: i64,
    path: String,
    filename: String,
    size: u64,
    mtime: i64,
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    #[serde(default)]
    genre: String,
    #[serde(default)]
    year: u16,
    #[serde(default)]
    track: u32,
    #[serde(default = "default_disc_one")]
    disc: u32,
    duration_ms: u64,
    codec: String,
    sample_rate: u32,
    channels: u16,
    bitrate: u32,
    #[serde(default)]
    artwork: bool,
    #[serde(default)]
    cover_file: String,
}

#[cfg(not(test))]
fn default_disc_one() -> u32 {
    1
}

#[cfg(not(test))]
#[derive(Deserialize)]
struct BundlePlaylistDto {
    path: String,
    name: String,
    #[serde(default)]
    entries: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DirFingerprint {
    entries: BTreeMap<String, (bool, u64, u128)>,
}

impl DirFingerprint {
    fn capture(dir: &Path) -> Result<Self, String> {
        let mut entries = BTreeMap::new();
        walk_fingerprint(dir, dir, &mut entries)?;
        Ok(Self { entries })
    }
}

fn walk_fingerprint(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, (bool, u64, u128)>,
) -> Result<(), String> {
    let rd = fs::read_dir(dir).map_err(|e| format!("watch {}: {e}", dir.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" || name_str == ".DS_Store" || name_str.starts_with("._") {
            continue;
        }
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        if meta.is_dir() {
            out.insert(rel, (true, 0, mtime_ns));
            walk_fingerprint(root, &path, out)?;
        } else if meta.is_file() || meta.file_type().is_symlink() {
            let target_meta = fs::metadata(&path).unwrap_or(meta);
            let target_ns = target_meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(mtime_ns);
            out.insert(rel, (false, target_meta.len(), target_ns));
        }
    }
    Ok(())
}

struct HeldControl {
    pressed_at: Instant,
    long_fired: bool,
    last_repeat: Option<Instant>,
}

struct QueuedToast {
    fire_at: Instant,
    message: String,
    flash_volume: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum SimCommand {
    InputDown {
        control: PhysicalControl,
    },
    InputUp {
        control: PhysicalControl,
    },
    InputTap {
        control: PhysicalControl,
    },
    InputHold {
        control: PhysicalControl,
    },
    Wheel {
        delta: i32,
    },
    Wake,
    Sleep,
    SetScreen {
        screen: String,
        filter: Option<String>,
    },
    SetTheme {
        id: String,
    },
    SetLightMode {
        enabled: bool,
    },
    LoadCustomSkin {
        path: String,
    },
    ReloadSkin,
    SetUiMotion {
        enabled: bool,
    },
    SetAlbumView {
        view: String,
    },
    Toast {
        message: String,
    },
    ToastBurst {
        kind: String,
        custom: Option<String>,
    },
    ClearToast,
    DismissAlert,
    SetBattery {
        percent: u8,
        charging: String,
        cable: Option<bool>,
        low_battery: Option<String>,
    },
    SetWifi {
        powered: bool,
        connected: bool,
        ssid: Option<String>,
    },
    SetBluetooth {
        powered: bool,
        connected: bool,
        audio_ready: Option<bool>,
        output_bluetooth: Option<bool>,
    },
    SetUsb {
        state: String,
    },
    PlayPause,
    NextTrack,
    PrevTrack,
    SeekTo {
        position_ms: u64,
    },
    SeekFraction {
        fraction: f64,
    },
    SeekDelta {
        delta_ms: i64,
    },
    ToggleFavorite,
    CycleShuffle,
    SetShuffle {
        mode: String,
    },
    CycleRepeat,
    SetRepeat {
        mode: String,
    },
    SetVolume {
        volume: u8,
    },
    SelectTrack {
        index: usize,
    },
    GiftsSetClock {
        datetime: Option<String>,
        timezone: Option<String>,
        time_valid: Option<bool>,
    },
    GiftsSetMilestone {
        milestone: String,
    },
    GiftsLoadWorkspace {
        path: String,
    },
    GiftsUseDemo,
    GiftsRescan,
    GiftsEvaluate {
        auto_reveal: Option<bool>,
    },
    GiftsForceUnlock {
        drop_id: String,
        seen: bool,
    },
    GiftsMarkSeen {
        drop_id: String,
    },
    GiftsRelock {
        drop_id: String,
    },
    GiftsResetStates,
    GiftsSelectDrop {
        drop_id: String,
    },
    GiftsPreviewReveal {
        drop_id: String,
        as_unseen: Option<bool>,
        auto_chain: Option<bool>,
    },
    GiftsPreviewHome,
    GiftsSaveManifest {
        drop_id: String,
        json: String,
    },
    GiftsCreateDrop {
        drop_id: String,
        kind: String,
        title: String,
        unlock_at: String,
    },
    GiftsApplySkin {
        skin_id: String,
    },
    GiftsOpenPlaylist {
        drop_id: String,
    },
    GiftsSetBootSplash {
        path: Option<String>,
        demo: Option<bool>,
        progress: Option<f32>,
        clear: Option<bool>,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinEntryDto {
    pub id: String,
    pub name: String,
    pub author: String,
    pub version: String,
    pub description: String,
    pub dir: String,
    pub problem: Option<String>,
    pub swatch: Vec<u32>,
    pub is_custom: bool,
}

#[derive(Clone)]
pub struct PublishedSnapshot {
    pub frame_bin: Vec<u8>,
    pub frame_seq: u32,
    pub state_dto: StateDto,
    pub skin_meta: SkinMetaDto,
    pub skin_atlas: Option<(u32, u32, Vec<u8>)>,
    pub video_rev: u32,
    pub video_rgba: Arc<Option<(u32, u32, Vec<u8>)>>,
    pub gifts_dto: Arc<UnlockWorkbenchDto>,
    pub gifts_banner_pngs: Arc<BTreeMap<String, Vec<u8>>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkinMetaDto {
    pub rev: u32,
    pub id: String,
    pub name: String,
    pub active: bool,
    pub light: bool,
    pub square_covers: bool,
    pub atlas_width: u32,
    pub atlas_height: u32,
    pub layouts: Vec<String>,
    pub warnings: Vec<String>,
    pub watch_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HotReloadDto {
    pub watching: bool,
    pub watch_dir: Option<String>,
    pub reload_count: u64,
    pub last_reload_unix_ms: Option<u64>,
    pub last_error: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusBarDto {
    pub battery_percent: u8,
    pub charging: String,
    pub cable: bool,
    pub low_battery: String,
    pub wifi_powered: bool,
    pub wifi_connected: bool,
    pub wifi_ssid: Option<String>,
    pub bt_powered: bool,
    pub bt_connected: bool,
    pub bt_audio_ready: bool,
    pub output: String,
    pub usb: String,
    pub clock: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaybackDto {
    pub state: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub codec: String,
    pub sample_rate: u32,
    pub bitrate: u64,
    pub duration_ms: u64,
    pub position_ms: u64,
    pub queue_index: usize,
    pub queue_len: usize,
    pub queue_source: String,
    pub volume: u8,
    pub shuffle: String,
    pub repeat: String,
    pub favorite: bool,
    pub album_view: String,
    pub art_key: String,
    pub is_radio: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct StateDto {
    pub state_rev: u32,
    pub skin_rev: u32,
    pub video_rev: u32,
    pub gifts_rev: u32,
    pub gifts_unlocked: usize,
    pub gifts_unseen: usize,
    pub frame_seq: u32,
    pub screen: String,
    pub filter: String,
    pub screen_off: bool,
    pub ui_motion: bool,
    pub light_mode: bool,
    pub active_theme: String,
    pub notice: String,
    pub queued_toasts: usize,
    pub has_alert: bool,
    pub playback: PlaybackDto,
    pub status: StatusBarDto,
    pub hot_reload: HotReloadDto,
    pub skins: Vec<SkinEntryDto>,
}

pub struct SimState {
    pub model: AppModel,
    pub ui: Ui,
    pub covers: Arc<Mutex<CoverCache>>,
    pub router: ActionRouter,
    pub wheel: WheelCadence,
    held: HashMap<PhysicalControl, HeldControl>,
    pending_toasts: VecDeque<QueuedToast>,
    skin_roots: Vec<PathBuf>,
    custom_skin_dir: Option<(String, PathBuf)>,
    host_root: Option<PathBuf>,
    container_root: PathBuf,
    watch_dir: Option<PathBuf>,
    watch_sig: Option<DirFingerprint>,
    last_watch_check: Instant,
    hot_reload_count: u64,
    last_reload_unix_ms: Option<u64>,
    last_reload_error: Option<String>,
    skin_rev: u32,
    state_rev: u32,
    frame_seq: u32,
    last_tick: Instant,
    start_instant: Instant,
    wheel_clock_us: u64,
    last_quads: Vec<reborn_graphics::Quad>,
    last_frame_bin: Vec<u8>,
    last_art_key: u64,
    dirty: bool,
    state_dirty: bool,
    fm_scan_until: Option<Instant>,
    pub gifts: GiftsSim,
    gifts_dto_cache: Arc<UnlockWorkbenchDto>,
    gifts_dto_rev: u32,
    gifts_banner_pngs: Arc<BTreeMap<String, Vec<u8>>>,
    sim_gift_track_ids: HashSet<i64>,
    sim_gift_playlist_paths: HashSet<PathBuf>,
    video_rev: u32,
    video_source_key: String,
    video_rgba: Arc<Option<(u32, u32, Vec<u8>)>>,
}

impl SimState {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_covers(Arc::new(Mutex::new(CoverCache::default())))
    }

    pub fn with_covers(covers: Arc<Mutex<CoverCache>>) -> Self {
        let (model, ui) = fixtures::initial_model_and_ui();
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let container_root = manifest_dir
            .parent()
            .unwrap_or(&manifest_dir)
            .to_path_buf();
        let host_root = std::env::var_os("ALEXSIM_HOST_ROOT").map(PathBuf::from);

        let mut skin_roots = Vec::new();
        if let Some(env_roots) = std::env::var_os("ALEXSIM_SKINS") {
            for p in std::env::split_paths(&env_roots) {
                if p.exists() {
                    skin_roots.push(p);
                }
            }
        }
        let upstream_skins = container_root.join("upstream/Y2Reborn/skins");
        if upstream_skins.exists() {
            skin_roots.push(upstream_skins);
        }
        let example_skins = container_root.join("upstream/Y2Reborn/docs/skin-example");
        if example_skins.exists() {
            skin_roots.push(example_skins);
        }
        let private_skins = container_root.join("private/skins");
        if private_skins.exists() {
            skin_roots.push(private_skins);
        }

        #[cfg(not(test))]
        let bundle_root = std::env::var_os("ALEXSIM_BUNDLE")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| {
                let p = container_root.join("private/xmas-2026");
                p.is_dir().then_some(p)
            });
        #[cfg(test)]
        let bundle_root: Option<PathBuf> = None;

        if let Some(ref bundle) = bundle_root {
            let bundle_skins = bundle.join("sd/Skins");
            if bundle_skins.is_dir() {
                skin_roots.push(bundle_skins);
            }
        }

        let mut router = ActionRouter::new();
        router.set_context(ui.button_context(&model));
        let gifts = GiftsSim::new();
        let initial_gifts_dto = Arc::new(gifts.workbench_dto(&ui.themes));
        let initial_gifts_rev = gifts.rev;

        let mut sim = Self {
            model,
            ui,
            covers,
            router,
            wheel: WheelCadence::default(),
            held: HashMap::new(),
            pending_toasts: VecDeque::new(),
            skin_roots,
            custom_skin_dir: None,
            host_root,
            container_root,
            watch_dir: None,
            watch_sig: None,
            last_watch_check: Instant::now(),
            hot_reload_count: 0,
            last_reload_unix_ms: None,
            last_reload_error: None,
            skin_rev: 1,
            state_rev: 1,
            frame_seq: 0,
            last_tick: Instant::now(),
            start_instant: Instant::now(),
            wheel_clock_us: 1_000_000,
            last_quads: Vec::new(),
            last_frame_bin: Vec::new(),
            last_art_key: 0,
            dirty: true,
            state_dirty: true,
            fm_scan_until: None,
            gifts,
            gifts_dto_cache: initial_gifts_dto,
            gifts_dto_rev: initial_gifts_rev.wrapping_sub(1),
            gifts_banner_pngs: Arc::new(BTreeMap::new()),
            sim_gift_track_ids: HashSet::new(),
            sim_gift_playlist_paths: HashSet::new(),
            video_rev: 1,
            video_source_key: String::new(),
            video_rgba: Arc::new(None),
        };

        sim.rescan_skins();
        #[cfg(not(test))]
        if let Some(ref bundle) = bundle_root {
            sim.load_bundle(bundle);
        }
        sim.sync_gifts_to_model(0);
        sim.refresh_gifts_cache();
        sim.sync_resident_thumbs();
        sim.sync_accent();
        sim.ui.observe(&sim.model);
        sim.redraw();
        sim
    }

    #[cfg(not(test))]
    fn load_bundle(&mut self, bundle: &Path) {
        let lib_path = bundle.join("alexsim_library.json");
        if lib_path.is_file() {
            if let Ok(raw) = fs::read_to_string(&lib_path) {
                if let Ok(cat) = serde_json::from_str::<BundleCatalogDto>(&raw) {
                    if !cat.tracks.is_empty() {
                        let mut real_tracks = Vec::with_capacity(cat.tracks.len());
                        let mut cover_map = Vec::new();
                        for t in cat.tracks {
                            let tr = Track {
                                id: t.id,
                                source_id: "uuid:CARD".into(),
                                path: PathBuf::from(&t.path),
                                filename: t.filename,
                                size: t.size,
                                mtime: t.mtime,
                                title: t.title,
                                artist: t.artist,
                                album: t.album,
                                album_artist: t.album_artist,
                                genre: t.genre,
                                year: t.year,
                                track: t.track,
                                disc: t.disc,
                                duration_ms: t.duration_ms,
                                codec: t.codec,
                                sample_rate: t.sample_rate,
                                channels: t.channels,
                                bitrate: t.bitrate,
                                artwork: t.artwork,
                                online: true,
                                ..Default::default()
                            };
                            if !t.cover_file.is_empty() {
                                cover_map.push((art_key(&tr), bundle.join(&t.cover_file)));
                            }
                            real_tracks.push(tr);
                        }
                        {
                            let mut cc = self.covers.lock().unwrap();
                            for (key, path) in cover_map {
                                cc.register_real(key, path);
                            }
                        }
                        let first_album = real_tracks[0].album.clone();
                        let queue: Vec<Track> = real_tracks
                            .iter()
                            .filter(|t| t.album == first_album)
                            .cloned()
                            .collect();
                        self.model.library.tracks = real_tracks;
                        self.model.replace_queue(queue, 0).ok();
                        self.model.queue_source = first_album;
                        self.model.position_ms = 0;

                        let playlists: Vec<Playlist> = cat
                            .playlists
                            .into_iter()
                            .map(|p| Playlist {
                                path: PathBuf::from(p.path),
                                name: p.name,
                                entries: p
                                    .entries
                                    .into_iter()
                                    .map(|loc| PlaylistEntry {
                                        location: loc,
                                        ..Default::default()
                                    })
                                    .collect(),
                                stamp: (1, 1),
                                ..Default::default()
                            })
                            .collect();
                        self.ui.playlists.set_lists(playlists);
                        self.ui.playlists.loaded = true;
                    }
                }
            }
        }

        if self.gifts.load_workspace(bundle).is_ok() {
            let _ = self.gifts.set_clock(
                Some("2026-12-23T18:00:00".into()),
                Some("America/Los_Angeles".into()),
                Some(true),
            );
        }

        let default_skin_path = bundle.join("data/reborn/default_skin");
        if let Ok(raw) = fs::read_to_string(&default_skin_path) {
            let skin_id = raw.trim();
            if !skin_id.is_empty() {
                self.apply_theme(skin_id, false);
            }
        }
    }

    pub fn format_key(key: u64) -> String {
        format!("{key:016x}")
    }

    pub fn parse_key(s: &str) -> Option<u64> {
        let trimmed = s.trim().trim_start_matches("0x");
        u64::from_str_radix(trimmed, 16)
            .ok()
            .or_else(|| trimmed.parse::<u64>().ok())
    }

    fn current_art_key(&self) -> u64 {
        self.model
            .current()
            .filter(|t| t.artwork)
            .map(art_key)
            .unwrap_or(0)
    }

    fn sync_accent(&mut self) {
        let key = self.current_art_key();
        if key != self.last_art_key {
            self.last_art_key = key;
            if key != 0 {
                self.ui.accent = self.covers.lock().unwrap().accent(key);
            } else {
                self.ui.accent = 0;
            }
            self.state_dirty = true;
        }
    }

    fn sync_resident_thumbs(&mut self) {
        let mut keys = HashSet::new();
        for t in &self.model.library.tracks {
            if t.artwork {
                keys.insert(art_key(t));
            }
        }
        for t in &self.model.queue {
            if t.artwork {
                keys.insert(art_key(t));
            }
        }
        for s in &self.ui.radio.stations {
            if let Some(k) = s.logo_key() {
                keys.insert(k);
            }
        }
        self.ui.set_resident_thumbs(keys);
    }

    fn rescan_skins(&mut self) {
        let mut seen = HashSet::new();
        let mut list: Vec<SkinInfo> = skins::scan(&self.skin_roots)
            .into_iter()
            .filter(|s| s.id != "gilded-grove" && s.id != "neon")
            .filter(|s| seen.insert(s.id.clone()))
            .collect();
        if let Some((custom_id, custom_dir)) = &self.custom_skin_dir {
            if !list.iter().any(|s| s.dir == *custom_dir) && seen.insert(custom_id.clone()) {
                let info = Self::inspect_skin_dir(custom_dir, custom_id);
                list.push(info);
            }
        }
        self.ui.themes = list;
        self.gifts_dto_rev = self.gifts.rev.wrapping_sub(1);
        self.state_dirty = true;
    }

    fn inspect_skin_dir(dir: &Path, id: &str) -> SkinInfo {
        let mut scanned = if let Some(parent) = dir.parent() {
            skins::scan(&[parent.to_path_buf()])
        } else {
            vec![]
        };
        if let Some(found) = scanned.drain(..).find(|s| s.dir == dir) {
            return found;
        }
        let manifest_path = dir.join(MANIFEST);
        let name = fs::read_to_string(&manifest_path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_owned))
            .unwrap_or_else(|| id.to_owned());
        SkinInfo {
            id: id.to_owned(),
            name,
            author: String::new(),
            version: String::new(),
            description: "Custom skin folder".into(),
            dir: dir.to_path_buf(),
            problem: None,
            swatch: Some((0x141822FF, 0x4DA3FFFF)),
        }
    }

    fn translate_path(&self, raw: &str) -> Result<PathBuf, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("Skin path is empty".into());
        }
        let p = PathBuf::from(trimmed);
        if p.exists() {
            return Ok(p);
        }
        if let Some(host_root) = &self.host_root {
            if let Ok(rel) = p.strip_prefix(host_root) {
                let mapped = self.container_root.join(rel);
                if mapped.exists() {
                    return Ok(mapped);
                }
                return Err(format!(
                    "Path '{}' not found inside container at '{}'",
                    trimmed,
                    mapped.display()
                ));
            }
        }
        if p.is_relative() {
            let rel = self.container_root.join(&p);
            if rel.exists() {
                return Ok(rel);
            }
            let skin_rel = self.container_root.join("upstream/Y2Reborn/skins").join(&p);
            if skin_rel.exists() {
                return Ok(skin_rel);
            }
        }
        Err(format!(
            "Skin path '{}' is not visible inside Docker (mount scope is {})",
            trimmed,
            self.container_root.display()
        ))
    }

    fn apply_theme(&mut self, id: &str, announce: bool) {
        if id.is_empty() {
            self.model.settings.theme.clear();
            self.ui.skin = None;
            self.ui.light = false;
            self.watch_dir = None;
            self.watch_sig = None;
            self.last_reload_error = None;
            self.skin_rev = self.skin_rev.wrapping_add(1);
            self.dirty = true;
            self.state_dirty = true;
            if announce {
                self.ui.flash("Theme: Reborn Dark");
            }
            return;
        }
        if id == REBORN_LIGHT {
            self.model.settings.theme = REBORN_LIGHT.into();
            self.ui.skin = None;
            self.ui.light = true;
            self.watch_dir = None;
            self.watch_sig = None;
            self.last_reload_error = None;
            self.skin_rev = self.skin_rev.wrapping_add(1);
            self.dirty = true;
            self.state_dirty = true;
            if announce {
                self.ui.flash("Theme: Reborn Light");
            }
            return;
        }

        self.rescan_skins();
        let Some(info) = self.ui.themes.iter().find(|t| t.id == id).cloned() else {
            let msg = format!("Skin '{id}' not found");
            self.last_reload_error = Some(msg.clone());
            self.ui.flash(msg);
            self.dirty = true;
            self.state_dirty = true;
            return;
        };

        self.load_skin_from_dir(&info.dir, &info.id, false, announce);
    }

    fn load_skin_from_dir(
        &mut self,
        dir: &Path,
        id: &str,
        is_hot_reload: bool,
        announce: bool,
    ) {
        match skins::load(dir, id, &|path, mw, mh| png::decode_image(path, mw, mh)) {
            Ok(skin) => {
                let name = skin.name.clone();
                let warn_count = skin.warnings.len();
                self.ui.light = false;
                self.ui.skin = Some(Rc::new(skin));
                self.model.settings.theme = id.to_owned();
                self.watch_dir = Some(dir.to_path_buf());
                self.watch_sig = DirFingerprint::capture(dir).ok();
                self.last_reload_error = None;
                self.skin_rev = self.skin_rev.wrapping_add(1);
                if is_hot_reload {
                    self.hot_reload_count += 1;
                    self.last_reload_unix_ms = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .ok()
                        .map(|d| d.as_millis() as u64);
                } else {
                    self.hot_reload_count = 0;
                    self.last_reload_unix_ms = None;
                }
                if announce || is_hot_reload {
                    let msg = if is_hot_reload {
                        if warn_count > 0 {
                            format!("Hot-reloaded {name} ({warn_count} warnings)")
                        } else {
                            format!("Hot-reloaded {name}")
                        }
                    } else if warn_count > 0 {
                        format!("Skin: {name} ({warn_count} warnings)")
                    } else {
                        format!("Skin: {name}")
                    };
                    self.ui.flash(msg);
                }
                self.dirty = true;
                self.state_dirty = true;
            }
            Err(err) => {
                self.watch_dir = Some(dir.to_path_buf());
                self.watch_sig = DirFingerprint::capture(dir).ok();
                self.last_reload_error = Some(err.clone());
                self.ui.flash(format!("Skin error: {err}"));
                self.dirty = true;
                self.state_dirty = true;
            }
        }
    }

    fn load_custom_skin(&mut self, raw_path: &str) {
        let dir = match self.translate_path(raw_path) {
            Ok(d) => d,
            Err(err) => {
                self.last_reload_error = Some(err.clone());
                self.ui.flash(err);
                self.dirty = true;
                self.state_dirty = true;
                return;
            }
        };
        if !dir.is_dir() {
            let err = format!("Not a folder: {}", dir.display());
            self.last_reload_error = Some(err.clone());
            self.ui.flash(err);
            self.dirty = true;
            self.state_dirty = true;
            return;
        }
        // If user pointed to a parent directory containing skins rather than a skin itself,
        // scan it as a skin root and load its first valid skin.
        if !dir.join(MANIFEST).exists() {
            let scanned = skins::scan(&[dir.clone()]);
            if !scanned.is_empty() {
                if !self.skin_roots.contains(&dir) {
                    self.skin_roots.push(dir.clone());
                }
                self.rescan_skins();
                if let Some(first) = scanned.into_iter().find(|s| s.problem.is_none()) {
                    self.load_skin_from_dir(&first.dir, &first.id, false, true);
                    return;
                }
            }
        }
        let folder_id = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "custom".into());
        let id = if self
            .ui
            .themes
            .iter()
            .any(|t| t.id == folder_id && t.dir != dir)
        {
            format!("custom-{folder_id}")
        } else {
            folder_id
        };
        self.custom_skin_dir = Some((id.clone(), dir.clone()));
        self.rescan_skins();
        self.load_skin_from_dir(&dir, &id, false, true);
    }

    fn check_hot_reload(&mut self) {
        let Some(dir) = self.watch_dir.clone() else {
            return;
        };
        if self.last_watch_check.elapsed() < Duration::from_millis(WATCH_POLL_MS) {
            return;
        }
        self.last_watch_check = Instant::now();
        match DirFingerprint::capture(&dir) {
            Ok(sig) => {
                if self.watch_sig.as_ref() != Some(&sig) {
                    let id = if self.model.settings.theme.is_empty() {
                        dir.file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "custom".into())
                    } else {
                        self.model.settings.theme.clone()
                    };
                    self.load_skin_from_dir(&dir, &id, true, false);
                }
            }
            Err(err) => {
                if self.last_reload_error.as_deref() != Some(err.as_str()) {
                    self.last_reload_error = Some(err);
                    self.state_dirty = true;
                }
            }
        }
    }

    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick);
        self.last_tick = now;
        let dt_ms = dt.as_millis() as u64;

        self.check_hot_reload();
        if self.gifts.check_hot_reload() {
            self.sync_gifts_to_model(0);
            self.refresh_gifts_cache();
            self.dirty = true;
            self.state_dirty = true;
        }

        // Drain scheduled rapid/overlapping toast bursts
        while let Some(front) = self.pending_toasts.front() {
            if now >= front.fire_at {
                let item = self.pending_toasts.pop_front().unwrap();
                self.ui.flash(item.message);
                if item.flash_volume {
                    self.ui.show_volume();
                }
                self.dirty = true;
                self.state_dirty = true;
            } else {
                break;
            }
        }

        // Held button timers (LongPress & Repeat)
        let mut scheduled_inputs: Vec<NormalizedInput> = Vec::new();
        for (&control, state) in &mut self.held {
            let held_for = now.duration_since(state.pressed_at);
            if !state.long_fired && held_for >= Duration::from_millis(LONG_PRESS_MS) {
                state.long_fired = true;
                scheduled_inputs.push(NormalizedInput::LongPress(control));
            }
            let can_repeat = matches!(
                control,
                PhysicalControl::Previous
                    | PhysicalControl::Next
                    | PhysicalControl::VolumeUp
                    | PhysicalControl::VolumeDown
                    | PhysicalControl::Back
            );
            if can_repeat && held_for >= Duration::from_millis(REPEAT_START_MS) {
                let ready = state
                    .last_repeat
                    .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(REPEAT_RATE_MS));
                if ready {
                    state.last_repeat = Some(now);
                    scheduled_inputs.push(NormalizedInput::Repeat(control));
                }
            }
        }
        for input in scheduled_inputs {
            self.route_normalized(input);
        }

        if let Some(effect) = self.ui.power_hold_complete() {
            self.apply_effect(effect);
        }

        // Simulated FM scan completion
        if let Some(until) = self.fm_scan_until {
            if now >= until {
                self.fm_scan_until = None;
                let stations = fixtures::fm_stations();
                self.ui.radio.fm = reborn_ui::FmView::Ready {
                    stations: stations.len(),
                };
                self.ui.radio.set_stations_in_order(stations);
                self.ui.flash("FM scan found 4 stations");
                self.dirty = true;
                self.state_dirty = true;
            }
        }

        // Advance playback clock & audio levels
        if self.model.playback == PlaybackState::Playing {
            let speed = self
                .model
                .book
                .as_ref()
                .map_or(1.0, |b| f64::from(b.speed));
            let advance = ((dt_ms as f64) * speed).round() as u64;
            let is_radio = self.model.current().is_some_and(Track::is_radio);
            let seeking = self.held.contains_key(&PhysicalControl::Previous)
                || self.held.contains_key(&PhysicalControl::Next);
            if !is_radio && !seeking && advance > 0 {
                let dur = self
                    .model
                    .current()
                    .map(|t| t.duration_ms)
                    .unwrap_or(0);
                if dur > 0 {
                    let next_pos = self.model.position_ms.saturating_add(advance);
                    if next_pos >= dur {
                        self.on_track_finished();
                    } else {
                        self.model.position_ms = next_pos;
                    }
                } else {
                    self.model.position_ms = self.model.position_ms.saturating_add(advance);
                }
            }

            if !self.model.screen_off {
                let t = self.start_instant.elapsed().as_secs_f32();
                let seed = self.model.current().map(|tr| tr.id as f32 * 0.73).unwrap_or(0.5);
                let bass = 0.25 + 0.65 * ((t * 3.1 + seed).sin() * 0.5 + 0.5).powf(1.5);
                let mid = 0.20 + 0.65 * ((t * 5.7 + seed * 1.4).sin() * 0.5 + 0.5);
                let high = 0.15 + 0.60 * ((t * 8.9 + seed * 2.1).cos() * 0.5 + 0.5);
                self.ui.set_heard(Some(Levels { bass, mid, high }));
            } else {
                self.ui.set_heard(None);
            }
        } else {
            self.ui.set_heard(None);
        }

        if self.ui.observe(&self.model) {
            self.dirty = true;
            self.state_dirty = true;
        }
        if self.ui.expire_notice() {
            self.dirty = true;
            self.state_dirty = true;
        }
        if self.ui.animating() || self.model.playback == PlaybackState::Playing {
            self.dirty = true;
        }

        if self.dirty {
            self.redraw();
            true
        } else {
            false
        }
    }

    fn on_track_finished(&mut self) {
        if let Some(t) = self.model.current().cloned() {
            self.model.play_stats.record(&t);
        }
        match self.model.settings.repeat {
            RepeatMode::Track => {
                self.model.position_ms = 0;
            }
            RepeatMode::All => {
                if self.model.queue_position + 1 < self.model.queue.len() {
                    self.model.queue_position += 1;
                } else {
                    self.model.queue_position = 0;
                }
                self.model.position_ms = 0;
                self.sync_accent();
            }
            RepeatMode::Off => {
                if self.model.queue_position + 1 < self.model.queue.len() {
                    self.model.queue_position += 1;
                    self.model.position_ms = 0;
                    self.sync_accent();
                } else {
                    self.model.playback = PlaybackState::Paused;
                    self.model.position_ms = self
                        .model
                        .current()
                        .map(|t| t.duration_ms)
                        .unwrap_or(0);
                }
            }
        }
        self.state_dirty = true;
        self.dirty = true;
    }

    fn route_normalized(&mut self, input: NormalizedInput) {
        self.router.set_context(self.ui.button_context(&self.model));
        let screen_on = !self.model.screen_off;
        let actions = self.router.route(
            &InputEvent {
                device: "alexsim".into(),
                input,
                kernel_mono_us: None,
            },
            screen_on,
        );
        for action in actions {
            self.dispatch_action(action);
        }
    }

    fn dispatch_action(&mut self, action: Action) {
        let before = (
            self.model.screen,
            self.model.navigation.filter.clone(),
            self.model.settings.volume,
            self.model.settings.theme.clone(),
            self.model.screen_off,
        );
        let effect = self.ui.model_action(&mut self.model, action);
        self.apply_effect(effect);
        self.sync_accent();
        let after = (
            self.model.screen,
            self.model.navigation.filter.clone(),
            self.model.settings.volume,
            self.model.settings.theme.clone(),
            self.model.screen_off,
        );
        if before != after {
            self.state_dirty = true;
        }
        self.dirty = true;
    }

    pub fn handle_command(&mut self, cmd: SimCommand) {
        match cmd {
            SimCommand::InputDown { control } => {
                self.held.insert(
                    control,
                    HeldControl {
                        pressed_at: Instant::now(),
                        long_fired: false,
                        last_repeat: None,
                    },
                );
                self.route_normalized(NormalizedInput::Press(control));
            }
            SimCommand::InputUp { control } => {
                self.held.remove(&control);
                self.route_normalized(NormalizedInput::Release(control));
            }
            SimCommand::InputTap { control } => {
                self.held.remove(&control);
                self.route_normalized(NormalizedInput::Press(control));
                self.route_normalized(NormalizedInput::Release(control));
            }
            SimCommand::InputHold { control } => {
                self.held.remove(&control);
                self.route_normalized(NormalizedInput::Press(control));
                self.route_normalized(NormalizedInput::LongPress(control));
                self.route_normalized(NormalizedInput::Release(control));
            }
            SimCommand::Wheel { delta } => {
                if delta == 0 {
                    return;
                }
                self.router.begin_batch();
                let cw = delta > 0;
                let count = delta.unsigned_abs().min(32);
                for _ in 0..count {
                    self.wheel_clock_us = self.wheel_clock_us.saturating_add(22_000);
                    let steps = self
                        .wheel
                        .detent(cw, self.wheel_clock_us)
                        .unwrap_or(1)
                        .max(1);
                    let norm = if cw {
                        NormalizedInput::WheelClockwise(steps)
                    } else {
                        NormalizedInput::WheelCounterClockwise(steps)
                    };
                    self.route_normalized(norm);
                }
            }
            SimCommand::Wake => {
                self.model.screen_off = false;
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::Sleep => {
                self.model.screen_off = true;
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::SetScreen { screen, filter } => {
                self.jump_screen(&screen, filter.as_deref().unwrap_or(""));
            }
            SimCommand::SetTheme { id } => {
                self.apply_theme(&id, true);
            }
            SimCommand::SetLightMode { enabled } => {
                if enabled {
                    self.apply_theme(REBORN_LIGHT, true);
                } else {
                    self.apply_theme("", true);
                }
            }
            SimCommand::LoadCustomSkin { path } => {
                self.load_custom_skin(&path);
            }
            SimCommand::ReloadSkin => {
                self.rescan_skins();
                if let Some(dir) = self.watch_dir.clone() {
                    let id = self.model.settings.theme.clone();
                    self.load_skin_from_dir(&dir, &id, true, true);
                } else {
                    self.skin_rev = self.skin_rev.wrapping_add(1);
                    self.ui.flash("Skins rescanned");
                    self.dirty = true;
                    self.state_dirty = true;
                }
            }
            SimCommand::SetUiMotion { enabled } => {
                self.ui.ui_motion = enabled;
                self.model.settings.smooth_scrolling = enabled;
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::SetAlbumView { view } => {
                let av = match view.as_str() {
                    "grid" | "list" => AlbumView::Grid,
                    _ => AlbumView::CoverFlow,
                };
                self.apply_effect(Effect::SetAlbumView(av));
            }
            SimCommand::Toast { message } => {
                let msg = message.trim();
                if !msg.is_empty() {
                    self.ui.flash(msg.to_owned());
                    self.dirty = true;
                    self.state_dirty = true;
                }
            }
            SimCommand::ToastBurst { kind, custom } => {
                self.trigger_toast_burst(&kind, custom.as_deref());
            }
            SimCommand::ClearToast => {
                self.pending_toasts.clear();
                self.ui.notice.clear();
                self.ui.notice_until = None;
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::DismissAlert => {
                self.ui.alert = None;
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::SetBattery {
                percent,
                charging,
                cable,
                low_battery,
            } => {
                let pct = percent.min(100);
                let cs = match charging.as_str() {
                    "charging" => ChargingState::Charging,
                    "full" => ChargingState::Full,
                    "unknown" => ChargingState::Unknown,
                    _ => ChargingState::OnBattery,
                };
                let cbl = cable.unwrap_or_else(|| matches!(cs, ChargingState::Charging | ChargingState::Full));
                let lvl = match low_battery.as_deref() {
                    Some("low") => LowBattery::Low,
                    Some("critical") => LowBattery::Critical,
                    Some("shutting_down") => LowBattery::ShuttingDown,
                    Some("normal") => LowBattery::Normal,
                    _ => {
                        if matches!(cs, ChargingState::Charging | ChargingState::Full) {
                            LowBattery::Normal
                        } else if pct <= 5 {
                            LowBattery::Critical
                        } else if pct <= 15 {
                            LowBattery::Low
                        } else {
                            LowBattery::Normal
                        }
                    }
                };
                self.model.platform.battery.percent = Some(pct);
                self.model.platform.battery.charging = cs;
                self.model.platform.battery.cable = cbl;
                self.model.platform.battery.level = lvl;
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::SetWifi {
                powered,
                connected,
                ssid,
            } => {
                let name = ssid.unwrap_or_else(|| "Home Wi-Fi".into());
                self.ui.wifi.powered = powered;
                self.ui.wifi.status = if powered && connected {
                    WifiStatus::Connected(name)
                } else {
                    WifiStatus::Disconnected
                };
                self.ui.radio.online = powered && connected;
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::SetBluetooth {
                powered,
                connected,
                audio_ready,
                output_bluetooth,
            } => {
                self.ui.bluetooth.powered = powered;
                let dev_connected = powered && connected;
                let ready = audio_ready.unwrap_or(dev_connected);
                if let Some(first) = self.ui.bluetooth.devices.first_mut() {
                    first.connected = dev_connected;
                    first.audio_ready = ready;
                    if output_bluetooth.unwrap_or(dev_connected && ready) {
                        self.model.output = AudioOutput::Bluetooth(first.name.clone());
                    } else if matches!(self.model.output, AudioOutput::Bluetooth(_)) {
                        self.model.output = AudioOutput::Wired;
                    }
                }
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::SetUsb { state } => {
                let usb = match state.as_str() {
                    "starting" => UsbTransfer::Starting,
                    "ready" => UsbTransfer::Ready,
                    "copying" => UsbTransfer::Copying,
                    "error" => UsbTransfer::Error,
                    _ => UsbTransfer::Disconnected,
                };
                self.model.platform.snapshot.usb = usb;
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::PlayPause => {
                self.apply_effect(Effect::TogglePlayback);
            }
            SimCommand::NextTrack => {
                self.apply_effect(Effect::NextTrack);
            }
            SimCommand::PrevTrack => {
                self.apply_effect(Effect::PreviousTrack);
            }
            SimCommand::SeekTo { position_ms } => {
                self.apply_effect(Effect::SeekTo(position_ms));
            }
            SimCommand::SeekFraction { fraction } => {
                let dur = self.model.current().map(|t| t.duration_ms).unwrap_or(0);
                let target = ((dur as f64) * fraction.clamp(0.0, 1.0)).round() as u64;
                self.apply_effect(Effect::SeekTo(target));
            }
            SimCommand::SeekDelta { delta_ms } => {
                let dur = self.model.current().map(|t| t.duration_ms).unwrap_or(0);
                let cur = self.model.position_ms as i64;
                let next = (cur + delta_ms).clamp(0, dur as i64) as u64;
                self.apply_effect(Effect::SeekTo(next));
            }
            SimCommand::ToggleFavorite => {
                self.toggle_current_favorite();
            }
            SimCommand::CycleShuffle => {
                let next = self.model.settings.shuffle_mode().next();
                self.apply_effect(Effect::SetShuffle(next));
            }
            SimCommand::SetShuffle { mode } => {
                let m = match mode.as_str() {
                    "songs" => ShuffleMode::Songs,
                    "albums" => ShuffleMode::Albums,
                    _ => ShuffleMode::Off,
                };
                self.apply_effect(Effect::SetShuffle(m));
            }
            SimCommand::CycleRepeat => {
                let next = match self.model.settings.repeat {
                    RepeatMode::Off => RepeatMode::All,
                    RepeatMode::All => RepeatMode::Track,
                    RepeatMode::Track => RepeatMode::Off,
                };
                self.apply_effect(Effect::SetRepeat(next));
            }
            SimCommand::SetRepeat { mode } => {
                let r = match mode.as_str() {
                    "track" => RepeatMode::Track,
                    "all" => RepeatMode::All,
                    _ => RepeatMode::Off,
                };
                self.apply_effect(Effect::SetRepeat(r));
            }
            SimCommand::SetVolume { volume } => {
                let clamped = volume.min(100);
                self.model.settings.volume = clamped;
                self.ui.volume_wheel = false;
                self.ui.show_volume();
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::SelectTrack { index } => {
                self.apply_effect(Effect::Play(index));
            }
            SimCommand::GiftsSetClock {
                datetime,
                timezone,
                time_valid,
            } => {
                if let Err(err) = self.gifts.set_clock(datetime, timezone, time_valid) {
                    self.ui.flash(format!("Clock error: {err}"));
                }
                self.sync_gifts_to_model(0);
                self.refresh_gifts_cache();
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsSetMilestone { milestone } => {
                self.gifts.set_milestone(milestone);
                self.refresh_gifts_cache();
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsLoadWorkspace { path } => {
                match self.translate_path(&path) {
                    Ok(dir) => match self.gifts.load_workspace(&dir) {
                        Ok(n) => {
                            self.sync_gifts_to_model(0);
                            self.ui.flash(format!("Loaded gift workspace ({n} drops)"));
                        }
                        Err(err) => {
                            self.ui.flash(format!("Workspace error: {err}"));
                        }
                    },
                    Err(err) => {
                        self.ui.flash(err);
                    }
                }
                self.refresh_gifts_cache();
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsUseDemo => {
                self.gifts.use_demo();
                self.gifts.clear_boot_splash();
                self.sync_gifts_to_model(0);
                self.refresh_gifts_cache();
                self.ui.flash("Loaded demo surprise drops");
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsRescan => {
                match self.gifts.rescan_workspace() {
                    Ok(n) => self.ui.flash(format!("Rescanned drops ({n})")),
                    Err(err) => self.ui.flash(format!("Rescan error: {err}")),
                }
                self.sync_gifts_to_model(0);
                self.refresh_gifts_cache();
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsEvaluate { auto_reveal } => {
                self.gifts.clear_boot_splash();
                let (newly_unlocked, first_unseen, time_ok) = self.gifts.evaluate_unlocks();
                self.sync_gifts_to_model(newly_unlocked);
                self.refresh_gifts_cache();
                if !time_ok {
                    self.ui.flash("Clock invalid — unlocks refused");
                } else if newly_unlocked > 0 {
                    self.ui
                        .flash(format!("Unlocked {newly_unlocked} surprise drop(s)!"));
                    if auto_reveal.unwrap_or(false) {
                        if let Some(id) = first_unseen {
                            self.model.screen_off = false;
                            self.model.navigation.modal = None;
                            self.ui.open_drop_reveal(&mut self.model, &id, true);
                        }
                    }
                } else if auto_reveal.unwrap_or(false) {
                    if let Some(id) = first_unseen {
                        self.model.screen_off = false;
                        self.model.navigation.modal = None;
                        self.ui.open_drop_reveal(&mut self.model, &id, true);
                    } else {
                        self.ui.flash("No new drops due at this clock");
                    }
                } else {
                    self.ui.flash("Evaluated drops (no new unlocks)");
                }
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsForceUnlock { drop_id, seen } => {
                match self.gifts.force_unlock(&drop_id, seen) {
                    Ok(()) => {
                        self.sync_gifts_to_model(usize::from(!seen));
                        self.ui.flash(if seen {
                            format!("Simulated unlocked (seen): {drop_id}")
                        } else {
                            format!("Simulated unlocked (NEW): {drop_id}")
                        });
                    }
                    Err(err) => self.ui.flash(err),
                }
                self.refresh_gifts_cache();
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsMarkSeen { drop_id } => {
                match self.gifts.mark_seen(&drop_id) {
                    Ok(()) => {
                        self.sync_gifts_to_model(0);
                        self.ui.flash(format!("Marked seen: {drop_id}"));
                    }
                    Err(err) => self.ui.flash(err),
                }
                self.refresh_gifts_cache();
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsRelock { drop_id } => {
                self.gifts.relock_drop(&drop_id);
                self.sync_gifts_to_model(0);
                if self.model.screen == Screen::DropReveal
                    && self.model.navigation.filter == drop_id
                {
                    self.jump_screen("home", "");
                }
                self.refresh_gifts_cache();
                self.ui.flash(format!("Relocked: {drop_id}"));
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsResetStates => {
                self.gifts.reset_states();
                self.gifts.clear_boot_splash();
                self.sync_gifts_to_model(0);
                if matches!(self.model.screen, Screen::Unlocked | Screen::DropReveal) {
                    self.jump_screen("home", "");
                }
                self.refresh_gifts_cache();
                self.ui.flash("Reset all simulated unlock states");
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsSelectDrop { drop_id } => {
                self.gifts.select_drop(&drop_id);
                self.refresh_gifts_cache();
                self.state_dirty = true;
            }
            SimCommand::GiftsPreviewReveal {
                drop_id,
                as_unseen,
                auto_chain,
            } => {
                self.gifts.clear_boot_splash();
                self.model.screen_off = false;
                self.model.navigation.modal = None;
                let already_unlocked = self
                    .model
                    .platform
                    .homelab
                    .gifts
                    .by_id(&drop_id)
                    .is_some();
                if let Some(unseen) = as_unseen {
                    let _ = self.gifts.force_unlock(&drop_id, !unseen);
                } else if !already_unlocked {
                    let _ = self.gifts.force_unlock(&drop_id, false);
                }
                self.gifts.select_drop(&drop_id);
                self.sync_gifts_to_model(0);
                self.refresh_gifts_cache();
                if self.model.navigation.history.is_empty() {
                    self.model.navigation.history.push(reborn_core::NavigationFrame {
                        screen: Screen::Home,
                        focus: 0,
                        scroll: 0,
                        filter: String::new(),
                    });
                }
                self.ui
                    .open_drop_reveal(&mut self.model, &drop_id, auto_chain.unwrap_or(false));
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsPreviewHome => {
                self.gifts.clear_boot_splash();
                self.sync_gifts_to_model(0);
                self.jump_screen("home", "");
            }
            SimCommand::GiftsSaveManifest { drop_id, json } => {
                match self.gifts.save_manifest(&drop_id, &json) {
                    Ok(saved_id) => {
                        self.sync_gifts_to_model(0);
                        self.ui.flash(format!("Saved drop manifest: {saved_id}"));
                    }
                    Err(err) => self.ui.flash(format!("Save failed: {err}")),
                }
                self.refresh_gifts_cache();
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsCreateDrop {
                drop_id,
                kind,
                title,
                unlock_at,
            } => {
                match self.gifts.create_drop(&drop_id, &kind, &title, &unlock_at) {
                    Ok(new_id) => {
                        self.sync_gifts_to_model(0);
                        self.ui.flash(format!("Created draft drop: {new_id}"));
                    }
                    Err(err) => self.ui.flash(format!("Create failed: {err}")),
                }
                self.refresh_gifts_cache();
                self.dirty = true;
                self.state_dirty = true;
            }
            SimCommand::GiftsApplySkin { skin_id } => {
                self.apply_gift_skin(&skin_id);
                self.refresh_gifts_cache();
            }
            SimCommand::GiftsOpenPlaylist { drop_id } => {
                self.gifts.clear_boot_splash();
                if self
                    .model
                    .platform
                    .homelab
                    .gifts
                    .by_id(&drop_id)
                    .is_none()
                {
                    let _ = self.gifts.force_unlock(&drop_id, true);
                }
                self.sync_gifts_to_model(0);
                self.refresh_gifts_cache();
                let pl_path = self
                    .model
                    .platform
                    .homelab
                    .gifts
                    .by_id(&drop_id)
                    .map(|d| d.playlist_path.clone())
                    .unwrap_or_default();
                if !pl_path.is_empty() {
                    self.ui.playlists.loaded = true;
                    self.jump_screen("playlist", &pl_path);
                } else {
                    self.ui.flash("Drop has no playlist");
                }
            }
            SimCommand::GiftsSetBootSplash {
                path,
                demo,
                progress,
                clear,
            } => {
                if clear.unwrap_or(false) {
                    self.gifts.clear_boot_splash();
                    self.refresh_gifts_cache();
                    self.state_dirty = true;
                } else if demo.unwrap_or(false) {
                    self.gifts.set_boot_splash_demo(progress.unwrap_or(0.0));
                    self.refresh_gifts_cache();
                    self.state_dirty = true;
                } else if let Some(raw_path) = path {
                    match self.translate_path(&raw_path) {
                        Ok(resolved) => {
                            if let Err(err) = self.gifts.set_boot_splash_file(
                                &resolved,
                                raw_path,
                                progress.unwrap_or(0.0),
                            ) {
                                self.ui.flash(format!("Splash error: {err}"));
                            }
                        }
                        Err(err) => {
                            self.gifts.set_boot_splash_error(raw_path, err.clone());
                            self.ui.flash(err);
                        }
                    }
                    self.refresh_gifts_cache();
                    self.state_dirty = true;
                } else if let Some(p) = progress {
                    if self.gifts.set_boot_splash_progress(p) {
                        self.refresh_gifts_cache();
                        self.state_dirty = true;
                    }
                }
                self.dirty = true;
            }
        }
        self.redraw();
    }

    fn trigger_toast_burst(&mut self, kind: &str, custom: Option<&str>) {
        self.pending_toasts.clear();
        let now = Instant::now();
        match kind {
            "rapid" => {
                let msgs = [
                    "1/5 Added to Queue",
                    "2/5 Shuffle: Songs",
                    "3/5 Connected to AirPods Pro",
                    "4/5 Added to Favorites",
                    "5/5 Rapid Toast Test Complete",
                ];
                for (i, msg) in msgs.iter().enumerate() {
                    let text = if i == 0 {
                        custom
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(msg)
                            .to_owned()
                    } else {
                        (*msg).to_owned()
                    };
                    self.pending_toasts.push_back(QueuedToast {
                        fire_at: now + Duration::from_millis(i as u64 * 260),
                        message: text,
                        flash_volume: false,
                    });
                }
            }
            "overlap" => {
                // Fire simultaneous volume line + rapid overlapping long/short/emoji notices
                self.ui.show_volume();
                let msgs = [
                    (0, "Volume + Toast Overlap Check", true),
                    (240, "Added to Up Next", false),
                    (480, "A deliberately long toast message to test truncation, wrapping, and pill padding across skins", false),
                    (820, "Connected to a computer · USB Ready", false),
                    (1150, "✓ Overlap Burst Verified", false),
                ];
                for (ms, text, vol) in msgs {
                    self.pending_toasts.push_back(QueuedToast {
                        fire_at: now + Duration::from_millis(ms),
                        message: text.into(),
                        flash_volume: vol,
                    });
                }
            }
            "long" => {
                self.ui.flash("Long notification layout stress test — Lumière à l'horizon (96 kHz · FLAC · Internal Storage)");
            }
            "cjk" => {
                self.ui.flash("再生中: 宇多田ヒカル — First Love ♪ ★");
            }
            _ => {
                self.ui.flash(
                    custom
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Simulated System Notification"),
                );
            }
        }
        self.dirty = true;
        self.state_dirty = true;
    }

    fn jump_screen(&mut self, name: &str, filter: &str) {
        self.model.navigation.modal = None;
        self.model.navigation.history.clear();
        self.model.navigation.focus = 0;
        self.model.navigation.scroll = 0;
        self.ui.keyboard = None;
        self.model.screen_off = false;
        let screen = match name {
            "home" => Screen::Home,
            "music" => Screen::Music,
            "artists" => Screen::Artists,
            "albums" => Screen::Albums,
            "genres" => Screen::Genres,
            "tracks" => Screen::Tracks,
            "folders" => Screen::Folders,
            "now_playing" => Screen::NowPlaying,
            "queue" => Screen::Queue,
            "playlists" => Screen::Playlists,
            "playlist" => Screen::Playlist,
            "unlocked" => Screen::Unlocked,
            "drop_reveal" => Screen::DropReveal,
            "radio" => Screen::Radio,
            "fm" => Screen::RadioStations,
            "audiobooks" => Screen::Audiobooks,
            "search" => Screen::Search,
            "theme" => Screen::Theme,
            "settings" => Screen::Settings,
            "battery" => Screen::Battery,
            "wifi" => Screen::Wifi,
            "bluetooth" => Screen::Bluetooth,
            "about" => Screen::About,
            _ => Screen::Home,
        };
        let actual_filter = if name == "fm" && filter.is_empty() {
            self.ui.radio.fm = reborn_ui::FmView::Ready { stations: 4 };
            self.ui.radio.set_stations_in_order(fixtures::fm_stations());
            "FM Radio".to_owned()
        } else {
            filter.to_owned()
        };
        if screen != Screen::Home {
            self.model.navigation.history.push(reborn_core::NavigationFrame {
                screen: Screen::Home,
                focus: 0,
                scroll: 0,
                filter: String::new(),
            });
        }
        self.model.screen = screen;
        self.model.navigation.filter = actual_filter;
        let tracks = self.model.library.tracks.clone();
        self.ui.normalize(&mut self.model, &tracks);
        self.dirty = true;
        self.state_dirty = true;
    }

    fn is_track_favorited(&self, idx: usize) -> bool {
        let Some(track) = self.model.library.tracks.get(idx) else {
            return false;
        };
        let path = favorites_path(&self.model.settings.music_directory);
        let Some(pl) = self.ui.playlists.get(&path) else {
            return false;
        };
        let target = norm_path(&track.path);
        pl.entries
            .iter()
            .any(|e| resolve_entry_path(&path, &e.location) == target)
    }

    fn toggle_current_favorite(&mut self) {
        let Some(cur) = self.model.current().cloned() else {
            self.ui.flash("Nothing playing");
            return;
        };
        if cur.is_radio() {
            self.handle_radio_request(RadioRequest::ToggleFavoriteCurrent);
            return;
        }
        let Some(idx) = self
            .model
            .library
            .tracks
            .iter()
            .position(|t| t.id == cur.id && t.path == cur.path)
        else {
            self.ui.flash("Track not in library");
            return;
        };
        let path = favorites_path(&self.model.settings.music_directory);
        let is_fav = self.is_track_favorited(idx);
        let fav_pl = self.ui.playlists.get(&path).cloned();
        if is_fav {
            if let Some(pl) = fav_pl {
                let mut locs = Vec::new();
                for entry in &pl.entries {
                    if resolve_entry_path(&path, &entry.location) == norm_path(&cur.path) {
                        locs.push(entry.location.clone());
                    }
                }
                if !locs.is_empty() {
                    let _ = self.handle_playlist_request(PlaylistRequest::Edit {
                        path,
                        edit: PlaylistEdit::RemoveLocations(locs),
                        create: false,
                    });
                }
            }
            self.ui.flash("Removed from Favorites");
        } else {
            let loc = playlist_entry_location(&self.model.settings.music_directory, &path, &cur.path);
            let _ = self.handle_playlist_request(PlaylistRequest::Edit {
                path,
                edit: PlaylistEdit::Append(vec![PlaylistEntry {
                    location: loc,
                    ..Default::default()
                }]),
                create: true,
            });
            self.ui.flash("Added to Favorites");
        }
        self.dirty = true;
        self.state_dirty = true;
    }

    fn apply_effect(&mut self, effect: Effect) {
        match effect {
            Effect::None | Effect::Checkpoint => {}
            Effect::Platform(task) => match task {
                PlatformTask::HomeLabGiftsCheck => {
                    let (newly_unlocked, _, _) = self.gifts.evaluate_unlocks();
                    self.sync_gifts_to_model(newly_unlocked);
                    self.refresh_gifts_cache();
                }
                PlatformTask::HomeLabGiftsList => {
                    self.sync_gifts_to_model(0);
                    self.refresh_gifts_cache();
                }
                _ => {}
            },
            Effect::GiftsMarkSeen(drop_id) => {
                let _ = self.gifts.mark_seen(&drop_id);
                self.sync_gifts_to_model(0);
                self.refresh_gifts_cache();
            }
            Effect::GiftsApplySkin { skin_id, mark_seen } => {
                if let Some(drop_id) = mark_seen {
                    let _ = self.gifts.mark_seen(&drop_id);
                    self.sync_gifts_to_model(0);
                }
                self.apply_gift_skin(&skin_id);
                self.refresh_gifts_cache();
            }
            Effect::TogglePlayback => {
                if self.model.queue.is_empty() {
                    let music: Vec<Track> = self
                        .model
                        .library
                        .tracks
                        .iter()
                        .filter(|t| t.is_music())
                        .cloned()
                        .collect();
                    if !music.is_empty() {
                        let _ = self.model.replace_queue(music, 0);
                        self.model.position_ms = 0;
                        self.model.playback = PlaybackState::Playing;
                    }
                } else {
                    self.model.playback = match self.model.playback {
                        PlaybackState::Playing | PlaybackState::Buffering => PlaybackState::Paused,
                        _ => PlaybackState::Playing,
                    };
                }
            }
            Effect::StopPlayback => {
                self.model.playback = PlaybackState::Stopped;
                self.model.position_ms = 0;
            }
            Effect::Play(idx) => {
                self.play_library_tracks(idx, ShuffleMode::Off, "Songs", None);
            }
            Effect::PlayShuffled(idx) => {
                self.play_library_tracks(idx, ShuffleMode::Songs, "Songs", None);
            }
            Effect::PlayCollection {
                selected,
                members,
                shuffle,
                source,
                origin,
            } => {
                self.play_collection(selected, &members, shuffle, source, origin);
            }
            Effect::PlayQueue(idx) => {
                if self.model.jump_to(idx) {
                    self.model.position_ms = 0;
                    self.model.playback = PlaybackState::Playing;
                    if let Some(cur) = self.model.current().cloned() {
                        self.model.note_played(&cur);
                    }
                }
            }
            Effect::PlayNow(idx) => {
                if let Some(track) = self.model.library.tracks.get(idx).cloned() {
                    let insert_at = if self.model.queue.is_empty() {
                        0
                    } else {
                        self.model.queue_position + 1
                    };
                    let _ = self.model.insert_queue_entry(insert_at, track);
                    if self.model.queue.len() > 1 {
                        self.model.queue_position = insert_at;
                    }
                    self.model.position_ms = 0;
                    self.model.playback = PlaybackState::Playing;
                }
            }
            Effect::PlayNext(idx) => {
                if let Some(t) = self.model.library.tracks.get(idx).cloned() {
                    let _ = self.model.queue_next(vec![t]);
                }
            }
            Effect::PlayNextCollection(members) => {
                let items: Vec<Track> = members
                    .iter()
                    .filter_map(|&i| self.model.library.tracks.get(i).cloned())
                    .collect();
                let _ = self.model.queue_next(items);
            }
            Effect::AddToQueue(idx) => {
                if let Some(t) = self.model.library.tracks.get(idx).cloned() {
                    let _ = self.model.queue_last(vec![t]);
                }
            }
            Effect::AddToQueueCollection(members) => {
                let items: Vec<Track> = members
                    .iter()
                    .filter_map(|&i| self.model.library.tracks.get(i).cloned())
                    .collect();
                let _ = self.model.queue_last(items);
            }
            Effect::NextTrack => {
                self.model.book = None;
                if self.model.queue_position + 1 < self.model.queue.len() {
                    self.model.queue_position += 1;
                    self.model.position_ms = 0;
                } else if self.model.settings.repeat == RepeatMode::All && !self.model.queue.is_empty() {
                    self.model.queue_position = 0;
                    self.model.position_ms = 0;
                }
            }
            Effect::PreviousTrack => {
                let is_radio = self.model.current().is_some_and(Track::is_radio);
                if !is_radio && self.model.position_ms > RESTART_SONG_AFTER_MS {
                    self.model.position_ms = 0;
                } else if self.model.queue_position > 0 {
                    self.model.queue_position -= 1;
                    self.model.position_ms = 0;
                } else if self.model.settings.repeat == RepeatMode::All && !self.model.queue.is_empty() {
                    self.model.queue_position = self.model.queue.len() - 1;
                    self.model.position_ms = 0;
                } else {
                    self.model.position_ms = 0;
                }
            }
            Effect::Seek(sign) => {
                let step = if sign >= 0 { 5_000 } else { -5_000 };
                let dur = self.model.current().map(|t| t.duration_ms).unwrap_or(0);
                let next = (self.model.position_ms as i64 + step).clamp(0, dur as i64) as u64;
                self.model.position_ms = next;
            }
            Effect::SeekTo(pos) => {
                let dur = self.model.current().map(|t| t.duration_ms).unwrap_or(0);
                self.model.position_ms = if dur > 0 { pos.min(dur) } else { pos };
            }
            Effect::AdjustVolume(delta) => {
                let v = (i16::from(self.model.settings.volume) + i16::from(delta)).clamp(0, 100) as u8;
                self.model.settings.volume = v;
                self.ui.volume_wheel = true;
                self.ui.show_volume();
            }
            Effect::SetTheme(id) => {
                self.apply_theme(&id, false);
            }
            Effect::ScanThemes => {
                self.rescan_skins();
            }
            Effect::SetAlbumView(v) => {
                self.model.settings.album_view = v;
            }
            Effect::SetAlbumOrder(o) => {
                self.model.settings.album_order = o;
                self.ui.invalidate_catalog();
            }
            Effect::SetArtistAlbums(a) => {
                self.model.settings.artist_albums = a;
            }
            Effect::SetArtistsList(l) => {
                self.model.settings.artists_list = l;
                self.ui.invalidate_catalog();
            }
            Effect::SetWrapAround(w) => {
                self.model.settings.wrap_around = w;
            }
            Effect::SetFastScroll(f) => {
                self.model.settings.fast_scroll = f;
            }
            Effect::SetHaptics(h) => {
                self.model.settings.haptics = h;
            }
            Effect::SetWheelClick(w) => {
                self.model.settings.wheel_click = w;
            }
            Effect::SetSpeaker(b) => {
                self.model.settings.speaker = b;
            }
            Effect::SetBrightness(v) => {
                self.model.settings.brightness = v;
            }
            Effect::SetCrossfade(ms) => {
                self.model.settings.crossfade_ms = ms;
            }
            Effect::SetBalance(db) => {
                self.model.settings.balance = db;
            }
            Effect::SetGapless(g) => {
                self.model.settings.gapless_enabled = g;
            }
            Effect::SetReplayGain(rg) => {
                self.model.settings.replay_gain = rg;
            }
            Effect::SetEqEnabled(b) => {
                self.model.settings.eq_enabled = b;
            }
            Effect::SetEqBandGain { index, gain_db } => {
                if self.model.settings.eq_bands.is_empty() {
                    self.model.settings.eq_bands = reborn_core::flat_eq_bands();
                }
                if let Some(band) = self.model.settings.eq_bands.get_mut(index) {
                    band.gain_db = gain_db as f32;
                }
            }
            Effect::ResetEq => {
                self.model.settings.eq_enabled = false;
                self.model.settings.eq_bands = reborn_core::flat_eq_bands();
            }
            Effect::SetEqPreset(gains) => {
                self.model.settings.eq_bands = reborn_core::flat_eq_bands();
                for (b, g) in self.model.settings.eq_bands.iter_mut().zip(gains) {
                    b.gain_db = f32::from(g);
                }
                self.model.settings.eq_enabled = gains.iter().any(|&g| g != 0);
            }
            Effect::SetHpLevel(hp) => {
                self.model.settings.hp_level = hp;
            }
            Effect::AllowLoudVolume => {
                self.model.settings.loud_ok = true;
            }
            Effect::SetDacFilter(f) => {
                self.model.settings.dac_filter = f;
            }
            Effect::SetButtons(cfg) => {
                self.model.settings.buttons = *cfg;
            }
            Effect::SetShuffle(mode) => {
                self.model.settings.set_shuffle_mode(mode);
                let seed = self.start_instant.elapsed().as_nanos() as u64 ^ 0x9E37_79B9_7F4A_7C15;
                match mode {
                    ShuffleMode::Off => {
                        self.model.unshuffle_source();
                    }
                    ShuffleMode::Songs => {
                        self.model.shuffle_source(seed);
                    }
                    ShuffleMode::Albums => {
                        self.model.shuffle_source_albums(seed);
                    }
                }
            }
            Effect::SetRepeat(r) => {
                self.model.settings.repeat = r;
            }
            Effect::SetScreenTimeout(s) => {
                self.model.settings.screen_timeout_seconds = s;
            }
            Effect::SetBatterySaver(b) => {
                self.model.settings.battery_saver = b;
            }
            Effect::SetTimeZone(tz) => {
                self.model.settings.time_zone = tz;
                self.model.settings.time_zone_auto = Some(false);
            }
            Effect::SetTimeZoneAuto(auto) => {
                self.model.settings.time_zone_auto = Some(auto);
            }
            Effect::SetHomePin(k, on) => {
                self.model.settings.pin_home(&k, on);
            }
            Effect::SetHomeOrder(order) => {
                self.model.settings.home_order = order;
            }
            Effect::SetPlaylistOrder(order) => {
                self.model.settings.playlist_order = order;
            }
            Effect::SetHomeShown(k, on) => {
                self.model.settings.show_on_home(&k, on);
            }
            Effect::SetAudiobooksOnHome(b) => {
                self.model.settings.audiobooks_on_home = b;
            }
            Effect::SetAudiobookSeries(b) => {
                self.model.settings.audiobook_series = b;
            }
            Effect::SetSmoothScrolling(b) => {
                self.model.settings.smooth_scrolling = b;
                self.ui.ui_motion = b;
            }
            Effect::SetPlaylistSort(path, sort) => {
                self.model.settings.set_playlist_sort(&path, sort);
            }
            Effect::SetSleepTimer(choice) => {
                self.model.sleep_timer = match choice {
                    SleepChoice::Off => None,
                    SleepChoice::Minutes(mins) => Some(reborn_core::SleepTimer {
                        choice,
                        until: Some(Instant::now() + Duration::from_secs(u64::from(mins) * 60)),
                        item: self.model.sleep_item(),
                    }),
                    SleepChoice::EndOfItem | SleepChoice::EndOfQueue => {
                        Some(reborn_core::SleepTimer {
                            choice,
                            until: None,
                            item: self.model.sleep_item(),
                        })
                    }
                };
            }
            Effect::PlayBook(key, start) => {
                self.play_book(&key, start);
            }
            Effect::SetBookSpeed(pct) => {
                if let Some(b) = &mut self.model.book {
                    b.speed = f32::from(pct) / 100.0;
                }
            }
            Effect::QueueRemove(idx) => {
                self.model.remove_queue_entry(idx);
            }
            Effect::QueueMove { index, delta } => {
                let target = (index as isize + isize::from(delta)).max(0) as usize;
                self.model.move_queue_entry(index, target);
            }
            Effect::QueueRemoveEntries(ids) => {
                self.model.remove_entries(&ids);
            }
            Effect::QueueEntriesNext(ids) => {
                self.model.entries_next(&ids);
            }
            Effect::QueueEntriesLast(ids) => {
                self.model.entries_last(&ids);
            }
            Effect::ClearQueued => {
                self.model.clear_queued();
            }
            Effect::ClearQueue => {
                self.model.clear_future_queue();
            }
            Effect::Playlist(req) => {
                let _ = self.handle_playlist_request(*req);
            }
            Effect::Radio(req) => {
                self.handle_radio_request(req);
            }
            Effect::WifiPower => {
                self.ui.wifi.powered = !self.ui.wifi.powered;
                if !self.ui.wifi.powered {
                    self.ui.wifi.status = WifiStatus::Disconnected;
                } else {
                    self.ui.wifi.status = WifiStatus::Connected("Home Wi-Fi".into());
                }
            }
            Effect::WifiDisconnect => {
                self.ui.wifi.status = WifiStatus::Disconnected;
            }
            Effect::WifiConnect { ssid, .. } => {
                self.ui.wifi.powered = true;
                self.ui.wifi.status = WifiStatus::Connected(ssid);
            }
            Effect::BluetoothPower => {
                self.ui.bluetooth.powered = !self.ui.bluetooth.powered;
                if !self.ui.bluetooth.powered {
                    for d in &mut self.ui.bluetooth.devices {
                        d.connected = false;
                    }
                    if matches!(self.model.output, AudioOutput::Bluetooth(_)) {
                        self.model.output = AudioOutput::Wired;
                    }
                }
            }
            Effect::BluetoothDevice { path, operation } => {
                let mut notice: Option<String> = None;
                if let Some(dev) = self.ui.bluetooth.devices.iter_mut().find(|d| d.path == path) {
                    match operation.as_str() {
                        "connect" | "pair" => {
                            dev.paired = true;
                            dev.bonded = true;
                            dev.connected = true;
                            dev.audio_ready = true;
                            self.model.output = AudioOutput::Bluetooth(dev.name.clone());
                            notice = Some(format!("Connected to {}", dev.name));
                        }
                        "disconnect" => {
                            dev.connected = false;
                            if matches!(self.model.output, AudioOutput::Bluetooth(_)) {
                                self.model.output = AudioOutput::Wired;
                            }
                            notice = Some(format!("Disconnected {}", dev.name));
                        }
                        _ => {}
                    }
                }
                if let Some(msg) = notice {
                    self.ui.flash(msg);
                }
            }
            Effect::Output(out) => {
                self.model.output = out;
            }
            Effect::ScreenSleep => {
                self.model.screen_off = true;
            }
            Effect::ScreenWake => {
                self.model.screen_off = false;
            }
            Effect::ScanLibrary | Effect::RebuildLibrary => {
                self.ui.invalidate_catalog();
                self.sync_resident_thumbs();
                self.ui.flash("Library refreshed");
            }
            Effect::PowerOff | Effect::Reboot => {
                self.ui.power_hold = None;
                self.ui.flash("Simulated power action (simulator stays running)");
            }
            _ => {}
        }
        self.state_dirty = true;
        self.dirty = true;
    }

    fn play_library_tracks(
        &mut self,
        selected_library_idx: usize,
        shuffle: ShuffleMode,
        source: &str,
        origin: Option<reborn_core::QueueOrigin>,
    ) {
        let mut indices: Vec<usize> = self
            .model
            .library
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.is_music())
            .map(|(i, _)| i)
            .collect();
        if indices.is_empty() {
            return;
        }
        let pos = indices
            .iter()
            .position(|&i| i == selected_library_idx)
            .unwrap_or(0);
        if shuffle == ShuffleMode::Songs {
            let lead = indices.remove(pos);
            indices.insert(0, lead);
            let seed = self.start_instant.elapsed().as_nanos() as u64 ^ 0xA5A5_5A5A;
            shuffle_from(&mut indices, 1, seed);
            let tracks: Vec<Track> = indices
                .iter()
                .map(|&i| self.model.library.tracks[i].clone())
                .collect();
            let _ = self.model.replace_queue(tracks, 0);
        } else {
            let tracks: Vec<Track> = indices
                .iter()
                .map(|&i| self.model.library.tracks[i].clone())
                .collect();
            let _ = self.model.replace_queue(tracks, pos);
        }
        self.model.book = None;
        self.model.queue_source = source.into();
        self.model.queue_origin = origin;
        self.model.position_ms = 0;
        self.model.playback = PlaybackState::Playing;
        self.model.settings.set_shuffle_mode(shuffle);
        if let Some(cur) = self.model.current().cloned() {
            self.model.note_played(&cur);
        }
        self.sync_accent();
    }

    fn play_collection(
        &mut self,
        selected: usize,
        members: &[usize],
        explicit_shuffle: ShuffleMode,
        source: String,
        origin: Option<reborn_core::QueueOrigin>,
    ) {
        if members.is_empty() {
            return;
        }
        let shuffle = if explicit_shuffle != ShuffleMode::Off {
            explicit_shuffle
        } else {
            self.model.settings.shuffle_mode()
        };
        let selected_pos = selected.min(members.len() - 1);
        let mut order: Vec<usize> = members.to_vec();
        let seed = self.start_instant.elapsed().as_nanos() as u64 ^ 0x517C_C1B7;
        let start_idx = match shuffle {
            ShuffleMode::Off => selected_pos,
            ShuffleMode::Songs => {
                order.swap(0, selected_pos);
                shuffle_from(&mut order, 1, seed);
                0
            }
            ShuffleMode::Albums => {
                let refs: Vec<&Track> = members
                    .iter()
                    .filter_map(|&i| self.model.library.tracks.get(i))
                    .collect();
                let shuffled = album_shuffle(&refs, None, seed);
                order = shuffled.into_iter().map(|i| members[i]).collect();
                0
            }
        };
        let tracks: Vec<Track> = order
            .iter()
            .filter_map(|&i| self.model.library.tracks.get(i).cloned())
            .collect();
        if self.model.replace_queue(tracks, start_idx).is_ok() {
            self.model.book = None;
            self.model.queue_source = source;
            self.model.queue_origin = origin;
            self.model.position_ms = 0;
            self.model.playback = PlaybackState::Playing;
            if let Some(cur) = self.model.current().cloned() {
                self.model.note_played(&cur);
            }
            self.sync_accent();
        }
    }

    fn play_book(&mut self, key: &str, start: reborn_core::BookStart) {
        let tracks = self.model.library.tracks.clone();
        let all = books::books(&tracks);
        let Some(book) = all.into_iter().find(|b| b.key == key) else {
            return;
        };
        let parts: Vec<Track> = book.parts.iter().map(|&i| tracks[i].clone()).collect();
        let part_refs: Vec<&Track> = parts.iter().collect();
        let marks: Vec<_> = parts
            .iter()
            .map(|t| {
                self.model
                    .library
                    .chapters
                    .get(&t.path)
                    .cloned()
                    .unwrap_or_default()
            })
            .collect();
        let mut listening = books::Listening::new(&book, &tracks, 1.0);
        listening.chapters = books::spans(&part_refs, &marks);
        let (part_idx, pos_ms) = match start {
            reborn_core::BookStart::Beginning => (0, 0),
            reborn_core::BookStart::Chapter(c) => listening
                .chapters
                .get(c)
                .map(|ch| (ch.part, ch.start_ms))
                .unwrap_or((0, 0)),
            reborn_core::BookStart::Resume => self
                .model
                .library
                .shelf
                .resume(&book, &tracks, 1_792_600_000),
        };
        if self.model.replace_queue(parts, part_idx).is_ok() {
            self.model.book = Some(listening);
            self.model.position_ms = pos_ms;
            self.model.queue_source = book.title.clone();
            self.model.playback = PlaybackState::Playing;
            self.sync_accent();
        }
    }

    fn handle_playlist_request(&mut self, req: PlaylistRequest) -> Result<(), String> {
        match req {
            PlaylistRequest::Refresh => {
                self.ui.playlists.loaded = true;
            }
            PlaylistRequest::Create { name, tracks } => {
                let path = self
                    .model
                    .settings
                    .music_directory
                    .join("Playlists")
                    .join(format!("{name}.m3u8"));
                let entries = tracks
                    .iter()
                    .filter_map(|&i| self.model.library.tracks.get(i))
                    .map(|t| PlaylistEntry {
                        location: playlist_entry_location(
                            &self.model.settings.music_directory,
                            &path,
                            &t.path,
                        ),
                        ..Default::default()
                    })
                    .collect();
                let mut lists = self.ui.playlists.lists.clone();
                lists.push(Playlist {
                    path,
                    name,
                    entries,
                    stamp: (1, 1),
                    ..Default::default()
                });
                self.ui.playlists.set_lists(lists);
            }
            PlaylistRequest::Edit { path, edit, create } => {
                let mut pl = self.ui.playlists.get(&path).cloned().unwrap_or_else(|| Playlist {
                    path: path.clone(),
                    name: path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    stamp: (1, 1),
                    ..Default::default()
                });
                if !create && self.ui.playlists.get(&path).is_none() {
                    return Err("Playlist not found".into());
                }
                pl.apply(&edit)?;
                self.ui.playlists.replace(pl);
            }
            PlaylistRequest::Rename { path, name } => {
                if let Some(mut pl) = self.ui.playlists.get(&path).cloned() {
                    let new_path = path.with_file_name(format!("{name}.m3u8"));
                    self.ui.playlists.remove(&path);
                    pl.path = new_path.clone();
                    pl.name = name;
                    self.ui.playlists.replace(pl);
                    if self.model.screen == Screen::Playlist
                        && self.model.navigation.filter == path.display().to_string()
                    {
                        self.model.navigation.filter = new_path.display().to_string();
                    }
                }
            }
            PlaylistRequest::Duplicate(path) => {
                if let Some(mut pl) = self.ui.playlists.get(&path).cloned() {
                    let copy_name = format!("{} Copy", pl.name);
                    pl.path = path.with_file_name(format!("{copy_name}.m3u8"));
                    pl.name = copy_name;
                    self.ui.playlists.replace(pl);
                }
            }
            PlaylistRequest::Delete(path) => {
                self.ui.playlists.remove(&path);
                if self.model.screen == Screen::Playlist
                    && self.model.navigation.filter == path.display().to_string()
                {
                    self.model.screen = Screen::Playlists;
                    self.model.navigation.filter.clear();
                }
            }
        }
        Ok(())
    }

    fn handle_radio_request(&mut self, req: RadioRequest) {
        let internet = fixtures::internet_radio_stations();
        match req {
            RadioRequest::Favorites => {
                let favs: Vec<RadioStation> = internet
                    .into_iter()
                    .filter(|s| self.ui.radio.is_favorite(s))
                    .collect();
                self.ui.radio.title = "Favorites".into();
                self.ui.radio.set_stations(favs);
            }
            RadioRequest::Own => {
                self.ui.radio.title = "Own Stations".into();
                self.ui.radio.set_stations(internet.into_iter().take(2).collect());
            }
            RadioRequest::Popular => {
                self.ui.radio.title = "Popular".into();
                self.ui.radio.set_stations_ranked(internet, 4);
            }
            RadioRequest::Countries => {
                self.ui.radio.genres = false;
                self.ui.radio.set_categories(fixtures::radio_countries());
            }
            RadioRequest::Genres => {
                self.ui.radio.genres = true;
                self.ui.radio.set_categories(fixtures::radio_genres());
            }
            RadioRequest::Country { code, name } => {
                let filtered: Vec<_> = internet
                    .into_iter()
                    .filter(|s| s.countrycode.eq_ignore_ascii_case(&code))
                    .collect();
                self.ui.radio.title = name;
                self.ui.radio.set_stations(filtered);
            }
            RadioRequest::Genre(g) => {
                let gl = g.to_ascii_lowercase();
                let filtered: Vec<_> = internet
                    .into_iter()
                    .filter(|s| s.tags.to_ascii_lowercase().contains(&gl))
                    .collect();
                self.ui.radio.title = g;
                self.ui.radio.set_stations(filtered);
            }
            RadioRequest::Search(q) => {
                let ql = q.to_ascii_lowercase();
                let filtered: Vec<_> = internet
                    .into_iter()
                    .filter(|s| {
                        s.name.to_ascii_lowercase().contains(&ql)
                            || s.tags.to_ascii_lowercase().contains(&ql)
                    })
                    .collect();
                self.ui.radio.title = format!("Search “{q}”");
                self.ui.radio.set_stations(filtered);
            }
            RadioRequest::Play(idx) => {
                if let Some(st) = self.ui.radio.stations.get(idx).cloned() {
                    self.play_radio_station(st);
                }
            }
            RadioRequest::PlayStation(st) => {
                self.play_radio_station(*st);
            }
            RadioRequest::ToggleFavorite(idx) => {
                if let Some(st) = self.ui.radio.stations.get(idx).cloned() {
                    self.toggle_radio_favorite(&st);
                }
            }
            RadioRequest::ToggleFavoriteStation(st) => {
                self.toggle_radio_favorite(&st);
            }
            RadioRequest::ToggleFavoriteCurrent => {
                if let Some(st) = self.ui.radio.now.clone() {
                    self.toggle_radio_favorite(&st);
                }
            }
            RadioRequest::Fm => {
                let fm = fixtures::fm_stations();
                self.ui.radio.fm = reborn_ui::FmView::Ready { stations: fm.len() };
                self.ui.radio.set_stations_in_order(fm);
            }
            RadioRequest::FmScan => {
                self.ui.radio.fm = reborn_ui::FmView::Scanning { progress: 45 };
                self.fm_scan_until = Some(Instant::now() + Duration::from_millis(900));
            }
            RadioRequest::FmCancel => {
                self.fm_scan_until = None;
                let fm = fixtures::fm_stations();
                self.ui.radio.fm = reborn_ui::FmView::Ready { stations: fm.len() };
                self.ui.radio.set_stations_in_order(fm);
            }
            RadioRequest::FmShow(show) => {
                self.model.settings.fm_radio = show;
            }
            RadioRequest::Subwave => {
                self.ui.radio.title = "SUB/WAVE".into();
                self.ui.radio.set_stations(internet);
            }
        }
    }

    fn play_radio_station(&mut self, st: RadioStation) {
        let track = Track::radio(&st);
        self.ui.radio.now = Some(st.clone());
        self.ui.radio.song = Some(("Live Stream".into(), st.name.clone()));
        let _ = self.model.replace_queue(vec![track], 0);
        self.model.book = None;
        self.model.queue_source = st.name;
        self.model.position_ms = 0;
        self.model.playback = PlaybackState::Playing;
        self.sync_resident_thumbs();
        self.sync_accent();
    }

    fn toggle_radio_favorite(&mut self, st: &RadioStation) {
        let key = st.key().to_owned();
        if let Some(pos) = self.ui.radio.favorites.iter().position(|k| *k == key) {
            self.ui.radio.favorites.remove(pos);
            self.ui.flash("Removed from Favorites");
        } else {
            self.ui.radio.favorites.push(key);
            self.ui.flash("Added to Favorites");
        }
    }

    fn apply_gift_skin(&mut self, skin_id: &str) {
        let trimmed = skin_id.trim();
        if trimmed.is_empty() {
            self.ui.flash("No skin ID on drop");
            return;
        }
        if let Some((dir, _source)) = self.gifts.resolve_skin_dir(trimmed) {
            self.custom_skin_dir = Some((trimmed.to_owned(), dir.clone()));
            self.rescan_skins();
            self.load_skin_from_dir(&dir, trimmed, false, true);
        } else {
            self.apply_theme(trimmed, true);
        }
    }

    fn sync_gifts_to_model(&mut self, newly_unlocked: usize) {
        // Remove previous simulated gift tracks and playlists before re-projecting.
        if !self.sim_gift_track_ids.is_empty() {
            self.model
                .library
                .tracks
                .retain(|t| !self.sim_gift_track_ids.contains(&t.id));
            self.sim_gift_track_ids.clear();
        }
        if !self.sim_gift_playlist_paths.is_empty() {
            for p in self.sim_gift_playlist_paths.drain() {
                self.ui.playlists.remove(&p);
            }
        }

        let (eff_valid, _) = self.gifts.effective_time_valid();
        let drops = self.gifts.unlocked_drops();
        self.model.platform.homelab.gifts.observed = true;
        self.model.platform.homelab.gifts.time_valid = eff_valid;
        self.model.platform.homelab.gifts.newly_unlocked = newly_unlocked;
        self.model.platform.homelab.gifts.drops = drops;

        let (playlists, tracks) = self.gifts.simulated_playlists_and_tracks(100_000);
        for tr in tracks {
            self.sim_gift_track_ids.insert(tr.id);
            self.model.library.tracks.push(tr);
        }
        for pl in playlists {
            self.sim_gift_playlist_paths.insert(pl.path.clone());
            self.ui.playlists.replace(pl);
        }
        self.ui.playlists.loaded = true;
        self.ui.invalidate_catalog();
        self.sync_resident_thumbs();
    }

    fn refresh_gifts_cache(&mut self) {
        if self.gifts_dto_rev == self.gifts.rev {
            return;
        }
        let dto = self.gifts.workbench_dto(&self.ui.themes);
        let mut png_map = BTreeMap::new();
        for d in &dto.drops {
            if d.banner.source == "synthetic_demo" {
                if let Some(bytes) = self.gifts.banner_png_bytes_for_drop(&d.drop_id) {
                    png_map.insert(d.drop_id.clone(), bytes);
                }
            }
        }
        self.gifts_dto_cache = Arc::new(dto);
        self.gifts_banner_pngs = Arc::new(png_map);
        self.gifts_dto_rev = self.gifts.rev;
    }

    fn sync_video_surface(&mut self) {
        if self.gifts.has_boot_splash() {
            let key = format!("splash:{}", self.gifts.boot_splash.image_rev);
            if self.video_source_key != key {
                self.video_rgba = Arc::new(self.gifts.boot_splash.rgba.clone());
                self.video_source_key = key;
                self.video_rev = self.video_rev.wrapping_add(1);
                self.state_dirty = true;
            }
            self.ui.unlocked.has_banner.set(false);
            return;
        }
        if self.model.screen == Screen::DropReveal {
            let drop_id = self.model.navigation.filter.clone();
            let key = format!("banner:{drop_id}:{}", self.gifts.rev);
            if self.video_source_key != key {
                let decoded = self.gifts.banner_rgba_for_drop(&drop_id);
                self.video_rgba = Arc::new(decoded);
                self.video_source_key = key;
                self.video_rev = self.video_rev.wrapping_add(1);
                self.state_dirty = true;
            }
            self.ui.unlocked.has_banner.set(self.video_rgba.is_some());
            return;
        }
        self.ui.unlocked.has_banner.set(false);
        if !self.video_source_key.is_empty() {
            self.video_source_key.clear();
            self.video_rgba = Arc::new(None);
            self.video_rev = self.video_rev.wrapping_add(1);
            self.state_dirty = true;
        }
    }

    pub fn redraw(&mut self) {
        self.dirty = false;
        if self.ui.observe(&self.model) {
            self.state_dirty = true;
        }
        // Match real hardware (`main_loop/render.rs`): normalize focus before every draw.
        let tracks = std::mem::take(&mut self.model.library.tracks);
        self.ui.normalize(&mut self.model, &tracks);
        self.model.library.tracks = tracks;
        self.sync_video_surface();
        let has_art = self.current_art_key() != 0;
        let mut quads = self.ui.draw(&self.model, &self.model.library.tracks, has_art);
        if let Some((key, _)) = self.ui.take_cover_request() {
            self.ui.collection_art.set(Some(key));
            quads = self.ui.draw(&self.model, &self.model.library.tracks, has_art);
        }
        if self.gifts.has_boot_splash() {
            quads = reborn_ui::boot_transition_image(quads, 1.0 - self.gifts.boot_splash.progress);
        }
        let _ = self.ui.take_wanted_thumbs();
        let _ = self.ui.take_wanted_logos();

        self.frame_seq = self.frame_seq.wrapping_add(1);
        if self.state_dirty {
            self.state_rev = self.state_rev.wrapping_add(1);
            self.state_dirty = false;
        }
        self.last_quads = quads;
        self.encode_last_frame();
    }

    fn encode_last_frame(&mut self) {
        let glyph_writes = reborn_graphics::glyph_page().writes() as u32;
        let art_k = self.current_art_key();
        let coll_k = self.ui.collection_art.get().unwrap_or(0);
        let round_art = self.ui.skin.is_none();
        let round_coll = self.ui.round_covers();
        let mut flags: u32 = 0;
        if art_k != 0 {
            flags |= 1 << 0;
        }
        if round_art {
            flags |= 1 << 1;
        }
        if round_coll {
            flags |= 1 << 2;
        }
        if self.ui.animating() {
            flags |= 1 << 3;
        }
        if self.model.screen_off {
            flags |= 1 << 4;
        }
        if self.ui.light {
            flags |= 1 << 5;
        }
        if self.video_rgba.is_some() {
            flags |= 1 << 6;
        }

        let mut buf = Vec::with_capacity(48 + self.last_quads.len() * 44);
        buf.extend_from_slice(&0x314D_5359u32.to_le_bytes()); // "YSM1"
        buf.extend_from_slice(&self.frame_seq.to_le_bytes());
        buf.extend_from_slice(&self.state_rev.to_le_bytes());
        buf.extend_from_slice(&self.skin_rev.to_le_bytes());
        buf.extend_from_slice(&glyph_writes.to_le_bytes());
        buf.extend_from_slice(&(self.last_quads.len() as u32).to_le_bytes());
        buf.extend_from_slice(&art_k.to_le_bytes());
        buf.extend_from_slice(&coll_k.to_le_bytes());
        buf.extend_from_slice(&flags.to_le_bytes());
        buf.extend_from_slice(&self.video_rev.to_le_bytes());

        for q in &self.last_quads {
            let (tex_kind, key): (u8, u64) = match q.tex {
                reborn_graphics::Tex::Solid => (0, 0),
                reborn_graphics::Tex::Font(0) => (1, 0),
                reborn_graphics::Tex::Font(1) => (2, 0),
                reborn_graphics::Tex::Font(_) => (3, 0),
                reborn_graphics::Tex::Mask => (4, 0),
                reborn_graphics::Tex::Skin => (5, 0),
                reborn_graphics::Tex::Art => (6, art_k),
                reborn_graphics::Tex::CollectionArt => (7, coll_k),
                reborn_graphics::Tex::Thumb(k) => (8, k),
                reborn_graphics::Tex::Glyphs => (9, 0),
                reborn_graphics::Tex::Video => (10, 0),
            };
            let has_warp = u8::from(q.warp.is_some());
            buf.push(tex_kind);
            buf.push(has_warp);
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&q.color.to_le_bytes());
            buf.extend_from_slice(&q.x.to_le_bytes());
            buf.extend_from_slice(&q.y.to_le_bytes());
            buf.extend_from_slice(&q.w.to_le_bytes());
            buf.extend_from_slice(&q.h.to_le_bytes());
            for s in q.src {
                buf.extend_from_slice(&s.to_le_bytes());
            }
            buf.extend_from_slice(&key.to_le_bytes());
            if let Some(w) = q.warp {
                for corner in w.corners {
                    buf.extend_from_slice(&corner[0].to_le_bytes());
                    buf.extend_from_slice(&corner[1].to_le_bytes());
                }
                for c in w.colors {
                    buf.extend_from_slice(&c.to_le_bytes());
                }
            }
        }
        self.last_frame_bin = buf;
    }

    #[cfg(test)]
    pub fn frame_bytes(&self) -> &[u8] {
        &self.last_frame_bin
    }

    pub fn is_active(&self) -> bool {
        self.dirty
            || self.ui.animating()
            || self.model.playback == PlaybackState::Playing
            || !self.held.is_empty()
            || !self.pending_toasts.is_empty()
            || self.fm_scan_until.is_some()
            || self.ui.notice_until.is_some()
            || self.ui.volume_until.is_some()
            || self.ui.fast_scroll_until.is_some()
    }

    pub fn skin_meta(&self) -> SkinMetaDto {
        match &self.ui.skin {
            Some(skin) => SkinMetaDto {
                rev: self.skin_rev,
                id: skin.id.clone(),
                name: skin.name.clone(),
                active: true,
                light: false,
                square_covers: skin.square_covers,
                atlas_width: skin.atlas_width as u32,
                atlas_height: skin.atlas_height as u32,
                layouts: skin.layout_names().into_iter().map(str::to_owned).collect(),
                warnings: skin.warnings.clone(),
                watch_dir: self.watch_dir.as_ref().map(|p| p.display().to_string()),
            },
            None => SkinMetaDto {
                rev: self.skin_rev,
                id: if self.ui.light {
                    REBORN_LIGHT.into()
                } else {
                    String::new()
                },
                name: if self.ui.light {
                    "Reborn Light".into()
                } else {
                    "Reborn Dark".into()
                },
                active: false,
                light: self.ui.light,
                square_covers: false,
                atlas_width: 0,
                atlas_height: 0,
                layouts: vec![],
                warnings: vec![],
                watch_dir: None,
            },
        }
    }

    pub fn skin_atlas_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        let skin = self.ui.skin.as_ref()?;
        Some((
            skin.atlas_width as u32,
            skin.atlas_height as u32,
            skin.atlas.clone(),
        ))
    }

    pub fn published_snapshot(&self) -> PublishedSnapshot {
        PublishedSnapshot {
            frame_bin: self.last_frame_bin.clone(),
            frame_seq: self.frame_seq,
            state_dto: self.state_dto(),
            skin_meta: self.skin_meta(),
            skin_atlas: self.skin_atlas_rgba(),
            video_rev: self.video_rev,
            video_rgba: Arc::clone(&self.video_rgba),
            gifts_dto: Arc::clone(&self.gifts_dto_cache),
            gifts_banner_pngs: Arc::clone(&self.gifts_banner_pngs),
        }
    }

    #[cfg(test)]
    pub fn gifts_dto(&self) -> &UnlockWorkbenchDto {
        &self.gifts_dto_cache
    }

    pub fn state_dto(&self) -> StateDto {
        let cur = self.model.current();
        let art_k = self.current_art_key();
        let is_fav = cur
            .and_then(|c| {
                self.model
                    .library
                    .tracks
                    .iter()
                    .position(|t| t.id == c.id && t.path == c.path)
            })
            .is_some_and(|idx| self.is_track_favorited(idx));

        let screen = format!("{:?}", self.model.screen);
        let playback_state = match self.model.playback {
            PlaybackState::Stopped => "stopped",
            PlaybackState::Buffering => "buffering",
            PlaybackState::Playing => "playing",
            PlaybackState::Paused => "paused",
            PlaybackState::Error => "error",
        }
        .to_owned();

        let shuffle = match self.model.settings.shuffle_mode() {
            ShuffleMode::Off => "off",
            ShuffleMode::Songs => "songs",
            ShuffleMode::Albums => "albums",
        }
        .to_owned();

        let repeat = match self.model.settings.repeat {
            RepeatMode::Off => "off",
            RepeatMode::Track => "track",
            RepeatMode::All => "all",
        }
        .to_owned();

        let album_view = match self.model.settings.album_view {
            AlbumView::CoverFlow => "cover_flow",
            AlbumView::Grid => "grid",
        }
        .to_owned();

        let charging = match self.model.platform.battery.charging {
            ChargingState::Unknown => "unknown",
            ChargingState::OnBattery => "on_battery",
            ChargingState::Charging => "charging",
            ChargingState::Full => "full",
        }
        .to_owned();

        let low_battery = match self.model.platform.battery.level {
            LowBattery::Normal => "normal",
            LowBattery::Low => "low",
            LowBattery::Critical => "critical",
            LowBattery::ShuttingDown => "shutting_down",
        }
        .to_owned();

        let usb = match self.model.platform.snapshot.usb {
            UsbTransfer::Unknown => "unknown",
            UsbTransfer::Disconnected => "disconnected",
            UsbTransfer::Starting => "starting",
            UsbTransfer::Ready => "ready",
            UsbTransfer::Copying => "copying",
            UsbTransfer::Developer => "developer",
            UsbTransfer::Error => "error",
        }
        .to_owned();

        let output = match &self.model.output {
            AudioOutput::Wired => "Wired".into(),
            AudioOutput::Bluetooth(d) => format!("Bluetooth ({d})"),
        };

        let custom_dir = self.custom_skin_dir.as_ref().map(|(_, p)| p);
        let skins = self
            .ui
            .themes
            .iter()
            .map(|t| SkinEntryDto {
                id: t.id.clone(),
                name: t.name.clone(),
                author: t.author.clone(),
                version: t.version.clone(),
                description: t.description.clone(),
                dir: t.dir.display().to_string(),
                problem: t.problem.clone(),
                swatch: t.swatch.map(|(a, b)| vec![a, b]).unwrap_or_default(),
                is_custom: custom_dir.is_some_and(|cd| *cd == t.dir),
            })
            .collect();

        StateDto {
            state_rev: self.state_rev,
            skin_rev: self.skin_rev,
            video_rev: self.video_rev,
            gifts_rev: self.gifts.rev,
            gifts_unlocked: self.model.platform.homelab.gifts.drops.len(),
            gifts_unseen: self.model.platform.homelab.gifts.unseen_count(),
            frame_seq: self.frame_seq,
            screen,
            filter: self.model.navigation.filter.clone(),
            screen_off: self.model.screen_off,
            ui_motion: self.ui.ui_motion,
            light_mode: self.ui.light,
            active_theme: if self.ui.light {
                REBORN_LIGHT.into()
            } else {
                self.model.settings.theme.clone()
            },
            notice: self.ui.notice.clone(),
            queued_toasts: self.pending_toasts.len(),
            has_alert: self.ui.alert.is_some(),
            playback: PlaybackDto {
                state: playback_state,
                title: cur.map(|t| t.title.clone()).unwrap_or_default(),
                artist: cur.map(|t| t.artist.clone()).unwrap_or_default(),
                album: cur.map(|t| t.album.clone()).unwrap_or_default(),
                album_artist: cur.map(|t| t.album_artist.clone()).unwrap_or_default(),
                codec: cur.map(|t| t.codec.clone()).unwrap_or_default(),
                sample_rate: cur.map(|t| t.sample_rate).unwrap_or(0),
                bitrate: cur.map(|t| t.bitrate).unwrap_or(0),
                duration_ms: cur.map(|t| t.duration_ms).unwrap_or(0),
                position_ms: self.model.position_ms,
                queue_index: self.model.queue_position,
                queue_len: self.model.queue.len(),
                queue_source: self.model.queue_source.clone(),
                volume: self.model.settings.volume,
                shuffle,
                repeat,
                favorite: is_fav,
                album_view,
                art_key: Self::format_key(art_k),
                is_radio: cur.is_some_and(Track::is_radio),
            },
            status: StatusBarDto {
                battery_percent: self.model.platform.battery.percent.unwrap_or(0),
                charging,
                cable: self.model.platform.battery.cable,
                low_battery,
                wifi_powered: self.ui.wifi.powered,
                wifi_connected: matches!(self.ui.wifi.status, WifiStatus::Connected(_)),
                wifi_ssid: self.ui.wifi.status.network().map(str::to_owned),
                bt_powered: self.ui.bluetooth.powered,
                bt_connected: self.ui.bluetooth.powered
                    && self.ui.bluetooth.devices.iter().any(|d| d.connected),
                bt_audio_ready: self
                    .ui
                    .bluetooth
                    .devices
                    .iter()
                    .any(|d| d.connected && d.audio_ready),
                output,
                usb,
                clock: self.ui.clock(&self.model),
            },
            hot_reload: HotReloadDto {
                watching: self.watch_dir.is_some(),
                watch_dir: self.watch_dir.as_ref().map(|d| d.display().to_string()),
                reload_count: self.hot_reload_count,
                last_reload_unix_ms: self.last_reload_unix_ms,
                last_error: self.last_reload_error.clone(),
                warnings: self
                    .ui
                    .skin
                    .as_ref()
                    .map(|s| s.warnings.clone())
                    .unwrap_or_default(),
            },
            skins,
        }
    }
}

fn favorites_path(music_dir: &Path) -> PathBuf {
    music_dir.join("Playlists").join("Favorites.m3u8")
}

fn resolve_entry_path(playlist_path: &Path, location: &str) -> PathBuf {
    let loc_path = Path::new(location);
    if loc_path.is_absolute() {
        norm_path(loc_path)
    } else {
        let base = playlist_path.parent().unwrap_or_else(|| Path::new("/"));
        norm_path(&base.join(loc_path))
    }
}

fn playlist_entry_location(music_dir: &Path, playlist_path: &Path, track_path: &Path) -> String {
    if let Ok(rel) = track_path.strip_prefix(music_dir) {
        if playlist_path.starts_with(music_dir) {
            return format!("../{}", rel.display());
        }
    }
    track_path.display().to_string()
}

fn norm_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}
