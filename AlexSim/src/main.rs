mod covers;
mod fixtures;
mod gifts_sim;
mod png;
mod server;
mod sim;
mod skin_assets;

use crate::covers::CoverCache;
use crate::server::{ServerContext, SimOp, WsHub};
use crate::sim::SimState;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

fn resolve_web_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("ALEXSIM_WEB_DIR") {
        let p = PathBuf::from(dir);
        if p.is_dir() {
            return p;
        }
    }
    let manifest_web = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web");
    if manifest_web.is_dir() {
        return manifest_web;
    }
    PathBuf::from("web")
}

fn resolve_port() -> u16 {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--port" || arg == "-p" {
            if let Some(val) = args.next().and_then(|s| s.parse::<u16>().ok()) {
                return val;
            }
        }
    }
    std::env::var("ALEXSIM_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(4800)
}

fn main() {
    let bind_host = std::env::var("ALEXSIM_BIND").unwrap_or_else(|_| "0.0.0.0".to_owned());
    let port = resolve_port();
    let addr = format!("{bind_host}:{port}");
    let web_dir = resolve_web_dir();

    let covers = Arc::new(Mutex::new(CoverCache::default()));
    let mut sim = SimState::with_covers(Arc::clone(&covers));
    let snapshot = Arc::new(Mutex::new(sim.published_snapshot()));
    let hub = Arc::new(WsHub::new());
    let (cmd_tx, cmd_rx) = mpsc::channel::<SimOp>();

    let skin_count = sim.ui.themes.len();
    let listener = TcpListener::bind(&addr).unwrap_or_else(|e| {
        eprintln!("Failed to bind {addr}: {e}");
        std::process::exit(1);
    });

    println!(
        "AlexSim ready: http://127.0.0.1:{port} (bound {addr}, {skin_count} skins, web: {})",
        web_dir.display()
    );

    let server_ctx = ServerContext {
        cmd_tx,
        snapshot: Arc::clone(&snapshot),
        covers,
        hub: Arc::clone(&hub),
    };
    thread::spawn(move || {
        server::run_http_server(listener, server_ctx, web_dir);
    });

    // Dedicated single-owner loop for `SimState` (`Ui` holds thread-local `Rc`/`RefCell` state).
    let mut last_tick = Instant::now();
    loop {
        let interval = Duration::from_millis(if sim.is_active() { 16 } else { 80 });
        let wait = interval.saturating_sub(last_tick.elapsed());
        match cmd_rx.recv_timeout(wait) {
            Ok(op) => {
                let mut replies = Vec::new();
                sim.handle_command(op.cmd);
                if let Some(reply) = op.reply {
                    replies.push((reply, sim.state_dto()));
                }
                while let Ok(next_op) = cmd_rx.try_recv() {
                    sim.handle_command(next_op.cmd);
                    if let Some(reply) = next_op.reply {
                        replies.push((reply, sim.state_dto()));
                    }
                }
                let snap = sim.published_snapshot();
                let frame = snap.frame_bin.clone();
                *snapshot.lock().unwrap() = snap;
                hub.broadcast(&frame);
                for (reply, dto) in replies {
                    let _ = reply.send(dto);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        if last_tick.elapsed() >= interval {
            last_tick = Instant::now();
            if sim.tick() {
                let snap = sim.published_snapshot();
                let frame = snap.frame_bin.clone();
                *snapshot.lock().unwrap() = snap;
                hub.broadcast(&frame);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::SimCommand;
    use reborn_core::PhysicalControl;

    #[test]
    fn sim_initializes_and_renders_valid_binary_frame() {
        let mut s = SimState::new();
        let bytes = s.frame_bytes();
        assert!(bytes.len() >= 44);
        assert_eq!(&bytes[0..4], b"YSM1");
        let quad_count = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
        assert!(quad_count > 5);

        s.handle_command(SimCommand::SetScreen {
            screen: "albums".into(),
            filter: None,
        });
        let dto = s.state_dto();
        assert_eq!(dto.screen, "Albums");

        s.handle_command(SimCommand::Wheel { delta: 1 });
        s.handle_command(SimCommand::Toast {
            message: "Hello AlexSim".into(),
        });
        assert_eq!(s.state_dto().notice, "Hello AlexSim");
    }

    #[test]
    fn all_shipped_skins_load_with_png_decoder() {
        let mut s = SimState::new();
        let ids: Vec<(String, Option<String>)> = s
            .ui
            .themes
            .iter()
            .map(|t| (t.id.clone(), t.problem.clone()))
            .collect();
        assert!(!ids.is_empty(), "expected shipped skins");
        for (id, problem) in ids {
            if id == "vice-city-day" || id == "vice-city-night" {
                assert!(problem.is_none(), "skin {id} has problem: {problem:?}");
            }
            if problem.is_none() {
                s.handle_command(SimCommand::SetTheme { id: id.clone() });
                let meta = s.skin_meta();
                assert_eq!(meta.id, id, "skin {id} failed to activate");
                assert!(meta.active);
                assert!(meta.atlas_width > 0 && meta.atlas_height > 0);
                if id == "vice-city-day" || id == "vice-city-night" {
                    assert!(
                        meta.warnings.is_empty(),
                        "skin {id} emitted warnings: {:?}",
                        meta.warnings
                    );
                }
                s.handle_command(SimCommand::InputTap {
                    control: PhysicalControl::PlayPause,
                });
            }
        }
        s.handle_command(SimCommand::SetLightMode { enabled: true });
        assert!(s.state_dto().light_mode);
        s.handle_command(SimCommand::SetLightMode { enabled: false });
        assert!(!s.state_dto().light_mode);
    }

    #[test]
    fn custom_skin_hot_reload_and_toast_burst_work() {
        let mut s = SimState::new();
        let src_skin_info = s
            .ui
            .themes
            .iter()
            .find(|t| t.problem.is_none())
            .expect("at least one shipped skin")
            .clone();
        let src_skin = src_skin_info.dir.clone();
        let orig_name = src_skin_info.name.clone();
        let tmp_dir = std::env::temp_dir().join(format!("alexsim-hotreload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        copy_dir_all(&src_skin, &tmp_dir);

        s.handle_command(SimCommand::LoadCustomSkin {
            path: tmp_dir.display().to_string(),
        });
        assert!(s.state_dto().hot_reload.watching);
        let initial_revs = s.state_dto().skin_rev;

        // Modify skin.json name on disk to verify hot-reload detection
        let manifest_path = tmp_dir.join(reborn_ui::skin::MANIFEST);
        let txt = std::fs::read_to_string(&manifest_path).unwrap();
        let renamed = format!("{orig_name} Reloaded");
        let needle = format!("\"{orig_name}\"");
        let updated = txt.replacen(&needle, &format!("\"{renamed}\""), 1);
        assert_ne!(txt, updated, "expected skin name in skin.json");
        std::fs::write(&manifest_path, updated).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(s.tick());
        let dto = s.state_dto();
        assert_eq!(dto.hot_reload.reload_count, 1);
        assert!(dto.skin_rev > initial_revs);
        assert_eq!(s.skin_meta().name, renamed);

        // Trigger overlapping toast burst & verify initial + queued notifications
        s.handle_command(SimCommand::ToastBurst {
            kind: "overlap".into(),
            custom: None,
        });
        s.tick();
        let dto = s.state_dto();
        assert!(!dto.notice.is_empty());
        assert!(dto.queued_toasts >= 1);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn gifts_demo_lifecycle_spoiler_guard_effects_and_video_work() {
        let mut s = SimState::new();
        // Spoiler-free default: all demo drops start locked and absent from player model.
        assert_eq!(s.gifts_dto().summary.total, 4);
        assert_eq!(s.gifts_dto().summary.unlocked, 0);
        assert_eq!(s.model.platform.homelab.gifts.drops.len(), 0);
        assert_eq!(s.state_dto().gifts_unlocked, 0);

        // Pre-gate date (before 2026-12-01 UTC) refuses unlocking.
        s.handle_command(SimCommand::GiftsSetClock {
            datetime: Some("2026-11-25T12:00:00".into()),
            timezone: Some("America/Los_Angeles".into()),
            time_valid: Some(true),
        });
        assert!(!s.gifts_dto().effective_time_valid);
        s.handle_command(SimCommand::GiftsEvaluate {
            auto_reveal: Some(true),
        });
        assert_eq!(s.model.platform.homelab.gifts.drops.len(), 0);

        // Valid clock before Dec 25 unlocks nothing.
        s.handle_command(SimCommand::GiftsSetClock {
            datetime: Some("2026-12-24T23:59:59".into()),
            timezone: None,
            time_valid: Some(true),
        });
        assert!(s.gifts_dto().effective_time_valid);
        s.handle_command(SimCommand::GiftsEvaluate {
            auto_reveal: Some(false),
        });
        assert_eq!(s.model.platform.homelab.gifts.drops.len(), 0);

        // Disabled NTP/RTC gate refuses unlocking even on Dec 25.
        s.handle_command(SimCommand::GiftsSetClock {
            datetime: Some("2026-12-25T00:00:00".into()),
            timezone: None,
            time_valid: Some(false),
        });
        s.handle_command(SimCommand::GiftsEvaluate {
            auto_reveal: Some(false),
        });
        assert_eq!(s.model.platform.homelab.gifts.drops.len(), 0);

        // Re-enable clock + trigger milestone unlocks ch01 (by date) and ch03 (by milestone),
        // while ch02 and ch04 stay strictly locked (zero spoilers).
        s.handle_command(SimCommand::GiftsSetClock {
            datetime: Some("2026-12-25T00:00:00".into()),
            timezone: None,
            time_valid: Some(true),
        });
        s.handle_command(SimCommand::GiftsSetMilestone {
            milestone: "first_flight".into(),
        });
        s.handle_command(SimCommand::GiftsEvaluate {
            auto_reveal: Some(true),
        });
        assert_eq!(s.model.platform.homelab.gifts.drops.len(), 2);
        assert_eq!(s.model.platform.homelab.gifts.unseen_count(), 2);
        assert_eq!(s.state_dto().screen, "DropReveal");
        assert!(s.model.platform.homelab.gifts.by_id("ch04-locked-future").is_none());

        // `Tex::Video` flag and `video_rev` are emitted in the YSM1 binary frame for reveal banner.
        let frame = s.frame_bytes();
        assert!(frame.len() >= 48);
        let flags = u32::from_le_bytes(frame[40..44].try_into().unwrap());
        let video_rev = u32::from_le_bytes(frame[44..48].try_into().unwrap());
        assert_ne!(flags & (1 << 6), 0, "expected hasVideo flag on DropReveal");
        assert!(video_rev > 1);

        // Dismiss on ch01 chains directly to ch03 and emits GiftsMarkSeen.
        s.handle_command(SimCommand::GiftsPreviewReveal {
            drop_id: "ch01-midnight-mix".into(),
            as_unseen: Some(true),
            auto_chain: Some(true),
        });
        s.handle_command(SimCommand::Wheel { delta: 2 });
        s.handle_command(SimCommand::InputTap {
            control: PhysicalControl::Select,
        });
        assert!(s
            .model
            .platform
            .homelab
            .gifts
            .by_id("ch01-midnight-mix")
            .unwrap()
            .seen);
        assert_eq!(s.state_dto().screen, "DropReveal");
        assert_eq!(s.state_dto().filter, "ch03-spring-theme");

        // On ch03 (skin-only drop), default button 0 is Apply Skin.
        s.handle_command(SimCommand::InputTap {
            control: PhysicalControl::Select,
        });
        assert_eq!(s.state_dto().active_theme, "vice-city-day");

        // Open Playlist populates simulated gift tracks and navigates to Screen::Playlist.
        s.handle_command(SimCommand::GiftsOpenPlaylist {
            drop_id: "ch01-midnight-mix".into(),
        });
        assert_eq!(s.state_dto().screen, "Playlist");
        assert!(s.model.library.tracks.iter().any(|t| t.id >= 100_000));

        // Boot splash dissolve preview wraps rendered frame with Tex::Video overlay.
        s.handle_command(SimCommand::GiftsSetBootSplash {
            path: None,
            demo: Some(true),
            progress: Some(0.25),
            clear: Some(false),
        });
        assert!(s.gifts_dto().boot_splash.active);
        let splash_flags = u32::from_le_bytes(s.frame_bytes()[40..44].try_into().unwrap());
        assert_ne!(splash_flags & (1 << 6), 0);

        // Reset restores zero unlocked drops and removes simulated tracks.
        s.handle_command(SimCommand::GiftsResetStates);
        assert_eq!(s.model.platform.homelab.gifts.drops.len(), 0);
        assert!(!s.model.library.tracks.iter().any(|t| t.id >= 100_000));
        assert!(!s.gifts_dto().boot_splash.active);
    }

    #[test]
    fn boot_splash_load_error_and_dissolve_progress_stay_in_sync() {
        let mut s = SimState::new();
        // Start with demo splash at 0% (opaque Tex::Video quad).
        s.handle_command(SimCommand::GiftsSetBootSplash {
            path: None,
            demo: Some(true),
            progress: Some(0.0),
            clear: None,
        });
        assert!(s.gifts_dto().boot_splash.active);
        let rev_after_load = s.state_dto().gifts_rev;
        let state_after_load = s.state_dto().state_rev;

        // Intermediate progress ticks animate alpha without churning gifts_rev/state_rev.
        s.handle_command(SimCommand::GiftsSetBootSplash {
            path: None,
            demo: None,
            progress: Some(0.5),
            clear: None,
        });
        assert_eq!(s.state_dto().gifts_rev, rev_after_load);
        assert_eq!(s.state_dto().state_rev, state_after_load);
        let frame_mid = s.frame_bytes();
        let qn = u32::from_le_bytes(frame_mid[20..24].try_into().unwrap()) as usize;
        let mut off = 48;
        let mut mid_video_alpha = None;
        for _ in 0..qn {
            let tex = frame_mid[off];
            let has_warp = frame_mid[off + 1];
            let col = u32::from_le_bytes(frame_mid[off + 4..off + 8].try_into().unwrap());
            if tex == 10 {
                mid_video_alpha = Some(col & 0xff);
            }
            off += 40 + if has_warp != 0 { 48 } else { 0 };
        }
        let a = mid_video_alpha.expect("expected Tex::Video quad at 50%");
        assert!(a > 0 && a < 255, "expected blended alpha at 50%, got {a}");

        // Loading a missing path immediately updates gifts_dto with error + active=false
        // and clears cached rgba so dragging progress cannot resurrect the old splash.
        s.handle_command(SimCommand::GiftsSetBootSplash {
            path: Some("/nonexistent/splash.png".into()),
            demo: None,
            progress: Some(0.0),
            clear: None,
        });
        assert!(!s.gifts_dto().boot_splash.active);
        assert!(s.gifts_dto().boot_splash.error.is_some());
        let err_flags = u32::from_le_bytes(s.frame_bytes()[40..44].try_into().unwrap());
        assert_eq!(err_flags & (1 << 6), 0);

        s.handle_command(SimCommand::GiftsSetBootSplash {
            path: None,
            demo: None,
            progress: Some(0.0),
            clear: None,
        });
        assert!(!s.gifts_dto().boot_splash.active);
    }

    #[test]
    fn gifts_workspace_validates_missing_materials_saves_and_hot_reloads() {
        let root = std::env::temp_dir().join(format!("alexsim-gifts-ws-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let drops_dir = root.join("gifts/drops");
        let vault_dir = root.join("sd/.gift_vault");
        let banners_dir = root.join("gifts/banners");
        std::fs::create_dir_all(&drops_dir).unwrap();
        std::fs::create_dir_all(&vault_dir).unwrap();
        std::fs::create_dir_all(&banners_dir).unwrap();

        let manifest = r##"{
  "schema_version": 1,
  "drop_id": "test-ws-drop",
  "revision": 1,
  "kind": "chapter",
  "title": "Workspace Test",
  "subtitle": "Validation Demo",
  "liner_note": "Testing missing files and hot reload.",
  "banner_path": "banners/missing.png",
  "accent_hex": "#47E4FF",
  "unlock_at": "2026-12-25T00:00:00",
  "playlist_name": "Workspace Test",
  "tracks": [
    {
      "hide_until_unlock": true,
      "vault_file": "missing-uuid.flac",
      "artist": "Test Artist",
      "title": "Secret Song",
      "duration": 200
    }
  ],
  "skin": { "id": "missing-skin", "name": "Missing Skin" }
}"##;
        let manifest_path = drops_dir.join("test-ws-drop.json");
        std::fs::write(&manifest_path, manifest).unwrap();

        let mut s = SimState::new();
        s.handle_command(SimCommand::GiftsLoadWorkspace {
            path: root.display().to_string(),
        });
        let dto = s.gifts_dto();
        assert_eq!(dto.mode, "workspace");
        assert_eq!(dto.drops.len(), 1);
        assert!(dto.drops[0].errors.iter().any(|e| e.contains("missing-uuid.flac")));
        assert!(dto.drops[0].errors.iter().any(|e| e.contains("missing.png")));
        assert!(dto.drops[0].errors.iter().any(|e| e.contains("missing-skin")));

        // Add the missing vault file and verify hot-reload clears that error.
        std::fs::write(vault_dir.join("missing-uuid.flac"), b"fakeflac").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(s.tick());
        let dto2 = s.gifts_dto();
        assert_eq!(dto2.reload_count, 1);
        assert!(!dto2.drops[0].errors.iter().any(|e| e.contains("missing-uuid.flac")));

        // Save manifest edit through SimCommand and verify disk write & re-parse.
        let updated = manifest.replace("Workspace Test", "Workspace Edited");
        s.handle_command(SimCommand::GiftsSaveManifest {
            drop_id: "test-ws-drop".into(),
            json: updated,
        });
        assert_eq!(s.gifts_dto().drops[0].title, "Workspace Edited");
        let on_disk = std::fs::read_to_string(&manifest_path).unwrap();
        assert!(on_disk.contains("Workspace Edited"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gifts_extra_playlists_and_milestone_unlock_offline() {
        let mut g = crate::gifts_sim::GiftsSim::new();
        let combo = r#"{
            "drop_id": "combo-drop",
            "title": "Combo Drop",
            "kind": "playlist",
            "milestone": "plays:5",
            "playlist_name": "Combo Drop",
            "tracks": [
                {"hide_until_unlock": true, "vault_file": "a.flac", "public_relpath": "Gift/P1/01.flac", "artist": "A", "title": "One", "duration": 120},
                {"hide_until_unlock": true, "vault_file": "b.flac", "public_relpath": "Gift/P2/02.flac", "artist": "B", "title": "Two", "duration": 150}
            ],
            "extra_playlists": [
                {"name": "Part One", "track_indices": [0]},
                {"name": "Part Two", "track_indices": [1]}
            ]
        }"#;
        g.create_drop("combo-drop", "playlist", "Combo Drop", "").unwrap();
        g.save_manifest("combo-drop", combo).unwrap();
        g.set_clock(Some("2026-12-23T18:00:00".into()), None, Some(false)).unwrap();
        g.set_milestone("plays:5".into());
        let (newly, _, _) = g.evaluate_unlocks();
        assert_eq!(newly, 1);
        let (playlists, tracks) = g.simulated_playlists_and_tracks(100_000);
        assert_eq!(tracks.len(), 2);
        let names: Vec<&str> = playlists.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"Combo Drop"));
        assert!(names.contains(&"Part One"));
        assert!(names.contains(&"Part Two"));
    }

    fn copy_dir_all(src: &std::path::Path, dst: &std::path::Path) {
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(src).unwrap() {
            let entry = entry.unwrap();
            let ty = entry.file_type().unwrap();
            let dest = dst.join(entry.file_name());
            if ty.is_dir() {
                copy_dir_all(&entry.path(), &dest);
            } else {
                std::fs::copy(entry.path(), &dest).unwrap();
            }
        }
    }
}
