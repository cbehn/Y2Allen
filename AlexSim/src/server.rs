use crate::covers::CoverCache;
use crate::sim::{PublishedSnapshot, SimCommand, SimState, StateDto};
use crate::skin_assets;
use reborn_graphics::{glyph_page, FONT_PAGE_WIDTH, GLYPH_PAGE};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_HTTP_BODY: usize = 2 * 1024 * 1024;

pub struct SimOp {
    pub cmd: SimCommand,
    pub reply: Option<SyncSender<StateDto>>,
}

#[derive(Clone)]
pub struct ServerContext {
    pub cmd_tx: Sender<SimOp>,
    pub snapshot: Arc<Mutex<PublishedSnapshot>>,
    pub covers: Arc<Mutex<CoverCache>>,
    pub hub: Arc<WsHub>,
}

#[derive(Clone)]
pub enum WsMsg {
    Frame(Arc<Vec<u8>>),
    Pong(Vec<u8>),
    Close,
}

#[derive(Default)]
pub struct WsHub {
    clients: Mutex<Vec<SyncSender<WsMsg>>>,
}

impl WsHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self, tx: SyncSender<WsMsg>) {
        let mut clients = self.clients.lock().unwrap();
        clients.push(tx);
    }

    pub fn broadcast(&self, frame_bytes: &[u8]) {
        let framed = Arc::new(build_ws_frame(0x02, frame_bytes));
        let mut clients = self.clients.lock().unwrap();
        clients.retain(|tx| match tx.try_send(WsMsg::Frame(Arc::clone(&framed))) {
            Ok(()) | Err(TrySendError::Full(_)) => true,
            Err(TrySendError::Disconnected(_)) => false,
        });
    }
}

pub fn run_http_server(listener: TcpListener, ctx: ServerContext, web_dir: PathBuf) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            continue;
        };
        let ctx = ctx.clone();
        let web_dir = web_dir.clone();
        thread::spawn(move || {
            let _ = handle_connection(stream, ctx, &web_dir);
        });
    }
}

struct HttpRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &TcpStream) -> Result<Option<HttpRequest>, std::io::Error> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    let n = reader.read_line(&mut request_line)?;
    if n == 0 {
        return Ok(None);
    }
    let line = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_uppercase();
    let target = parts.next().unwrap_or("/").to_owned();

    let mut headers = HashMap::new();
    let mut content_length: usize = 0;
    loop {
        let mut hline = String::new();
        let hn = reader.read_line(&mut hline)?;
        if hn == 0 {
            break;
        }
        let trimmed = hline.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_length = val.parse::<usize>().unwrap_or(0);
            }
            headers.insert(key, val);
        }
    }

    let len = content_length.min(MAX_HTTP_BODY);
    let mut body = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut body)?;
    }

    Ok(Some(HttpRequest {
        method,
        target,
        headers,
        body,
    }))
}

