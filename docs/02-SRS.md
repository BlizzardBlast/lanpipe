# 02 — Software Requirements Specification (SRS)

**Product:** `lanpipe` v1.0.0
**Conventions:** Requirements use RFC 2119 keywords (`MUST`, `SHOULD`, `MAY`). Every requirement has a stable ID (`FR-*`, `NFR-*`, `SEC-*`) traced through Architecture (`docs/03-ARCHITECTURE.md`), Implementation (`docs/08-IMPLEMENTATION-PLAN.md`), and QA (`docs/09-TEST-AND-QA-PLAN.md`).

---

## 1. Functional Requirements (`FR`)

### FR-1: Session Lifecycle & CLI Invocation Modes

| ID | Requirement | Acceptance Criteria |
|---|---|---|
| **FR-1.1** | **Composable Modes:** The CLI MUST automatically detect and compose workspace modules from positional arguments, flags, and terminal state: **Send** (`lanpipe <PATH>...`), **Drop** (`--drop <DIR>`), **Pipe Out** (non-TTY `stdin`), **Pipe In** (`lanpipe recv`), **Scratchpad** (enabled by default on interactive sessions or explicitly via `--pad`, disabled via `--no-pad`), and **Preview** (`--proxy [NAME=]PORT`, repeatable). | Invoking `lanpipe ./a.txt --drop ./in --proxy web=3000` activates Send, Drop, Scratchpad, and Preview simultaneously in one room. Running `lanpipe` with zero arguments and TTY `stdin` starts a Scratchpad-only session (never exposing `$PWD`). |
| **FR-1.2** | **Bounded Lifetimes:** The CLI MUST support `--ttl <DURATION>` (max session wall-clock lifetime, e.g., `15m`, `2h`), `--idle <DURATION>` (shutdown after no active transfers/WS messages/HTTP requests), and `--once` (graceful shutdown after the first completed download or upload). | Session exits cleanly with code `0` when `--ttl`, `--idle`, or `--once` triggers, draining in-flight transfers first. |
| **FR-1.3** | **Read-Only Lock:** The CLI MUST support `--read-only`, which disables all upload endpoints, peer scratchpad mutations, and `recv` mode (rejecting conflicting `--drop` + `--read-only` or `recv` + `--read-only` at CLI parse time with exit code `2`). | Any mutating HTTP/WS request from a peer returns `403 Forbidden` (or WS error frame) when `--read-only` is set. |

### FR-2: Network Discovery & Connection Preflight

| ID | Requirement | Acceptance Criteria |
|---|---|---|
| **FR-2.1** | **Smart LAN Interface Selection:** At startup, `lanpipe` MUST enumerate all active network interfaces and deterministically select the highest-confidence physical LAN IPv4 address, deprioritizing/filtering loopback (`127.0.0.0/8`), link-local (`169.254.0.0/16`), down interfaces, point-to-point VPN tunnels (`utun`, `wg`, `tun`, `tap`, `tailscale`, `zt`), Docker/container bridges (`docker0`, `br-*`, `veth*`, `cni*`, `virbr*`), and WSL/Hyper-V virtual NICs (`vEthernet*`). | On a host running Docker + WireGuard + Wi-Fi (`192.168.1.42`), `lanpipe` automatically selects `192.168.1.42` without manual flags. |
| **FR-2.2** | **Manual Override & Interactive NIC Switching:** The CLI MUST support `--bind <IP>` and `--port <PORT>` (default `0`, OS-assigned ephemeral). When binding `0.0.0.0` with multiple viable LAN interfaces, pressing `Tab` (when stderr is an interactive TTY) MUST cycle the advertised IP and re-render the QR code without restarting the server or dropping existing sessions. | Pressing `Tab` switches between Wi-Fi and Ethernet QR URLs live; `--bind 192.168.1.50 --port 8443` binds exclusively to that socket. |
| **FR-2.3** | **Terminal QR & Optional mDNS:** The CLI MUST render a compact UTF-8 half-block QR code to `stderr` (suppressible via `--no-qr`). When `--mdns` is passed, `lanpipe` MUST publish an RFC 6762 `_http._tcp.local.` (or `_https._tcp.local.`) service with a friendly hostname (e.g., `lanpipe-a4f2.local`) and unregister cleanly on exit. | Scanning the rendered terminal QR on iOS Camera and Android Lens resolves the exact `/join?t=...` URL. With `--mdns`, another LAN device resolves the `.local` address. |
| **FR-2.4** | **Connectivity Diagnostics:** The CLI MUST detect WSL2 NAT environments (via `/proc/version` + interface heuristics) and emit a concise remediation warning to `stderr`. If zero authenticated peer requests arrive within 20 seconds of launch (in interactive mode), display a non-intrusive hint mentioning OS firewall rules and Wi-Fi AP/client isolation. | Hints print strictly to `stderr`, never clutter `--quiet` or `recv` stdout, and never crash startup. |

