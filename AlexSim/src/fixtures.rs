use reborn_core::playlist::{Playlist, PlaylistEntry};
use reborn_core::platform::{BatteryState, ChargingState, Fact, LowBattery, NetworkSecurity, UsbTransfer};
use reborn_core::{books, AlbumView, AppModel, MediaSource, PlaybackState, RadioStation, Source, Track};
use reborn_platform::{client, fm};
use reborn_ui::{BluetoothDeviceView, BluetoothView, FmView, LastFmView, NetworkView, RadioCategory, RadioView, Ui, WifiStatus, WifiView};
use serde_json::json;
use std::path::PathBuf;

pub fn build_music_tracks() -> Vec<Track> {
    let albums = [
        (
            "Northark",
            "Night Drive",
            2023u16,
            "Ambient",
            ["A Brighter Silence", "Fields of Tomorrow", "The Weighing Sky"],
        ),
        (
            "Northark",
            "Echoes of a Higher Place",
            2021,
            "Ambient",
            ["Halcyon Lights", "Still Water", "Morning Ferry"],
        ),
        (
            "Quiet Harbour",
            "Low Tide",
            2022,
            "Folk",
            ["Halcyon", "Harbour Lights", "Salt and Cedar"],
        ),
        (
            "Émilie & the Northern Lights",
            "A Landscape in Sound",
            2020,
            "Classical",
            [
                "Lumière à l'horizon",
                "Северный свет",
                "A very long title that extends well beyond the edge of a small physical music player",
            ],
        ),
        (
            "Verdant",
            "Halcyon Days",
            2024,
            "Folk",
            ["Green Room", "Fern", "Understory"],
        ),
        (
            "Marlowe",
            "Slow Light",
            2019,
            "Jazz",
            ["Amber", "Late Afternoon", "Dust"],
        ),
        (
            "Ines Calder",
            "Paper Moons",
            2023,
            "Jazz",
            ["Paper Moons", "Orbit", "Quiet Hours"],
        ),
        (
            "Lowlands",
            "Cold Water",
            2018,
            "",
            ["Cold Water", "Deep End", "Kelp"],
        ),
    ];

    let mut out = Vec::new();
    for (a, (artist, album, year, genre, titles)) in albums.iter().enumerate() {
        for (n, title) in titles.iter().enumerate() {
            let i = out.len();
            let on_card = a >= 6;
            let root = if on_card {
                "/media/sd/Music"
            } else {
                "/media/internal/music"
            };
            out.push(Track {
                id: i as i64 + 1,
                source_id: if on_card { "uuid:CARD" } else { "internal" }.into(),
                path: format!("{root}/{artist}/{album}/{n:02}.flac").into(),
                filename: format!("{n:02} {title}.flac"),
                size: 28_000_000 + i as u64 * 1_450_000,
                mtime: 1_735_000_000 + i as i64 * 3600,
                title: (*title).into(),
                artist: (*artist).into(),
                album: (*album).into(),
                album_artist: (*artist).into(),
                track: n as u32 + 1,
                disc: 1,
                duration_ms: 198_000 + i as u64 * 17_000,
                codec: "flac".into(),
                sample_rate: if i % 2 == 0 { 96_000 } else { 44_100 },
                channels: 2,
                bitrate: if i % 2 == 0 { 2_840_000 } else { 1_024_000 },
                artwork: true,
                online: true,
                genre: (*genre).into(),
                year: *year,
                ..Default::default()
            });
        }
    }
    out
}

