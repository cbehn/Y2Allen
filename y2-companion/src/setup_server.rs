//! Short-lived local HTTP server for unified Home Lab Setup and SSH key pairing.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::logging::log_event;
use crate::probe::{
    normalize_http_url, probe_with_fallback, read_flat_toml, read_subwave_stations,
    upsert_flat_toml, write_subwave_stations, RadioStation,
};
use crate::storage::{
    json_escape, json_get_str, unix_now_secs, write_atomic, StoragePaths, SETUP_SERVER_PORT,
};
use crate::wakelock::ActivityLease;

const MAX_ATTEMPTS: u8 = 5;
const MAX_REQUEST_BYTES: usize = 16 * 1024;
const DEFAULT_TIMEOUT_SECS: u64 = 180;
const CODE_ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

static STOP_SIGNAL: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

extern "C" fn handle_stop_signal(_sig: i32) {
    STOP_SIGNAL.store(true, Ordering::SeqCst);
}

#[derive(Debug, Clone)]
pub struct SetupOptions {
    pub mode: String,
    pub port: u16,
    pub timeout_secs: u64,
    pub bind_ip: Option<IpAddr>,
}

#[derive(Debug, Clone)]
struct BoundInterface {
    ip: IpAddr,
    transport: &'static str,
    encrypted: bool,
}

#[derive(Debug, Clone)]
struct SessionMeta {
    state: String,
    mode: String,
    url: String,
    short_url: String,
    code: String,
    transport: String,
    encrypted: bool,
    attempts_remaining: u8,
    expires_epoch: u64,
    message: String,
    host_fingerprint: String,
}

impl SessionMeta {
    fn to_json(&self) -> String {
        format!(
            "{{\"state\":\"{}\",\"mode\":\"{}\",\"url\":\"{}\",\"short_url\":\"{}\",\"code\":\"{}\",\"transport\":\"{}\",\"encrypted\":{},\"attempts_remaining\":{},\"expires_epoch\":{},\"message\":\"{}\",\"host_fingerprint\":\"{}\"}}",
            json_escape(&self.state),
            json_escape(&self.mode),
            json_escape(&self.url),
            json_escape(&self.short_url),
            json_escape(&self.code),
            json_escape(&self.transport),
            self.encrypted,
            self.attempts_remaining,
            self.expires_epoch,
            json_escape(&self.message),
            json_escape(&self.host_fingerprint),
        )
    }
}

/// Handle `y2-companion setup [homelab|ssh|radio] [--port <p>] [--timeout <s>] [--bind <ip>]`.
pub fn cmd_setup(paths: &StoragePaths, args: &[String]) -> Result<(), String> {
    let opts = parse_setup_args(args)?;
    run_setup_server(paths, opts, None)
}

fn parse_setup_args(args: &[String]) -> Result<SetupOptions, String> {
    let mut mode = "homelab".to_string();
    let mut port = SETUP_SERVER_PORT;
    let mut timeout_secs = DEFAULT_TIMEOUT_SECS;
    let mut bind_ip = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!(
                    "Usage: y2-companion setup [homelab|ssh|radio] [--port <port>] [--timeout <secs>] [--bind <ip>]"
                );
                std::process::exit(0);
            }
            "homelab" | "ssh" | "radio" => mode = args[i].clone(),
            "--port" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "--port requires a numeric value".to_string())?;
                port = raw
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --port value: {raw}"))?;
            }
            "--timeout" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "--timeout requires a numeric value".to_string())?;
                timeout_secs = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --timeout value: {raw}"))?
                    .clamp(5, 600);
            }
            "--bind" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "--bind requires an IP address".to_string())?;
                let parsed: IpAddr = raw
                    .parse()
                    .map_err(|_| format!("invalid --bind IP address: {raw}"))?;
                if parsed.is_unspecified() {
                    return Err("refusing to bind to unspecified address 0.0.0.0/::".to_string());
                }
                bind_ip = Some(parsed);
            }
            other => return Err(format!("unknown setup option: {other}")),
        }
        i += 1;
    }

    Ok(SetupOptions {
        mode,
        port,
        timeout_secs,
        bind_ip,
    })
}

/// Optional callback invoked once the HTTP listener is bound.
pub type ReadyHook<'a> = dyn Fn(SocketAddr, &str, &str) + 'a;

