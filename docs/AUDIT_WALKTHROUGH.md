# Localhost — audit guide

How to read this: every feature has three short parts.
- **What & why**: what it is, and why the server needs it.
- **How it works**: the steps the code takes, in plain words.
- **Tell the auditor**: a paragraph you can say out loud, in your own words.

> On Linux (audit machine) type `curl`. On Windows PowerShell type `curl.exe`.

**Contents**
1. Run it
2. The files
3. Features, one by one
4. Proving it works (siege, memory leaks, hanging connections, tests)
5. Demo commands
6. If asked "what would you improve?"

---

## 1. Run it

```
cargo run                         # starts with config.conf
cargo run -- config.conflict-example.conf    # starts with another config
cargo test                        # runs all tests
```
After `cargo run` it prints `listening on http://0.0.0.0:8080` and goes quiet. That's normal: it's waiting for requests. **Ctrl+C** stops it.

---

## 2. The files

**Code (`src/`)**

| File | In one sentence |
| --- | --- |
| `main.rs` | Starts the program: loads the config, prints config errors, starts the server. |
| `config.rs` | Reads `config.conf`, checks every setting, and finds the right server and route for a request. |
| `http.rs` | Turns raw bytes into a request, and a status + body into response bytes. |
| `poller.rs` | Asks the OS "which sockets are ready?" (epoll on Linux). |
| `server.rs` | The main loop, plus every feature: files, listing, redirect, upload, delete, CGI, timeouts. |
| `session.rs` | Remembers each browser through its cookie. |

**Tests (`tests/`)**

| File | What it tests |
| --- | --- |
| `tests/unit/http_tests.rs` | Request parsing: GET/POST/DELETE, headers, normal and chunked bodies, bad requests → 400, too big → 413. |
| `tests/unit/config_tests.rs` | Config checks: duplicate ports, conflicts, missing folders, body limit out of range, route matching. |
| `tests/unit/server_tests.rs` | Routing and status codes: 200, 404, 405, 403, 301, which file or CGI script a URL maps to. |
| `tests/unit/session_tests.rs` | Sessions: new visitor, returning visitor, expiry. |
| `tests/integration.rs` | Starts the **real server** and talks to it over the network, one test per feature. |

**Other files:**
- `config.conf`: the real config.
- `config.conflict-example.conf`: broken on purpose, to show config errors.
- `cgi-bin/*.py`: the CGI scripts.
- `www/`, `www_vhost/`, `errors/`: the website files.

---

## 3. Features, one by one

### 3.1 How the server works (the main loop + epoll)

**What & why.** A web server waits for browsers to ask for things and answers them using HTTP. Ours must use **one process and one thread**, so it can't give each visitor its own thread. Instead it uses **epoll**, which watches all the sockets at once and tells us which ones are ready. That way we never get stuck waiting on one slow visitor.

**How it works**
1. At startup, open a listening socket for every host:port in the config. Make them non-blocking.
2. Create **one** epoll and register the listening sockets.
3. Loop forever:
   - `epoll_wait`: sleep until some socket is ready (the **only** place we wait).
   - New connection ready → `accept` it and register it with epoll for reading.
   - Client ready to read → **one** `read`. Once the full request is in, build the response.
   - Client ready to write → **one** `write`. When everything is sent, close it.
   - Read/write error or a closed connection → remove the client.
   - Check timeouts and running CGI scripts.

**Tell the auditor.**
> "My server is a single loop. It starts by opening a socket for every port in the config and registering them with one epoll instance. Each turn it calls `epoll_wait` once. That's the only place it waits, so one slow client can never freeze the others. For each ready socket I do exactly one step: accept a new client, one read, or one write. I check every return value. Zero bytes means the client left, 'would block' means try again next turn, and any other error means I remove that client. I use only one epoll because with one thread, waiting anywhere else would block everyone."

📍 `server.rs` → `run`, `read_one`, `write_one` · `poller.rs` → `wait`

---

### 3.2 The configuration file

**What & why.** The config file is a text file that tells the server *what* to serve, so we never have to change code to add a site, a port or a rule. It looks like nginx's config:

