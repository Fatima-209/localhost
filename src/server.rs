//! The main loop and request handling: static files, redirects, uploads,
//! deletes and CGI.

use crate::config::{Config, Method, RouteConfig, ServerConfig};
use crate::http::{self, BodyOutcome, Head, HeadOutcome, Request};
use crate::poller::Poller;
use crate::session::{self, SessionStore};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

/// Wake up at least this often, to notice timed-out clients.
const POLL_TICK: Duration = Duration::from_millis(250);
/// Total time a connection gets. Set once at accept, never pushed back.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Extra time to send the 408 answer before closing.
const TIMEOUT_WRITE_GRACE: Duration = Duration::from_secs(5);
/// Body limit used if no server block matched.
const FALLBACK_MAX_BODY: u64 = 1024 * 1024;
/// A CGI script running longer than this is killed (504).
const CGI_TIMEOUT: Duration = Duration::from_secs(5);
/// How often to check running CGI scripts.
const CGI_POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Reading,
    /// Waiting for a CGI script; the socket is not watched meanwhile.
    RunningCgi,
    Writing,
}

pub struct Client {
    pub stream: TcpStream,
    pub phase: Phase,
    peer: SocketAddr,
    listen_host: IpAddr,
    listen_port: u16,
    input: Vec<u8>,
    output: Vec<u8>,
    written: usize,
    head: Option<Head>,
    deadline: Instant,
    cgi: Option<PendingCgi>,
}

/// A running CGI script and what's needed to finish the response later.
struct PendingCgi {
    job: CgiJob,
    extra_headers: Vec<(String, String)>,
    request_line: String,
}

struct Listening {
    listener: TcpListener,
    host: IpAddr,
    port: u16,
}

pub fn run(config: Config) -> std::io::Result<()> {
    let mut listenings = Vec::new();
    for (host, port) in config.listen_targets() {
        match TcpListener::bind((host, port)) {
            Ok(listener) => {
                listener.set_nonblocking(true)?;
                println!("listening on http://{host}:{port}");
                listenings.push(Listening {
                    listener,
                    host,
                    port,
                });
            }
            Err(e) => eprintln!("could not listen on {host}:{port}: {e}"),
        }
    }
    if listenings.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "no listener could be started",
        ));
    }

    let mut listeners: Vec<TcpListener> = Vec::with_capacity(listenings.len());
    for l in &listenings {
        // One copy for accept(), one for the poller.
        listeners.push(l.listener.try_clone()?);
    }
    let mut poller = Poller::new(&listeners)?;
    let mut clients: HashMap<usize, Client> = HashMap::new();
    let mut sessions = SessionStore::new();

    loop {
        let tick = if clients.values().any(|c| c.phase == Phase::RunningCgi) {
            CGI_POLL_INTERVAL
        } else {
            POLL_TICK
        };
        let ready = match poller.wait(&listeners, &clients, tick) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("readiness wait failed: {e}");
                continue;
            }
        };

        for &i in &ready.accepts {
            match listenings[i].listener.accept() {
                Ok((stream, peer)) => {
                    if let Err(e) = stream.set_nonblocking(true) {
                        eprintln!("{peer}: nonblocking setup failed: {e}");
                        continue;
                    }
                    let key = stream_key(&stream);
                    let now = Instant::now();
                    if let Err(e) = poller.add_client(key, &stream) {
                        eprintln!("{peer}: could not register with poller: {e}");
                        continue;
                    }
                    clients.insert(
                        key,
                        Client {
                            stream,
                            phase: Phase::Reading,
                            peer,
                            listen_host: listenings[i].host,
                            listen_port: listenings[i].port,
                            input: Vec::new(),
                            output: Vec::new(),
                            written: 0,
                            head: None,
                            deadline: now + REQUEST_TIMEOUT,
                            cgi: None,
                        },
                    );
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => eprintln!("accept failed: {e}"),
            }
        }

        let mut remove = Vec::new();
        for key in ready.clients {
            let Some(c) = clients.get_mut(&key) else {
                continue;
            };
            let result = match c.phase {
                Phase::Reading => read_one(c, &config, &mut sessions),
                Phase::Writing => write_one(c),
                // Not watched by the poller, nothing to do.
                Phase::RunningCgi => Ok(Action::Continue),
            };
            match result {
                Ok(Action::Done) => remove.push(key),
                Ok(Action::Continue) => {}
                Ok(Action::SwitchTo(phase)) => {
                    if let Err(e) = poller.set_phase(key, &c.stream, phase) {
                        eprintln!("{}: could not switch phase: {e}", c.peer);
                        remove.push(key);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    if e.kind() != std::io::ErrorKind::ConnectionReset
                        && e.kind() != std::io::ErrorKind::ConnectionAborted
                    {
                        eprintln!("{}: connection error: {e}", c.peer);
                    }
                    remove.push(key);
                }
            }
        }

        // Check running CGI scripts without waiting for them.
        for (&key, c) in clients.iter_mut() {
            if c.phase != Phase::RunningCgi || remove.contains(&key) {
                continue;
            }
            let Some(response) = c.cgi.as_mut().and_then(|p| p.job.poll()) else {
                continue;
            };
            // Taking the job out drops it: kills the script if still running, deletes temp files.
            let Some(pending) = c.cgi.take() else {
                continue;
            };
            let response = http::with_headers(response, &pending.extra_headers);
            log_response(c.peer, &pending.request_line, &response);
            finish_with(c, response);
            if let Err(e) = poller.set_phase(key, &c.stream, Phase::Writing) {
                eprintln!("{}: could not switch to writing: {e}", c.peer);
                remove.push(key);
            }
        }

        // Timeouts: past the deadline, send 408 (or just close if already writing).
        let now = Instant::now();
        for (&key, c) in clients.iter_mut() {
            if remove.contains(&key) || now < c.deadline {
                continue;
            }
            if c.phase == Phase::Reading {
                c.output = http::error_response(408, &HashMap::new(), &[]);
                c.written = 0;
                c.phase = Phase::Writing;
                c.deadline = now + TIMEOUT_WRITE_GRACE;
                if let Err(e) = poller.set_phase(key, &c.stream, Phase::Writing) {
                    eprintln!(
                        "{}: could not switch timed-out client to writing: {e}",
                        c.peer
                    );
                    remove.push(key);
                }
            } else {
                remove.push(key);
            }
        }

        for key in remove {
            if let Some(c) = clients.remove(&key) {
                let _ = poller.remove_client(key, &c.stream);
            }
        }

        sessions.prune(session::SESSION_TTL);
    }
}

