//! Unit tests for src/http.rs

use super::*;

/// Runs both parsing steps; Err(None) = incomplete, Err(Some(code)) = error status.
fn try_parse(buf: &[u8], max_body: u64) -> Result<(Request, usize), Option<u16>> {
    let head = match parse_head(buf) {
        HeadOutcome::Incomplete => return Err(None),
        HeadOutcome::TooLarge => return Err(Some(413)),
        HeadOutcome::Invalid => return Err(Some(400)),
        HeadOutcome::Parsed(h) => h,
    };
    match read_body(buf, &head, max_body) {
        BodyOutcome::Incomplete => Err(None),
        BodyOutcome::TooLarge => Err(Some(413)),
        BodyOutcome::Invalid => Err(Some(400)),
        BodyOutcome::Done { body, consumed } => Ok((
            Request {
                method: head.method,
                target: head.target,
                path: head.path,
                query: head.query,
                version: head.version,
                headers: head.headers,
                body,
            },
            consumed,
        )),
    }
}

#[test]
fn parses_simple_get() {
    let raw = b"GET /index.html HTTP/1.1\r\nHost: localhost\r\n\r\n";
    let (request, consumed) = try_parse(raw, 1024).expect("expected a complete parse");
    assert_eq!(request.method, "GET");
    assert_eq!(request.path, "/index.html");
    assert_eq!(consumed, raw.len());
    assert!(request.body.is_empty());
}

#[test]
fn parses_query_string() {
    let raw = b"GET /search?q=rust HTTP/1.1\r\nHost: localhost\r\n\r\n";
    let (request, _) = try_parse(raw, 1024).expect("expected a complete parse");
    assert_eq!(request.path, "/search");
    assert_eq!(request.query, "q=rust");
}

#[test]
fn incomplete_headers_wait_for_more_bytes() {
    let raw = b"GET / HTTP/1.1\r\nHost: localhost\r\n";
    assert!(matches!(try_parse(raw, 1024), Err(None)));
}

#[test]
fn parses_post_with_content_length_body() {
    let raw = b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 5\r\n\r\nhello";
    let (request, consumed) = try_parse(raw, 1024).expect("expected a complete parse");
    assert_eq!(request.method, "POST");
    assert_eq!(request.body, b"hello");
    assert_eq!(consumed, raw.len());
}

#[test]
fn waits_for_full_body_before_completing() {
    let raw = b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 10\r\n\r\nhello";
    assert!(matches!(try_parse(raw, 1024), Err(None)));
}

#[test]
fn body_over_limit_is_rejected() {
    let raw = b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 999999\r\n\r\n";
    assert!(matches!(try_parse(raw, 1024), Err(Some(413))));
}

#[test]
fn parses_chunked_body() {
    let raw = b"POST /upload HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
    let (request, consumed) = try_parse(raw, 1024).expect("expected a complete chunked parse");
    assert_eq!(request.body, b"hello world");
    assert_eq!(consumed, raw.len());
}

#[test]
fn incomplete_chunked_body_waits() {
    let raw =
        b"POST /upload HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel";
    assert!(matches!(try_parse(raw, 1024), Err(None)));
}

#[test]
fn chunked_body_over_limit_is_rejected() {
    let raw = b"POST /upload HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\nA\r\n0123456789\r\n0\r\n\r\n";
    assert!(matches!(try_parse(raw, 5), Err(Some(413))));
}

#[test]
fn malformed_request_line_is_bad_request() {
    let raw = b"NOT A REQUEST\r\n\r\n";
    assert!(matches!(try_parse(raw, 1024), Err(Some(400))));
}

#[test]
fn header_without_colon_is_bad_request() {
    let raw = b"GET / HTTP/1.1\r\nBrokenHeader\r\n\r\n";
    assert!(matches!(try_parse(raw, 1024), Err(Some(400))));
}

#[test]
fn http11_request_without_host_is_bad_request() {
    let raw = b"GET / HTTP/1.1\r\nAccept: */*\r\n\r\n";
    assert!(matches!(try_parse(raw, 1024), Err(Some(400))));
}

#[test]
fn parses_delete_request() {
    let raw = b"DELETE /uploads/a.txt HTTP/1.1\r\nHost: localhost\r\n\r\n";
    let (request, _) = try_parse(raw, 1024).expect("expected a complete parse");
    assert_eq!(request.method, "DELETE");
    assert_eq!(request.path, "/uploads/a.txt");
}

#[test]
fn invalid_chunk_size_is_bad_request() {
    let raw = b"POST / HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\nZZ\r\nhello\r\n0\r\n\r\n";
    assert!(matches!(try_parse(raw, 1024), Err(Some(400))));
}

#[test]
fn host_header_strips_port() {
    let raw = b"GET / HTTP/1.1\r\nHost: example.com:8080\r\n\r\n";
    let head = match parse_head(raw) {
        HeadOutcome::Parsed(h) => h,
        _ => panic!("expected parsed head"),
    };
    assert_eq!(head.host(), "example.com");
}

#[test]
fn oversized_headers_are_rejected() {
    let mut raw = b"GET / HTTP/1.1\r\n".to_vec();
    raw.extend(std::iter::repeat_n(b'X', MAX_HEADER_SIZE + 1));
    assert!(matches!(parse_head(&raw), HeadOutcome::TooLarge));
}

#[test]
fn parses_cookie_header_with_multiple_pairs() {
    let pairs = parse_cookie_header("session_id=abc123; theme=dark");
    assert_eq!(
        pairs,
        vec![
            ("session_id".to_string(), "abc123".to_string()),
            ("theme".to_string(), "dark".to_string())
        ]
    );
}

#[test]
fn parses_single_cookie() {
    let pairs = parse_cookie_header("session_id=abc123");
    assert_eq!(
        pairs,
        vec![("session_id".to_string(), "abc123".to_string())]
    );
}

#[test]
fn with_headers_inserts_right_after_the_status_line() {
    let base = response(200, "text/plain", b"hi", &[]);
    let out = with_headers(
        base,
        &[(
            "Set-Cookie".to_string(),
            "session_id=abc; Path=/".to_string(),
        )],
    );
    let text = String::from_utf8_lossy(&out);
    let mut lines = text.split("\r\n");
    assert_eq!(lines.next().unwrap(), "HTTP/1.1 200 OK");
    assert_eq!(lines.next().unwrap(), "Set-Cookie: session_id=abc; Path=/");
    assert!(text.ends_with("hi"));
}

#[test]
fn with_headers_is_a_no_op_for_an_empty_list() {
    let base = response(200, "text/plain", b"hi", &[]);
    let out = with_headers(base.clone(), &[]);
    assert_eq!(base, out);
}
