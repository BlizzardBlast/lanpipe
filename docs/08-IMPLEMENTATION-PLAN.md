# 08 — Implementation Plan & Cargo Blueprint

**Product:** `lanpipe` v1.0.0
**Strategy:** Incremental vertical slices (`M0` through `M5`). Every milestone produces a runnable, testable binary and must pass all verification gates in `AGENTS.md` before advancing.

---

## 1. Verified Crate Stack & `Cargo.toml` Blueprint

All crate versions below are verified for the late-2026 Rust ecosystem (Edition 2024, MSRV `1.88.0`):

```toml
[package]
name = "lanpipe"
version = "0.1.0"
edition = "2024"
rust-version = "1.88"
description = "Zero-install, session-scoped LAN workspace for files, CLI pipes, scratchpad, and localhost previews"
license = "MIT"

[features]
default = []
dev-no-web = [] # Allows backend-only compilation/tests without building web/dist

[dependencies]
# Async runtime & HTTP server
tokio = { version = "1", features = ["full"] }
tokio-util = { version = "0.7", features = ["io", "rt"] }
axum = { version = "0.8", features = ["ws", "macros"] }
axum-server = { version = "0.9", features = ["tls-rustls"] }
axum-reverse-proxy = { version = "3", default-features = false }
tower = "0.5"
tower-http = { version = "0.6", features = ["catch-panic", "set-header"] }
futures-util = { version = "0.3", features = ["io"] }
bytes = "1"
http = "1"

# CLI, terminal, QR & TUI
clap = { version = "4.6", features = ["derive", "env"] }
bytesize = "2"
qr2term = "0.3"
crossterm = { version = "0.28", features = ["use-dev-tty"] }
ratatui = { version = "0.30", default-features = false, features = ["crossterm_0_28"] }

# Networking & Discovery
if-addrs = "0.16"
mdns-sd = "0.23"

# Security, Auth & TLS
rand = "0.9"
base64 = "0.22"
hmac = "0.12"
sha2 = "0.10"
subtle = "2.6"
zeroize = "1"
rcgen = { version = "0.14", default-features = false, features = ["crypto", "pem", "aws_lc_rs"] }
rustls = { version = "0.23", default-features = false, features = ["aws_lc_rs", "std", "tls12"] }

# Transfers, Embedded Assets & Serialization
rust-embed = { version = "8", features = ["compression", "interpolate-folder-path"] }
async_zip = { version = "0.0.19", features = ["tokio", "deflate"] }
mime_guess = "2"
percent-encoding = "2"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
time = { version = "0.3", features = ["formatting", "parsing", "serde"] }
uuid = { version = "1", features = ["v7"] }
dashmap = "6"
parking_lot = "0.12"
fs2 = "0.4" # Free disk space inspection for upload quota calculation

# Errors & Logging
thiserror = "2"
anyhow = "1"
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter"] }

[dev-dependencies]
reqwest = { version = "0.12", default-features = false, features = ["cookies", "json", "rustls-tls", "stream"] }
tokio-tungstenite = { version = "0.26", features = ["rustls-tls-webpki-roots"] }
tempfile = "3"
async-zip-test = { package = "zip", version = ">=9.0.5, <9.8", default-features = false, features = ["deflate"] } # Independent std ZIP verifier for streaming ZIP tests

[profile.release]
opt-level = "z"
lto = "thin"
codegen-units = 1
strip = true
```

*Implementation Notes on 2026 Crate APIs:*
1. Call `let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();` once at startup in `main.rs` (required by `axum-server` 0.9 when using `tls-rustls` alongside `axum-reverse-proxy` TLS features).
2. With `rand 0.9`, generate cryptographic random bytes via `rand::rngs::OsRng` (`use rand::TryRngCore; OsRng.try_fill_bytes(&mut buf)` or `rand::rng().fill_bytes(&mut buf)` backed by `ThreadRng` seeded from OS CSPRNG). Prefer explicit OS CSPRNG (`getrandom` / `OsRng`) for the 256-bit session capability token and cookie HMAC key.

---

## 2. Milestone Roadmap & Dependency Graph

```text
M0 (Core Shell, Net, Auth, Lifecycle)
  ├──> M1 (Embedded SPA + Send Files + Streaming ZIP + Scratchpad)
  │      └──> M2 (Resumable tus Uploads + Path Guard + Quota + Recv Mode)
  ├──> M3 (Live Pipe Out Ring Buffer + Backpressure + ANSI Viewer)
  └──> M4 (Authenticated Multi-Port Localhost Proxy + HMR + TLS + mDNS)
         └──> M5 (Interactive Tab NIC Switcher, Optional TUI, Hardening, Benchmarks & Packaging)
```

### Milestone M0: Foundation, Networking & Security Core
* **Goal:** Runnable CLI that scores LAN interfaces, prints a working QR code to `stderr`, authenticates peers via `/join?t=...` -> `lanpipe_sid` HMAC cookie, enforces Origin/Read-Only guards, serves `/api/session`, and shuts down cleanly on `Ctrl+C` / `--ttl` / `--idle`.
* **Modules:** `cli.rs`, `error.rs`, `state.rs`, `net/interfaces.rs`, `net/qr.rs`, `net/diag.rs`, `auth/token.rs`, `auth/middleware.rs`, `server/mod.rs`, `server/routes.rs` (`/join`, `/healthz`, `/api/session`), `lifecycle/mod.rs`.
* **Requirements Covered:** `FR-1.1` (parsing), `FR-1.2`, `FR-1.3`, `FR-2.1`, `FR-2.3` (QR), `FR-2.4`, `SEC-1`, `SEC-2`, `SEC-4`, `NFR-2`, `NFR-5`, `NFR-6`.
* **Exit Gate:** `tests/auth_security.rs` (handshake, invalid token `401`, forged cookie `401`, bad `Origin` `403`, read-only `403`) + unit tests for `net::interfaces` scoring with mock Docker/VPN/Wi-Fi adapters + zero bytes on `stdout`.