enum Action {
    Continue,
    SwitchTo(Phase),
    Done,
}

/// Either the response is ready now, or a CGI script will produce it later.
enum Reply {
    Now(Vec<u8>),
    Cgi(CgiJob),
}

fn log_response(peer: SocketAddr, request_line: &str, response: &[u8]) {
    let status_line = response
        .split(|&b| b == b'\n')
        .next()
        .map(|l| String::from_utf8_lossy(l).trim().to_string())
        .unwrap_or_default();
    println!("{peer} \"{request_line}\" -> {status_line}");
}

fn read_one(
    c: &mut Client,
    config: &Config,
    sessions: &mut SessionStore,
) -> std::io::Result<Action> {
    let mut buf = [0u8; 8192];
    match c.stream.read(&mut buf) {
        Ok(0) => Ok(Action::Done),
        Ok(n) => {
            c.input.extend_from_slice(&buf[..n]);

            if c.head.is_none() {
                match http::parse_head(&c.input) {
                    HeadOutcome::Incomplete => return Ok(Action::Continue),
                    HeadOutcome::TooLarge => {
                        finish_with(c, http::error_response(413, &HashMap::new(), &[]));
                        return Ok(Action::SwitchTo(Phase::Writing));
                    }
                    HeadOutcome::Invalid => {
                        finish_with(c, http::error_response(400, &HashMap::new(), &[]));
                        return Ok(Action::SwitchTo(Phase::Writing));
                    }
                    HeadOutcome::Parsed(head) => c.head = Some(head),
                }
            }

            let head = c.head.as_ref().unwrap();
            let server = config.resolve(c.listen_host, c.listen_port, head.host());
            let max_body = server
                .map(|s| s.client_max_body_size)
                .unwrap_or(FALLBACK_MAX_BODY);
            let error_pages = server.map(|s| s.error_pages.clone()).unwrap_or_default();

            match http::read_body(&c.input, head, max_body) {
                BodyOutcome::Incomplete => Ok(Action::Continue),
                BodyOutcome::TooLarge => {
                    finish_with(c, http::error_response(413, &error_pages, &[]));
                    Ok(Action::SwitchTo(Phase::Writing))
                }
                BodyOutcome::Invalid => {
                    finish_with(c, http::error_response(400, &error_pages, &[]));
                    Ok(Action::SwitchTo(Phase::Writing))
                }
                BodyOutcome::Done { body, .. } => {
                    let head = c.head.take().unwrap();
                    let request = Request {
                        method: head.method,
                        target: head.target,
                        path: head.path,
                        query: head.query,
                        version: head.version,
                        headers: head.headers,
                        body,
                    };

                    // Recognize the browser by its session cookie, or start a new session.
                    let claimed_session = request
                        .header("Cookie")
                        .map(http::parse_cookie_header)
                        .and_then(|pairs| {
                            pairs
                                .into_iter()
                                .find(|(k, _)| k == session::COOKIE_NAME)
                                .map(|(_, v)| v)
                        });
                    let (session_id, hits, is_new_session) =
                        sessions.touch(claimed_session.as_deref());

                    let reply = if request.path == "/whoami"
                        && request.method.eq_ignore_ascii_case("GET")
                    {
                        Reply::Now(session_info_page(&session_id, hits))
                    } else {
                        match server {
                            Some(server) => dispatch(server, &request),
                            None => Reply::Now(http::error_response(400, &HashMap::new(), &[])),
                        }
                    };

                    let mut extra_headers = vec![
                        ("X-Session-Id".to_string(), session_id.clone()),
                        ("X-Session-Hits".to_string(), hits.to_string()),
                    ];
                    if is_new_session {
                        // Only new sessions need Set-Cookie.
                        extra_headers.push((
                            "Set-Cookie".to_string(),
                            format!(
                                "{}={session_id}; Path=/; Max-Age={}; HttpOnly",
                                session::COOKIE_NAME,
                                session::SESSION_TTL.as_secs()
                            ),
                        ));
                    }
                    let request_line =
                        format!("{} {} {}", request.method, request.target, request.version);
                    match reply {
                        Reply::Now(response) => {
                            let response = http::with_headers(response, &extra_headers);
                            log_response(c.peer, &request_line, &response);
                            finish_with(c, response);
                            Ok(Action::SwitchTo(Phase::Writing))
                        }
                        Reply::Cgi(job) => {
                            c.cgi = Some(PendingCgi {
                                job,
                                extra_headers,
                                request_line,
                            });
                            c.phase = Phase::RunningCgi;
                            Ok(Action::SwitchTo(Phase::RunningCgi))
                        }
                    }
                }
            }
        }
        Err(e) => Err(e),
    }
}