### FR-3: Resumable File & Folder Transfers

| ID | Requirement | Acceptance Criteria |
|---|---|---|
| **FR-3.1** | **Chunked Resumable Uploads (`tus`):** All uploads into `--drop <DIR>` MUST implement `tus` v1.0.0 core + `creation` + `termination` extensions (`POST`, `HEAD`, `PATCH`, `DELETE`, `OPTIONS`), streaming chunks directly to disk. | Interrupting TCP mid-upload and issuing `HEAD` followed by `PATCH` from the returned `Upload-Offset` yields a byte-identical file verified by SHA-256. |
| **FR-3.2** | **Atomic Staging & Collision Policy:** In-flight uploads MUST write to `<drop_root>/.lanpipe-staging/<upload_id>.part` and atomically rename into `<drop_root>/<sanitized_rel_path>` only once `committed_bytes == upload_length`. Collisions MUST follow `--on-conflict <rename|overwrite|reject>` (default: `rename`, appending ` (1)`, ` (2)`, etc., before extension). | Partial uploads never appear in `<drop_root>`. Uploading `notes.txt` twice under default policy creates `notes.txt` and `notes (1).txt`. |
| **FR-3.3** | **Resumable Downloads & Streaming Folder ZIPs:** Single-file downloads MUST support HTTP `Range` (`206 Partial Content`, `Accept-Ranges: bytes`, `416 Range Not Satisfiable`) and safe RFC 5987 `Content-Disposition: attachment`. Shared directories MUST be downloadable as an on-the-fly streamed ZIP archive (`GET /api/files/{id}`) without creating temporary ZIP files on disk. | `curl -r 0-1023` returns `206` with exact byte slice. Downloading a 2 GiB folder streams immediately (TTFB `< 200 ms`) with flat RSS (`NFR-1`) and extracts cleanly with standard `unzip`. |
| **FR-3.4** | **Recursive Folder Uploads:** Peers MUST be able to upload directory trees by providing a sanitized `relativePath` in `tus` `Upload-Metadata`. The server MUST create intermediate subdirectories safely inside `<drop_root>`. | Uploading a nested folder `photos/2026/img.jpg` recreates `<drop_root>/photos/2026/img.jpg` while rejecting `../escape.txt` with `400 Bad Request`. |

### FR-4: Live CLI Pipe & Reverse Pipe