fn add_audiobooks(m: &mut AppModel) {
    let base = m.library.tracks[0].clone();
    let part = |id: i64, title: &str, album: &str, author: &str, path: &str, ms: u64| {
        let mut t = Track {
            id,
            source_id: "internal".into(),
            title: title.into(),
            album: album.into(),
            artist: author.into(),
            album_artist: author.into(),
            path: path.into(),
            filename: path.rsplit('/').next().unwrap_or(title).into(),
            size: id as u64 * 1_000_000,
            duration_ms: ms,
            codec: "mp3".into(),
            sample_rate: 44_100,
            channels: 2,
            bitrate: 128_000,
            artwork: true,
            online: true,
            genre: String::new(),
            ..base.clone()
        };
        t.book = books::is_book(&t);
        t
    };

    let momo = "/media/internal/music/Hörbücher/Michael Ende/Momo";
    for n in 1..=3 {
        m.library.tracks.push(part(
            900 + n,
            &format!("Momo – Teil {n}"),
            "Momo",
            "Michael Ende",
            &format!("{momo}/0{n}.mp3"),
            2_400_000,
        ));
    }

    let dune = "/media/internal/music/Audiobooks/Dune.m4b";
    m.library.tracks.push(part(
        910,
        "Dune",
        "Dune",
        "Frank Herbert",
        dune,
        75_600_000,
    ));
    m.library.tracks.push(part(
        911,
        "The Hobbit",
        "The Hobbit",
        "J. R. R. Tolkien",
        "/media/internal/music/Audiobooks/The Hobbit.m4b",
        40_000_000,
    ));

    let titles = [
        "Opening Credits",
        "Book One: Dune",
        "Arrakis",
        "The Sietch",
        "Muad'Dib",
        "Book Two: Muad'Dib",
        "The Water of Life",
        "Book Three: The Prophet",
        "End Credits",
    ];
    let step = 75_600_000 / titles.len() as u64;
    m.library.chapters.insert(
        dune.into(),
        titles
            .iter()
            .enumerate()
            .map(|(n, t)| books::ChapterMark {
                start_ms: n as u64 * step,
                end_ms: (n as u64 + 1) * step,
                title: (*t).into(),
            })
            .collect(),
    );

    let tracks = m.library.tracks.clone();
    let all = books::books(&tracks);
    if let Some(momo_book) = all.iter().find(|b| b.title == "Momo") {
        let now = 1_792_600_000;
        m.library
            .shelf
            .record(momo_book, &tracks, 1, 1_200_000, 1.0, now - 3_600);
    }
    if let Some(hobbit) = all.iter().find(|b| b.title == "The Hobbit") {
        let now = 1_792_600_000;
        m.library.shelf.set_finished(hobbit, &tracks, true, now - 86_400);
    }
}