fn finish_with(c: &mut Client, response: Vec<u8>) {
    c.output = response;
    c.written = 0;
    c.phase = Phase::Writing;
}

fn write_one(c: &mut Client) -> std::io::Result<Action> {
    match c.stream.write(&c.output[c.written..]) {
        Ok(0) => Ok(Action::Done),
        Ok(n) => {
            c.written += n;
            if c.written == c.output.len() {
                Ok(Action::Done)
            } else {
                Ok(Action::Continue)
            }
        }
        Err(e) => Err(e),
    }
}

// ---- Request handling ----

fn dispatch(server: &ServerConfig, request: &Request) -> Reply {
    let (route, method, fs_path) = match resolve_target(server, request) {
        Ok(target) => target,
        Err(response) => return Reply::Now(response),
    };

    if let Some(interpreter) = cgi_interpreter(route, &fs_path) {
        return match start_cgi(interpreter, &fs_path, method, request, server) {
            Ok(job) => Reply::Cgi(job),
            Err(response) => Reply::Now(response),
        };
    }

    Reply::Now(match method {
        Method::Get => serve_get(&fs_path, route, server, &request.path),
        Method::Post => serve_post(&fs_path, request, server),
        Method::Delete => serve_delete(&fs_path, server),
    })
}

/// Finds the route and the file on disk. Err = answer right away
/// (404 no route, 405 method not allowed, redirect, 403 for `..`).
fn resolve_target<'a>(
    server: &'a ServerConfig,
    request: &Request,
) -> Result<(&'a RouteConfig, Method, PathBuf), Vec<u8>> {
    let Some(route) = server.match_route(&request.path) else {
        return Err(http::error_response(404, &server.error_pages, &[]));
    };

    let Ok(method) = request.method.parse::<Method>() else {
        return Err(method_not_allowed(route, server));
    };
    if !route.allows(method) {
        return Err(method_not_allowed(route, server));
    }

    if let Some((code, target)) = &route.redirect {
        return Err(http::response(
            *code,
            "text/html; charset=utf-8",
            b"",
            &[("Location", target.clone())],
        ));
    }

    let Some(root) = &route.root else {
        return Err(http::error_response(500, &server.error_pages, &[]));
    };

    let rel = request.path[route.path.len()..].trim_start_matches('/');
    let rel_path = Path::new(rel);
    if rel_path
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(http::error_response(403, &server.error_pages, &[]));
    }
    Ok((route, method, root.join(rel_path)))
}

