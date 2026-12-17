//! Reads and validates the config file (nginx-like `server { route { } }` blocks).
//! Each server block is checked on its own: a broken one is skipped, the rest still run.

use std::collections::HashMap;
use std::fmt;
use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;

/// Highest allowed client_max_body_size, to catch typos.
const MAX_BODY_SIZE_BOUND: u64 = 100 * 1024 * 1024; // 100 MiB

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Get,
    Post,
    Delete,
}

impl FromStr for Method {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        match s.to_ascii_uppercase().as_str() {
            "GET" => Ok(Method::Get),
            "POST" => Ok(Method::Post),
            "DELETE" => Ok(Method::Delete),
            _ => Err(()),
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Delete => "DELETE",
        })
    }
}

#[derive(Debug, Clone)]
pub struct RouteConfig {
    /// URL prefix this route matches, e.g. "/" or "/uploads".
    pub path: String,
    pub methods: Vec<Method>,
    pub root: Option<PathBuf>,
    pub index: Option<String>,
    pub redirect: Option<(u16, String)>,
    /// file extension (with leading dot, e.g. ".py") -> interpreter path
    pub cgi: HashMap<String, PathBuf>,
    pub autoindex: bool,
}

impl RouteConfig {
    pub fn allows(&self, m: Method) -> bool {
        self.methods.contains(&m)
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: IpAddr,
    pub ports: Vec<u16>,
    pub server_names: Vec<String>,
    pub error_pages: HashMap<u16, PathBuf>,
    pub client_max_body_size: u64,
    pub routes: Vec<RouteConfig>,
    /// Line of `server {` in the file, for error messages.
    pub source_line: usize,
}

impl ServerConfig {
    /// Longest matching route prefix wins (`/uploads/a` -> `/uploads`, not `/`).
    pub fn match_route(&self, request_path: &str) -> Option<&RouteConfig> {
        self.routes
            .iter()
            .filter(|r| {
                request_path == r.path
                    || request_path.starts_with(&r.path)
                        && (r.path.ends_with('/') || request_path[r.path.len()..].starts_with('/'))
            })
            .max_by_key(|r| r.path.len())
    }
}

pub struct Config {
    pub servers: Vec<ServerConfig>,
}

impl Config {
    /// Every distinct (host, port) that needs a listening socket.
    pub fn listen_targets(&self) -> Vec<(IpAddr, u16)> {
        let mut targets = Vec::new();
        for s in &self.servers {
            for &port in &s.ports {
                let t = (s.host, port);
                if !targets.contains(&t) {
                    targets.push(t);
                }
            }
        }
        targets
    }

    /// Picks the server block by Host header; falls back to the first block on that port.
    pub fn resolve<'a>(
        &'a self,
        host: IpAddr,
        port: u16,
        server_name: &str,
    ) -> Option<&'a ServerConfig> {
        let candidates: Vec<&ServerConfig> = self
            .servers
            .iter()
            .filter(|s| s.host == host && s.ports.contains(&port))
            .collect();
        let name = server_name.to_ascii_lowercase();
        candidates
            .iter()
            .find(|s| s.server_names.iter().any(|n| n.eq_ignore_ascii_case(&name)))
            .or_else(|| candidates.first())
            .copied()
    }
}

/// A config problem, with its line number.
#[derive(Debug)]
pub struct ConfigError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// Loads the file. Returns the valid servers and the errors found.
pub fn load(path: &std::path::Path) -> std::io::Result<(Config, Vec<ConfigError>)> {
    let text = std::fs::read_to_string(path)?;
    Ok(parse(&text))
}

