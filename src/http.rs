//! HTTP parsing (bytes -> request) and response building (status + body -> bytes).
//! Parsing is in two steps: headers first (to learn the Host, and so the body
//! limit), then the body.

use std::path::Path;

/// Max size of the request line + headers (413 if bigger).
pub const MAX_HEADER_SIZE: usize = 16 * 1024;

pub struct Head {
    pub method: String,
    pub target: String,
    pub path: String,
    pub query: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    /// Where the body starts in the buffer.
    pub header_end: usize,
}

impl Head {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn host(&self) -> &str {
        self.header("Host")
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("")
    }

    pub fn is_chunked(&self) -> bool {
        self.header("Transfer-Encoding")
            .map(|v| v.to_ascii_lowercase().contains("chunked"))
            .unwrap_or(false)
    }

    pub fn content_length(&self) -> Result<u64, ()> {
        match self.header("Content-Length") {
            Some(v) => v.trim().parse().map_err(|_| ()),
            None => Ok(0),
        }
    }
}

pub struct Request {
    pub method: String,
    pub target: String,
    pub path: String,
    pub query: String,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub enum HeadOutcome {
    Incomplete,
    /// Headers alone exceeded `MAX_HEADER_SIZE`.
    TooLarge,
    Invalid,
    Parsed(Head),
}

/// Reads the request line and headers only.
pub fn parse_head(buf: &[u8]) -> HeadOutcome {
    let Some(header_end) = find_header_end(buf) else {
        return if buf.len() > MAX_HEADER_SIZE {
            HeadOutcome::TooLarge
        } else {
            HeadOutcome::Incomplete
        };
    };
    if header_end > MAX_HEADER_SIZE {
        return HeadOutcome::TooLarge;
    }
    let head = match std::str::from_utf8(&buf[..header_end]) {
        Ok(s) => s,
        Err(_) => return HeadOutcome::Invalid,
    };
    let mut lines = head.split("\r\n");
    let Some(request_line) = lines.next() else {
        return HeadOutcome::Invalid;
    };
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return HeadOutcome::Invalid;
    };
    if parts.next().is_some() || !version.starts_with("HTTP/1.") {
        return HeadOutcome::Invalid;
    }
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) {
        return HeadOutcome::Invalid;
    }

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            return HeadOutcome::Invalid;
        };
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    // HTTP/1.1 requires a Host header (nginx answers 400 without one).
    if version == "HTTP/1.1" && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("Host")) {
        return HeadOutcome::Invalid;
    }

    let path = target.split('?').next().unwrap_or("/").to_string();
    let query = target
        .split_once('?')
        .map(|(_, q)| q.to_string())
        .unwrap_or_default();

    HeadOutcome::Parsed(Head {
        method: method.to_string(),
        target: target.to_string(),
        path,
        query,
        version: version.to_string(),
        headers,
        header_end,
    })
}

pub enum BodyOutcome {
    Incomplete,
    TooLarge,
    Invalid,
    Done {
        body: Vec<u8>,
        /// Bytes used by the whole request (used by tests).
        #[allow(dead_code)]
        consumed: usize,
    },
}

