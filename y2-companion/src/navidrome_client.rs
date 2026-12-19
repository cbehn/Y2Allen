//! OpenSubsonic 1.16.1 HTTP client over curl with salted MD5 token auth and Range resume.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::JsonValue;
use crate::md5::md5_hex;
use crate::navidrome_config::{NavidromeConfig, Tier2Quality, TranscodeCodec};
use crate::probe::join_probe_url;

static SALT_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    ServerUnreachable(String),
    AuthFailed(String),
    AuthProxyBlocked(String),
    ApiError(String),
    Interrupted(String),
}

impl ClientError {
    pub fn failure_state(&self) -> &'static str {
        match self {
            Self::ServerUnreachable(_) => "server_unreachable",
            Self::AuthFailed(_) | Self::AuthProxyBlocked(_) => "auth_proxy_blocked",
            Self::ApiError(_) => "api_error",
            Self::Interrupted(_) => "storage_low_or_interrupted",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::ServerUnreachable(m)
            | Self::AuthFailed(m)
            | Self::AuthProxyBlocked(m)
            | Self::ApiError(m)
            | Self::Interrupted(m) => m,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_id: String,
    pub track: u32,
    pub disc_number: u32,
    pub duration: u64,
    pub size: u64,
    pub bit_rate: u64,
    pub suffix: String,
    pub play_count: u64,
    pub played: String,
    pub created: String,
    pub starred: bool,
    pub mbid: String,
    pub path: String,
    pub album_order: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePlaylist {
    pub id: String,
    pub name: String,
    pub track_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct NavidromeClient {
    primary_url: String,
    fallback_url: String,
    active_url: String,
    username: String,
    password: String,
    tailscale_connected: bool,
    curl_bin: String,
}

impl NavidromeClient {
    pub fn new(cfg: &NavidromeConfig, tailscale_connected: bool) -> Self {
        let curl_bin = std::env::var("Y2_CURL_BIN")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/usr/bin/curl".to_string());
        Self {
            primary_url: cfg.url.trim().to_string(),
            fallback_url: cfg.fallback_url.trim().to_string(),
            active_url: cfg.url.trim().to_string(),
            username: cfg.username.trim().to_string(),
            password: cfg.password.clone(),
            tailscale_connected,
            curl_bin,
        }
    }

    pub fn active_url(&self) -> &str {
        &self.active_url
    }

    fn next_salt() -> String {
        let n = SALT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("y2{:x}{n:x}", (nanos as u64) ^ 0x5a17_c0de)
    }

    fn build_rest_url(&self, base: &str, endpoint: &str, params: &[(&str, &str)]) -> String {
        let salt = Self::next_salt();
        let token_input = format!("{}{}", self.password, salt);
        let token = md5_hex(token_input.as_bytes());
        let path = join_probe_url(base, endpoint);
        let mut qs = format!(
            "u={}&t={}&s={}&v=1.16.1&c=y2allen&f=json",
            percent_encode(&self.username),
            token,
            percent_encode(&salt),
        );
        for (k, v) in params {
            qs.push('&');
            qs.push_str(&percent_encode(k));
            qs.push('=');
            qs.push_str(&percent_encode(v));
        }
        format!("{path}?{qs}")
    }

    /// Ping the server (with optional fallback URL) and lock onto the reachable base URL.
    pub fn ping(&mut self) -> Result<(), ClientError> {
        if self.primary_url.is_empty() {
            return Err(ClientError::ServerUnreachable(
                "Navidrome URL is not configured".to_string(),
            ));
        }
        match self.request_json_on(&self.primary_url, "/rest/ping.view", &[], 6) {
            Ok(_) => {
                self.active_url = self.primary_url.clone();
                Ok(())
            }
            Err(ClientError::ServerUnreachable(first_err)) if !self.fallback_url.is_empty() => {
                match self.request_json_on(&self.fallback_url, "/rest/ping.view", &[], 6) {
                    Ok(_) => {
                        self.active_url = self.fallback_url.clone();
                        Ok(())
                    }
                    Err(ClientError::ServerUnreachable(_)) => {
                        Err(ClientError::ServerUnreachable(first_err))
                    }
                    Err(other) => Err(other),
                }
            }
            Err(err) => Err(err),
        }
    }

    fn request_json(
        &self,
        endpoint: &str,
        params: &[(&str, &str)],
    ) -> Result<JsonValue, ClientError> {
        self.request_json_on(&self.active_url, endpoint, params, 20)
    }

    fn request_json_on(
        &self,
        base: &str,
        endpoint: &str,
        params: &[(&str, &str)],
        timeout_secs: u64,
    ) -> Result<JsonValue, ClientError> {
        let url = self.build_rest_url(base, endpoint, params);
        let marker = "__Y2_HTTP_STATUS__:";
        let write_out = format!("\n{marker}%{{http_code}}|%{{redirect_url}}");
        let timeout = timeout_secs.clamp(1, 120).to_string();
        let out = Command::new(&self.curl_bin)
            .args([
                "-sS",
                "--max-redirs",
                "0",
                "--max-time",
                &timeout,
                "-w",
                &write_out,
                &url,
            ])
            .output()
            .map_err(|e| ClientError::ServerUnreachable(format!("curl failed: {e}")))?;

        let raw_stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let (body, status_line) = match raw_stdout.rsplit_once(marker) {
            Some((b, s)) => (b.trim(), s.trim()),
            None => (raw_stdout.trim(), ""),
        };

        let mut parts = status_line.splitn(2, '|');
        let http_code: u16 = parts.next().unwrap_or("0").trim().parse().unwrap_or(0);
        let redirect = parts.next().unwrap_or("").trim();

        if !out.status.success() && http_code == 0 {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(ClientError::ServerUnreachable(
                self.unreachable_reason(base, &stderr),
            ));
        }

        if matches!(http_code, 301 | 302 | 303 | 307 | 308) {
            let lower = redirect.to_ascii_lowercase();
            let msg = if lower.contains("auth") || lower.contains("authentik") {
                "Blocked by SSO/Proxy redirect".to_string()
            } else {
                format!("Unexpected redirect HTTP {http_code}")
            };
            return Err(ClientError::AuthProxyBlocked(msg));
        }

        if matches!(http_code, 401 | 403) {
            return Err(ClientError::AuthFailed(format!(
                "Login failed — check Navidrome credentials (HTTP {http_code})"
            )));
        }

        if http_code == 0 {
            return Err(ClientError::ServerUnreachable(
                self.unreachable_reason(base, "no HTTP response"),
            ));
        }

        let trimmed = body.trim_start();
        if trimmed.starts_with('<') {
            return Err(ClientError::AuthProxyBlocked(
                "Blocked by SSO/Proxy redirect (HTML login response)".to_string(),
            ));
        }

        if !(200..300).contains(&http_code) {
            return Err(ClientError::ApiError(format!("HTTP {http_code}")));
        }

        let parsed = JsonValue::parse(body)
            .map_err(|e| ClientError::ApiError(format!("invalid OpenSubsonic JSON: {e}")))?;
        let resp = parsed
            .get("subsonic-response")
            .ok_or_else(|| ClientError::ApiError("missing subsonic-response".to_string()))?;

        if resp.get_str("status") != Some("ok") {
            let err_obj = resp.get("error");
            let code = err_obj.and_then(|e| e.get_u64("code")).unwrap_or(0);
            let msg = err_obj
                .and_then(|e| e.get_str("message"))
                .unwrap_or("OpenSubsonic error");
            if matches!(code, 40 | 41 | 44) {
                return Err(ClientError::AuthFailed(format!(
                    "Login failed — check Navidrome credentials ({msg})"
                )));
            }
            return Err(ClientError::ApiError(format!(
                "Subsonic error {code}: {msg}"
            )));
        }
        Ok(parsed)
    }

    fn unreachable_reason(&self, base: &str, detail: &str) -> String {
        if !self.tailscale_connected && base.contains(".homeport.fyi") {
            "Can't reach Navidrome — Tailscale is Off".to_string()
        } else if detail.is_empty() {
            "Can't reach Navidrome — check Wi-Fi or Tailscale".to_string()
        } else {
            format!("Can't reach Navidrome: {detail}")
        }
    }

    pub fn fetch_playlists(&self) -> Result<Vec<RemotePlaylist>, ClientError> {
        let list_json = self.request_json("/rest/getPlaylists.view", &[])?;
        let Some(entries) = list_json
            .get("subsonic-response")
            .and_then(|r| r.get("playlists"))
            .and_then(|p| p.get_array("playlist"))
        else {
            return Ok(Vec::new());
        };

        let metas: Vec<(String, String)> = entries
            .iter()
            .filter_map(|pl| {
                let id = pl.get_str("id")?;
                let name = pl.get_str("name").unwrap_or(id).to_string();
                Some((id.to_string(), name))
            })
            .collect();
        if metas.is_empty() {
            return Ok(Vec::new());
        }

        // Fetch playlist entries concurrently (up to 4 workers) to keep multi-playlist sync fast.
        let worker_count = metas.len().min(4);
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let results: std::sync::Mutex<Vec<(usize, Result<RemotePlaylist, ClientError>)>> =
            std::sync::Mutex::new(Vec::with_capacity(metas.len()));

        std::thread::scope(|s| {
            for _ in 0..worker_count {
                s.spawn(|| loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    let Some((id, name)) = metas.get(idx) else {
                        break;
                    };
                    let res = self
                        .request_json("/rest/getPlaylist.view", &[("id", id.as_str())])
                        .map(|detail| {
                            let track_ids = detail
                                .get("subsonic-response")
                                .and_then(|r| r.get("playlist"))
                                .and_then(|p| p.get_array("entry"))
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|t| t.get_str("id").map(ToString::to_string))
                                        .collect()
                                })
                                .unwrap_or_default();
                            RemotePlaylist {
                                id: id.clone(),
                                name: name.clone(),
                                track_ids,
                            }
                        });
                    if let Ok(mut guard) = results.lock() {
                        guard.push((idx, res));
                    }
                });
            }
        });