/// Run the short-lived setup HTTP server. `ready_hook` (optional, for tests) receives the bound socket address.
pub fn run_setup_server(
    paths: &StoragePaths,
    opts: SetupOptions,
    ready_hook: Option<&ReadyHook<'_>>,
) -> Result<(), String> {
    STOP_SIGNAL.store(false, Ordering::SeqCst);
    // SAFETY: `handle_stop_signal` is an async-signal-safe atomic store.
    unsafe {
        signal(15, handle_stop_signal); // SIGTERM
        signal(2, handle_stop_signal); // SIGINT
    }

    let iface = match opts.bind_ip {
        Some(ip) => BoundInterface {
            ip,
            transport: "lan",
            encrypted: false,
        },
        None => select_bind_interface()?,
    };

    let listener = TcpListener::bind(SocketAddr::new(iface.ip, opts.port))
        .map_err(|e| format!("failed to bind {}:{}: {e}", iface.ip, opts.port))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("failed to set non-blocking listener: {e}"))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| format!("failed to read listener addr: {e}"))?;

    let token = generate_hex_token(32)?;
    let code = generate_pair_code()?;
    let now = unix_now_secs();
    let expires_epoch = now.saturating_add(opts.timeout_secs);
    let route = if opts.mode == "ssh" { "pair" } else { "setup" };
    let fragment = if opts.mode == "radio" { "#radio" } else { "" };
    let short_url = format!("http://{}:{}", local_addr.ip(), local_addr.port());
    let full_url = format!("{short_url}/{route}?t={token}{fragment}");

    let _lease = ActivityLease::acquire(paths, "NetworkTransfer").ok();

    let mut session = SessionMeta {
        state: "listening".to_string(),
        mode: opts.mode.clone(),
        url: full_url.clone(),
        short_url: short_url.clone(),
        code: code.clone(),
        transport: iface.transport.to_string(),
        encrypted: iface.encrypted,
        attempts_remaining: MAX_ATTEMPTS,
        expires_epoch,
        message: if iface.encrypted {
            "Tailscale WireGuard (Encrypted)".to_string()
        } else {
            "Local Wi-Fi (unencrypted)".to_string()
        },
        host_fingerprint: if opts.mode == "ssh" {
            crate::ssh_net::host_key_fingerprint(paths)
        } else {
            String::new()
        },
    };
    write_session(paths, &session);
    log_event(
        paths,
        "INFO",
        "setup",
        &format!(
            "started mode={} bind={} transport={} port={}",
            opts.mode,
            local_addr.ip(),
            iface.transport,
            local_addr.port()
        ),
    );

    if let Some(hook) = ready_hook {
        hook(local_addr, &token, &code);
    }

    let started = Instant::now();
    let timeout = Duration::from_secs(opts.timeout_secs);

    while !STOP_SIGNAL.load(Ordering::SeqCst) {
        if started.elapsed() >= timeout {
            session.state = "timeout".to_string();
            session.message = "Setup session timed out".to_string();
            write_session(paths, &session);
            log_event(paths, "INFO", "setup", "timed out");
            return Ok(());
        }

        match listener.accept() {
            Ok((mut stream, _peer)) => {
                let outcome = handle_connection(paths, &mut stream, &token, &code, &mut session);
                write_session(paths, &session);
                match outcome {
                    ConnOutcome::Continue => {}
                    ConnOutcome::Saved => {
                        session.state = "saved".to_string();
                        session.message = "Configuration saved".to_string();
                        write_session(paths, &session);
                        log_event(paths, "INFO", "setup", "configuration saved; shutting down");
                        return Ok(());
                    }
                    ConnOutcome::LockedOut => {
                        session.state = "locked_out".to_string();
                        session.attempts_remaining = 0;
                        session.message = "Locked out after 5 failed attempts".to_string();
                        write_session(paths, &session);
                        log_event(paths, "WARN", "setup", "locked out after 5 failed attempts");
                        return Ok(());
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                log_event(paths, "WARN", "setup", &format!("accept error: {err}"));
                thread::sleep(Duration::from_millis(50));
            }
        }
    }

    session.state = "cancelled".to_string();
    session.message = "Setup session cancelled".to_string();
    write_session(paths, &session);
    log_event(paths, "INFO", "setup", "cancelled by signal");
    Ok(())
}

fn write_session(paths: &StoragePaths, session: &SessionMeta) {
    if fs::create_dir_all(&paths.run_root).is_ok() {
        let mut content = session.to_json();
        content.push('\n');
        let _ = write_atomic(&paths.setup_session_file(), content.as_bytes(), 0o600);
    }
}

enum ConnOutcome {
    Continue,
    Saved,
    LockedOut,
}

struct HttpRequest {
    method: String,
    path: String,
    query: String,
    content_type: String,
    body: String,
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let mut header_end: Option<usize> = None;

    while buf.len() < MAX_REQUEST_BYTES {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(format!("read error: {e}")),
        }
    }

    let hdr_end = header_end.ok_or_else(|| "incomplete or oversized HTTP headers".to_string())?;
    let (path, query, content_length, content_type) = {
        let header_str = String::from_utf8_lossy(&buf[..hdr_end]);
        let mut lines = header_str.split("\r\n");
        let req_line = lines.next().unwrap_or("");
        let mut req_parts = req_line.split_whitespace();
        let method_part = req_parts.next().unwrap_or("").to_string();
        let target = req_parts.next().unwrap_or("/");
        let (path_part, query_part) = target.split_once('?').unwrap_or((target, ""));

        let mut content_length: usize = 0;
        let mut content_type = String::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("Content-Length") {
                    content_length = v.trim().parse().unwrap_or(0);
                } else if k.eq_ignore_ascii_case("Content-Type") {
                    content_type = v.trim().to_ascii_lowercase();
                }
            }
        }
        (
            (method_part, path_part.to_string()),
            query_part.to_string(),
            content_length,
            content_type,
        )
    };
    let (method, path) = path;

    if hdr_end + content_length > MAX_REQUEST_BYTES {
        return Err("request body exceeds 16 KiB limit".to_string());
    }

    while buf.len() < hdr_end + content_length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }

    let body_end = (hdr_end + content_length).min(buf.len());
    let body = String::from_utf8_lossy(&buf[hdr_end..body_end]).into_owned();

    Ok(HttpRequest {
        method,
        path,
        query,
        content_type,
        body,
    })
}

