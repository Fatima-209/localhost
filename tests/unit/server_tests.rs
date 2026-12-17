//! Unit tests for src/server.rs: routing and status codes, no sockets needed.

use super::*;
use crate::config;

fn server_with(extra_routes: &str) -> ServerConfig {
    let text = format!(
        "server {{\n listen 8080;\n\
         route / {{ methods GET POST; root www; index index.html; }}\n\
         route /gallery {{ methods GET; root www/gallery; }}\n\
         route /uploads {{ methods GET POST DELETE; root www/uploads; }}\n\
         route /old-page {{ redirect 301 /; }}\n\
         {extra_routes}\n}}\n"
    );
    let (mut cfg, errors) = config::parse(&text);
    assert!(errors.is_empty(), "test config rejected: {errors:?}");
    cfg.servers.remove(0)
}

fn request(method: &str, path: &str) -> Request {
    Request {
        method: method.to_string(),
        target: path.to_string(),
        path: path.to_string(),
        query: String::new(),
        version: "HTTP/1.1".to_string(),
        headers: vec![("Host".to_string(), "localhost".to_string())],
        body: Vec::new(),
    }
}

/// The status code `dispatch` would answer with.
fn status_of(server: &ServerConfig, method: &str, path: &str) -> u16 {
    match dispatch(server, &request(method, path)) {
        Reply::Now(bytes) => String::from_utf8_lossy(&bytes)[9..12].parse().unwrap(),
        Reply::Cgi(_) => panic!("expected an immediate response, not a CGI run"),
    }
}

#[test]
fn existing_file_is_200() {
    assert_eq!(status_of(&server_with(""), "GET", "/"), 200);
    assert_eq!(status_of(&server_with(""), "GET", "/index.html"), 200);
}

#[test]
fn missing_file_is_404() {
    assert_eq!(
        status_of(&server_with(""), "GET", "/no-such-page.html"),
        404
    );
}

#[test]
fn deleting_a_missing_file_is_404() {
    assert_eq!(
        status_of(&server_with(""), "DELETE", "/uploads/no-such-file.txt"),
        404
    );
}

#[test]
fn method_not_listed_for_the_route_is_405() {
    // "/" only allows GET and POST.
    assert_eq!(status_of(&server_with(""), "DELETE", "/index.html"), 405);
    // A method the server doesn't know at all.
    assert_eq!(status_of(&server_with(""), "PATCH", "/"), 405);
}

#[test]
fn directory_without_index_and_without_listing_is_403() {
    assert_eq!(status_of(&server_with(""), "GET", "/gallery/"), 403);
}

#[test]
fn escaping_the_root_with_dot_dot_is_403() {
    assert_eq!(status_of(&server_with(""), "GET", "/../Cargo.toml"), 403);
}

#[test]
fn redirect_route_answers_301_with_location() {
    let server = server_with("");
    let Reply::Now(bytes) = dispatch(&server, &request("GET", "/old-page")) else {
        panic!("expected a redirect")
    };
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.starts_with("HTTP/1.1 301"));
    assert!(text.contains("\r\nLocation: /\r\n"));
}

#[test]
fn request_maps_to_the_right_file_under_the_route_root() {
    let server = server_with("");
    let (route, _, fs_path) = resolve_target(&server, &request("GET", "/uploads/sample.txt"))
        .ok()
        .unwrap();
    assert_eq!(route.path, "/uploads");
    assert_eq!(fs_path, Path::new("www/uploads").join("sample.txt"));
}

#[test]
fn cgi_extension_maps_to_its_interpreter() {
    // The `cgi` directive checks that the interpreter file exists, so
    // use this test binary itself as a stand-in interpreter.
    let fake_interpreter = std::env::current_exe().unwrap();
    let server = server_with(&format!(
        "route /cgi-bin {{ methods GET POST; root cgi-bin; cgi .py {}; }}",
        fake_interpreter.display()
    ));

    let (route, _, script) = resolve_target(&server, &request("GET", "/cgi-bin/hello.py"))
        .ok()
        .unwrap();
    assert_eq!(cgi_interpreter(route, &script), Some(&fake_interpreter));

    // A file without a cgi rule for its extension is not run as CGI.
    let (route, _, other) = resolve_target(&server, &request("GET", "/cgi-bin/notes.txt"))
        .ok()
        .unwrap();
    assert_eq!(cgi_interpreter(route, &other), None);
}

#[test]
fn cgi_output_headers_become_the_response_status_and_type() {
    let out = parse_cgi_output(b"Status: 201 Created\r\nContent-Type: text/plain\r\n\r\nhi");
    let text = String::from_utf8_lossy(&out);
    assert!(text.starts_with("HTTP/1.1 201 Created"));
    assert!(text.contains("Content-Type: text/plain\r\n"));
    assert!(text.ends_with("\r\n\r\nhi"));
}