/// Reads the body (Content-Length or chunked) and enforces the size limit.
pub fn read_body(buf: &[u8], head: &Head, max_body: u64) -> BodyOutcome {
    let body_start = head.header_end + 4;
    if head.is_chunked() {
        match decode_chunked(&buf[body_start..], max_body) {
            ChunkedOutcome::Incomplete => BodyOutcome::Incomplete,
            ChunkedOutcome::TooLarge => BodyOutcome::TooLarge,
            ChunkedOutcome::Invalid => BodyOutcome::Invalid,
            ChunkedOutcome::Done { body, used } => BodyOutcome::Done {
                body,
                consumed: body_start + used,
            },
        }
    } else {
        let Ok(content_length) = head.content_length() else {
            return BodyOutcome::Invalid;
        };
        if content_length > max_body {
            return BodyOutcome::TooLarge;
        }
        let available = buf.len().saturating_sub(body_start) as u64;
        if available < content_length {
            return BodyOutcome::Incomplete;
        }
        let end = body_start + content_length as usize;
        BodyOutcome::Done {
            body: buf[body_start..end].to_vec(),
            consumed: end,
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

enum ChunkedOutcome {
    Incomplete,
    TooLarge,
    Invalid,
    Done { body: Vec<u8>, used: usize },
}

/// Chunked body: pieces of "size in hex, then data", ending with a 0-size chunk.
fn decode_chunked(data: &[u8], max_body: u64) -> ChunkedOutcome {
    let mut body = Vec::new();
    let mut pos = 0usize;
    loop {
        let Some(line_end) = data[pos..].windows(2).position(|w| w == b"\r\n") else {
            return ChunkedOutcome::Incomplete;
        };
        let size_line = &data[pos..pos + line_end];
        let size_str = std::str::from_utf8(size_line)
            .ok()
            .and_then(|s| s.split(';').next())
            .unwrap_or("");
        let Ok(size) = usize::from_str_radix(size_str.trim(), 16) else {
            return ChunkedOutcome::Invalid;
        };
        pos += line_end + 2;
        if size == 0 {
            // Skip optional trailer headers.
            return match data[pos..].windows(4).position(|w| w == b"\r\n\r\n") {
                Some(p) => ChunkedOutcome::Done {
                    body,
                    used: pos + p + 4,
                },
                None => match data[pos..].windows(2).position(|w| w == b"\r\n") {
                    Some(p) => ChunkedOutcome::Done {
                        body,
                        used: pos + p + 2,
                    },
                    None => ChunkedOutcome::Incomplete,
                },
            };
        }
        // Check the limit before waiting for the chunk, so a huge chunk is refused early.
        if body.len() as u64 + size as u64 > max_body {
            return ChunkedOutcome::TooLarge;
        }
        if pos + size + 2 > data.len() {
            return ChunkedOutcome::Incomplete;
        }
        body.extend_from_slice(&data[pos..pos + size]);
        pos += size;
        if &data[pos..pos + 2] != b"\r\n" {
            return ChunkedOutcome::Invalid;
        }
        pos += 2;
    }
}

pub fn content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

pub fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Content Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

fn default_error_body(code: u16) -> String {
    let reason = status_reason(code);
    let text = match code {
        400 => "The request is malformed.",
        403 => "Access to this resource is forbidden.",
        404 => "The requested resource was not found.",
        405 => "This method is not allowed for this resource.",
        408 => "The server timed out waiting for the request.",
        413 => "The request is larger than this server accepts.",
        501 => "This feature is not implemented.",
        504 => "A script this server depends on did not finish in time.",
        _ => "The server encountered an error.",
    };
    format!(
        "<!doctype html><html><head><title>{code} {reason}</title></head>\
         <body><h1>{code} {reason}</h1><p>{text}</p></body></html>"
    )
}

/// Error response: the custom page from the config if set, else a built-in page.
pub fn error_response(
    code: u16,
    custom_pages: &std::collections::HashMap<u16, std::path::PathBuf>,
    extra: &[(&str, String)],
) -> Vec<u8> {
    let body = custom_pages
        .get(&code)
        .and_then(|p| std::fs::read(p).ok())
        .unwrap_or_else(|| default_error_body(code).into_bytes());
    response(code, "text/html; charset=utf-8", &body, extra)
}

pub fn response(code: u16, content_type: &str, body: &[u8], extra: &[(&str, String)]) -> Vec<u8> {
    let reason = status_reason(code);
    let mut out = format!(
        "HTTP/1.1 {code} {reason}\r\nServer: localhost-rust\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    )
    .into_bytes();
    for (k, v) in extra {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

/// Adds headers (e.g. Set-Cookie) right after the status line.
pub fn with_headers(response: Vec<u8>, extra: &[(String, String)]) -> Vec<u8> {
    if extra.is_empty() {
        return response;
    }
    let Some(status_line_end) = response
        .windows(2)
        .position(|w| w == b"\r\n")
        .map(|p| p + 2)
    else {
        return response;
    };
    let mut out = Vec::with_capacity(response.len() + extra.len() * 32);
    out.extend_from_slice(&response[..status_line_end]);
    for (k, v) in extra {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(&response[status_line_end..]);
    out
}

/// Splits `a=1; b=2` into (name, value) pairs.
pub fn parse_cookie_header(value: &str) -> Vec<(String, String)> {
    value
        .split(';')
        .filter_map(|pair| {
            pair.trim()
                .split_once('=')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        })
        .collect()
}

#[cfg(test)]
#[path = "../tests/unit/http_tests.rs"]
mod tests;