        let mut collected = results.into_inner().unwrap_or_default();
        collected.sort_by_key(|(idx, _)| *idx);
        let mut out = Vec::with_capacity(collected.len());
        for (_, item) in collected {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn fetch_starred2(&self) -> Result<(BTreeSet<String>, BTreeSet<String>), ClientError> {
        let json = self.request_json("/rest/getStarred2.view", &[])?;
        let starred2 = json
            .get("subsonic-response")
            .and_then(|r| r.get("starred2"));
        let songs = starred2
            .and_then(|s| s.get_array("song"))
            .map(|arr| {
                arr.iter()
                    .filter_map(|t| t.get_str("id").map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let albums = starred2
            .and_then(|s| s.get_array("album"))
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| a.get_str("id").map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        Ok((songs, albums))
    }

    pub fn fetch_catalog(&self) -> Result<Vec<RemoteTrack>, ClientError> {
        // Fetch recently added order map first to track album recency.
        let mut recent_rank: BTreeMap<String, usize> = BTreeMap::new();
        if let Ok(recent_json) = self.request_json(
            "/rest/getAlbumList2.view",
            &[("type", "newest"), ("size", "500"), ("offset", "0")],
        ) {
            if let Some(albums) = recent_json
                .get("subsonic-response")
                .and_then(|r| r.get("albumList2"))
                .and_then(|a| a.get_array("album"))
            {
                for (idx, alb) in albums.iter().enumerate() {
                    if let Some(id) = alb.get_str("id") {
                        recent_rank.insert(id.to_string(), idx);
                    }
                }
            }
        }

        if let Ok(fast_tracks) = self.fetch_catalog_via_search3(&recent_rank) {
            if !fast_tracks.is_empty() {
                return Ok(fast_tracks);
            }
        }

        let mut tracks = Vec::new();
        let mut seen_ids = BTreeSet::new();
        let mut offset = 0usize;
        let page_size = 500usize;
        loop {
            let offset_str = offset.to_string();
            let size_str = page_size.to_string();
            let list = self.request_json(
                "/rest/getAlbumList2.view",
                &[
                    ("type", "alphabeticalByName"),
                    ("size", &size_str),
                    ("offset", &offset_str),
                ],
            )?;
            let albums = list
                .get("subsonic-response")
                .and_then(|r| r.get("albumList2"))
                .and_then(|a| a.get_array("album"))
                .unwrap_or(&[]);
            if albums.is_empty() {
                break;
            }
            for alb in albums {
                let Some(alb_id) = alb.get_str("id") else {
                    continue;
                };
                let recency = *recent_rank.get(alb_id).unwrap_or(&(usize::MAX / 2));
                let alb_detail = self.request_json("/rest/getAlbum.view", &[("id", alb_id)])?;
                let songs = alb_detail
                    .get("subsonic-response")
                    .and_then(|r| r.get("album"))
                    .and_then(|a| a.get_array("song"))
                    .unwrap_or(&[]);
                for s in songs {
                    let Some(id) = s.get_str("id") else {
                        continue;
                    };
                    if !seen_ids.insert(id.to_string()) {
                        continue;
                    }
                    tracks.push(RemoteTrack {
                        id: id.to_string(),
                        title: s.get_str("title").unwrap_or("Unknown Title").to_string(),
                        artist: s
                            .get_str("artist")
                            .or_else(|| alb.get_str("artist"))
                            .unwrap_or("Unknown Artist")
                            .to_string(),
                        album: s
                            .get_str("album")
                            .or_else(|| alb.get_str("name"))
                            .unwrap_or("Unknown Album")
                            .to_string(),
                        album_id: alb_id.to_string(),
                        track: s.get_u64("track").unwrap_or(0) as u32,
                        disc_number: s.get_u64("discNumber").unwrap_or(1) as u32,
                        duration: s.get_u64("duration").unwrap_or(0),
                        size: s.get_u64("size").unwrap_or(0),
                        bit_rate: s.get_u64("bitRate").unwrap_or(0),
                        suffix: s.get_str("suffix").unwrap_or("flac").to_ascii_lowercase(),
                        play_count: s.get_u64("playCount").unwrap_or(0),
                        played: s.get_str("played").unwrap_or_default().to_string(),
                        created: s.get_str("created").unwrap_or_default().to_string(),
                        starred: s.get_str("starred").is_some(),
                        mbid: s.get_str("musicBrainzId").unwrap_or_default().to_string(),
                        path: s.get_str("path").unwrap_or_default().to_string(),
                        album_order: recency,
                    });
                }
            }
            if albums.len() < page_size {
                break;
            }
            offset += albums.len();
        }
        Ok(tracks)
    }

    /// Fast OpenSubsonic catalog fetch via paginated `search3.view` (500 songs per HTTP request).
    fn fetch_catalog_via_search3(
        &self,
        recent_rank: &BTreeMap<String, usize>,
    ) -> Result<Vec<RemoteTrack>, ClientError> {
        let mut tracks = Vec::new();
        let mut seen_ids = BTreeSet::new();
        let mut offset = 0usize;
        let page_size = 500usize;
        loop {
            let offset_str = offset.to_string();
            let size_str = page_size.to_string();
            let resp = self.request_json(
                "/rest/search3.view",
                &[
                    ("query", ""),
                    ("artistCount", "0"),
                    ("albumCount", "0"),
                    ("songCount", &size_str),
                    ("songOffset", &offset_str),
                ],
            )?;
            let songs = resp
                .get("subsonic-response")
                .and_then(|r| r.get("searchResult3"))
                .and_then(|s| s.get_array("song"))
                .unwrap_or(&[]);
            if songs.is_empty() {
                break;
            }
            for s in songs {
                let Some(id) = s.get_str("id") else {
                    continue;
                };
                if !seen_ids.insert(id.to_string()) {
                    continue;
                }
                let alb_id = s.get_str("albumId").unwrap_or_default().to_string();
                let recency = *recent_rank.get(&alb_id).unwrap_or(&(usize::MAX / 2));
                tracks.push(RemoteTrack {
                    id: id.to_string(),
                    title: s.get_str("title").unwrap_or("Unknown Title").to_string(),
                    artist: s.get_str("artist").unwrap_or("Unknown Artist").to_string(),
                    album: s.get_str("album").unwrap_or("Unknown Album").to_string(),
                    album_id: alb_id,
                    track: s.get_u64("track").unwrap_or(0) as u32,
                    disc_number: s.get_u64("discNumber").unwrap_or(1) as u32,
                    duration: s.get_u64("duration").unwrap_or(0),
                    size: s.get_u64("size").unwrap_or(0),
                    bit_rate: s.get_u64("bitRate").unwrap_or(0),
                    suffix: s.get_str("suffix").unwrap_or("flac").to_ascii_lowercase(),
                    play_count: s.get_u64("playCount").unwrap_or(0),
                    played: s.get_str("played").unwrap_or_default().to_string(),
                    created: s.get_str("created").unwrap_or_default().to_string(),
                    starred: s.get_str("starred").is_some(),
                    mbid: s.get_str("musicBrainzId").unwrap_or_default().to_string(),
                    path: s.get_str("path").unwrap_or_default().to_string(),
                    album_order: recency,
                });
            }
            if songs.len() < page_size {
                break;
            }
            offset += songs.len();
        }
        Ok(tracks)
    }

    pub fn scrobble(&self, track_id: &str, time_ms: u64) -> Result<(), ClientError> {
        let time_s = time_ms.to_string();
        self.request_json(
            "/rest/scrobble.view",
            &[("id", track_id), ("time", &time_s), ("submission", "true")],
        )?;
        Ok(())
    }

    pub fn set_star(&self, track_id: &str, starred: bool) -> Result<(), ClientError> {
        let endpoint = if starred {
            "/rest/star.view"
        } else {
            "/rest/unstar.view"
        };
        self.request_json(endpoint, &[("id", track_id)])?;
        Ok(())
    }

    /// Probe configured Tier 2 transcode codec and fall back (`Opus -> AAC 256k -> MP3 192k`) if server rejects it.
    pub fn probe_transcode(
        &self,
        song_id: &str,
        preferred: Tier2Quality,
        staging_dir: &Path,
    ) -> Result<(TranscodeCodec, Option<String>), ClientError> {
        let mut candidates = vec![TranscodeCodec::from_quality(preferred)];
        if !matches!(preferred, Tier2Quality::Aac256) {
            candidates.push(TranscodeCodec::Aac(256));
        }
        candidates.push(TranscodeCodec::Mp3(192));

        let _ = fs::create_dir_all(staging_dir);
        for (idx, codec) in candidates.iter().enumerate() {
            let probe_file = staging_dir.join(format!(".probe-{idx}.{}", codec.extension()));
            let _ = fs::remove_file(&probe_file);
            let max_br = codec.bitrate().to_string();
            let url = self.build_rest_url(
                &self.active_url,
                "/rest/stream.view",
                &[
                    ("id", song_id),
                    ("format", codec.subsonic_format()),
                    ("maxBitRate", &max_br),
                ],
            );
            let out = Command::new(&self.curl_bin)
                .args([
                    "-sS",
                    "--max-redirs",
                    "0",
                    "--max-time",
                    "15",
                    "-f",
                    "-o",
                    &probe_file.display().to_string(),
                    &url,
                ])
                .output();
            let valid = if out.is_ok_and(|o| o.status.success()) {
                verify_audio_container_header(&probe_file, *codec).is_ok()
            } else {
                false
            };
            let _ = fs::remove_file(&probe_file);
            if valid {
                let notice = if idx == 0 {
                    None
                } else {
                    Some(format!(
                        "{} transcoding unavailable on server — fell back to {}",
                        preferred.label(),
                        codec.label()
                    ))
                };
                return Ok((*codec, notice));
            }
        }
        Err(ClientError::ApiError(
            "Server failed transcode probe for Opus, AAC, and MP3".to_string(),
        ))
    }

    /// Download original lossless/source file via `/rest/download.view` with HTTP Range resume (`-C -`).
    pub fn download_lossless(
        &self,
        song_id: &str,
        staging_path: &Path,
        expected_size: u64,
    ) -> Result<u64, ClientError> {
        if let Some(parent) = staging_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| ClientError::Interrupted(format!("mkdir staging: {e}")))?;
        }
        let url = self.build_rest_url(&self.active_url, "/rest/download.view", &[("id", song_id)]);
        let code = self.run_curl_download(&url, staging_path, true)?;
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            return Err(ClientError::AuthProxyBlocked(
                "Blocked by SSO/Proxy redirect during download".to_string(),
            ));
        }
        if matches!(code, 401 | 403) {
            return Err(ClientError::AuthFailed(format!(
                "Download unauthorized (HTTP {code})"
            )));
        }
        if !(200..300).contains(&code) && code != 206 {
            return Err(ClientError::Interrupted(format!(
                "Download interrupted (HTTP {code})"
            )));
        }
        let actual = fs::metadata(staging_path)
            .map_err(|e| ClientError::Interrupted(format!("stat staging: {e}")))?
            .len();
        if actual == 0 {
            return Err(ClientError::Interrupted(
                "Downloaded file is empty".to_string(),
            ));
        }
        if expected_size > 0 && actual != expected_size {
            return Err(ClientError::Interrupted(format!(
                "Size mismatch: got {actual} bytes, expected {expected_size}"
            )));
        }
        Ok(actual)
    }

    /// Download server-transcoded stream via `/rest/stream.view` and verify container header, EOF, and Opus duration.
    pub fn download_transcoded(
        &self,
        song_id: &str,
        codec: TranscodeCodec,
        staging_path: &Path,
        expected_duration_secs: u64,
    ) -> Result<u64, ClientError> {
        if let Some(parent) = staging_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| ClientError::Interrupted(format!("mkdir staging: {e}")))?;
        }
        let _ = fs::remove_file(staging_path);
        let max_br = codec.bitrate().to_string();
        let url = self.build_rest_url(
            &self.active_url,
            "/rest/stream.view",
            &[
                ("id", song_id),
                ("format", codec.subsonic_format()),
                ("maxBitRate", &max_br),
            ],
        );
        let code = self.run_curl_download(&url, staging_path, false)?;
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            return Err(ClientError::AuthProxyBlocked(
                "Blocked by SSO/Proxy redirect during stream".to_string(),
            ));
        }
        if matches!(code, 401 | 403) {
            return Err(ClientError::AuthFailed(format!(
                "Stream unauthorized (HTTP {code})"
            )));
        }
        if !(200..300).contains(&code) {
            return Err(ClientError::ApiError(format!(
                "Transcode stream failed (HTTP {code})"
            )));
        }
        verify_audio_container_header(staging_path, codec).map_err(ClientError::ApiError)?;
        if matches!(codec, TranscodeCodec::Opus(_)) && expected_duration_secs > 0 {
            verify_ogg_opus_duration(staging_path, expected_duration_secs)
                .map_err(ClientError::Interrupted)?;
        }
        let actual = fs::metadata(staging_path)
            .map_err(|e| ClientError::Interrupted(format!("stat staging: {e}")))?
            .len();
        Ok(actual)
    }

    fn run_curl_download(
        &self,
        url: &str,
        staging_path: &Path,
        resume: bool,
    ) -> Result<u16, ClientError> {
        let mut cmd = Command::new(&self.curl_bin);
        cmd.args(["-sS", "--max-redirs", "0", "--max-time", "300"]);
        if resume && staging_path.exists() {
            cmd.args(["-C", "-"]);
        }
        let out = cmd
            .args([
                "-w",
                "%{http_code}",
                "-o",
                &staging_path.display().to_string(),
                url,
            ])
            .output()
            .map_err(|e| ClientError::Interrupted(format!("curl failed: {e}")))?;
        let code: u16 = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .unwrap_or(0);
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(ClientError::Interrupted(if stderr.is_empty() {
                format!("transfer failed (HTTP {code})")
            } else {
                stderr
            }));
        }
        Ok(code)
    }
}