| ID | Requirement | Acceptance Criteria |
|---|---|---|
| **FR-4.1** | **Late-Joiner Ring Buffer:** In Pipe Out mode, the host MUST maintain an in-memory bounded ring buffer (default: `5,000` frames or `10 MiB`, configurable via `--pipe-buffer-lines` / `--pipe-buffer-mb`). Newly connected WebSocket peers MUST receive the current backlog before live frames without gaps or duplicates. | Connecting a peer 30 seconds after `seq 1 10000 \| lanpipe` starts displays the tail backlog seamlessly followed by live lines. |
| **FR-4.2** | **Interactive ANSI Log Viewer:** The embedded UI MUST render standard SGR ANSI color/style codes (foreground/background 16/256/truecolor, bold, dim, underline) safely without HTML/XSS injection, supporting substring/regex search, line-wrap toggle, auto-scroll pause/resume, and `.log` download. | Malicious HTML tags in piped logs (`<script>alert(1)</script>`) render as escaped literal text; ANSI colors render accurately. |
| **FR-4.3** | **Non-Blocking Backpressure:** Slow or stalled WebSocket subscribers MUST NOT block or slow the host `stdin` reader. When a subscriber falls behind the broadcast ring, intermediate frames MUST be dropped for that subscriber alone and a `pipe_lagged` banner (`Skipped N lines`) displayed in its UI. | Piping `yes \| head -n 500000 \| lanpipe` with a throttled client completes at full host speed while the throttled client shows the lag banner and recovers at the live edge. |
| **FR-4.4** | **Reverse Pipe (`lanpipe recv`):** Running `lanpipe recv` MUST open a minimal "Send to Host Terminal" UI accepting text or a single file upload (`POST /api/receive`), stream raw received bytes directly to `stdout`, write all QR/status output strictly to `stderr`, and exit `0` upon completion. Only the first peer submission may claim the stream; concurrent submissions receive `409 Conflict`. | `lanpipe recv > out.bin` produces a SHA-256 match to the uploaded file with zero extra CLI text mixed into `out.bin`. |

### FR-5: Ephemeral Scratchpad

| ID | Requirement | Acceptance Criteria |
|---|---|---|
| **FR-5.1** | **Real-Time Bidirectional Sync:** Text snippets, code blocks, and auto-linked `http(s)://` URLs submitted by any peer browser MUST broadcast immediately to all connected peers with unique ID, UTC timestamp, and peer display label. Bounded to `500` items and `5 MiB` total RAM (`64 KiB` max per item). | Submitting a snippet on Phone A appears on Laptop B within `< 150 ms` on LAN; exceeding `64 KiB` returns a clear validation error. |
| **FR-5.2** | **Plain-HTTP Clipboard Resilience:** One-tap copy MUST work on plain `http://192.168.x.x` origins where `navigator.clipboard.writeText` is blocked by browser secure-context restrictions. | Tapping **Copy** on iOS Safari and Android Chrome over plain HTTP copies the exact text to the system clipboard. |
| **FR-5.3** | **Zero Disk Persistence:** Scratchpad entries MUST reside strictly in volatile memory and MUST NEVER be written to disk, swap files, or browser persistent storage. | Stopping `lanpipe` leaves zero scratchpad artifacts on host disk. |

### FR-6: Localhost Reverse Proxy (Preview Mode)

| ID | Requirement | Acceptance Criteria |
|---|---|---|
| **FR-6.1** | **Full Dev-Server Fidelity:** Each `--proxy [NAME=]PORT` MUST forward HTTP/1.1, HTTP/2, chunked/SSE responses, and bidirectional WebSocket upgrades to `127.0.0.1:<PORT>`, stripping hop-by-hop headers per RFC 9110, rewriting `Host` to `localhost:<PORT>`, and adding `X-Forwarded-For`, `X-Forwarded-Proto`, and `X-Forwarded-Host`. | A local Vite + React app running strictly on `127.0.0.1:5173` loads on a phone and applies Hot Module Reloading (HMR) live on file save. |
| **FR-6.2** | **Root-Path Preservation:** Each proxy target MUST bind its own dedicated ephemeral TCP port so the proxied app is served directly at `/` without subpath rewriting. | Root-relative assets (`/assets/index.js`), API calls (`/api/me`), and root cookies work unmodified. |
| **FR-6.3** | **Live Workspace Cards & Health:** The Workspace UI MUST display a Preview card per proxy target showing its name, upstream port, LAN URL, and live TCP reachability badge (`Online` / `Offline`), probed every `3 seconds`. | Stopping the local dev server flips the UI badge to `Offline` within `4 seconds` without crashing `lanpipe`. |

### FR-7: Embedded Web UI & Host Feedback