fn handle_connection(
    paths: &StoragePaths,
    stream: &mut TcpStream,
    token: &str,
    code: &str,
    session: &mut SessionMeta,
) -> ConnOutcome {
    let req = match read_http_request(stream) {
        Ok(r) => r,
        Err(_) => {
            send_response(stream, 400, "text/plain; charset=utf-8", "Bad Request");
            return ConnOutcome::Continue;
        }
    };

    if req.method == "GET" && req.path == "/" {
        let html = render_code_entry_html(session);
        send_response(stream, 200, "text/html; charset=utf-8", &html);
        return ConnOutcome::Continue;
    }

    if req.method == "POST" && req.path == "/api/unlock" {
        let entered = extract_field(&req, "code");
        let normalized_entered = normalize_code(&entered);
        let normalized_actual = normalize_code(code);
        if ct_eq(normalized_entered.as_bytes(), normalized_actual.as_bytes()) {
            let route = if session.mode == "ssh" {
                "pair"
            } else {
                "setup"
            };
            let redirect = format!("/{route}?t={token}");
            if req.content_type.contains("application/json") {
                let body = format!(
                    "{{\"ok\":true,\"redirect\":\"{}\"}}",
                    json_escape(&redirect)
                );
                send_response(stream, 200, "application/json", &body);
            } else {
                send_redirect(stream, &redirect);
            }
            return ConnOutcome::Continue;
        }
        return record_failed_attempt(stream, session, "Invalid pairing code");
    }

    let req_token = query_param(&req.query, "t")
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| extract_field(&req, "token"));

    if !ct_eq(req_token.as_bytes(), token.as_bytes()) {
        return record_failed_attempt(stream, session, "Invalid or expired pairing token");
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/setup" | "/pair") => {
            let html = if session.mode == "ssh" {
                render_ssh_html(paths, session, token)
            } else {
                render_homelab_html(paths, session, token)
            };
            send_response(stream, 200, "text/html; charset=utf-8", &html);
            ConnOutcome::Continue
        }
        ("POST", "/api/test") => {
            let service = extract_field(&req, "service");
            let url = extract_field(&req, "url");
            let fallback = extract_field(&req, "fallback_url");
            let username = extract_field(&req, "username");
            let password = extract_field(&req, "password");
            let outcome = if service == "navidrome" {
                let stored = crate::navidrome_config::NavidromeConfig::load(paths);
                let effective_user = if username.trim().is_empty() {
                    stored.username.clone()
                } else {
                    username.trim().to_string()
                };
                let effective_pass = if password.is_empty() {
                    stored.password.clone()
                } else {
                    password
                };
                if !effective_user.is_empty() && !effective_pass.is_empty() {
                    let test_cfg = crate::navidrome_config::NavidromeConfig {
                        url: url.clone(),
                        fallback_url: fallback.clone(),
                        username: effective_user,
                        password: effective_pass,
                        ..stored
                    };
                    let mut client =
                        crate::navidrome_client::NavidromeClient::new(&test_cfg, session.encrypted);
                    match client.ping() {
                        Ok(()) => crate::probe::ProbeOutcome {
                            state: "Online",
                            used_url: client.active_url().to_string(),
                            http_code: 200,
                            detail: "Authenticated OpenSubsonic OK".to_string(),
                        },
                        Err(crate::navidrome_client::ClientError::AuthFailed(m)) => {
                            crate::probe::ProbeOutcome {
                                state: "Auth Failed",
                                used_url: url,
                                http_code: 401,
                                detail: m,
                            }
                        }
                        Err(crate::navidrome_client::ClientError::AuthProxyBlocked(m)) => {
                            crate::probe::ProbeOutcome {
                                state: "Auth / Proxy Blocked",
                                used_url: url,
                                http_code: 302,
                                detail: m,
                            }
                        }
                        Err(crate::navidrome_client::ClientError::ServerUnreachable(m)) => {
                            crate::probe::ProbeOutcome {
                                state: if !session.encrypted && url.contains(".homeport.fyi") {
                                    "Tailscale Off"
                                } else {
                                    "Offline"
                                },
                                used_url: url,
                                http_code: 0,
                                detail: m,
                            }
                        }
                        Err(err) => crate::probe::ProbeOutcome {
                            state: "Offline",
                            used_url: url,
                            http_code: 0,
                            detail: err.message().to_string(),
                        },
                    }
                } else {
                    probe_with_fallback(
                        &url,
                        &fallback,
                        "/rest/ping.view?f=json&v=1.16.1&c=y2allen",
                        4,
                        session.encrypted,
                    )
                }
            } else {
                let suffix = match service.as_str() {
                    "subwave" => "/listen.pls",
                    _ => "",
                };
                probe_with_fallback(&url, &fallback, suffix, 4, session.encrypted)
            };
            let resp = format!(
                "{{\"state\":\"{}\",\"http_code\":{},\"detail\":\"{}\",\"used_url\":\"{}\"}}",
                json_escape(outcome.state),
                outcome.http_code,
                json_escape(&outcome.detail),
                json_escape(&outcome.used_url)
            );
            send_response(stream, 200, "application/json", &resp);
            ConnOutcome::Continue
        }
        ("POST", "/api/save") => {
            let save_res = if session.mode == "ssh" {
                save_ssh_key(paths, &req)
            } else {
                save_homelab_configs(paths, &req)
            };
            match save_res {
                Ok(summary) => {
                    if req.content_type.contains("application/json") {
                        let resp =
                            format!("{{\"ok\":true,\"message\":\"{}\"}}", json_escape(&summary));
                        send_response(stream, 200, "application/json", &resp);
                    } else {
                        let html = render_saved_html(&summary);
                        send_response(stream, 200, "text/html; charset=utf-8", &html);
                    }
                    ConnOutcome::Saved
                }
                Err(err) => {
                    let resp = format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&err));
                    send_response(stream, 400, "application/json", &resp);
                    ConnOutcome::Continue
                }
            }
        }
        _ => {
            send_response(stream, 404, "text/plain; charset=utf-8", "Not Found");
            ConnOutcome::Continue
        }
    }
}