/// The interpreter for this file, if its extension has a `cgi` rule.
fn cgi_interpreter<'a>(route: &'a RouteConfig, fs_path: &Path) -> Option<&'a PathBuf> {
    let ext = fs_path.extension()?.to_str()?;
    let interpreter = route.cgi.get(&format!(".{}", ext.to_ascii_lowercase()))?;
    fs_path.is_file().then_some(interpreter)
}

/// The /whoami page: shows the session id and visit count.
fn session_info_page(session_id: &str, hits: u64) -> Vec<u8> {
    let body = format!(
        "<!doctype html><html><head><title>Session info</title></head><body>\
         <h1>Session info</h1>\
         <p>Your session id is <code>{session_id}</code>.</p>\
         <p>You have made <strong>{hits}</strong> request(s) with this session.</p>\
         <p>Refresh this page to watch the count go up. Open it in a private/incognito \
         window (no cookies yet) to see a brand new session start at 1.</p>\
         </body></html>"
    );
    http::response(200, "text/html; charset=utf-8", body.as_bytes(), &[])
}

fn method_not_allowed(route: &RouteConfig, server: &ServerConfig) -> Vec<u8> {
    let allow = route
        .methods
        .iter()
        .map(|m| m.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    http::error_response(405, &server.error_pages, &[("Allow", allow)])
}

fn serve_get(
    fs_path: &Path,
    route: &RouteConfig,
    server: &ServerConfig,
    request_path: &str,
) -> Vec<u8> {
    let target = if fs_path.is_dir() {
        let index_name = route.index.as_deref().unwrap_or("index.html");
        let candidate = fs_path.join(index_name);
        if candidate.is_file() {
            candidate
        } else if route.autoindex {
            return list_directory(fs_path, request_path);
        } else {
            return http::error_response(403, &server.error_pages, &[]);
        }
    } else {
        fs_path.to_path_buf()
    };

    match std::fs::read(&target) {
        Ok(data) => http::response(200, http::content_type(&target), &data, &[]),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            http::error_response(404, &server.error_pages, &[])
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            http::error_response(403, &server.error_pages, &[])
        }
        Err(_) => http::error_response(500, &server.error_pages, &[]),
    }
}

fn serve_post(fs_path: &Path, request: &Request, server: &ServerConfig) -> Vec<u8> {
    if fs_path.is_dir() {
        return http::error_response(403, &server.error_pages, &[]);
    }
    if let Some(parent) = fs_path.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return http::error_response(500, &server.error_pages, &[]);
    }
    match std::fs::write(fs_path, &request.body) {
        Ok(()) => http::response(
            201,
            "text/plain; charset=utf-8",
            b"Created",
            &[("Location", request.path.clone())],
        ),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            http::error_response(403, &server.error_pages, &[])
        }
        Err(_) => http::error_response(500, &server.error_pages, &[]),
    }
}

fn serve_delete(fs_path: &Path, server: &ServerConfig) -> Vec<u8> {
    if !fs_path.exists() {
        return http::error_response(404, &server.error_pages, &[]);
    }
    if fs_path.is_dir() {
        return http::error_response(403, &server.error_pages, &[]);
    }
    match std::fs::remove_file(fs_path) {
        Ok(()) => http::response(204, "text/plain; charset=utf-8", b"", &[]),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            http::error_response(403, &server.error_pages, &[])
        }
        Err(_) => http::error_response(500, &server.error_pages, &[]),
    }
}

fn list_directory(path: &Path, request_path: &str) -> Vec<u8> {
    let base = if request_path.ends_with('/') {
        request_path.to_string()
    } else {
        format!("{request_path}/")
    };
    let mut entries: Vec<String> = std::fs::read_dir(path)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if e.path().is_dir() {
                        format!("{name}/")
                    } else {
                        name
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    entries.sort();

    let mut html = format!(
        "<!doctype html><html><head><title>Index of {base}</title></head><body><h1>Index of {base}</h1><ul>"
    );
    html.push_str("<li><a href=\"../\">../</a></li>");
    for entry in entries {
        html.push_str(&format!("<li><a href=\"{entry}\">{entry}</a></li>"));
    }
    html.push_str("</ul></body></html>");
    http::response(200, "text/html; charset=utf-8", html.as_bytes(), &[])
}

/// A running CGI script. Its stdin/stdout are temp files, so the server
/// never waits on it and keeps serving other clients.
struct CgiJob {
    child: Child,
    input: PathBuf,
    output: PathBuf,
    deadline: Instant,
    error_pages: HashMap<u16, PathBuf>,
}

impl CgiJob {
    /// Done? -> its output, 500 if it failed, 504 if too slow. None = still running.
    fn poll(&mut self) -> Option<Vec<u8>> {
        match self.child.try_wait() {
            Ok(Some(status)) if status.success() => Some(match std::fs::read(&self.output) {
                Ok(raw) => parse_cgi_output(&raw),
                Err(_) => http::error_response(500, &self.error_pages, &[]),
            }),
            Ok(Some(_failed)) => Some(http::error_response(500, &self.error_pages, &[])),
            Ok(None) if Instant::now() >= self.deadline => {
                Some(http::error_response(504, &self.error_pages, &[]))
            }
            Ok(None) => None,
            Err(_) => Some(http::error_response(500, &self.error_pages, &[])),
        }
    }
}

impl Drop for CgiJob {
    /// Cleanup: kill the script if needed, reap it (no zombies), delete temp files.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.input);
        let _ = std::fs::remove_file(&self.output);
    }
}