| ID | Requirement | Acceptance Criteria |
|---|---|---|
| **FR-7.1** | **Zero-Dependency Embedded SPA:** All HTML, CSS, JS, and SVG icons MUST be compiled and embedded inside the Rust binary (`rust-embed`) with pre-compressed `.br`/`.gz` serving and `ETag` `304 Not Modified` caching. Zero external network requests. | Browser DevTools Network tab shows zero requests outside the LAN origin when offline. |
| **FR-7.2** | **Context-Adaptive Layout:** The UI MUST read `/api/session` on boot and render only enabled tabs, auto-selecting the primary intent (Pipe Out -> Log Viewer; `recv` -> Receive Dropzone; `--proxy` only -> Previews; Send/Drop -> Files & Drop). | Running `tail -f app.log \| lanpipe` opens directly to the full-screen Log Viewer. |
| **FR-7.3** | **Host Telemetry:** The CLI MUST print real-time connection events, transfer progress/speeds, and completed transfer summaries to `stderr`. Support `--quiet` (prints only the join URL to `stderr` for scripting) and optional `--tui` (`ratatui` live status view). | `--quiet` emits a single parseable URL line to `stderr`; default mode prints clean human-readable status updates. |

---

## 2. Non-Functional Requirements (`NFR`)

| ID | Category | Measurable Requirement |
|---|---|---|
| **NFR-1** | **Memory Footprint** | Steady-state RSS `<= 25 MiB` idle; `<= 60 MiB` peak RSS during concurrent `10 GiB` uploads/downloads (O(1) with respect to file size). |
| **NFR-2** | **Startup Latency** | Cold binary execution to rendered QR code on `stderr` in `<= 150 ms` on a standard modern laptop (Apple Silicon / x86_64 SSD). |
| **NFR-3** | **Transfer Throughput** | Sustain `>= 90%` of raw TCP/LAN throughput (`>= 800 Mbps` on Gigabit Ethernet) without saturating more than 2 CPU cores. |
| **NFR-4** | **Binary Portability & Size** | Single self-contained executable `<= 15 MiB` (release, stripped). Prebuilt releases currently ship for Linux (`x86_64`), macOS (`aarch64`), and Windows (`x86_64`); other architectures build cleanly from source. |
| **NFR-5** | **Fault Tolerance** | Resumable uploads survive network disconnects up to `5 minutes` (or session lifetime). Handler panics are caught cleanly (`500`) without terminating the server. |
| **NFR-6** | **Graceful Teardown** | On `SIGINT`/`SIGTERM`, `--ttl`, `--idle`, or `--once`: broadcast `session_closing`, stop accepting new connections, drain active streams up to `5 seconds`, delete `.lanpipe-staging/` `.part` files, unregister mDNS, and exit `0`. |
| **NFR-7** | **Browser Compatibility** | Full core functionality on latest two major releases of iOS Safari, Android Chrome, desktop Chrome, Firefox, and Safari over plain HTTP (and HTTPS when `--tls` is enabled). |

---

## 3. Security & Privacy Requirements (`SEC`)

