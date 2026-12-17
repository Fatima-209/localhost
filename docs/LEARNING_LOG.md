# Localhost Server — Learning Log

Everything you need to read before the audit now lives in one place:
**[`docs/AUDIT_WALKTHROUGH.md`](AUDIT_WALKTHROUGH.md)** — what the project
is, the concepts worth knowing, what each file is responsible for, how each
feature behaves in plain English, and the tests with exact commands and
expected output.

This file used to hold a long, phase-by-phase technical log alongside that
one, which ended up repeating the same information twice and making it
harder to study from, not easier. It has been folded into
`AUDIT_WALKTHROUGH.md` so there's a single source to prepare from.

If you ever want to look something up in the Rust source itself (not for
audit prep, just for your own reference), the short version is:

| File | What to look for there |
| --- | --- |
| `src/main.rs` | Startup: loading the config, handing off to the server |
| `src/config.rs` | Parsing and validating `config.conf` |
| `src/http.rs` | Turning bytes into requests, and responses into bytes |
| `src/poller.rs` | The `epoll` (Linux) / `select` (Windows) readiness wait |
| `src/server.rs` | The main loop, routing, and every feature's handling code |
| `src/session.rs` | Cookies and sessions |