pub fn build_playlists() -> Vec<Playlist> {
    let entry = |l: &str| PlaylistEntry {
        location: l.into(),
        ..Default::default()
    };
    let list = |path: &str, entries: Vec<PlaylistEntry>| Playlist {
        path: path.into(),
        name: std::path::Path::new(path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        entries,
        stamp: (1, 1),
        ..Default::default()
    };
    vec![
        list(
            "/media/internal/music/Playlists/Favorites.m3u8",
            vec![
                entry("../Quiet Harbour/Low Tide/01.flac"),
                entry("../Marlowe/Slow Light/00.flac"),
            ],
        ),
        list(
            "/media/internal/music/Playlists/Road Trip.m3u8",
            vec![
                entry("../Northark/Night Drive/00.flac"),
                entry("../Verdant/Halcyon Days/01.flac"),
                entry("../Quiet Harbour/Low Tide/02.flac"),
                entry("../Marlowe/Slow Light/02.flac"),
                entry("../Northark/Echoes of a Higher Place/00.flac"),
            ],
        ),
        list(
            "/media/internal/music/Playlists/Focus.m3u8",
            vec![
                entry("../Quiet Harbour/Low Tide/00.flac"),
                entry("../Verdant/Halcyon Days/02.flac"),
            ],
        ),
        list(
            "/media/sd/Mixes/Late Night.m3u",
            vec![entry("../../media/internal/music/Northark/Night Drive/01.flac")],
        ),
    ]
}

pub fn internet_radio_stations() -> Vec<RadioStation> {
    vec![
        RadioStation {
            uuid: "a".into(),
            name: "Radio Swiss Jazz".into(),
            url: "http://stream.radioswissjazz.ch/".into(),
            country: "Switzerland".into(),
            codec: "MP3".into(),
            bitrate: 128,
            tags: "jazz,smooth jazz,swiss".into(),
            favicon: "http://a/logo.png".into(),
            homepage: "https://www.radioswissjazz.ch".into(),
            language: "german,english".into(),
            countrycode: "CH".into(),
            votes: 4210,
            clicks: 2380,
            ..Default::default()
        },
        RadioStation {
            uuid: "b".into(),
            name: "FIP".into(),
            url: "http://icecast.radiofrance.fr/fip-hifi.aac".into(),
            country: "France".into(),
            codec: "AAC".into(),
            bitrate: 192,
            tags: "eclectic,jazz,world music".into(),
            favicon: "http://b/logo.png".into(),
            homepage: "https://www.radiofrance.fr/fip".into(),
            language: "french".into(),
            countrycode: "FR".into(),
            votes: 9120,
            clicks: 5021,
            ..Default::default()
        },
        RadioStation {
            uuid: "c".into(),
            name: "SomaFM Groove Salad".into(),
            url: "https://ice2.somafm.com/groovesalad-128-mp3".into(),
            country: "USA".into(),
            codec: "MP3".into(),
            bitrate: 128,
            tags: "ambient,chillout".into(),
            favicon: String::new(),
            homepage: "https://somafm.com".into(),
            language: "english".into(),
            countrycode: "US".into(),
            votes: 15400,
            clicks: 3900,
            ..Default::default()
        },
        RadioStation {
            uuid: "d".into(),
            name: "BBC World Service".into(),
            url: "http://stream.live.vc.bbcmedia.co.uk/bbc_world_service".into(),
            country: "UK".into(),
            codec: "MP3".into(),
            bitrate: 56,
            tags: "news".into(),
            favicon: String::new(),
            homepage: "https://www.bbc.co.uk/worldservice".into(),
            language: "english".into(),
            countrycode: "GB".into(),
            votes: 7300,
            clicks: 8800,
            ..Default::default()
        },
    ]
}

pub fn fm_stations() -> Vec<RadioStation> {
    [88_300u32, 94_300, 100_600, 104_000]
        .map(fm::station)
        .to_vec()
}

pub fn radio_countries() -> Vec<RadioCategory> {
    vec![
        RadioCategory {
            id: "CH".into(),
            name: "Switzerland".into(),
            stations: 218,
        },
        RadioCategory {
            id: "FR".into(),
            name: "France".into(),
            stations: 642,
        },
        RadioCategory {
            id: "US".into(),
            name: "United States".into(),
            stations: 3420,
        },
        RadioCategory {
            id: "GB".into(),
            name: "United Kingdom".into(),
            stations: 1180,
        },
    ]
}

pub fn radio_genres() -> Vec<RadioCategory> {
    vec![
        RadioCategory {
            id: "ambient".into(),
            name: "Ambient".into(),
            stations: 410,
        },
        RadioCategory {
            id: "jazz".into(),
            name: "Jazz".into(),
            stations: 890,
        },
        RadioCategory {
            id: "electronic".into(),
            name: "Electronic".into(),
            stations: 1240,
        },
        RadioCategory {
            id: "news".into(),
            name: "News".into(),
            stations: 520,
        },
    ]
}

fn status_json() -> serde_json::Value {
    json!({
        "schema": "org.y2linux.status/v1",
        "record": { "kernel": "6.18.0-y2linux-sim", "boot_id": "alexsim-boot" },
        "cpu": {
            "online": "0-3",
            "load_average": "0.18 0.14 0.10",
            "policies": [{ "scaling_cur_freq": "598000", "affected_cpus": "0 1 2 3", "scaling_governor": "schedutil" }],
            "timer": { "clocksource": "arch_sys_counter", "highres_active": true, "no_hz_active": true }
        },
        "memory": { "meminfo": { "MemTotal": 954376, "MemAvailable": 742112 }, "processes": [{ "pss_kib": 22400 }] },
        "thermal": { "zones": [{ "type": "cpu", "temperature_millicelsius": 42800 }] },
        "power": {
            "soc_percent": 72,
            "soc_source": "fuel_gauge",
            "soc_confidence": "measured",
            "low_battery": { "state": "Normal", "voltage_uv": 3912000 },
            "supplies": [{ "name": "BAT0", "type": "Battery", "status": "Discharging" }]
        },
        "storage": {
            "volumes": [
                { "path": "/data", "state": "Ready", "space_state": "Normal", "filesystem": "ext4", "total_bytes": 6_442_450_944_u64, "available_bytes": 3_221_225_472_u64, "uuid": "sim" },
                { "path": "/media/sd", "state": "Ready", "space_state": "Normal", "filesystem": "exfat", "total_bytes": 64_000_000_000_u64, "available_bytes": 48_000_000_000_u64 },
                { "path": "/", "state": "Ready", "space_state": "Normal", "filesystem": "ext4", "total_bytes": 536_870_912, "available_bytes": 400_000_000 }
            ]
        },
        "wifi": {
            "state": "Online",
            "ip_addresses": ["192.0.2.42"],
            "default_route": [{ "gateway": "192.0.2.1", "dev": "wlan0" }],
            "dns_ready": true,
            "rssi_dbm": -51
        },
        "bluetooth": {
            "selected_peer": { "trusted": true },
            "reconnect": { "state": "Connected" }
        },
        "system": {
            "versions": {
                "release_version": "1.0.0-reborn-alexsim",
                "rootfs_version": "2025.02.18-platform-v1.10",
                "build_id": "Y2LINUX-REBORN-ALEXSIM",
                "reborn_source_commit": "alexsim",
                "build_git_commit": "alexsim"
            },
            "time": { "tls_ready": true, "source": "ntp" },
            "ssh": { "state": "Ready", "bind": "10.42.0.1:22", "sftp": true },
            "usb": {
                "file_transfer": { "schema": "org.y2linux.usb-transfer/v1", "boot_id": "alexsim-boot", "mode": "mtp", "state": "Disconnected" },
                "udcs": [{ "state": "not configured" }],
                "dma": { "transfer": "dma", "dma_errors": 0 }
            },
            "update": { "state": "Idle", "download": { "state": "Checked", "release_version": "1.0.0-reborn-alexsim" } },
            "boot_history": { "previous_boot_id": "previous", "last_stage": "application_ready" },
            "previous_boot_evidence": { "previous_orderly_shutdown": true },
            "kernel_taint": 0
        },
        "readiness": { "storage": { "state": "Ready" }, "audio": { "state": "Ready" } }
    })
}

fn caps_json() -> serde_json::Value {
    json!({
        "schema": "org.y2linux.capabilities/v1",
        "capabilities": {
            "ota": { "implemented": true, "enabled": true },
            "storage": { "implemented": true, "enabled": true },
            "audio": { "implemented": true, "enabled": true, "enabled_formats": ["S16_LE"], "enabled_rates_hz": [44100, 48000] },
            "bluetooth": { "implemented": true, "enabled": true, "optional_codecs": ["AAC", "LDAC"], "codec_auto": { "eligible_codecs": ["AAC"] } },
            "usb_host": { "implemented": true, "enabled": false, "experimental": true }
        }
    })
}

pub fn initial_model_and_ui() -> (AppModel, Ui) {
    let music = build_music_tracks();
    let mut m = AppModel {
        playback: PlaybackState::Playing,
        ..Default::default()
    };
    m.library.tracks = music.clone();
    add_audiobooks(&mut m);
    m.replace_queue(music[..6].to_vec(), 0).ok();
    m.queue_source = "Night Drive".into();
    m.position_ms = 42_000;
    m.settings.volume = 56;
    m.settings.music_directory = PathBuf::from("/media/internal/music");
    m.settings.album_view = AlbumView::CoverFlow;
    m.settings.time_zone = "America/Los_Angeles".into();
    m.settings.time_zone_auto = Some(false);
    m.sources = vec![
        Source {
            id: "internal".into(),
            kind: MediaSource::Internal,
            root: "/media/internal/music".into(),
            online: true,
            mount: "internal".into(),
            mount_id: Some(41),
        },
        Source {
            id: "uuid:CARD".into(),
            kind: MediaSource::SdCard("CARD".into()),
            root: "/media/sd".into(),
            online: true,
            mount: "sd".into(),
            mount_id: Some(52),
        },
    ];
    m.platform.snapshot = client::snapshot(&status_json(), &caps_json());
    m.platform.snapshot.usb = UsbTransfer::Disconnected;
    m.platform.battery = BatteryState {
        percent: Some(72),
        estimated: false,
        charging: ChargingState::OnBattery,
        cable: false,
        level: LowBattery::Normal,
    };
    m.platform.brightness_available = true;
    m.platform.audio_facts = vec![
        Fact::new("PCM format", "S16_LE · 96 kHz"),
        Fact::new("Output", "Simulated DAC"),
    ];

    let mut ui = Ui::default();
    ui.ui_motion = true;
    ui.wifi = WifiView {
        available: true,
        powered: true,
        status: WifiStatus::Connected("Home Wi-Fi".into()),
        networks: vec![
            NetworkView {
                ssid: "Home Wi-Fi".into(),
                bars: 3,
                security: NetworkSecurity::Password,
                saved_id: Some(7),
                visible: true,
            },
            NetworkView {
                ssid: "Studio 5GHz".into(),
                bars: 2,
                security: NetworkSecurity::Password,
                saved_id: Some(3),
                visible: true,
            },
            NetworkView {
                ssid: "Café Gäste".into(),
                bars: 2,
                security: NetworkSecurity::Open,
                saved_id: None,
                visible: true,
            },
        ],
        ..Default::default()
    };
    ui.bluetooth = BluetoothView {
        available: true,
        powered: true,
        devices: vec![
            BluetoothDeviceView {
                name: "AirPods Pro".into(),
                path: "/bt/a".into(),
                address: "AA:11:22:33:44:55".into(),
                paired: true,
                bonded: true,
                connected: true,
                audio_ready: true,
                codec: Some("AAC".into()),
                ..Default::default()
            },
            BluetoothDeviceView {
                name: "Living Room Speaker".into(),
                path: "/bt/b".into(),
                address: "BB:11:22:33:44:55".into(),
                paired: true,
                bonded: true,
                ..Default::default()
            },
            BluetoothDeviceView {
                name: "Studio Headphones".into(),
                path: "/bt/c".into(),
                address: "CC:11:22:33:44:55".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    ui.playlists.set_lists(build_playlists());
    ui.playlists.loaded = true;
    ui.radio = RadioView {
        online: true,
        favorites: vec!["a".into(), "b".into()],
        fm: FmView::Ready { stations: 4 },
        ..Default::default()
    };
    ui.radio.set_stations(internet_radio_stations());
    ui.lastfm = LastFmView {
        available: true,
        user: Some("alexsim".into()),
        waiting: 0,
        ..Default::default()
    };

    (m, ui)
}