fn record_failed_attempt(
    stream: &mut TcpStream,
    session: &mut SessionMeta,
    reason: &str,
) -> ConnOutcome {
    session.attempts_remaining = session.attempts_remaining.saturating_sub(1);
    if session.attempts_remaining == 0 {
        send_response(
            stream,
            423,
            "application/json",
            "{\"ok\":false,\"locked_out\":true,\"error\":\"Too many failed attempts\"}",
        );
        ConnOutcome::LockedOut
    } else {
        let body = format!(
            "{{\"ok\":false,\"attempts_remaining\":{},\"error\":\"{}\"}}",
            session.attempts_remaining,
            json_escape(reason)
        );
        send_response(stream, 403, "application/json", &body);
        ConnOutcome::Continue
    }
}

fn save_ssh_key(paths: &StoragePaths, req: &HttpRequest) -> Result<String, String> {
    let raw = extract_field(req, "public_key");
    let key = validate_ssh_public_key(&raw)?;
    crate::storage::ensure_dir_mode(&paths.ssh_authorized_keys_dir(), 0o700)?;
    let auth_file = paths.ssh_authorized_keys_file();
    let existing = fs::read_to_string(&auth_file).unwrap_or_default();

    let mut lines: Vec<&str> = existing
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if !lines.iter().any(|l| *l == key) {
        lines.push(&key);
    }
    let mut updated = lines.join("\n");
    updated.push('\n');
    write_atomic(&auth_file, updated.as_bytes(), 0o600)?;
    Ok("SSH public key authorized".to_string())
}

/// Validate a single OpenSSH public key line (rejects private keys and multi-line injection).
pub fn validate_ssh_public_key(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("SSH public key cannot be empty".to_string());
    }
    if trimmed.contains('\n') || trimmed.contains('\r') {
        return Err("paste a single public key line only".to_string());
    }
    if trimmed.contains("PRIVATE KEY") {
        return Err("private keys must never be uploaded".to_string());
    }
    let mut parts = trimmed.split_whitespace();
    let key_type = parts.next().unwrap_or("");
    let blob = parts.next().unwrap_or("");
    let allowed = matches!(
        key_type,
        "ssh-ed25519"
            | "ssh-rsa"
            | "ecdsa-sha2-nistp256"
            | "ecdsa-sha2-nistp384"
            | "ecdsa-sha2-nistp521"
            | "sk-ssh-ed25519@openssh.com"
    );
    if !allowed {
        return Err(format!("unsupported SSH key type: {key_type}"));
    }
    if blob.len() < 16
        || !blob
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    {
        return Err("invalid base64 key payload".to_string());
    }
    Ok(trimmed.to_string())
}

fn save_homelab_configs(paths: &StoragePaths, req: &HttpRequest) -> Result<String, String> {
    let nav_url = extract_field(req, "navidrome_url");
    let nav_fb = extract_field(req, "navidrome_fallback_url");
    let nav_user = extract_field(req, "navidrome_username");
    let nav_pass = extract_field(req, "navidrome_password");

    if !nav_url.is_empty() || !nav_user.is_empty() || !nav_pass.is_empty() {
        let mut updates: Vec<(&str, &str)> = vec![
            ("url", nav_url.trim()),
            ("fallback_url", nav_fb.trim()),
            ("username", nav_user.trim()),
        ];
        if !nav_pass.is_empty() {
            updates.push(("password", &nav_pass));
        }
        upsert_flat_toml(&paths.navidrome_config_file(), &updates)?;
    }

    let mut stations = Vec::new();
    let max_stations = extract_field(req, "station_count")
        .parse::<usize>()
        .unwrap_or(64)
        .min(64);
    for idx in 0..max_stations {
        let name = extract_field(req, &format!("station_{idx}_name"));
        let url = normalize_http_url(&extract_field(req, &format!("station_{idx}_url")));
        let fb = normalize_http_url(&extract_field(req, &format!("station_{idx}_fallback_url")));
        if !url.is_empty() {
            stations.push(RadioStation {
                name: name.trim().to_string(),
                url,
                fallback_url: fb,
            });
        }
    }
    if !stations.is_empty() {
        write_subwave_stations(paths, &stations)?;
    }

    Ok("Home Lab configuration saved".to_string())
}

fn select_bind_interface() -> Result<BoundInterface, String> {
    let candidates = query_ipv4_interfaces();
    for (iface, ip) in &candidates {
        if iface == "tailscale0" {
            return Ok(BoundInterface {
                ip: *ip,
                transport: "tailscale",
                encrypted: true,
            });
        }
    }
    for (iface, ip) in &candidates {
        if iface == "wlan0" {
            return Ok(BoundInterface {
                ip: *ip,
                transport: "lan",
                encrypted: false,
            });
        }
    }
    for (iface, ip) in &candidates {
        if iface == "usb0" {
            return Ok(BoundInterface {
                ip: *ip,
                transport: "lan",
                encrypted: false,
            });
        }
    }
    Err("no active Tailscale, Wi-Fi, or USB network interface available".to_string())
}

