//! End-to-end tests: each test starts the *actual compiled server binary*
//! as a real OS process, listening on a real port, and talks to it over a
//! real TCP connection - the same way a browser or curl would. Unlike the
//! unit tests in `src/*.rs` (which check internal functions in isolation),
//! these prove the whole pipeline works together: config file -> listening
//! socket -> parsed request -> routed response -> bytes on the wire.
//!
//! Run with `cargo test --test integration` (or just `cargo test`, which
//! runs these alongside the unit tests). Each test uses its own port and
//! its own generated config file, so they can run in parallel safely.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A running server instance for one test. Killed automatically when
/// dropped, even if the test panics partway through.
struct TestServer {
    // `Option` so `kill_and_collect_output` can take ownership of the
    // child out of `&mut self` without fighting the `Drop` impl below.
    child: Option<Child>,
    port: u16,
}

impl TestServer {
    fn start(config_path: &Path, port: u16) -> Self {
        let exe = env!("CARGO_BIN_EXE_localhost-server");
        let child = Command::new(exe)
            .arg(config_path)
            .current_dir(manifest_dir())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to start the server binary - did `cargo build` run first?");
        let server = TestServer {
            child: Some(child),
            port,
        };
        server.wait_until_listening();
        server
    }

    fn wait_until_listening(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        panic!(
            "server never started listening on 127.0.0.1:{} within 5s",
            self.port
        );
    }

