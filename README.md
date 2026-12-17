# localhost

A small HTTP/1.1 web server written in Rust from scratch, with no web framework or async runtime. Everything runs in one thread with one event loop, driven by `epoll` on Linux (with a `select` fallback on Windows). Its only dependency is `libc`, for the raw `epoll` calls.

## Features

- **Configuration file:** servers, ports, hostnames, routes, error pages and body-size limits all come from `config.conf`. Nothing is hard-coded.
- **Several servers and ports.** Virtual hosts can share one `ip:port` and are chosen by the `Host` header.
- **Routes**, each with:
  - its allowed methods
  - a root folder
  - a default index file
  - optional directory listing
  - an optional redirect
- **Methods:** `GET`, `POST` (file uploads) and `DELETE`.
- **Request bodies:** normal and `chunked` bodies are both accepted, and anything over the size limit gets `413`.
- **CGI:** the server can run scripts (Python in the examples) to build pages. A script that crashes returns `500`, and one that hangs is stopped after a timeout and returns `504`.
- **Cookies and sessions**
- **Error pages:** custom pages for the usual status codes (`400`, `403`, `404`, `405`, `413`, `500`, …).
- **No hanging connections:** idle connections time out, and the server never blocks on one slow client.
- **Config checking:** a broken or conflicting `server` block is rejected with a clear message, and the valid blocks still start.

## Getting started

You need [Rust](https://www.rust-lang.org/tools/install) (edition 2024).

```sh
cargo run                                   # start with config.conf
cargo run -- config.conflict-example.conf   # start with another config file
cargo test                                  # unit + integration tests
```

Then open <http://127.0.0.1:8080>. A few things to try:

```sh
curl -i http://127.0.0.1:8080/                                     # index page
curl -i http://127.0.0.1:8080/gallery/                             # directory listing
curl -i -X POST --data "hello" http://127.0.0.1:8080/uploads/a.txt # upload  -> 201
curl -i -X DELETE http://127.0.0.1:8080/uploads/a.txt              # delete  -> 204
curl -i http://127.0.0.1:8080/old-page                             # redirect -> 301
curl -i --resolve test.com:8080:127.0.0.1 http://test.com:8080/    # virtual host
```

On Windows PowerShell, type `curl.exe` instead of `curl`.

The CGI demo on port `8081` points at `/usr/bin/python3`. On Windows, change that path in `config.conf` to your own Python interpreter.

## Configuration

```nginx
server {
    host 0.0.0.0;
    listen 8080;
    server_name localhost;
    client_max_body_size 1048576;
    error_page 404 errors/404.html;

    route /uploads {
        methods GET POST DELETE;
        root www/uploads;
        autoindex on;
    }

    route /cgi-bin {
        methods GET POST;
        root cgi-bin;
        cgi .py /usr/bin/python3;
    }

    route /old-page {
        redirect 301 /;
    }
}
```

See [`config.conf`](config.conf) for the full example. Lines starting with `#` are comments.

## Project layout

```
src/
  main.rs       start-up: load the config, report errors, start the server
  config.rs     read and check the config file; match requests to a server and route
  http.rs       parse requests and build responses
  poller.rs     wait for ready sockets (epoll on Linux, select on Windows)
  server.rs     the event loop and every feature: files, listing, uploads, CGI, timeouts
  session.rs    cookies and sessions
tests/
  unit/         unit tests, one file per module
  integration.rs  starts the real server and talks to it over TCP
  fixtures/     files used by the tests
cgi-bin/        example CGI scripts (hello, slow, broken)
www/            the default site
www_vhost/      the site for the test.com virtual host
errors/         custom error pages
docs/           AUDIT_WALKTHROUGH.md: every feature explained in plain English
```

## Tests

`cargo test` runs:
- **Unit tests** for request parsing, config checking, routing and sessions.
- **Integration tests**, which start the real server and send it real requests: one test per feature.

The CGI integration test needs Python. If it can't find Python, it skips instead of failing. To point it at a specific interpreter, set the `PYTHON` environment variable.

## Documentation

[`docs/AUDIT_WALKTHROUGH.md`](docs/AUDIT_WALKTHROUGH.md) walks through each feature: what it does, how the code handles it, and the commands to demo it.