pub fn parse(text: &str) -> (Config, Vec<ConfigError>) {
    let tokens = tokenize(text);
    let mut errors = Vec::new();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            Tok::Word(w, line) if w == "server" => {
                let block_start_line = *line;
                i += 1;
                match expect_open(&tokens, &mut i) {
                    Ok(()) => match read_block(&tokens, &mut i) {
                        Ok(stmts) => blocks.push((block_start_line, stmts)),
                        Err(e) => {
                            errors.push(e);
                            skip_to_matching_close(&tokens, &mut i);
                        }
                    },
                    Err(e) => errors.push(e),
                }
            }
            Tok::Word(w, line) => {
                errors.push(ConfigError {
                    line: *line,
                    message: format!(
                        "unexpected top-level directive '{w}', only 'server' blocks are allowed"
                    ),
                });
                i += 1;
            }
            Tok::Open(line) | Tok::Close(line) => {
                errors.push(ConfigError {
                    line: *line,
                    message: "unexpected '{' or '}'".to_string(),
                });
                i += 1;
            }
        }
    }

    let mut servers = Vec::new();
    // (host, port, server_name) -> line of the block that already uses it
    let mut claimed: HashMap<(IpAddr, u16, String), usize> = HashMap::new();
    for (line, stmts) in blocks {
        match build_server(line, &stmts) {
            Ok(server) => {
                if let Some(conflict) = find_conflict(&server, &claimed) {
                    errors.push(conflict);
                    continue;
                }
                for &port in &server.ports {
                    let names: Vec<String> = if server.server_names.is_empty() {
                        vec![String::new()]
                    } else {
                        server
                            .server_names
                            .iter()
                            .map(|n| n.to_ascii_lowercase())
                            .collect()
                    };
                    for name in names {
                        claimed.insert((server.host, port, name), server.source_line);
                    }
                }
                servers.push(server);
            }
            Err(e) => errors.push(e),
        }
    }

    (Config { servers }, errors)
}

fn find_conflict(
    server: &ServerConfig,
    claimed: &HashMap<(IpAddr, u16, String), usize>,
) -> Option<ConfigError> {
    for &port in &server.ports {
        let names: Vec<String> = if server.server_names.is_empty() {
            vec![String::new()]
        } else {
            server
                .server_names
                .iter()
                .map(|n| n.to_ascii_lowercase())
                .collect()
        };
        for name in &names {
            if let Some(&other_line) = claimed.get(&(server.host, port, name.clone())) {
                let who = if name.is_empty() {
                    "as the default server (no server_name)".to_string()
                } else {
                    format!("for server_name '{name}'")
                };
                return Some(ConfigError {
                    line: server.source_line,
                    message: format!(
                        "server block conflicts with the block starting at line {other_line}: both listen on {}:{} {who}",
                        server.host, port
                    ),
                });
            }
        }
    }
    None
}

// ---- Tokenizer: cut the text into words, `{` and `}` ----

#[derive(Debug, Clone)]
enum Tok {
    Word(String, usize),
    Open(usize),
    Close(usize),
}

fn tokenize(text: &str) -> Vec<Tok> {
    let mut tokens = Vec::new();
    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = match raw_line.find('#') {
            Some(p) => &raw_line[..p],
            None => raw_line,
        };
        let mut current = String::new();
        for ch in line.chars() {
            match ch {
                '{' | '}' | ';' => {
                    let trimmed = current.trim();
                    if !trimmed.is_empty() {
                        tokens.push(Tok::Word(trimmed.to_string(), line_no));
                    }
                    current.clear();
                    if ch == '{' {
                        tokens.push(Tok::Open(line_no));
                    } else if ch == '}' {
                        tokens.push(Tok::Close(line_no));
                    }
                    // ';' just ends a statement, nothing to push for it.
                }
                _ => current.push(ch),
            }
        }
        let trimmed = current.trim();
        if !trimmed.is_empty() {
            tokens.push(Tok::Word(trimmed.to_string(), line_no));
        }
    }
    tokens
}

fn expect_open(tokens: &[Tok], i: &mut usize) -> Result<(), ConfigError> {
    match tokens.get(*i) {
        Some(Tok::Open(_)) => {
            *i += 1;
            Ok(())
        }
        Some(Tok::Word(_, line)) | Some(Tok::Close(line)) => Err(ConfigError {
            line: *line,
            message: "expected '{' to open a block".to_string(),
        }),
        None => Err(ConfigError {
            line: 0,
            message: "unexpected end of file, expected '{'".to_string(),
        }),
    }
}

/// Reads directives and nested blocks until the matching `}`.
enum Stmt {
    Directive(String, usize),
    Block(String, usize, Vec<Stmt>),
}

fn read_block(tokens: &[Tok], i: &mut usize) -> Result<Vec<Stmt>, ConfigError> {
    let mut stmts = Vec::new();
    loop {
        match tokens.get(*i) {
            Some(Tok::Close(_)) => {
                *i += 1;
                return Ok(stmts);
            }
            Some(Tok::Word(w, line)) => {
                let w = w.clone();
                let line = *line;
                *i += 1;
                if matches!(tokens.get(*i), Some(Tok::Open(_))) {
                    *i += 1;
                    let inner = read_block(tokens, i)?;
                    stmts.push(Stmt::Block(w, line, inner));
                } else {
                    stmts.push(Stmt::Directive(w, line));
                }
            }
            Some(Tok::Open(line)) => {
                return Err(ConfigError {
                    line: *line,
                    message: "unexpected '{'".to_string(),
                });
            }
            None => {
                return Err(ConfigError {
                    line: 0,
                    message: "unexpected end of file, missing '}'".to_string(),
                });
            }
        }
    }
}