### Milestone M1: Embedded SPA, File/Folder Downloads & Ephemeral Scratchpad
* **Goal:** End-to-end usable v0.1! Users can run `lanpipe ./file.pdf ./folder/`, scan the QR on a phone, browse files, download files with HTTP `Range`, download folders as live-streamed ZIPs, and exchange notes/links in real time via Scratchpad with plain-HTTP clipboard copy.
* **Modules:** `web/` (Vite/Preact scaffold, `App.tsx`, `FilesView.tsx`, `ScratchpadView.tsx`, `ws.ts`, `clipboard.ts`), `build.rs`, `server/assets.rs`, `server/ws.rs`, `transfer/registry.rs`, `transfer/zip_stream.rs`, `scratchpad/mod.rs`.
* **Requirements Covered:** `FR-3.3`, `FR-5.1`, `FR-5.2`, `FR-5.3`, `FR-7.1`, `FR-7.2`, `NFR-1` (download streaming), `NFR-3`, `NFR-7`.
* **Exit Gate:** Integration tests verifying `206 Partial Content`, `416`, streaming ZIP integrity extracted with an independent `zip` crate, symlink-escape exclusion in ZIPs, Scratchpad WS fan-out & 64 KiB cap, and offline network test confirming zero external requests.

### Milestone M2: Resumable `tus` Uploads, Path Containment & Reverse Pipe (`recv`)
* **Goal:** Complete bidirectional file and terminal ingestion (`--drop` and `lanpipe recv`).
* **Modules:** `transfer/path_guard.rs`, `transfer/tus.rs`, `server/routes.rs` (`/api/receive`), `web/src/api/tus.ts`, `web/src/views/RecvView.tsx`, dropzone integration in `FilesView.tsx`.
* **Requirements Covered:** `FR-3.1`, `FR-3.2`, `FR-3.4`, `FR-4.4`, `SEC-3`, `NFR-1` (upload streaming), `NFR-5`.
* **Exit Gate:** `tests/transfer_tus.rs` covering multi-chunk upload, simulated mid-upload disconnect + `HEAD` offset resume, SHA-256 verification, `rename`/`overwrite`/`reject` policies, nested folder creation, exhaustive path traversal & symlink escape attacks, quota enforcement, staging `.part` cleanup on shutdown, and `lanpipe recv` streaming cleanly to `stdout` with `409` on second concurrent sender.

### Milestone M3: Live CLI Pipe Out (`stdin` Ring Buffer + Backpressure + ANSI Viewer)
* **Goal:** Full support for `cmd | lanpipe` with late-joiner backlog sync, non-blocking lag recovery, and a fast XSS-safe ANSI browser log viewer.
* **Modules:** `pipe/ring_buffer.rs`, `pipe/broker.rs`, `server/ws.rs` (pipe subscription + batching), `web/src/utils/ansi.ts`, `web/src/views/PipeView.tsx`.
* **Requirements Covered:** `FR-4.1`, `FR-4.2`, `FR-4.3`.
* **Exit Gate:** `tests/pipe_backpressure.rs` verifying bounded ring buffer eviction, zero gap/duplicate handoff on late join, `pipe_lagged` event under high-rate burst (`500,000` lines) without stalling producer, and frontend unit tests verifying SGR ANSI rendering + HTML XSS escaping.

### Milestone M4: Authenticated Multi-Port Localhost Proxy, `--tls` & `--mdns`
* **Goal:** Full support for `--proxy [NAME=]PORT` with HTTP + WebSocket HMR, optional `--tls` (`rcgen` / `mkcert`), and `--mdns` `.local` announcements.
* **Modules:** `proxy/mod.rs`, `server/tls.rs`, `net/mdns.rs`, `web/src/views/ProxyView.tsx`.
* **Requirements Covered:** `FR-2.3` (mDNS), `FR-6.1`, `FR-6.2`, `FR-6.3`, `SEC-5`, `SEC-6`.
* **Exit Gate:** `tests/proxy_hmr.rs` spinning up a mock loopback HTTP+WS server and asserting: (1) unauthenticated proxy port request -> `401`, (2) authenticated peer cookie from Workspace port works seamlessly on Proxy port, (3) `Host` header rewritten to `localhost:<port>`, (4) bidirectional WebSocket frames flow cleanly, (5) health badge flips offline when upstream stops, and (6) `--tls` serves valid HTTPS/WSS with `Secure` cookie.

### Milestone M5: Polish, Interactive `Tab` NIC Switcher, Optional TUI & Release Verification
* **Goal:** Production polish, cross-platform verification, binary size & memory benchmarking, and release readiness.
* **Modules:** Interactive `Tab` cycling in `net/qr.rs`, optional `--tui` in `tui/mod.rs`, `--quiet` formatting, release build checks.
* **Requirements Covered:** `FR-2.2`, `FR-7.3`, `NFR-1`, `NFR-2`, `NFR-3`, `NFR-4`, `NFR-7`.
* **Exit Gate:** Full pass of `docs/09-TEST-AND-QA-PLAN.md` including 2 GiB streaming RSS measurement (`<= 60 MiB`), cold startup timing (`<= 150 ms`), stripped release binary size (`<= 15 MiB`), and real-device iOS Safari + Android Chrome smoke tests.