fn handle_connection(
    mut stream: TcpStream,
    ctx: ServerContext,
    web_dir: &Path,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let _ = stream.set_nodelay(true);

    let Some(req) = read_request(&stream)? else {
        return Ok(());
    };

    let (path, query) = req
        .target
        .split_once('?')
        .map_or((req.target.as_str(), ""), |(p, q)| (p, q));

    if path == "/ws"
        && req
            .headers
            .get("upgrade")
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
    {
        return handle_websocket(stream, &req, ctx);
    }

    match (req.method.as_str(), path) {
        ("GET", "/" | "/index.html") => serve_web_file(
            &mut stream,
            &web_dir.join("index.html"),
            "text/html; charset=utf-8",
        ),
        ("GET", "/style.css") => serve_web_file(
            &mut stream,
            &web_dir.join("style.css"),
            "text/css; charset=utf-8",
        ),
        ("GET", "/app.js") => serve_web_file(
            &mut stream,
            &web_dir.join("app.js"),
            "application/javascript; charset=utf-8",
        ),
        ("GET", "/assets" | "/assets.html") => serve_web_file(
            &mut stream,
            &web_dir.join("assets.html"),
            "text/html; charset=utf-8",
        ),
        ("GET", "/assets.css") => serve_web_file(
            &mut stream,
            &web_dir.join("assets.css"),
            "text/css; charset=utf-8",
        ),
        ("GET", "/assets.js") => serve_web_file(
            &mut stream,
            &web_dir.join("assets.js"),
            "application/javascript; charset=utf-8",
        ),
        ("GET", "/api/health") => {
            let seq = ctx.snapshot.lock().unwrap().frame_seq;
            let json = format!(r#"{{"ok":true,"frame_seq":{seq}}}"#);
            send_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                "no-store",
                &[],
                json.as_bytes(),
            )
        }
        ("GET", "/api/state") => {
            let dto = ctx.snapshot.lock().unwrap().state_dto.clone();
            let json = serde_json::to_vec(&dto).unwrap_or_else(|_| b"{}".to_vec());
            send_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                "no-store",
                &[],
                &json,
            )
        }
        ("GET", "/api/frame") => {
            let bytes = ctx.snapshot.lock().unwrap().frame_bin.clone();
            send_response(
                &mut stream,
                "200 OK",
                "application/octet-stream",
                "no-store",
                &[],
                &bytes,
            )
        }
        ("POST", "/api/command") => match serde_json::from_slice::<SimCommand>(&req.body) {
            Ok(cmd) => {
                let (reply_tx, reply_rx) = mpsc::sync_channel(1);
                if ctx
                    .cmd_tx
                    .send(SimOp {
                        cmd,
                        reply: Some(reply_tx),
                    })
                    .is_err()
                {
                    return send_response(
                        &mut stream,
                        "503 Service Unavailable",
                        "application/json; charset=utf-8",
                        "no-store",
                        &[],
                        br#"{"error":"simulator shut down"}"#,
                    );
                }
                match reply_rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(dto) => {
                        let json = serde_json::to_vec(&dto).unwrap_or_else(|_| b"{}".to_vec());
                        send_response(
                            &mut stream,
                            "200 OK",
                            "application/json; charset=utf-8",
                            "no-store",
                            &[],
                            &json,
                        )
                    }
                    Err(_) => send_response(
                        &mut stream,
                        "504 Gateway Timeout",
                        "application/json; charset=utf-8",
                        "no-store",
                        &[],
                        br#"{"error":"command timed out"}"#,
                    ),
                }
            }
            Err(err) => {
                let json = serde_json::json!({ "error": err.to_string() }).to_string();
                send_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json; charset=utf-8",
                    "no-store",
                    &[],
                    json.as_bytes(),
                )
            }
        },
        ("GET", "/api/font/0.a8" | "/api/font/1.a8" | "/api/font/2.a8") => {
            let idx = match path {
                "/api/font/0.a8" => 0,
                "/api/font/1.a8" => 1,
                _ => 2,
            };
            let atlases = reborn_ui::atlases();
            let bytes = atlases.font_pages[idx];
            let width = FONT_PAGE_WIDTH;
            let height = bytes.len() / width.max(1);
            let w_str = width.to_string();
            let h_str = height.to_string();
            send_response(
                &mut stream,
                "200 OK",
                "application/octet-stream",
                "public, max-age=86400",
                &[("X-Width", &w_str), ("X-Height", &h_str)],
                bytes,
            )
        }
        ("GET", "/api/masks.a8") => {
            let atlases = reborn_ui::atlases();
            let w_str = atlases.mask_size.0.to_string();
            let h_str = atlases.mask_size.1.to_string();
            send_response(
                &mut stream,
                "200 OK",
                "application/octet-stream",
                "public, max-age=86400",
                &[("X-Width", &w_str), ("X-Height", &h_str)],
                atlases.masks,
            )
        }
        ("GET", "/api/glyphs.a8") => {
            let page = glyph_page();
            let allocated = page.allocated() && !page.pixels().is_empty();
            let writes_str = page.writes().to_string();
            let (dim_str, bytes) = if allocated {
                (GLYPH_PAGE.to_string(), page.pixels().to_vec())
            } else {
                ("0".to_owned(), Vec::new())
            };
            drop(page);
            send_response(
                &mut stream,
                "200 OK",
                "application/octet-stream",
                "no-store",
                &[
                    ("X-Width", &dim_str),
                    ("X-Height", &dim_str),
                    ("X-Writes", &writes_str),
                ],
                &bytes,
            )
        }
        ("GET", "/api/skin/meta") => {
            let meta = ctx.snapshot.lock().unwrap().skin_meta.clone();
            let json = serde_json::to_vec(&meta).unwrap_or_else(|_| b"{}".to_vec());
            send_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                "no-store",
                &[],
                &json,
            )
        }
        ("GET", "/api/skin/atlas.rgba") => {
            let atlas = ctx.snapshot.lock().unwrap().skin_atlas.clone();
            match atlas {
                Some((w, h, rgba)) => {
                    let w_str = w.to_string();
                    let h_str = h.to_string();
                    send_response(
                        &mut stream,
                        "200 OK",
                        "application/octet-stream",
                        "no-store",
                        &[("X-Width", &w_str), ("X-Height", &h_str)],
                        &rgba,
                    )
                }
                None => send_response(
                    &mut stream,
                    "200 OK",
                    "application/octet-stream",
                    "no-store",
                    &[("X-Width", "0"), ("X-Height", "0")],
                    &[],
                ),
            }
        }
        ("GET", "/api/skins/assets") => {
            let params = parse_query(query);
            let requested_param = params.get("id").map(|s| s.as_str());
            let (skins, active_theme, light_mode, skin_meta) = {
                let snap = ctx.snapshot.lock().unwrap();
                (
                    snap.state_dto.skins.clone(),
                    snap.state_dto.active_theme.clone(),
                    snap.state_dto.light_mode,
                    snap.skin_meta.clone(),
                )
            };
            let req_id = match requested_param {
                Some(id) => id,
                None if light_mode => "reborn-light",
                None if !active_theme.is_empty() => active_theme.as_str(),
                None => "reborn-dark",
            };
            let dto = if req_id.is_empty() || req_id == "reborn-dark" {
                let is_active = !light_mode && active_theme.is_empty();
                skin_assets::inspect_builtin_skin("reborn-dark", is_active)
            } else if req_id == "reborn-light" {
                skin_assets::inspect_builtin_skin("reborn-light", light_mode)
            } else {
                let Some(entry) = skins.iter().find(|s| s.id == req_id) else {
                    let json = serde_json::json!({ "error": format!("Skin '{req_id}' not found") })
                        .to_string();
                    return send_response(
                        &mut stream,
                        "404 Not Found",
                        "application/json; charset=utf-8",
                        "no-store",
                        &[],
                        json.as_bytes(),
                    );
                };
                let is_active = !light_mode && active_theme == entry.id;
                let (warnings, atlas) = if skin_meta.active && skin_meta.id == entry.id {
                    (
                        skin_meta.warnings,
                        Some((skin_meta.atlas_width, skin_meta.atlas_height)),
                    )
                } else {
                    (Vec::new(), None)
                };
                skin_assets::inspect_skin(entry, is_active, warnings, atlas)
            };
            let json = serde_json::to_vec(&dto).unwrap_or_else(|_| b"{}".to_vec());
            send_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                "no-store",
                &[],
                &json,
            )
        }
        ("GET", "/api/skins/file") => {
            let params = parse_query(query);
            let skin_id = params.get("id").map(String::as_str).unwrap_or("");
            let rel_path = params.get("path").map(String::as_str).unwrap_or("");
            let dir_opt = {
                let snap = ctx.snapshot.lock().unwrap();
                snap.state_dto
                    .skins
                    .iter()
                    .find(|s| s.id == skin_id)
                    .map(|s| s.dir.clone())
            };
            let Some(dir) = dir_opt else {
                return send_response(
                    &mut stream,
                    "404 Not Found",
                    "text/plain; charset=utf-8",
                    "no-store",
                    &[],
                    b"Skin not found",
                );
            };
            match skin_assets::resolve_skin_file(Path::new(&dir), rel_path) {
                Ok((file_path, content_type)) => match fs::read(&file_path) {
                    Ok(bytes) => send_response(
                        &mut stream,
                        "200 OK",
                        content_type,
                        "no-store",
                        &[],
                        &bytes,
                    ),
                    Err(_) => send_response(
                        &mut stream,
                        "404 Not Found",
                        "text/plain; charset=utf-8",
                        "no-store",
                        &[],
                        b"File not found",
                    ),
                },
                Err(msg) => {
                    let status = if msg.contains("not found") {
                        "404 Not Found"
                    } else {
                        "400 Bad Request"
                    };
                    send_response(
                        &mut stream,
                        status,
                        "text/plain; charset=utf-8",
                        "no-store",
                        &[],
                        msg.as_bytes(),
                    )
                }
            }
        }
        ("GET", "/api/video.rgba") => {
            let (rev, video) = {
                let snap = ctx.snapshot.lock().unwrap();
                (snap.video_rev, Arc::clone(&snap.video_rgba))
            };
            let rev_str = rev.to_string();
            match video.as_ref() {
                Some((w, h, rgba)) => {
                    let w_str = w.to_string();
                    let h_str = h.to_string();
                    send_response(
                        &mut stream,
                        "200 OK",
                        "application/octet-stream",
                        "no-store",
                        &[
                            ("X-Width", &w_str),
                            ("X-Height", &h_str),
                            ("X-Rev", &rev_str),
                        ],
                        rgba,
                    )
                }
                None => send_response(
                    &mut stream,
                    "200 OK",
                    "application/octet-stream",
                    "no-store",
                    &[("X-Width", "0"), ("X-Height", "0"), ("X-Rev", &rev_str)],
                    &[],
                ),
            }
        }
        ("GET", "/api/gifts") => {
            let dto = Arc::clone(&ctx.snapshot.lock().unwrap().gifts_dto);
            let json = serde_json::to_vec(dto.as_ref()).unwrap_or_else(|_| b"{}".to_vec());
            send_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                "no-store",
                &[],
                &json,
            )
        }
        ("GET", "/api/gifts/banner") => {
            let params = parse_query(query);
            let drop_id = params.get("drop_id").map(String::as_str).unwrap_or("");
            let (file_path, synthetic) = {
                let snap = ctx.snapshot.lock().unwrap();
                let fp = snap
                    .gifts_dto
                    .drops
                    .iter()
                    .find(|d| d.drop_id == drop_id)
                    .filter(|d| d.banner.source == "file" && d.banner.exists)
                    .map(|d| d.banner.resolved_path.clone());
                let syn = snap.gifts_banner_pngs.get(drop_id).cloned();
                (fp, syn)
            };
            if let Some(path) = file_path {
                if let Ok(bytes) = fs::read(path) {
                    return send_response(
                        &mut stream,
                        "200 OK",
                        "image/png",
                        "no-store",
                        &[],
                        &bytes,
                    );
                }
            }
            if let Some(bytes) = synthetic {
                return send_response(
                    &mut stream,
                    "200 OK",
                    "image/png",
                    "no-store",
                    &[],
                    &bytes,
                );
            }
            send_response(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                "no-store",
                &[],
                b"No banner for drop",
            )
        }
        ("GET", "/api/cover") => {
            let params = parse_query(query);
            let key = params
                .get("key")
                .and_then(|s| SimState::parse_key(s))
                .unwrap_or(0);
            let size = params
                .get("size")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(180)
                .clamp(16, 256);
            let rounded = params
                .get("rounded")
                .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            let pixels = {
                let mut guard = ctx.covers.lock().unwrap();
                guard.get(key, size, rounded)
            };
            let s_str = size.to_string();
            send_response(
                &mut stream,
                "200 OK",
                "application/octet-stream",
                "public, max-age=3600",
                &[("X-Width", &s_str), ("X-Height", &s_str)],
                &pixels,
            )
        }
        _ => send_response(
            &mut stream,
            "404 Not Found",
            "text/plain; charset=utf-8",
            "no-store",
            &[],
            b"Not Found",
        ),
    }
}