/// Starts the script and returns right away. Err = 500 (could not start).
fn start_cgi(
    interpreter: &Path,
    script: &Path,
    method: Method,
    request: &Request,
    server: &ServerConfig,
) -> Result<CgiJob, Vec<u8>> {
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    let fail = || http::error_response(500, &server.error_pages, &[]);

    // Absolute path, because the script runs inside its own folder.
    let script = std::fs::canonicalize(script).map_err(|_| fail())?;
    let dir = script.parent().unwrap_or(Path::new("."));

    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!("localhost-cgi-{}-{id}", std::process::id()));
    let input = base.with_extension("in");
    let output = base.with_extension("out");
    let cleanup = || {
        let _ = std::fs::remove_file(&input);
        let _ = std::fs::remove_file(&output);
    };

    let files = std::fs::write(&input, &request.body)
        .and_then(|_| std::fs::File::open(&input))
        .and_then(|stdin| Ok((stdin, std::fs::File::create(&output)?)));
    let (stdin, stdout) = match files {
        Ok(f) => f,
        Err(_) => {
            cleanup();
            return Err(fail());
        }
    };

    let mut cmd = Command::new(interpreter);
    cmd.arg(&script)
        .current_dir(dir)
        .env("REQUEST_METHOD", method.to_string())
        .env("PATH_INFO", &request.path)
        .env("SCRIPT_FILENAME", &script)
        .env("QUERY_STRING", &request.query)
        .env("CONTENT_LENGTH", request.body.len().to_string())
        .env("SERVER_PROTOCOL", "HTTP/1.1")
        .env("GATEWAY_INTERFACE", "CGI/1.1")
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::null());
    if let Some(ct) = request.header("Content-Type") {
        cmd.env("CONTENT_TYPE", ct);
    }

    match cmd.spawn() {
        Ok(child) => Ok(CgiJob {
            child,
            input,
            output,
            deadline: Instant::now() + CGI_TIMEOUT,
            error_pages: server.error_pages.clone(),
        }),
        Err(_) => {
            cleanup();
            Err(fail())
        }
    }
}

fn parse_cgi_output(raw: &[u8]) -> Vec<u8> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| (p, 4))
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2)));

    let Some((pos, sep_len)) = split else {
        return http::response(200, "text/html; charset=utf-8", raw, &[]);
    };
    let header_text = String::from_utf8_lossy(&raw[..pos]).into_owned();
    let body = &raw[pos + sep_len..];

    let mut status = 200u16;
    let mut content_type = "text/html; charset=utf-8".to_string();
    let mut extra: Vec<(String, String)> = Vec::new();
    for line in header_text.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if k.eq_ignore_ascii_case("Status") {
            status = v
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(200);
        } else if k.eq_ignore_ascii_case("Content-Type") {
            content_type = v.to_string();
        } else {
            extra.push((k.to_string(), v.to_string()));
        }
    }
    let extra_ref: Vec<(&str, String)> =
        extra.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    http::response(status, &content_type, body, &extra_ref)
}

// ---- Socket id (Linux fd / Windows socket handle) ----

#[cfg(unix)]
pub fn stream_key(s: &TcpStream) -> usize {
    use std::os::unix::io::AsRawFd;
    s.as_raw_fd() as usize
}

#[cfg(windows)]
pub fn stream_key(s: &TcpStream) -> usize {
    use std::os::windows::io::AsRawSocket;
    s.as_raw_socket() as usize
}

#[cfg(test)]
#[path = "../tests/unit/server_tests.rs"]
mod tests;