```
server {
    host 0.0.0.0;                 # which IP to listen on
    listen 8080;                  # one or more ports
    server_name localhost;        # name used for virtual hosts
    client_max_body_size 1048576; # max upload size, in bytes
    error_page 404 errors/404.html;

    route /uploads {              # rules for URLs starting with /uploads
        methods GET POST DELETE;  # allowed methods
        root www/uploads;         # folder on disk
        index index.html;         # default file for a folder
        autoindex on;             # list the folder if there's no index
    }
    route /old-page { redirect 301 /; }      # redirect
    route /cgi-bin  { root cgi-bin; cgi .py /usr/bin/python3; }   # CGI
}
```

**How it works**
1. Read the whole file and cut it into words, `{` and `}`.
2. Group the words into `server { }` blocks, with `route { }` blocks inside.
3. Check **each server block on its own**. Is the port valid? Do the folders and error pages exist? Is the body limit between 1 byte and 100 MB? Is a port listed twice? Does it clash with another block?
4. Bad block → print the error with its line number and skip it. Good blocks start.
5. No good blocks at all → stop with an error.

**Tell the auditor.**
> "Everything the server does comes from the config file, nothing is hardcoded. I wrote a small parser. It cuts the file into words and braces, groups them into server and route blocks, then validates each server block separately. If one block is wrong, I print exactly what's wrong and on which line, skip that block, and still start the others. One broken website shouldn't take down the working ones. The server only refuses to start if no block is valid."

📍 `config.rs` → `parse`, `build_server`, `build_route`, `find_conflict`

---

### 3.3 Several servers, ports and hostnames (virtual hosts)

**What & why.** One program can serve several websites. They can be on different ports, or even on the **same** port and told apart by name. The browser always sends a `Host:` header (like `Host: test.com`), and that's how we know which site it wants.

**How it works**
1. Each distinct host:port gets one listening socket (shared if several sites use it).
2. When a request arrives, we know which port it came in on, and we read its `Host` header.
3. We look for a server block on that port whose `server_name` matches.
4. No match → we use the **first** server block for that port (the default).

**Tell the auditor.**
> "My config has two sites on port 8080: the normal one, and `test.com`. They share one socket. When a request comes in I read the Host header and pick the server block with that `server_name`. If nothing matches, I use the first block on that port as the default, like nginx. You can see it with `curl --resolve test.com:8080:127.0.0.1 http://test.com:8080/`: same IP and port, different page."

📍 `config.rs` → `resolve`, `listen_targets`

---

### 3.4 Routes

**What & why.** A route is a rule for a group of URLs: "URLs starting with `/uploads` use this folder and allow these methods." It's how one site can have different rules in different places.

**How it works**
1. Find every route whose path is the start of the URL.
2. Pick the **longest** one. `/uploads/a.txt` matches both `/` and `/uploads`, and `/uploads` wins.
3. No route → **404**.
4. Method not in the route's list → **405**, with an `Allow:` header listing the allowed methods.
5. Route has a redirect → answer the redirect.
6. Otherwise, build the file path: the route's folder + the rest of the URL. `/uploads/a.txt` → `www/uploads/a.txt`.
7. If the URL contains `..` (an attempt to leave the folder) → **403**.

**Tell the auditor.**
> "For each request I find the matching route by longest prefix. I check the method is allowed on that route, otherwise I send 405. Then I turn the URL into a real file path inside the route's folder. I refuse any path with `..` so nobody can read files outside the website."

📍 `config.rs` → `match_route` · `server.rs` → `resolve_target`

---

### 3.5 GET: static files, default file, directory listing

**What & why.** GET means "give me this". This is how the server delivers web pages, images and CSS, so a whole static website works in the browser.

**How it works**
1. The path is a **file** → read it and send **200** with the right `Content-Type` (`.html` → `text/html`, `.png` → `image/png`, …).
2. The path is a **folder** →
   - it has the default file (`index` in the config, e.g. `index.html`) → send that;
   - otherwise, if `autoindex on` → build an HTML page listing the folder;
   - otherwise → **403 Forbidden**.
3. File doesn't exist → **404**. No permission → **403**. Other error → **500**.

**Tell the auditor.**
> "For a GET, I check whether the path is a file or a folder. A file I send with a Content-Type based on its extension. For a folder I first look for the default file. If there isn't one, I list the folder only if `autoindex` is on, otherwise I answer 403. Missing files get 404 with the custom error page."

📍 `server.rs` → `serve_get`, `list_directory` · `http.rs` → `content_type`

---

### 3.6 Redirects

**What & why.** A redirect tells the browser "this page moved, go here instead". It's useful when a URL changes.