pub fn verify_audio_container_header(path: &Path, codec: TranscodeCodec) -> Result<(), String> {
    let mut file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut buf = [0u8; 64];
    let n = file
        .read(&mut buf)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    let head = &buf[..n];
    if n < 8 {
        return Err("audio stream truncated (<8 bytes)".to_string());
    }
    if head.starts_with(b"<") || head.starts_with(b"{") {
        return Err("server returned markup/JSON instead of audio stream".to_string());
    }
    match codec {
        TranscodeCodec::Opus(_) => {
            if !head.starts_with(b"OggS") {
                return Err("missing OggS header on Opus stream".to_string());
            }
            if !head.windows(8).any(|w| w == b"OpusHead") {
                return Err("missing OpusHead packet in Ogg stream".to_string());
            }
        }
        TranscodeCodec::Aac(_) => {
            let is_mp4 = head.len() >= 8 && &head[4..8] == b"ftyp";
            let is_adts = head[0] == 0xff && (head[1] & 0xf0) == 0xf0;
            if !is_mp4 && !is_adts {
                return Err("missing M4A/ADTS header on AAC stream".to_string());
            }
        }
        TranscodeCodec::Mp3(_) => {
            let is_id3 = head.starts_with(b"ID3");
            let is_sync = head[0] == 0xff && (head[1] & 0xe0) == 0xe0;
            if !is_id3 && !is_sync {
                return Err("missing ID3/MPEG sync on MP3 stream".to_string());
            }
        }
    }
    Ok(())
}