    /// Sends raw bytes and reads the raw response. Every response in this
    /// project closes the connection afterward (`Connection: close`), so
    /// reading to EOF captures exactly one complete response.
    fn raw(&self, request: &[u8]) -> Vec<u8> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).expect("connect failed");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(request).unwrap();
        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        buf
    }

    fn get(&self, path: &str) -> Vec<u8> {
        self.raw(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
    }

    fn request(&self, method: &str, path: &str, body: &[u8]) -> Vec<u8> {
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        req.extend_from_slice(body);
        self.raw(&req)
    }

    /// Kills the process and returns whatever it had printed, so a test can
    /// assert on config-error messages without racing the still-running
    /// server for its stdout.
    fn kill_and_collect_output(&mut self) -> (String, String) {
        let mut child = self.child.take().expect("child already taken");
        let _ = child.kill();
        let output = child
            .wait_with_output()
            .expect("failed to collect process output");
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn status_line(response: &[u8]) -> String {
    String::from_utf8_lossy(response)
        .lines()
        .next()
        .unwrap_or("")
        .to_string()
}

fn header(response: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(response);
    text.lines()
        .find(|l| {
            l.to_ascii_lowercase()
                .starts_with(&format!("{}:", name.to_ascii_lowercase()))
        })
        .map(|l| l.split_once(':').unwrap().1.trim().to_string())
}

fn body_text(response: &[u8]) -> String {
    let text = String::from_utf8_lossy(response).into_owned();
    text.split("\r\n\r\n").nth(1).unwrap_or("").to_string()
}

/// Writes a config file with `{PORT}` substituted, into the OS temp
/// directory, and returns its path. Each test picks its own port so these
/// files (and the servers they start) never collide with one another.
fn write_config(name: &str, port: u16, template: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("localhost_integration_{name}_{port}.conf"));
    let text = template.replace("{PORT}", &port.to_string());
    std::fs::write(&path, text).expect("failed to write generated test config");
    path
}

// ---------------------------------------------------------------------
// Static pages, error pages, redirects, methods, uploads
// ---------------------------------------------------------------------

const BASE_CONFIG: &str = r#"
server {
    host 127.0.0.1;
    listen {PORT};
    client_max_body_size 2048;
    error_page 404 tests/fixtures/errors/404.html;

    route / {
        methods GET POST;
        root tests/fixtures/www;
        index index.html;
    }

    route /listing {
        methods GET;
        root tests/fixtures/www/listing;
        autoindex on;
    }

    route /old {
        redirect 301 /;
    }

    route /uploads {
        methods GET POST DELETE;
        root tests/fixtures/uploads;
    }
}
"#;

#[test]
fn static_page_is_served() {
    let config = write_config("static", 8970, BASE_CONFIG);
    let server = TestServer::start(&config, 8970);
    let resp = server.get("/");
    assert_eq!(status_line(&resp), "HTTP/1.1 200 OK");
    assert!(body_text(&resp).contains("INTEGRATION-TEST-HOMEPAGE"));
}

#[test]
fn missing_page_uses_the_configured_custom_404_page() {
    let config = write_config("404", 8971, BASE_CONFIG);
    let server = TestServer::start(&config, 8971);
    let resp = server.get("/this-does-not-exist");
    assert_eq!(status_line(&resp), "HTTP/1.1 404 Not Found");
    assert!(
        body_text(&resp).contains("INTEGRATION-TEST-CUSTOM-404-PAGE"),
        "expected the configured errors/404.html body, not the built-in default page"
    );
}

#[test]
fn redirect_route_answers_301_with_location() {
    let config = write_config("redirect", 8972, BASE_CONFIG);
    let server = TestServer::start(&config, 8972);
    let resp = server.get("/old");
    assert_eq!(status_line(&resp), "HTTP/1.1 301 Moved Permanently");
    assert_eq!(header(&resp, "Location").as_deref(), Some("/"));
}

#[test]
fn directory_listing_shows_both_fixture_files() {
    let config = write_config("listing", 8973, BASE_CONFIG);
    let server = TestServer::start(&config, 8973);
    let resp = server.get("/listing/");
    assert_eq!(status_line(&resp), "HTTP/1.1 200 OK");
    let body = body_text(&resp);
    assert!(body.contains("one.txt"));
    assert!(body.contains("two.txt"));
}

#[test]
fn method_not_in_the_route_config_gets_405_with_allow_header() {
    let config = write_config("405", 8974, BASE_CONFIG);
    let server = TestServer::start(&config, 8974);
    // The `/` route only lists GET and POST.
    let resp = server.request("DELETE", "/", b"");
    assert_eq!(status_line(&resp), "HTTP/1.1 405 Method Not Allowed");
    let allow = header(&resp, "Allow").unwrap_or_default();
    assert!(allow.contains("GET"));
    assert!(!allow.contains("DELETE"));
}

#[test]
fn upload_then_download_then_delete_round_trip() {
    let config = write_config("crud", 8975, BASE_CONFIG);
    let server = TestServer::start(&config, 8975);

    let create = server.request("POST", "/uploads/new.txt", b"round trip content");
    assert_eq!(status_line(&create), "HTTP/1.1 201 Created");

    let fetch = server.get("/uploads/new.txt");
    assert_eq!(status_line(&fetch), "HTTP/1.1 200 OK");
    assert_eq!(
        body_text(&fetch),
        "round trip content",
        "the uploaded content must come back byte-for-byte"
    );

    let delete = server.request("DELETE", "/uploads/new.txt", b"");
    assert_eq!(status_line(&delete), "HTTP/1.1 204 No Content");

    let gone = server.get("/uploads/new.txt");
    assert_eq!(
        status_line(&gone),
        "HTTP/1.1 404 Not Found",
        "the file should really be gone after DELETE"
    );
}

#[test]
fn body_over_the_configured_limit_is_rejected_with_413() {
    let config = write_config("limit", 8976, BASE_CONFIG);
    let server = TestServer::start(&config, 8976);
    // BASE_CONFIG sets client_max_body_size 2048.
    let big_body = vec![b'x'; 5000];
    let resp = server.request("POST", "/uploads/too_big.txt", &big_body);
    assert_eq!(status_line(&resp), "HTTP/1.1 413 Content Too Large");
}

#[test]
fn chunked_body_is_decoded_and_also_enforces_the_limit() {
    let config = write_config("chunked", 8977, BASE_CONFIG);
    let server = TestServer::start(&config, 8977);

    let ok = server.raw(b"POST /uploads/chunked.txt HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n");
    assert_eq!(status_line(&ok), "HTTP/1.1 201 Created");
    let fetch = server.get("/uploads/chunked.txt");
    assert_eq!(body_text(&fetch), "hello");

    // One chunk bigger than the 2048-byte limit must still be rejected,
    // not just over-limit Content-Length requests.
    let big_hex = format!("{:X}\r\n", 5000);
    let mut too_big = b"POST /uploads/chunked_big.txt HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    too_big.extend_from_slice(big_hex.as_bytes());
    too_big.extend(std::iter::repeat_n(b'y', 5000));
    too_big.extend_from_slice(b"\r\n0\r\n\r\n");
    let rejected = server.raw(&too_big);
    assert_eq!(status_line(&rejected), "HTTP/1.1 413 Content Too Large");

    // The 413 case never creates a file, but the successful upload above
    // did - clean it up so the fixture directory doesn't accumulate
    // generated files across test runs.
    let _ = server.request("DELETE", "/uploads/chunked.txt", b"");
}

// ---------------------------------------------------------------------
// Dynamic pages (CGI)
// ---------------------------------------------------------------------

/// Looks for a working Python interpreter so the CGI test can run anywhere
/// (the audit's Linux machine, this Windows dev machine, CI, ...). If none
/// is found, the CGI test prints a note and skips its assertions instead
/// of failing the whole suite over an environment difference.
///
/// Only absolute file paths are considered - bare command names like
/// "python3" are deliberately excluded. The config file's `cgi` directive
/// requires a real path (it checks `.is_file()` at load time, the same way
/// `config.conf` does), and on Windows "python3"/"python" can resolve
/// through an app-execution-alias stub that passes `--version` but is not
/// a usable file path, which caused this test to silently never start its
/// server (the CGI route failed config validation) before this fix.
///
/// Set the `PYTHON` environment variable to a full interpreter path to
/// override the search. On Windows, the standard per-user install folder
/// (`%LOCALAPPDATA%\Programs\Python\Python3xx\python.exe`) is also checked.
fn find_python() -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("PYTHON") {
        candidates.push(PathBuf::from(p));
    }
    candidates.push(PathBuf::from("/usr/bin/python3"));
    candidates.push(PathBuf::from("/usr/local/bin/python3"));
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = Path::new(&local).join("Programs").join("Python");
        if let Ok(entries) = std::fs::read_dir(&base) {
            let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            dirs.sort();
            dirs.reverse(); // newest version first
            candidates.extend(dirs.into_iter().map(|d| d.join("python.exe")));
        }
    }
    candidates
        .into_iter()
        .find(|c| {
            c.is_file()
                && Command::new(c)
                    .arg("--version")
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false)
        })
        .map(|c| c.to_string_lossy().into_owned())
}