| ID | Requirement | Acceptance Criteria |
|---|---|---|
| **SEC-1** | **Capability Token -> Cookie Handshake:** Each session generates a fresh 256-bit cryptographically random token (`OsRng`) embedded in `/join?t=<base64url>`. Token verification MUST use constant-time comparison (`subtle`). On success, set an HMAC-SHA256 signed `lanpipe_sid` cookie (`HttpOnly; SameSite=Lax; Path=/`, plus `Secure` under `--tls`) and return `303 See Other` to `/`. | Replaying a forged/tampered cookie or missing cookie returns `401 Unauthorized` with zero metadata leakage; token is scrubbed from address bar immediately via `303`. |
| **SEC-2** | **Zero Implicit Exposure & Opaque IDs:** Never expose `$PWD` implicitly. Every shared file/directory MUST be referenced by an opaque `ResourceId`, never a raw filesystem path. | Requests for arbitrary paths or non-existent IDs return `404` without revealing host directory structure. |
| **SEC-3** | **Path Containment, Symlink & Quota Guardrails:** All uploaded relative paths MUST reject `..`, root prefixes (`/` or `C:\`), drive letters, null bytes, control chars, and symlink traversal outside canonical `<drop_root>`. Enforce `--max-upload-size` (default: `min(free_disk * 0.80, 100 GiB)` or user-specified cap) via pre-allocation reservation. | Path traversal payloads (`../../.ssh/authorized_keys`, `..\evil`, symlink escapes) are rejected with `400 Bad Request`; oversized uploads return `413 Payload Too Large` or `507 Insufficient Storage`. |
| **SEC-4** | **Origin & Cross-Site Defense:** Every state-changing HTTP request and WebSocket upgrade (`/ws`) MUST validate `Origin` (when present) against the server's allowed LAN IP / `.local` hostname and port, preventing DNS-rebinding and Cross-Site WebSocket Hijacking (CSWSH). | Requests with `Origin: https://evil.example` are rejected with `403 Forbidden`. |
| **SEC-5** | **Authenticated Reverse Proxy:** Every `--proxy` port MUST enforce the exact same `lanpipe_sid` HMAC cookie authentication before forwarding any HTTP request or WebSocket upgrade, and MUST restrict upstream targets to loopback (`127.0.0.1` / `::1`) by default (requiring explicit `--allow-non-loopback-proxy` to override). | Unauthenticated LAN requests directly to `http://<lan-ip>:<proxy-port>/` receive `401 Unauthorized`. |
| **SEC-6** | **Optional TLS (`--tls`):** Support `--tls` (auto-generating an ephemeral self-signed X.509 certificate via `rcgen` with SANs for the bound LAN IP + `.local` host) and `--tls-cert <PATH> --tls-key <PATH>` (for `mkcert` trusted local certificates) served via `axum-server` + `rustls`. | With `--tls`, both Workspace and Proxy listeners serve HTTPS/WSS cleanly and set the `Secure` cookie attribute. |

---

## 4. Canonical CLI Specification

```text
USAGE:
    lanpipe [OPTIONS] [PATHS]...
    lanpipe recv [OPTIONS]        # Supports --ttl, --idle, --bind, --port, --mdns, --tls, --tls-cert, --tls-key, --no-qr, --quiet, -v/--verbose

ARGS:
    [PATHS]...                    Files or directories to share for download (Send mode)

SUBCOMMANDS:
    recv                          Receive a single file or text payload from a peer to stdout

OPTIONS:
    -d, --drop <DIR>              Enable uploads into target directory (created if missing)
    -p, --proxy <[NAME=][HOST:]PORT>  Reverse-proxy localhost:<PORT> (or HOST:PORT with opt-in) on an ephemeral LAN port (repeatable)
        --allow-non-loopback-proxy    Permit non-loopback upstream hosts in --proxy (disabled by default; SEC-5)
        --pad / --no-pad          Explicitly enable or disable Scratchpad tab (default: auto)
    -r, --read-only               Disallow all uploads, peer scratchpad writes, and recv
        --ttl <DURATION>          Auto-shutdown after wall-clock duration (e.g., 15m, 2h)
        --idle <DURATION>         Auto-shutdown after inactivity duration (e.g., 10m)
        --once                    Auto-shutdown after first completed download or upload
        --on-conflict <POLICY>    Upload filename conflict policy: rename | overwrite | reject [default: rename]
        --max-upload-size <SIZE>  Max total upload quota (e.g., 5GB, 500MB)
        --pipe-buffer-lines <N>   Max lines retained in Pipe Out ring buffer [default: 5000]
        --pipe-buffer-mb <N>      Max MiB retained in Pipe Out ring buffer [default: 10]
        --bind <IP>               Specific IP address to bind (default: 0.0.0.0)
        --port <PORT>             Workspace TCP port (default: 0 = ephemeral)
        --mdns                    Announce session on LAN via mDNS (.local)
        --tls                     Enable HTTPS using an ephemeral self-signed cert (rustls)
        --tls-cert <PATH>         PEM certificate file (requires --tls-key)
        --tls-key <PATH>          PEM private key file (requires --tls-cert)
        --no-qr                   Suppress terminal QR code rendering
        --tui                     Launch interactive terminal dashboard (stderr/tty)
    -q, --quiet                   Print only the join URL to stderr
    -v, --verbose                 Enable debug tracing to stderr (never logs secrets)
    -h, --help                    Print help
    -V, --version                 Print version
```