fn serve_web_file(stream: &mut TcpStream, path: &Path, content_type: &str) -> std::io::Result<()> {
    match fs::read(path) {
        Ok(bytes) => send_response(stream, "200 OK", content_type, "no-store", &[], &bytes),
        Err(_) => send_response(
            stream,
            "404 Not Found",
            "text/plain; charset=utf-8",
            "no-store",
            &[],
            format!("Missing asset: {}", path.display()).as_bytes(),
        ),
    }
}

fn send_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    cache_control: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: {cache_control}\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: X-Width, X-Height, X-Writes, X-Rev\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in q.split('&').filter(|s| !s.is_empty()) {
        if let Some((k, v)) = pair.split_once('=') {
            out.insert(url_decode(k), url_decode(v));
        } else {
            out.insert(url_decode(pair), String::new());
        }
    }
    out
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn handle_websocket(
    mut stream: TcpStream,
    req: &HttpRequest,
    ctx: ServerContext,
) -> std::io::Result<()> {
    let Some(ws_key) = req.headers.get("sec-websocket-key") else {
        return send_response(
            &mut stream,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            "no-store",
            &[],
            b"Missing Sec-WebSocket-Key",
        );
    };

    let accept = websocket_accept(ws_key);
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(handshake.as_bytes())?;
    stream.flush()?;

    stream.set_read_timeout(None)?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;

    let (tx, rx) = mpsc::sync_channel::<WsMsg>(8);
    let initial_frame = ctx.snapshot.lock().unwrap().frame_bin.clone();
    let _ = tx.try_send(WsMsg::Frame(Arc::new(build_ws_frame(0x02, &initial_frame))));
    ctx.hub.subscribe(tx.clone());

    let mut write_stream = stream.try_clone()?;
    thread::spawn(move || {
        while let Ok(msg) = rx.recv() {
            match msg {
                WsMsg::Frame(packet) => {
                    if write_stream.write_all(&packet).is_err() || write_stream.flush().is_err() {
                        break;
                    }
                }
                WsMsg::Pong(payload) => {
                    let pkt = build_ws_frame(0x0A, &payload);
                    if write_stream.write_all(&pkt).is_err() || write_stream.flush().is_err() {
                        break;
                    }
                }
                WsMsg::Close => {
                    let pkt = build_ws_frame(0x08, &[]);
                    let _ = write_stream.write_all(&pkt);
                    let _ = write_stream.flush();
                    break;
                }
            }
        }
        let _ = write_stream.shutdown(Shutdown::Both);
    });

    let mut frag_buf = Vec::new();
    let mut frag_opcode = 0u8;
    loop {
        let Some((fin, opcode, payload)) = read_ws_frame(&mut stream)? else {
            break;
        };
        match opcode {
            0x08 => {
                let _ = tx.try_send(WsMsg::Close);
                break;
            }
            0x09 => {
                let _ = tx.try_send(WsMsg::Pong(payload));
            }
            0x0A => {}
            0x00 | 0x01 | 0x02 => {
                let actual_opcode = if opcode == 0x00 {
                    frag_opcode
                } else {
                    frag_buf.clear();
                    frag_opcode = opcode;
                    opcode
                };
                if frag_buf.len() + payload.len() <= MAX_HTTP_BODY {
                    frag_buf.extend_from_slice(&payload);
                }
                if fin {
                    if actual_opcode == 0x01 {
                        if let Ok(cmd) = serde_json::from_slice::<SimCommand>(&frag_buf) {
                            let _ = ctx.cmd_tx.send(SimOp { cmd, reply: None });
                        }
                    }
                    frag_buf.clear();
                }
            }
            _ => {}
        }
    }

    Ok(())
}