/// Verify Ogg/Opus last page granule position (48 kHz) matches `expected_duration_secs` within tolerance.
pub fn verify_ogg_opus_duration(path: &Path, expected_duration_secs: u64) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut last_granule: Option<u64> = None;
    let mut saw_eos = false;
    let mut i = 0usize;
    while i + 27 <= bytes.len() {
        if &bytes[i..i + 4] == b"OggS" {
            let header_type = bytes[i + 5];
            if (header_type & 0x04) != 0 {
                saw_eos = true;
            }
            let granule = u64::from_le_bytes([
                bytes[i + 6],
                bytes[i + 7],
                bytes[i + 8],
                bytes[i + 9],
                bytes[i + 10],
                bytes[i + 11],
                bytes[i + 12],
                bytes[i + 13],
            ]);
            if granule != u64::MAX {
                last_granule = Some(granule);
            }
            let page_segs = bytes[i + 26] as usize;
            if i + 27 + page_segs > bytes.len() {
                return Err("truncated Ogg page table".to_string());
            }
            let body_len: usize = bytes[i + 27..i + 27 + page_segs]
                .iter()
                .map(|&b| b as usize)
                .sum();
            let next = i + 27 + page_segs + body_len;
            if next > bytes.len() {
                return Err("truncated Ogg page body (unexpected EOF)".to_string());
            }
            i = next;
        } else {
            i += 1;
        }
    }
    if !saw_eos {
        return Err("Ogg/Opus stream missing EOS flag (incomplete transfer)".to_string());
    }
    if let Some(granule) = last_granule {
        let actual_secs = granule / 48_000;
        let diff = actual_secs.abs_diff(expected_duration_secs);
        let tol = (expected_duration_secs / 10).max(5);
        if diff > tol {
            return Err(format!(
                "Opus duration mismatch: got {actual_secs}s, expected {expected_duration_secs}s"
            ));
        }
    }
    Ok(())
}

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn make_ogg_opus_bytes(granule: u64, eos: bool) -> Vec<u8> {
        let mut out = Vec::new();
        // Page 1: OpusHead
        out.extend_from_slice(b"OggS");
        out.push(0); // version
        out.push(0x02); // BOS
        out.extend_from_slice(&0u64.to_le_bytes()); // granule
        out.extend_from_slice(&1u32.to_le_bytes()); // serial
        out.extend_from_slice(&0u32.to_le_bytes()); // seq
        out.extend_from_slice(&0u32.to_le_bytes()); // crc
        out.push(1); // 1 segment
        out.push(19); // seg len
        out.extend_from_slice(b"OpusHead");
        out.extend_from_slice(&[1, 2, 0, 0, 0x80, 0xbb, 0, 0, 0, 0, 0]);
        // Page 2: audio + EOS
        out.extend_from_slice(b"OggS");
        out.push(0);
        out.push(if eos { 0x04 } else { 0x00 });
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.push(1);
        out.push(4);
        out.extend_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd]);
        out
    }

    #[test]
    fn ogg_opus_validation_checks_header_eos_and_duration() {
        let tmp = std::env::temp_dir().join(format!("y2allen-ogg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let good = tmp.join("good.opus");
        fs::write(&good, make_ogg_opus_bytes(120 * 48_000, true)).unwrap();
        verify_audio_container_header(&good, TranscodeCodec::Opus(192)).unwrap();
        verify_ogg_opus_duration(&good, 121).unwrap();

        let truncated = tmp.join("truncated.opus");
        fs::write(&truncated, make_ogg_opus_bytes(30 * 48_000, false)).unwrap();
        assert!(verify_ogg_opus_duration(&truncated, 120).is_err());

        let short_dur = tmp.join("short.opus");
        fs::write(&short_dur, make_ogg_opus_bytes(30 * 48_000, true)).unwrap();
        assert!(verify_ogg_opus_duration(&short_dur, 120).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn client_handles_auth_proxy_fallback_and_range_resume_with_fake_curl() {
        let tmp = std::env::temp_dir().join(format!("y2allen-client-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let fake_curl = tmp.join("fake-curl.sh");
        let log_file = tmp.join("curl.log");
        let script = format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             echo \"$*\" >> \"{}\"\n\
             out_file=\"\"\n\
             resume=\"0\"\n\
             url=\"\"\n\
             while [[ $# -gt 0 ]]; do\n\
               case \"$1\" in\n\
                 -o) out_file=\"$2\"; shift 2 ;;\n\
                 -C) resume=\"1\"; shift 2 ;;\n\
                 -w|--max-redirs|--max-time) shift 2 ;;\n\
                 -sS|-f) shift ;;\n\
                 *) url=\"$1\"; shift ;;\n\
               esac\n\
             done\n\
             if [[ \"$url\" == *\"p=\"* ]]; then exit 99; fi\n\
             if [[ \"$url\" == *\"ping.view\"* ]]; then\n\
               if [[ \"$url\" == *\"badpass\"* ]]; then\n\
                 printf '{{\"subsonic-response\":{{\"status\":\"failed\",\"error\":{{\"code\":40,\"message\":\"Wrong username or password\"}}}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
               elif [[ \"$url\" == *\"proxy.example\"* ]]; then\n\
                 printf '\\n__Y2_HTTP_STATUS__:302|https://auth.homeport.fyi/if/flow/'\n\
               else\n\
                 printf '{{\"subsonic-response\":{{\"status\":\"ok\",\"version\":\"1.16.1\"}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
               fi\n\
             elif [[ \"$url\" == *\"download.view\"* ]]; then\n\
               if [[ \"$resume\" == \"1\" ]] && [[ -f \"$out_file\" ]]; then\n\
                 printf '567890' >> \"$out_file\"\n\
               else\n\
                 printf '1234567890' > \"$out_file\"\n\
               fi\n\
               printf '206'\n\
             fi\n",
            log_file.display()
        );
        fs::write(&fake_curl, script).unwrap();
        fs::set_permissions(&fake_curl, fs::Permissions::from_mode(0o755)).unwrap();

        let mut cfg = NavidromeConfig {
            url: "https://navidrome.homeport.fyi".into(),
            username: "allen".into(),
            password: "good".into(),
            ..Default::default()
        };
        let mut client = NavidromeClient::new(&cfg, true);
        client.curl_bin = fake_curl.display().to_string();
        client.ping().expect("ping ok");

        // Partial file resumes with -C -
        let stage = tmp.join("track.flac");
        fs::write(&stage, b"1234").unwrap();
        let bytes = client
            .download_lossless("tr1", &stage, 10)
            .expect("resume ok");
        assert_eq!(bytes, 10);
        assert_eq!(fs::read(&stage).unwrap(), b"1234567890");
        assert!(fs::read_to_string(&log_file).unwrap().contains("-C -"));

        // Proxy 302 classified as AuthProxyBlocked
        cfg.url = "https://proxy.example".into();
        let mut proxy_client = NavidromeClient::new(&cfg, true);
        proxy_client.curl_bin = fake_curl.display().to_string();
        assert!(matches!(
            proxy_client.ping(),
            Err(ClientError::AuthProxyBlocked(_))
        ));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn search3_fast_catalog_avoids_per_album_queries() {
        let tmp = std::env::temp_dir().join(format!("y2allen-search3-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let fake_curl = tmp.join("fake-curl.sh");
        let log_file = tmp.join("curl.log");
        let script = format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             echo \"$*\" >> \"{}\"\n\
             url=\"\"\n\
             while [[ $# -gt 0 ]]; do\n\
               case \"$1\" in\n\
                 -o|-C|-w|--max-redirs|--max-time) shift 2 ;;\n\
                 -sS|-f) shift ;;\n\
                 *) url=\"$1\"; shift ;;\n\
               esac\n\
             done\n\
             if [[ \"$url\" == *\"getAlbumList2.view\"* ]]; then\n\
               printf '{{\"subsonic-response\":{{\"status\":\"ok\",\"albumList2\":{{\"album\":[{{\"id\":\"alb2\"}},{{\"id\":\"alb1\"}}]}}}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
             elif [[ \"$url\" == *\"search3.view\"* ]]; then\n\
               printf '{{\"subsonic-response\":{{\"status\":\"ok\",\"searchResult3\":{{\"song\":[{{\"id\":\"s1\",\"title\":\"One\",\"artist\":\"A\",\"album\":\"B\",\"albumId\":\"alb2\",\"duration\":200,\"size\":1000,\"suffix\":\"flac\"}},{{\"id\":\"s2\",\"title\":\"Two\",\"artist\":\"A\",\"album\":\"C\",\"albumId\":\"alb1\",\"duration\":180,\"size\":900,\"suffix\":\"mp3\"}}]}}}}}}\\n__Y2_HTTP_STATUS__:200|'\n\
             elif [[ \"$url\" == *\"getAlbum.view\"* ]]; then\n\
               exit 99\n\
             fi\n",
            log_file.display()
        );
        fs::write(&fake_curl, script).unwrap();
        fs::set_permissions(&fake_curl, fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = NavidromeConfig {
            url: "https://navidrome.homeport.fyi".into(),
            username: "allen".into(),
            password: "good".into(),
            ..Default::default()
        };
        let mut client = NavidromeClient::new(&cfg, true);
        client.curl_bin = fake_curl.display().to_string();

        let tracks = client.fetch_catalog().expect("search3 catalog ok");
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].album_order, 0);
        assert_eq!(tracks[1].album_order, 1);
        let log = fs::read_to_string(&log_file).unwrap();
        assert!(log.contains("search3.view"));
        assert!(!log.contains("getAlbum.view"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