/// Skips the rest of a broken block so parsing can continue.
fn skip_to_matching_close(tokens: &[Tok], i: &mut usize) {
    let mut depth = 1usize;
    while *i < tokens.len() && depth > 0 {
        match &tokens[*i] {
            Tok::Open(_) => depth += 1,
            Tok::Close(_) => depth -= 1,
            Tok::Word(..) => {}
        }
        *i += 1;
    }
}

// ---- Validation: turn statements into a checked ServerConfig ----

fn build_server(block_line: usize, stmts: &[Stmt]) -> Result<ServerConfig, ConfigError> {
    let mut host: IpAddr = IpAddr::from([0, 0, 0, 0]);
    let mut ports: Vec<u16> = Vec::new();
    let mut server_names = Vec::new();
    let mut error_pages = HashMap::new();
    let mut client_max_body_size: u64 = 1024 * 1024; // 1 MiB default
    let mut routes = Vec::new();

    for stmt in stmts {
        match stmt {
            Stmt::Directive(text, line) => {
                let mut parts = text.split_whitespace();
                let key = parts.next().unwrap_or("");
                let args: Vec<&str> = parts.collect();
                match key {
                    "host" => {
                        let Some(v) = args.first() else {
                            return err(*line, "'host' needs a value, e.g. 'host 0.0.0.0;'");
                        };
                        host = v.parse().map_err(|_| {
                            cfg_err(*line, format!("'{v}' is not a valid IP address"))
                        })?;
                    }
                    "listen" => {
                        let Some(v) = args.first() else {
                            return err(*line, "'listen' needs a port number, e.g. 'listen 8080;'");
                        };
                        let port: u16 = v.parse().map_err(|_| {
                            cfg_err(*line, format!("'{v}' is not a valid port (1-65535)"))
                        })?;
                        if port == 0 {
                            return err(*line, "port 0 is not a valid port to listen on");
                        }
                        if ports.contains(&port) {
                            return err(
                                *line,
                                format!("port {port} is listed twice in the same server block"),
                            );
                        }
                        ports.push(port);
                    }
                    "server_name" => {
                        server_names.extend(args.iter().map(|s| s.to_string()));
                    }
                    "client_max_body_size" => {
                        let Some(v) = args.first() else {
                            return err(*line, "'client_max_body_size' needs a byte count");
                        };
                        let size: u64 = v.parse().map_err(|_| {
                            cfg_err(*line, format!("'{v}' is not a valid byte count"))
                        })?;
                        if size == 0 || size > MAX_BODY_SIZE_BOUND {
                            return err(
                                *line,
                                format!(
                                    "client_max_body_size {size} is out of bounds (must be between 1 and {MAX_BODY_SIZE_BOUND} bytes)"
                                ),
                            );
                        }
                        client_max_body_size = size;
                    }
                    "error_page" => {
                        if args.len() != 2 {
                            return err(
                                *line,
                                "'error_page' needs a status code and a file path, e.g. 'error_page 404 errors/404.html;'",
                            );
                        }
                        let code: u16 = args[0].parse().map_err(|_| {
                            cfg_err(*line, format!("'{}' is not a valid status code", args[0]))
                        })?;
                        let path = PathBuf::from(args[1]);
                        if !path.is_file() {
                            return err(
                                *line,
                                format!(
                                    "error page path '{}' does not exist or is not a file",
                                    path.display()
                                ),
                            );
                        }
                        error_pages.insert(code, path);
                    }
                    "" => {}
                    other => {
                        return err(
                            *line,
                            format!("unknown directive '{other}' in server block"),
                        );
                    }
                }
            }
            Stmt::Block(name, line, inner) => {
                if name.starts_with("route") {
                    let route_path = name
                        .split_once(char::is_whitespace)
                        .map(|(_, p)| p)
                        .unwrap_or("")
                        .trim();
                    if route_path.is_empty() || !route_path.starts_with('/') {
                        return err(
                            *line,
                            "route needs a path starting with '/', e.g. 'route /uploads {'",
                        );
                    }
                    routes.push(build_route(route_path.to_string(), *line, inner)?);
                } else {
                    return err(
                        *line,
                        format!("unknown block '{name}' in server block, expected 'route <path>'"),
                    );
                }
            }
        }
    }

    if ports.is_empty() {
        return err(
            block_line,
            "server block has no 'listen' directive, needs at least one port",
        );
    }
    if routes.is_empty() {
        return err(
            block_line,
            "server block has no routes, add at least a 'route /' block",
        );
    }

    Ok(ServerConfig {
        host,
        ports,
        server_names,
        error_pages,
        client_max_body_size,
        routes,
        source_line: block_line,
    })
}