#[test]
fn cgi_script_produces_dynamic_output_reflecting_the_request() {
    let Some(python) = find_python() else {
        eprintln!("skipping CGI test: no Python interpreter found on this machine");
        return;
    };
    let template = format!(
        r#"
server {{
    host 127.0.0.1;
    listen {{PORT}};
    client_max_body_size 2048;

    route /cgi {{
        methods GET POST;
        root tests/fixtures/cgi;
        cgi .py {python};
    }}
}}
"#
    );
    let config = write_config("cgi", 8978, &template);
    let server = TestServer::start(&config, 8978);

    let get_resp = server.get("/cgi/echo.py?x=1");
    assert_eq!(status_line(&get_resp), "HTTP/1.1 200 OK");
    assert!(
        body_text(&get_resp).contains("DYNAMIC:GET:x=1:"),
        "got: {}",
        body_text(&get_resp)
    );

    let post_resp = server.request("POST", "/cgi/echo.py", b"posted body");
    assert_eq!(status_line(&post_resp), "HTTP/1.1 200 OK");
    assert!(
        body_text(&post_resp).contains("DYNAMIC:POST::posted body"),
        "got: {}",
        body_text(&post_resp)
    );

    // Same script, but the body arrives chunked: the server decodes it and
    // the script must see the plain, reassembled body.
    let chunked = server.raw(b"POST /cgi/echo.py HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n6\r\nchunk-\r\n4\r\ned!!\r\n0\r\n\r\n");
    assert_eq!(status_line(&chunked), "HTTP/1.1 200 OK");
    assert!(
        body_text(&chunked).contains("DYNAMIC:POST::chunk-ed!!"),
        "got: {}",
        body_text(&chunked)
    );
}