**How it works:** if the route has `redirect 301 /new;`, answer status **301** with the header `Location: /new` and no body. The browser then requests `/new` by itself.

**Tell the auditor.**
> "A route can have a redirect. Then I don't look for any file. I answer 301 with a Location header, and the browser follows it on its own. Try `/old-page` and it goes to `/`."

📍 `server.rs` → `resolve_target`

---

### 3.7 Uploads (POST)

**What & why.** POST sends data *to* the server. We use it to upload files, so a visitor can store a file and download it again later.

**How it works**
1. **Read the body.** It arrives either with a `Content-Length` (size given up front) or **chunked** (in pieces). Both are supported.
2. **Check the size.** If the body is bigger than `client_max_body_size` → **413**. This is checked as soon as we know the size, before the whole body arrives.
3. **Check the route.** It must allow POST, otherwise → **405**.
4. **Find the destination.** The URL becomes a file path: `/uploads/photo.png` → `www/uploads/photo.png`.
5. **Refuse folders.** If that path is a folder → **403** (you can't overwrite a folder with a file).
6. **Make the parent folder** if it's missing.
7. **Write the body** byte-for-byte into the file. Images aren't corrupted, because nothing is changed.
8. Answer **201 Created** with `Location:` = where the file now is. No permission → 403. Other error → 500.

**Tell the auditor.**
> "I made the upload feature with POST. First the server reads the body. It supports both a normal body with Content-Length and a chunked body, and it checks the body limit from the config. If the body is too big I answer 413 right away, without waiting for the rest. Then I check the route allows POST, otherwise 405. I turn the URL into a file path in the route's folder. If that path is a folder I refuse with 403, because I can't replace a folder with a file. I create any missing parent folder, then write the body exactly as received, so binary files like images stay identical. Finally I answer 201 Created with a Location header saying where the file is, and you can GET it back right away."

📍 `server.rs` → `serve_post` · `http.rs` → `read_body`, `decode_chunked`

---

### 3.8 DELETE

**What & why.** DELETE removes a file from the server. Only routes that list `DELETE` allow it, so you can't delete files anywhere you like.

**How it works**
1. Route must allow DELETE → otherwise **405**.
2. File doesn't exist → **404**.
3. It's a folder → **403** (we only delete files).
4. Delete it → **204 No Content** (success, nothing to send back).

**Tell the auditor.**
> "DELETE first checks the route allows it. On `/` it doesn't, so you get 405. Then I check the file exists (404 if not) and that it isn't a folder (403). Then I delete it and answer 204, which means success with no body."

📍 `server.rs` → `serve_delete`

---

### 3.9 Body size limit and chunked requests

**What & why.** The **limit** stops someone from filling the server's memory or disk with a giant upload. **Chunked** is the other way HTTP can send a body: when the sender doesn't know the size in advance, it sends pieces like `5\r\nhello\r\n`, ending with a `0` piece.

**How it works**
- **Normal body:** read `Content-Length`. If it's over the limit → 413 immediately. Otherwise wait until that many bytes have arrived.
- **Chunked body:** read each piece's size (in hex) and add it to a running total. If the total would pass the limit → 413. A `0` piece means the end. Invalid sizes → 400.

**Tell the auditor.**
> "The body limit comes from `client_max_body_size` in the config, and it's per server block. Since the limit depends on which site the request is for, I read the headers first, find the site from the Host header, and only then read the body with that site's limit. For chunked bodies I check the size of each piece before waiting for it, so a client can't sneak a huge body through in pieces."

📍 `http.rs` → `parse_head`, `read_body`, `decode_chunked`

---

### 3.10 Error pages and status codes

**What & why.** Every response starts with a status code that says what happened. A nice error page helps the visitor understand.

| Code | Meaning | When |
| --- | --- | --- |
| 200 / 201 / 204 | OK / Created / Deleted | success |
| 301 | Moved | redirect route |
| 400 | Bad Request | broken request, e.g. lowercase method or missing Host |
| 403 | Forbidden | folder without listing, `..` in path |
| 404 | Not Found | no such file or route |
| 405 | Method Not Allowed | method not in the route's list |
| 408 | Request Timeout | client took longer than 30 s |
| 413 | Too Large | body over the limit |
| 500 | Server Error | e.g. a CGI script crashed |
| 504 | Gateway Timeout | CGI script took longer than 5 s |

**How it works:** if the config has `error_page 404 errors/404.html;`, that file is sent. Otherwise the server builds a simple built-in page for that code. So every code always has a page.

**Tell the auditor.**
> "Each error goes through one function. It uses the custom page from the config if one is set, and a built-in default page otherwise. That's how I cover 400, 403, 404, 405, 413 and 500 even when no custom page is configured."

📍 `http.rs` → `error_response`

---

### 3.11 Timeouts and no hanging connections

**What & why.** A client could connect and never finish, either on purpose or because of a bug. Without a timeout it would hold a connection forever.

**How it works**
1. When a client connects, it gets a **deadline 30 s in the future**.
2. Sending data does **not** move the deadline. Even a client sending one byte per second gets cut off.
3. Every loop turn, any client still sending its request past the deadline gets **408** and is closed.
4. Every response has `Connection: close`, and the socket is closed right after the last byte.

**Tell the auditor.**
> "Each connection gets one fixed 30-second deadline when it's accepted, and activity doesn't extend it, so a very slow client can't keep it open forever. I check deadlines every loop turn, even when nothing is ready. And I close every connection after its response, so no connection is ever left hanging."

📍 `server.rs` → `run` (timeout part), `REQUEST_TIMEOUT`

---

### 3.12 Cookies and sessions

**What & why.** HTTP has **no memory**: every request is a stranger. **Cookies** fix that. The server gives the browser a small ticket with `Set-Cookie`, and the browser sends it back on every request (`Cookie:` header). A **session** is what the *server* remembers about that ticket, here a visit count. The cookie only holds the id; the data stays on the server.

**How it works**
1. Every request: look for a `session_id` cookie.
2. Known id → it's a returning visitor → visit count + 1.
3. No id, or an unknown one → make a new random-looking id, store it, and add `Set-Cookie: session_id=...; Path=/; Max-Age=1800; HttpOnly` to the response.
4. Sessions not used for 30 minutes are deleted, so memory doesn't grow forever.
5. The `/whoami` page shows your id and count. Refresh → the count goes up. Private window → a new session starting at 1.

**Tell the auditor.**
> "Because HTTP forgets everything between requests, I added sessions. On the first visit I create a session id, save it on the server in a map, and send it to the browser with Set-Cookie. After that the browser sends the cookie back automatically, so I recognize the visitor and increase their visit count. The cookie is `HttpOnly` so page JavaScript can't read it. Old sessions expire after 30 minutes. Open `/whoami` and refresh to see the count go up, and in DevTools you can see the Set-Cookie header only on the first visit."

📍 `session.rs` → `touch`, `prune` · `server.rs` → `read_one` (session part)

---

### 3.13 CGI (dynamic pages)

**What & why.** Normally the server only sends files that already exist. **CGI** (Common Gateway Interface) lets the server **run a program** and send back whatever that program prints. That's how you get *dynamic* pages that change per request: forms, calculations, data. It's the old, simple standard way to plug any language into a web server: Python, PHP, Perl… We chose **Python**, for `.py` files.

The CGI "contract" (what the subject asks for):
- the script file is passed as the **first argument**;
- the request body goes into the script's **input**, ending with **EOF**;
- request details go in **environment variables**: `REQUEST_METHOD`, `PATH_INFO`, `QUERY_STRING`, `CONTENT_LENGTH`, `CONTENT_TYPE`;
- the script prints headers, an empty line, then the body;
- it runs **inside its own folder**, so relative paths in the script work.

**How it works**
1. The route has `cgi .py /usr/bin/python3;` and the file ends in `.py` → this is CGI.
2. The body is already fully read, whether it came chunked or not, so the script always gets a normal body.
3. Write the body to a temp file. That file becomes the script's input, so the script reads it and then hits EOF.
4. Start `python3 /full/path/script.py` inside the script's folder, with the environment variables. Its output goes to another temp file.
5. **Don't wait for it.** Go back to the loop and keep serving other clients.
6. Each loop turn, ask "is the script done?" (`try_wait`, which doesn't wait):
   - done OK → read its output, turn its `Status:` / `Content-Type:` lines into the response;
   - crashed → **500**;
   - still running after 5 s → kill it → **504**.
7. Delete the temp files and reap the process (no zombie processes).

**Tell the auditor.**
> "CGI lets the server run a script and send its output, which gives dynamic pages. I chose Python. When a URL ends in `.py` on a route with a CGI rule, I start the Python interpreter with the script path as the first argument. I run it from the script's own folder so relative paths work, and I pass the request through environment variables like `REQUEST_METHOD` and `PATH_INFO`. The body is decoded before the script starts, so chunked and normal requests look the same to the script, and it reads the body until EOF. Most importantly, I don't wait for the script. I start it and go back to the loop, so other visitors are still served, and each turn I check whether it finished. A crashed script gives 500, and a script that runs more than 5 seconds is killed and gives 504. The server never freezes or crashes because of a script."

📍 `server.rs` → `cgi_interpreter`, `start_cgi`, `CgiJob::poll`, `parse_cgi_output` · scripts in `cgi-bin/`

---

### 3.14 Port conflicts and broken configs

**What & why.** The auditor will put the same port twice in the config and expect the server to notice.

**How it works**
- Same port twice **in one block** → error, block skipped.
- Two blocks on the same host:port, **both without a `server_name`** → both would be the default, which is ambiguous → the second one is an error and is skipped.
- Same port with **different** `server_name`s → allowed (virtual hosts).
- Each block is checked on its own, so the valid blocks still run.

**Tell the auditor.**
> "I detect the same port listed twice in one server, and two servers fighting to be the default on the same port. Both are reported with line numbers. Same port with different server names is fine, that's virtual hosting. The rest of the config still works, because each website is independent: one mistake shouldn't take every site offline. Run `cargo run -- config.conflict-example.conf` to see it."

📍 `config.rs` → `find_conflict`, `build_server`

---

## 4. Proving it works (your supervisor's checklist)

The auditor will want **proof**, not just explanations. Here's what to prepare and what to say.

### Before the audit, do this once
1. Run `cargo test` and make sure you see `51 passed` and `13 passed`.
2. On a Linux machine (or Docker), install siege and run it once, so you know the numbers (see below).
3. Practise the demo commands in section 5 with the server running.
4. Re-read sections 3.7 (upload), 3.12 (sessions) and 3.13 (CGI). Those get asked the most.
5. Check that `config.conf`'s CGI line points at a Python that exists on the audit machine (`which python3`).

### Siege (availability ≥ 99.5%)
```
cargo build --release
./target/release/localhost-server config.conf &
siege -b -t30S http://127.0.0.1:8080/
```
Look at **Availability**. It must be at least 99.5%.

Our result on Linux (14 Dec 2026):

| Test | Requests | Availability | Failed |
| --- | --- | --- | --- |
| 50 users, 30 s, static page | 338,568 | **100.00 %** | 0 |
| 20 users, 15 s, CGI script | 3,978 | **100.00 %** | 0 |

> **Say:** "It stays available because nothing ever blocks: there's one epoll wait, non-blocking sockets, and CGI doesn't freeze the loop. And every connection is cleaned up after its response."

### Memory leaks
While siege runs, in another terminal: `top -p $(pgrep localhost-server)` and watch **RES** (memory).
It should stay flat. Ours stayed at about 1 MB before and after 338,000 requests.

> **Say:** "Rust frees memory automatically when a value is no longer used. Each client is removed from the map when it's done, sessions expire after 30 minutes, and CGI processes and temp files are cleaned up when a job ends. So nothing keeps piling up."

### Hanging connections
During or after siege: `ss -tanp | grep 8080`. You shouldn't see a pile of open connections left over.

> **Say:** "Every response closes its connection, and the 30-second deadline cuts off any client that never finishes."

### Show and explain the tests
```
cargo test                                   # everything
cargo test --test integration                # only the real-server tests
cargo test --test integration a_hanging_cgi_script_gets_504_and_does_not_block_other_clients -- --nocapture
```

> **Say:** "I have two kinds of tests. Unit tests, in `tests/unit/`, check one piece at a time: parsing, config validation, route matching, status codes. Integration tests, in `tests/integration.rs`, start the real server program and talk to it over the network like a browser, one test per feature."

| Case | Integration test |
| --- | --- |
| Static page | `static_page_is_served` |
| Error page (custom 404) | `missing_page_uses_the_configured_custom_404_page` |
| Redirect | `redirect_route_answers_301_with_location` |
| Directory listing | `directory_listing_shows_both_fixture_files` |
| Wrong method → 405 | `method_not_in_the_route_config_gets_405_with_allow_header` |
| Upload → download → delete | `upload_then_download_then_delete_round_trip` |
| Body limit → 413 | `body_over_the_configured_limit_is_rejected_with_413` |
| Chunked body | `chunked_body_is_decoded_and_also_enforces_the_limit` |
| Dynamic page (CGI, GET + POST + chunked) | `cgi_script_produces_dynamic_output_reflecting_the_request` |
| Slow CGI → 504, others not blocked | `a_hanging_cgi_script_gets_504_and_does_not_block_other_clients` |
| Big CGI output | `large_cgi_output_comes_back_complete` |
| Bad config file | `conflicting_config_is_reported_and_the_valid_block_still_runs` |
| Garbage request → 400, server survives | `a_malformed_request_gets_400_and_the_server_keeps_working` |

---

## 5. Demo commands (server running with `cargo run`)

**Easiest: open `http://localhost:8080/` in the browser.** The home page is a demo page: links for the GET cases, buttons for upload / download / delete / 405 / 403 / sessions, and the response (status + headers + body) appears in a box at the bottom. The few things a browser can't send are listed at the bottom of that page; use the commands below for those.

| Try | Command | Expect |
| --- | --- | --- |
| Home | `curl -i http://127.0.0.1:8080/` | 200 |
| Wrong URL | `curl -i http://127.0.0.1:8080/missing` | 404 custom page |
| Listing | `curl -i http://127.0.0.1:8080/gallery/` | 200, file list |
| Redirect | `curl -i http://127.0.0.1:8080/old-page` | 301, `Location: /` |
| Upload | `curl -i -X POST --data "hello" http://127.0.0.1:8080/uploads/test.txt` | 201 |
| Download | `curl -i http://127.0.0.1:8080/uploads/test.txt` | 200, `hello` |
| Delete | `curl -i -X DELETE http://127.0.0.1:8080/uploads/test.txt` | 204 |
| Delete not allowed | `curl -i -X DELETE http://127.0.0.1:8080/` | 405 |
| Bad request | `curl -i -X "get" http://127.0.0.1:8080/` | 400, server keeps working |
| Virtual host | `curl --resolve test.com:8080:127.0.0.1 http://test.com:8080/` | different page |
| Session | `curl -i -c c.txt -b c.txt http://127.0.0.1:8080/whoami` (twice) | count 1, then 2 |
| CGI | `curl -i "http://127.0.0.1:8081/cgi-bin/hello.py?x=1"` | 200, Hello from CGI |
| CGI + body | `curl -i --data "abc" http://127.0.0.1:8081/cgi-bin/hello.py` | `Body received (3 bytes)` |
| CGI + chunked | `curl -i -H "Transfer-Encoding: chunked" --data "abc" http://127.0.0.1:8081/cgi-bin/hello.py` | same |
| CGI too slow | `curl -i http://127.0.0.1:8081/cgi-bin/slow.py` | 504 after 5 s |
| CGI crash | `curl -i http://127.0.0.1:8081/cgi-bin/broken.py` | 500 |
| Bad config | `cargo run -- config.conflict-example.conf` | 2 errors, valid site still starts |

**Upload a real file, check it's identical:**
```
curl -X POST --data-binary @photo.png http://127.0.0.1:8080/uploads/photo.png
curl -o back.png http://127.0.0.1:8080/uploads/photo.png
cmp photo.png back.png      # prints nothing = identical
```

**Body limit demo:** in `config.conf` change `client_max_body_size 1048576;` to `client_max_body_size 10;` and restart. Then:
```
curl -i -X POST -H "Content-Type: plain/text" --data "short" http://127.0.0.1:8080/uploads/a.txt                     # 201
curl -i -X POST -H "Content-Type: plain/text" --data "much longer than ten bytes" http://127.0.0.1:8080/uploads/a.txt # 413
```
POST to `/uploads/...`, not to `/`. `/` is a folder, so a POST there gives 403. Put the limit back afterwards.

**Browser:** press F12 → Network tab, then visit `/`, `/missing`, `/gallery/`, `/old-page`, `/whoami`. Click a request to show the auditor its status, `Content-Type`, `Content-Length` and `Set-Cookie`.

---

## 6. If asked "what would you improve?"

- **Keep-alive:** reuse one connection for several requests. Today each response closes it, which is valid but slower.
- **More CGI languages:** e.g. PHP, by adding `cgi .php /usr/bin/php-cgi;` to the config (this is a bonus item).
- **Session ids:** use a cryptographically secure random generator.
- **Encoded URLs:** decode `%20` (a space) in URLs.