fn build_route(
    path: String,
    block_line: usize,
    stmts: &[Stmt],
) -> Result<RouteConfig, ConfigError> {
    let mut methods = Vec::new();
    let mut root = None;
    let mut index = None;
    let mut redirect = None;
    let mut cgi = HashMap::new();
    let mut autoindex = false;

    for stmt in stmts {
        let Stmt::Directive(text, line) = stmt else {
            let (name, line) = match stmt {
                Stmt::Block(n, l, _) => (n.clone(), *l),
                _ => unreachable!(),
            };
            return err(
                line,
                format!("unexpected nested block '{name}' inside a route"),
            );
        };
        let mut parts = text.split_whitespace();
        let key = parts.next().unwrap_or("");
        let args: Vec<&str> = parts.collect();
        match key {
            "methods" => {
                for a in &args {
                    let m: Method = a.parse().map_err(|_| {
                        cfg_err(
                            *line,
                            format!("'{a}' is not a supported method (use GET, POST or DELETE)"),
                        )
                    })?;
                    if !methods.contains(&m) {
                        methods.push(m);
                    }
                }
            }
            "root" => {
                let Some(v) = args.first() else {
                    return err(*line, "'root' needs a directory path");
                };
                let p = PathBuf::from(v);
                if !p.is_dir() {
                    return err(
                        *line,
                        format!(
                            "root path '{}' does not exist or is not a directory",
                            p.display()
                        ),
                    );
                }
                root = Some(p);
            }
            "index" => {
                let Some(v) = args.first() else {
                    return err(*line, "'index' needs a file name");
                };
                index = Some(v.to_string());
            }
            "redirect" => match args.len() {
                1 => redirect = Some((302, args[0].to_string())),
                2 => {
                    let code: u16 = args[0].parse().map_err(|_| {
                        cfg_err(
                            *line,
                            format!("'{}' is not a valid redirect status code", args[0]),
                        )
                    })?;
                    redirect = Some((code, args[1].to_string()));
                }
                _ => {
                    return err(
                        *line,
                        "'redirect' needs a target, and optionally a status code, e.g. 'redirect 301 /new;'",
                    );
                }
            },
            "cgi" => {
                if args.len() != 2 {
                    return err(
                        *line,
                        "'cgi' needs an extension and an interpreter path, e.g. 'cgi .py /usr/bin/python3;'",
                    );
                }
                let ext = if args[0].starts_with('.') {
                    args[0].to_string()
                } else {
                    format!(".{}", args[0])
                };
                let interpreter = PathBuf::from(args[1]);
                if !interpreter.is_file() {
                    return err(
                        *line,
                        format!("cgi interpreter '{}' does not exist", interpreter.display()),
                    );
                }
                cgi.insert(ext, interpreter);
            }
            "autoindex" => {
                let Some(v) = args.first() else {
                    return err(*line, "'autoindex' needs 'on' or 'off'");
                };
                autoindex = match *v {
                    "on" => true,
                    "off" => false,
                    other => return err(*line, format!("'{other}' is not 'on' or 'off'")),
                };
            }
            "" => {}
            other => return err(*line, format!("unknown directive '{other}' in route block")),
        }
    }

    if methods.is_empty() {
        methods.push(Method::Get);
    }
    if redirect.is_none() && root.is_none() {
        return err(
            block_line,
            format!("route '{path}' needs either a 'root' or a 'redirect'"),
        );
    }

    Ok(RouteConfig {
        path,
        methods,
        root,
        index,
        redirect,
        cgi,
        autoindex,
    })
}

fn err<T>(line: usize, message: impl Into<String>) -> Result<T, ConfigError> {
    Err(ConfigError {
        line,
        message: message.into(),
    })
}

fn cfg_err(line: usize, message: impl Into<String>) -> ConfigError {
    ConfigError {
        line,
        message: message.into(),
    }
}

#[cfg(test)]
#[path = "../tests/unit/config_tests.rs"]
mod tests;