fn read_ws_frame(stream: &mut TcpStream) -> std::io::Result<Option<(bool, u8, Vec<u8>)>> {
    let mut hdr = [0u8; 2];
    match stream.read_exact(&mut hdr) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let fin = (hdr[0] & 0x80) != 0;
    let opcode = hdr[0] & 0x0F;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = u64::from(hdr[1] & 0x7F);
    if len == 126 {
        let mut ext = [0u8; 2];
        stream.read_exact(&mut ext)?;
        len = u64::from(u16::from_be_bytes(ext));
    } else if len == 127 {
        let mut ext = [0u8; 8];
        stream.read_exact(&mut ext)?;
        len = u64::from_be_bytes(ext);
    }
    if len > MAX_HTTP_BODY as u64 {
        return Ok(None);
    }
    let mask = if masked {
        let mut m = [0u8; 4];
        stream.read_exact(&mut m)?;
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; len as usize];
    if len > 0 {
        stream.read_exact(&mut payload)?;
    }
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i & 3];
        }
    }
    Ok(Some((fin, opcode, payload)))
}

fn build_ws_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let mut out = Vec::with_capacity(10 + len);
    out.push(0x80 | (opcode & 0x0F));
    if len < 126 {
        out.push(len as u8);
    } else if len <= u16::MAX as usize {
        out.push(126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(payload);
    out
}

pub fn websocket_accept(key: &str) -> String {
    let mut input = key.trim().as_bytes().to_vec();
    input.extend_from_slice(WS_GUID.as_bytes());
    let digest = sha1(&input);
    base64_encode(&digest)
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            let j = i * 4;
            w[i] = u32::from_be_bytes([chunk[j], chunk[j + 1], chunk[j + 2], chunk[j + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in [h0, h1, h2, h3, h4].into_iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        let v = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(TABLE[((v >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((v >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((v >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(v & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{parse_query, url_decode, websocket_accept};

    #[test]
    fn rfc6455_accept_vector() {
        assert_eq!(
            websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn decodes_percent_encoded_query_params() {
        assert_eq!(url_decode("images%2Fhighlight.png"), "images/highlight.png");
        assert_eq!(url_decode("My+Skin%20v1"), "My Skin v1");
        let q = parse_query("id=vice%2Dcity%2Dnight&path=images%2Fsky.png");
        assert_eq!(q.get("id").map(String::as_str), Some("vice-city-night"));
        assert_eq!(q.get("path").map(String::as_str), Some("images/sky.png"));
    }
}