fn cgi_config(python: &str) -> String {
    format!(
        r#"
server {{
    host 127.0.0.1;
    listen {{PORT}};

    route / {{
        methods GET;
        root tests/fixtures/www;
        index index.html;
    }}

    route /cgi {{
        methods GET POST;
        root tests/fixtures/cgi;
        cgi .py {python};
    }}
}}
"#
    )
}

#[test]
fn a_hanging_cgi_script_gets_504_and_does_not_block_other_clients() {
    let Some(python) = find_python() else {
        eprintln!("skipping CGI test: no Python interpreter found on this machine");
        return;
    };
    let config = write_config("cgi_slow", 8980, &cgi_config(&python));
    let server = TestServer::start(&config, 8980);
    let port = server.port;

    // Start the never-ending script in the background...
    let slow = std::thread::spawn(move || {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        stream
            .write_all(b"GET /cgi/slow.py HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut buf = Vec::new();
        let _ = stream.read_to_end(&mut buf);
        buf
    });
    std::thread::sleep(Duration::from_millis(500));

    // ...and while it runs, a normal page must still come back quickly.
    let started = Instant::now();
    let page = server.get("/");
    assert_eq!(status_line(&page), "HTTP/1.1 200 OK");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "static page took {:?} while a CGI script was running",
        started.elapsed()
    );

    // The hanging script itself is killed and answered with 504.
    let slow_resp = slow.join().unwrap();
    assert_eq!(status_line(&slow_resp), "HTTP/1.1 504 Gateway Timeout");
}

#[test]
fn large_cgi_output_comes_back_complete() {
    let Some(python) = find_python() else {
        eprintln!("skipping CGI test: no Python interpreter found on this machine");
        return;
    };
    let config = write_config("cgi_big", 8981, &cgi_config(&python));
    let server = TestServer::start(&config, 8981);
    let resp = server.get("/cgi/big.py");
    assert_eq!(status_line(&resp), "HTTP/1.1 200 OK");
    assert_eq!(body_text(&resp).len(), 300_000);
}

// ---------------------------------------------------------------------
// Bad configuration files
// ---------------------------------------------------------------------

#[test]
fn conflicting_config_is_reported_and_the_valid_block_still_runs() {
    let config = manifest_dir().join("config.conflict-example.conf");
    assert!(
        config.is_file(),
        "expected config.conflict-example.conf to exist at the repo root"
    );

    // This file's first working server block listens on port 9090 (see the
    // file's own comments). It is not parameterized by {PORT} since it is
    // the project's committed proof file for this exact scenario.
    let mut server = TestServer::start(&config, 9090);
    let resp = server.get("/");
    assert_eq!(
        status_line(&resp),
        "HTTP/1.1 200 OK",
        "the surviving, valid server block should still answer requests"
    );

    let (_stdout, stderr) = server.kill_and_collect_output();
    assert!(
        stderr.contains("conflicts"),
        "expected a conflict error to be printed, got:\n{stderr}"
    );
    assert!(
        stderr.contains("rejected, continuing with"),
        "expected confirmation that valid blocks kept running, got:\n{stderr}"
    );
}

#[test]
fn a_malformed_request_gets_400_and_the_server_keeps_working() {
    let config = write_config("malformed", 8979, BASE_CONFIG);
    let server = TestServer::start(&config, 8979);

    let garbage = server.raw(b"NOT A REQUEST AT ALL\r\n\r\n");
    assert_eq!(status_line(&garbage), "HTTP/1.1 400 Bad Request");

    // The server must still be healthy afterward, not just the bad request.
    let followup = server.get("/");
    assert_eq!(status_line(&followup), "HTTP/1.1 200 OK");
}