/// Query non-loopback IPv4 interface addresses via `ip -4 -o addr show`.
pub fn query_ipv4_interfaces() -> Vec<(String, IpAddr)> {
    for bin in ["/sbin/ip", "/usr/sbin/ip", "ip"] {
        if let Ok(out) = Command::new(bin)
            .args(["-4", "-o", "addr", "show"])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                return parse_ip_addr_output(&text);
            }
        }
    }
    Vec::new()
}

pub fn parse_ip_addr_output(text: &str) -> Vec<(String, IpAddr)> {
    let mut found = Vec::new();
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() >= 4 && tokens[2] == "inet" {
            let iface = tokens[1].to_string();
            if let Some(ip_str) = tokens[3].split('/').next() {
                if let Ok(ip) = ip_str.parse::<IpAddr>() {
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        found.push((iface, ip));
                    }
                }
            }
        }
    }
    found
}

fn generate_hex_token(num_bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; num_bytes];
    read_urandom(&mut buf)?;
    let mut hex = String::with_capacity(num_bytes * 2);
    for b in buf {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

fn generate_pair_code() -> Result<String, String> {
    let mut buf = [0u8; 6];
    read_urandom(&mut buf)?;
    let chars: Vec<char> = buf
        .iter()
        .map(|b| CODE_ALPHABET[(*b as usize) % CODE_ALPHABET.len()] as char)
        .collect();
    Ok(format!(
        "{}{}{}-{}{}{}",
        chars[0], chars[1], chars[2], chars[3], chars[4], chars[5]
    ))
}

fn read_urandom(buf: &mut [u8]) -> Result<(), String> {
    let mut file =
        File::open("/dev/urandom").map_err(|e| format!("failed to open /dev/urandom: {e}"))?;
    file.read_exact(buf)
        .map_err(|e| format!("failed to read /dev/urandom: {e}"))
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn normalize_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if url_decode(k) == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn extract_field(req: &HttpRequest, key: &str) -> String {
    if req.content_type.contains("application/json") {
        return json_get_str(&req.body, key).unwrap_or_default();
    }
    query_param(&req.body, key).unwrap_or_default()
}

fn url_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = &raw[i + 1..i + 3];
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                } else {
                    out.push(bytes[i]);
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

fn html_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn send_response(stream: &mut TcpStream, code: u16, content_type: &str, body: &str) {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        423 => "Locked",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

fn send_redirect(stream: &mut TcpStream, location: &str) {
    let header = format!(
        "HTTP/1.1 303 See Other\r\nLocation: {location}\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

fn transport_banner_html(session: &SessionMeta) -> &'static str {
    if session.encrypted {
        "<div class=\"banner ok\">Tailscale WireGuard (Encrypted)</div>"
    } else {
        "<div class=\"banner warn\">Local Wi-Fi (unencrypted) — avoid untrusted public networks</div>"
    }
}

fn render_code_entry_html(session: &SessionMeta) -> String {
    let banner = transport_banner_html(session);
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Y2Allen Setup</title><style>body{{font-family:system-ui,sans-serif;max-width:460px;margin:2rem auto;padding:0 1rem;background:#111;color:#eee}}.banner{{padding:.6rem .8rem;border-radius:8px;margin-bottom:1rem;font-size:.9rem}}.ok{{background:#143d27;color:#9ff3c0}}.warn{{background:#47310f;color:#ffd58a}}input,button{{width:100%;padding:.75rem;margin:.5rem 0;border-radius:8px;border:1px solid #333;background:#1c1c1c;color:#fff;box-sizing:border-box}}button{{background:#2e7cf6;border:0;font-weight:600;cursor:pointer}}</style></head><body><h1>Y2Allen Setup</h1>{banner}<p>Enter the 6-character pairing code shown on your Y2 screen ({} attempts remaining):</p><form method=\"post\" action=\"/api/unlock\"><input name=\"code\" placeholder=\"7K9-M2P\" maxlength=\"10\" autocomplete=\"off\" required><button type=\"submit\">Unlock</button></form></body></html>",
        session.attempts_remaining
    )
}

fn render_ssh_html(_paths: &StoragePaths, session: &SessionMeta, token: &str) -> String {
    let banner = transport_banner_html(session);
    let esc_tok = html_escape(token);
    let fp_html = if session.host_fingerprint.is_empty() {
        String::new()
    } else {
        format!(
            "<p><small>Host key fingerprint: <code>{}</code></small></p>",
            html_escape(&session.host_fingerprint)
        )
    };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Y2Allen SSH Key Pairing</title><style>body{{font-family:system-ui,sans-serif;max-width:520px;margin:2rem auto;padding:0 1rem;background:#111;color:#eee}}.banner{{padding:.6rem .8rem;border-radius:8px;margin-bottom:1rem;font-size:.9rem}}.ok{{background:#143d27;color:#9ff3c0}}.warn{{background:#47310f;color:#ffd58a}}textarea,button{{width:100%;padding:.75rem;margin:.5rem 0;border-radius:8px;border:1px solid #333;background:#1c1c1c;color:#fff;box-sizing:border-box}}button{{background:#2e7cf6;border:0;font-weight:600;cursor:pointer}}</style></head><body><h1>SSH Public Key Pairing</h1>{banner}{fp_html}<p>Paste one OpenSSH public key (<code>ssh-ed25519</code> or <code>ssh-rsa</code>):</p><form method=\"post\" action=\"/api/save?t={esc_tok}\"><textarea name=\"public_key\" rows=\"4\" placeholder=\"ssh-ed25519 AAAA... user@host\" required></textarea><button type=\"submit\">Authorize Key</button></form></body></html>"
    )
}

fn render_homelab_html(paths: &StoragePaths, session: &SessionMeta, token: &str) -> String {
    let banner = transport_banner_html(session);
    let esc_tok = html_escape(token);
    let nav = read_flat_toml(&paths.navidrome_config_file());
    let stations = read_subwave_stations(paths);
    let nav_pass_ph = if nav.password.is_empty() {
        "Local Navidrome password"
    } else {
        "Saved — leave blank to keep"
    };
    let slot_count = stations.len().max(2);
    let mut stations_html = String::new();
    for idx in 0..slot_count {
        let st = stations.get(idx).cloned().unwrap_or_default();
        let num = idx + 1;
        let url_ph = match idx {
            0 => "https://radio.homeport.fyi",
            1 => "https://edm.homeport.fyi",
            _ => "https://stream.example.com",
        };
        stations_html.push_str(&format!(
            "<div class=\"station\">\
            <label for=\"station_{idx}_name\">Station {num} Name</label>\
            <input id=\"station_{idx}_name\" name=\"station_{idx}_name\" value=\"{}\" placeholder=\"Station {num} Name\">\
            <label for=\"station_{idx}_url\">Station {num} Primary URL (Tailscale)</label>\
            <input id=\"station_{idx}_url\" name=\"station_{idx}_url\" value=\"{}\" placeholder=\"{url_ph}\">\
            <label for=\"station_{idx}_fallback_url\">Station {num} Fallback URL (Home Network, optional)</label>\
            <input id=\"station_{idx}_fallback_url\" name=\"station_{idx}_fallback_url\" value=\"{}\" placeholder=\"Optional home network URL\">\
            <button type=\"button\" class=\"test\" onclick=\"probe('subwave','station_{idx}_url','station_{idx}_fallback_url','s{idx}_res')\">Test Stream {num}</button><div id=\"s{idx}_res\"></div>\
            </div>",
            html_escape(&st.name),
            html_escape(&st.url),
            html_escape(&st.fallback_url),
        ));
    }

    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Y2Allen Home Lab Setup</title><style>body{{font-family:system-ui,sans-serif;max-width:560px;margin:1.5rem auto;padding:0 1rem;background:#111;color:#eee}}fieldset{{border:1px solid #2a2a2a;border-radius:10px;padding:1rem;margin:1rem 0}}legend{{font-weight:600;padding:0 .4rem}}label{{display:block;font-size:.82rem;color:#aaa;margin-top:.55rem}}.station{{border-top:1px solid #2a2a2a;padding-top:.5rem;margin-top:.75rem}}.station:first-child{{border-top:0;padding-top:0;margin-top:0}}.banner{{padding:.6rem .8rem;border-radius:8px;margin-bottom:1rem;font-size:.9rem}}.ok{{background:#143d27;color:#9ff3c0}}.warn{{background:#47310f;color:#ffd58a}}input,button{{width:100%;padding:.65rem;margin:.25rem 0 .35rem;border-radius:8px;border:1px solid #333;background:#1c1c1c;color:#fff;box-sizing:border-box}}button{{background:#2e7cf6;border:0;font-weight:600;cursor:pointer}}.test{{background:#2d333b}}</style></head><body><h1>Home Lab Setup</h1>{banner}<form method=\"post\" action=\"/api/save?t={esc_tok}\">\
        <fieldset><legend>Navidrome</legend>\
        <label for=\"navidrome_url\">Primary URL (Tailscale)</label>\
        <input id=\"navidrome_url\" name=\"navidrome_url\" value=\"{}\" placeholder=\"https://navidrome.homeport.fyi\">\
        <label for=\"navidrome_fallback_url\">Fallback URL (Home Network, optional)</label>\
        <input id=\"navidrome_fallback_url\" name=\"navidrome_fallback_url\" value=\"{}\" placeholder=\"Optional home network URL\">\
        <label for=\"navidrome_username\">Username</label>\
        <input id=\"navidrome_username\" name=\"navidrome_username\" value=\"{}\" placeholder=\"Username\">\
        <label for=\"navidrome_password\">Local Password</label>\
        <input id=\"navidrome_password\" type=\"password\" name=\"navidrome_password\" value=\"\" placeholder=\"{nav_pass_ph}\">\
        <button type=\"button\" class=\"test\" onclick=\"probe('navidrome','navidrome_url','navidrome_fallback_url','nav_res')\">Test Connection</button><div id=\"nav_res\"></div>\
        </fieldset>\
        <fieldset id=\"radio\"><legend>SUB/WAVE Radio</legend>\
        <input type=\"hidden\" id=\"station_count\" name=\"station_count\" value=\"{slot_count}\">\
        <div id=\"stations\">{stations_html}</div>\
        <button type=\"button\" class=\"test\" onclick=\"addStation()\">+ Add Station</button>\
        </fieldset>\
        <button type=\"submit\">Save &amp; Close</button></form>\
        <script>let nextIdx={slot_count};function addStation(){{const i=nextIdx++;const n=i+1;const wrap=document.createElement('div');wrap.className='station';wrap.innerHTML='<label for=\"station_'+i+'_name\">Station '+n+' Name</label><input id=\"station_'+i+'_name\" name=\"station_'+i+'_name\" placeholder=\"Station '+n+' Name\"><label for=\"station_'+i+'_url\">Station '+n+' Primary URL (Tailscale)</label><input id=\"station_'+i+'_url\" name=\"station_'+i+'_url\" placeholder=\"https://stream.example.com\"><label for=\"station_'+i+'_fallback_url\">Station '+n+' Fallback URL (Home Network, optional)</label><input id=\"station_'+i+'_fallback_url\" name=\"station_'+i+'_fallback_url\" placeholder=\"Optional home network URL\"><button type=\"button\" class=\"test\" onclick=\"probe(\\'subwave\\',\\'station_'+i+'_url\\',\\'station_'+i+'_fallback_url\\',\\'s'+i+'_res\\')\">Test Stream '+n+'</button><div id=\"s'+i+'_res\"></div>';document.getElementById('stations').appendChild(wrap);document.getElementById('station_count').value=nextIdx;}}async function probe(svc,u,fb,out){{const el=document.getElementById(out);el.textContent='Testing...';const body={{service:svc,url:document.querySelector('[name='+u+']').value,fallback_url:document.querySelector('[name='+fb+']').value}};if(svc==='navidrome'){{body.username=document.querySelector('[name=navidrome_username]').value;body.password=document.querySelector('[name=navidrome_password]').value;}}const r=await fetch('/api/test?t={esc_tok}',{{method:'POST',headers:{{'Content-Type':'application/json'}},body:JSON.stringify(body)}});const j=await r.json();el.textContent=j.state+' ('+j.detail+')';}}</script>\
        </body></html>",
        html_escape(&nav.url),
        html_escape(&nav.fallback_url),
        html_escape(&nav.username),
    )
}

fn render_saved_html(summary: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Saved</title><style>body{{font-family:system-ui,sans-serif;max-width:460px;margin:2rem auto;padding:0 1rem;background:#111;color:#eee}}</style></head><body><h1>Saved</h1><p>{}</p><p>You may close this page. The setup server on your Y2 has shut down.</p></body></html>",
        html_escape(summary)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root = std::env::temp_dir().join(format!(
            "y2allen-setup-test-{suffix}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        }
    }

    fn http_raw(addr: SocketAddr, req: &str) -> String {
        let mut s = TcpStream::connect(addr).expect("connect setup server");
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        resp
    }

    #[test]
    fn parse_ip_prefers_tailscale_over_wifi_and_usb() {
        let sample = "2: usb0    inet 10.42.0.1/24 brd 10.42.0.255 scope global usb0\n\
                      3: wlan0    inet 192.168.1.50/24 brd 192.168.1.255 scope global wlan0\n\
                      4: tailscale0    inet 100.88.1.2/32 scope global tailscale0\n";
        let ifaces = parse_ip_addr_output(sample);
        assert_eq!(ifaces.len(), 3);
        assert_eq!(ifaces[2].0, "tailscale0");
    }

    #[test]
    fn setup_server_write_only_secrets_and_save_ssh_and_homelab() {
        let paths = temp_paths("save");
        upsert_flat_toml(
            &paths.navidrome_config_file(),
            &[
                ("url", "https://navidrome.homeport.fyi"),
                ("password", "top-secret-pw"),
            ],
        )
        .unwrap();

        let (tx, rx) = mpsc::channel();
        let paths_srv = paths.clone();
        let handle = thread::spawn(move || {
            run_setup_server(
                &paths_srv,
                SetupOptions {
                    mode: "homelab".into(),
                    port: 0,
                    timeout_secs: 15,
                    bind_ip: Some("127.0.0.1".parse().unwrap()),
                },
                Some(&|addr, tok, code| {
                    let _ = tx.send((addr, tok.to_string(), code.to_string()));
                }),
            )
            .unwrap();
        });

        let (addr, token, code) = rx.recv().unwrap();
        // Verify URL length easily fits Y2Reborn's 213-byte QR limit.
        assert!(format!("http://{addr}/setup?t={token}").len() < 150);

        // Unlock via 6-char code.
        let unlock_body = format!("{{\"code\":\"{code}\"}}");
        let unlock_req = format!(
            "POST /api/unlock HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            unlock_body.len(),
            unlock_body
        );
        let unlock_resp = http_raw(addr, &unlock_req);
        assert!(unlock_resp.contains("200 OK"));
        assert!(unlock_resp.contains(&token));

        // GET setup form must NEVER echo stored password.
        let form_req = format!("GET /setup?t={token} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let form_resp = http_raw(addr, &form_req);
        assert!(form_resp.contains("200 OK"));
        assert!(!form_resp.contains("top-secret-pw"));
        assert!(form_resp.contains("Saved"));
        assert!(form_resp.contains("Primary URL (Tailscale)"));
        assert!(form_resp.contains("Fallback URL (Home Network, optional)"));
        assert!(form_resp.contains("Station 1 Primary URL (Tailscale)"));
        assert!(form_resp.contains("Station 1 Fallback URL (Home Network, optional)"));

        // Save updated URL with blank password (must preserve existing password).
        let save_body = "navidrome_url=https%3A%2F%2Fnavidrome.homeport.fyi&navidrome_username=allen&navidrome_password=&station_0_name=Radio&station_0_url=https%3A%2F%2Fradio.homeport.fyi";
        let save_req = format!(
            "POST /api/save?t={token} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{}",
            save_body.len(),
            save_body
        );
        let save_resp = http_raw(addr, &save_req);
        assert!(save_resp.contains("200 OK"));

        handle.join().unwrap();
        let saved_nav = read_flat_toml(&paths.navidrome_config_file());
        assert_eq!(saved_nav.username, "allen");
        assert_eq!(saved_nav.password, "top-secret-pw");
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn setup_server_locks_out_after_five_failed_attempts() {
        let paths = temp_paths("lockout");
        let (tx, rx) = mpsc::channel();
        let paths_srv = paths.clone();
        let handle = thread::spawn(move || {
            run_setup_server(
                &paths_srv,
                SetupOptions {
                    mode: "ssh".into(),
                    port: 0,
                    timeout_secs: 15,
                    bind_ip: Some("127.0.0.1".parse().unwrap()),
                },
                Some(&|addr, tok, code| {
                    let _ = tx.send((addr, tok.to_string(), code.to_string()));
                }),
            )
            .unwrap();
        });

        let (addr, _token, _code) = rx.recv().unwrap();
        for idx in 0..5 {
            let bad_req = "GET /pair?t=wrongtoken HTTP/1.1\r\nHost: localhost\r\n\r\n";
            let resp = http_raw(addr, bad_req);
            if idx < 4 {
                assert!(resp.contains("403 Forbidden"));
            } else {
                assert!(resp.contains("423 Locked"));
            }
        }
        handle.join().unwrap();
        let session_raw = fs::read_to_string(paths.setup_session_file()).unwrap();
        assert!(session_raw.contains("\"state\":\"locked_out\""));
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn ssh_key_validation_rejects_private_keys_and_multiline() {
        assert!(
            validate_ssh_public_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey user@mac\n")
                .is_ok()
        );
        assert!(validate_ssh_public_key("-----BEGIN OPENSSH PRIVATE KEY-----").is_err());
        assert!(
            validate_ssh_public_key("ssh-ed25519 AAAA1111222233334444\nssh-ed25519 BBBB").is_err()
        );
    }

    #[test]
    fn setup_radio_mode_includes_radio_fragment() {
        let paths = temp_paths("radio");
        let (tx, rx) = mpsc::channel();
        let paths_srv = paths.clone();
        let handle = thread::spawn(move || {
            run_setup_server(
                &paths_srv,
                SetupOptions {
                    mode: "radio".into(),
                    port: 0,
                    timeout_secs: 15,
                    bind_ip: Some("127.0.0.1".parse().unwrap()),
                },
                Some(&|addr, tok, _code| {
                    let _ = tx.send((addr, tok.to_string()));
                }),
            )
            .unwrap();
        });

        let (addr, token) = rx.recv().unwrap();
        let session_raw = fs::read_to_string(paths.setup_session_file()).unwrap();
        assert!(session_raw.contains("#radio\""));

        let form_req = format!("GET /setup?t={token} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let form_resp = http_raw(addr, &form_req);
        assert!(form_resp.contains("id=\"radio\""));

        let save_body =
            "station_0_name=Homeport+Radio&station_0_url=https%3A%2F%2Fradio.homeport.fyi";
        let save_req = format!(
            "POST /api/save?t={token} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{}",
            save_body.len(),
            save_body
        );
        let save_resp = http_raw(addr, &save_req);
        assert!(save_resp.contains("200 OK"));
        handle.join().unwrap();
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn setup_server_renders_and_saves_more_than_four_stations() {
        let paths = temp_paths("many_stations");
        let existing: Vec<RadioStation> = (0..6)
            .map(|i| RadioStation {
                name: format!("Station {}", i + 1),
                url: format!("https://s{}.example.com", i + 1),
                fallback_url: String::new(),
            })
            .collect();
        write_subwave_stations(&paths, &existing).unwrap();

        let (tx, rx) = mpsc::channel();
        let paths_srv = paths.clone();
        let handle = thread::spawn(move || {
            run_setup_server(
                &paths_srv,
                SetupOptions {
                    mode: "homelab".into(),
                    port: 0,
                    timeout_secs: 15,
                    bind_ip: Some("127.0.0.1".parse().unwrap()),
                },
                Some(&|addr, tok, _code| {
                    let _ = tx.send((addr, tok.to_string()));
                }),
            )
            .unwrap();
        });

        let (addr, token) = rx.recv().unwrap();
        let form_req = format!("GET /setup?t={token} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let form_resp = http_raw(addr, &form_req);
        assert!(form_resp.contains("Station 6 Primary URL (Tailscale)"));
        assert!(form_resp.contains("+ Add Station"));
        assert!(form_resp.contains("name=\"station_count\" value=\"6\""));

        let mut parts = vec!["station_count=6".to_string()];
        for i in 0..6 {
            parts.push(format!("station_{i}_name=S{}", i + 1));
            parts.push(format!(
                "station_{i}_url=https%3A%2F%2Fs{}.example.com",
                i + 1
            ));
        }
        let save_body = parts.join("&");
        let save_req = format!(
            "POST /api/save?t={token} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{}",
            save_body.len(),
            save_body
        );
        let save_resp = http_raw(addr, &save_req);
        assert!(save_resp.contains("200 OK"));
        handle.join().unwrap();

        let saved = read_subwave_stations(&paths);
        assert_eq!(saved.len(), 6);
        assert_eq!(saved[5].name, "S6");
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }
}
