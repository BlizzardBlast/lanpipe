# 03 — System Architecture Design

**Product:** `lanpipe` v1.0.0
**Architectural Style:** Async Modular Monolith (Single Rust Binary + Embedded SPA)

---

## 1. High-Level Topology

`lanpipe` runs a single Tokio multi-threaded runtime hosting one **Workspace Server** and zero or more **Proxy Listeners** (one dedicated ephemeral port per `--proxy` target).

```text
+---------------------------------------------------------------------------------+
|                         HOST MACHINE (Single `lanpipe` Process)                 |
|                                                                                 |
|  [CLI / Stdio]                                       [Network & Discovery]      |
|   - stdin  ---> PipeBroker (RingBuffer + Broadcast)   - if-addrs NIC Scorer     |
|   - stdout <--- RecvBridge (Single-Claim Stream)      - qr2term (stderr)        |
|   - stderr <--- Status / QR / TUI / Tracing           - mdns-sd (.local)        |
|                                                                                 |
|  +---------------------------+      Shared Arc<AppState>                        |
|  | Workspace Server (:49152) |<-----------------------------+                   |
|  |  - Auth & Origin MW       |                              |                   |
|  |  - Embedded SPA (/)       |    +--------------------+    |                   |
|  |  - Files & ZIP (/api/files)    |  Core Subsystems   |    |                   |
|  |  - tus Uploads (/api/uploads)  |  - AuthService     |    |                   |
|  |  - Recv (/api/receive)    |    |  - ResourceRegistry|    |                   |
|  |  - WS Hub (/ws)           |    |  - UploadManager   |    |                   |
|  +---------------------------+    |  - PipeHub         |    |                   |
|                                   |  - ScratchpadStore |    |                   |
|  +---------------------------+    |  - LifecycleGuard  |    |                   |
|  | Proxy Listener (:49153)   |<---+--------------------+    |                   |
|  |  - Shared Auth MW         |                              |                   |
|  |  - HTTP/WS Reverse Proxy  |---> 127.0.0.1:3000 (Vite/Next/API)              |
|  +---------------------------+                                                  |
+---------------------------------------------------------------------------------+
                 ^                                        ^
                 | HTTP(S) / WS (Cookie: lanpipe_sid)     | HTTP(S) / WS (Same Cookie!)
                 v                                        v
+---------------------------------------------------------------------------------+
|                   LAN PEER (iOS Safari / Android Chrome / Desktop)              |
|   1. Scans QR -> GET :49152/join?t=... -> Sets Host Cookie -> 303 to /          |
|   2. Uses Workspace SPA on :49152 (Files, tus Drop, Live Logs, Scratchpad)      |
|   3. Taps Preview Card -> Opens :49153/ (Auto-authenticated via same-host cookie)|
+---------------------------------------------------------------------------------+
```

---

## 2. Requirements-to-Architecture Traceability Matrix

| Requirement IDs | Subsystem / Module | Mechanism & Crates |
|---|---|---|
| `FR-1.1`, `FR-1.2`, `FR-1.3`, `FR-7.3` | `cli`, `lifecycle`, `tui` | `clap` v4.6, `std::io::IsTerminal`, `CancellationToken`, `TaskTracker`, `ratatui` |
| `FR-2.1`, `FR-2.2`, `FR-2.3`, `FR-2.4` | `net::interfaces`, `net::qr`, `net::mdns`, `net::diag` | `if-addrs` v0.16, UDP default-route probe, `qr2term` v0.3, `mdns-sd` v0.22 |
| `FR-3.1`, `FR-3.2`, `FR-3.3`, `FR-3.4`, `NFR-1`, `NFR-3`, `NFR-5` | `transfer::tus`, `transfer::registry`, `transfer::zip_stream` | Streaming `tokio::fs::File`, atomic `.part` rename, `Range` responder, `async_zip` v0.0.19 over `tokio::io::duplex`, transfer `Semaphore` |
| `FR-4.1`, `FR-4.2`, `FR-4.3`, `FR-4.4` | `pipe::ring_buffer`, `pipe::broker`, `server::routes`, `server::ws` | Bounded `VecDeque` (`parking_lot::RwLock`), `tokio::sync::broadcast`, single-claim `AtomicBool` -> `tokio::io::stdout()` |
| `FR-5.1`, `FR-5.2`, `FR-5.3` | `scratchpad`, `web/src/utils/clipboard.ts` | Bounded in-memory `Vec<ScratchItem>`, WS fan-out, dual Clipboard API + `execCommand` fallback |
| `FR-6.1`, `FR-6.2`, `FR-6.3`, `SEC-5` | `proxy` | Dedicated `axum-server` listener per target, `axum-reverse-proxy` v2.4, Host header rewrite, 3s TCP health poller |
| `FR-7.1`, `FR-7.2`, `NFR-2`, `NFR-4`, `NFR-7` | `server::assets`, `web/` | Preact + TypeScript + Vite -> `rust-embed` v8 with `.br`/`.gz` & ETag `304` |
| `SEC-1`, `SEC-2`, `SEC-3`, `SEC-4`, `SEC-6`, `NFR-6` | `auth`, `transfer::path_guard`, `server::tls` | `rand::rngs::OsRng`, `subtle`, HMAC-SHA256 (`hmac` + `sha2`), canonical path guard, `rcgen` v0.14 + `axum-server` v0.9 (`tls-rustls`) |

---

## 3. Core Shared State (`src/state.rs`)

All HTTP routers, WebSocket connections, proxy servers, and background watchdogs share `Arc<AppState>`:

```rust
pub struct AppState {
    pub config: SessionConfig,                  // Immutable CLI flags, modes, limits
    pub auth: AuthService,                      // 256-bit token, HMAC key, peer DashMap
    pub resources: ResourceRegistry,            // Opaque ResourceId -> Canonical Path
    pub uploads: Option<UploadManager>,         // Active when --drop is configured
    pub pipe: Option<PipeHub>,                  // Active in Pipe Out mode
    pub recv: Option<RecvGate>,                 // Active in `lanpipe recv` mode
    pub scratchpad: Option<ScratchpadStore>,    // Active unless --no-pad or recv-only
    pub proxies: RwLock<Vec<ProxyStatus>>,      // Configured localhost proxy descriptors
    pub events: broadcast::Sender<ServerEvent>, // Unified fan-out for files/pad/proxy/closing
    pub transfer_permits: Arc<Semaphore>,       // Max 8 concurrent heavy disk/ZIP streams
    pub lifecycle: LifecycleCoordinator,        // CancellationToken, TaskTracker, idle clock
}
```

### Lock & Concurrency Rules
* **Never hold a `parking_lot::RwLock` across `.await`.** All lock acquisitions are sub-microsecond in-memory mutations or snapshot clones.
* **Two separate broadcast channels:**
  * `PipeHub.tx` (`capacity = 1024`): High-frequency terminal stream frames; lagging here drops only log lines without dropping critical control events.
  * `AppState.events` (`capacity = 256`): Low-frequency workspace control events (`files_updated`, `scratchpad_added`, `scratchpad_deleted`, `proxy_health`, `session_closing`).

---

## 4. Detailed Subsystem Designs

### 4.1 Network & Discovery Engine (`src/net/`)

#### Interface Scoring Algorithm (`src/net/interfaces.rs`)
1. Query all OS interfaces via `if_addrs::get_if_addrs()`.
2. Probe the OS default outbound IPv4 address using a non-transmitting UDP socket (`UdpSocket::bind("0.0.0.0:0")` -> `connect("1.1.1.1:80")` -> `local_addr()`). Never sends a packet.
3. Filter candidates to IPv4 addresses that are NOT loopback (`127.0.0.0/8`), NOT link-local (`169.254.0.0/16`), and NOT down (when operational status is available).
4. Compute deterministic score per candidate:
   * `+100` if RFC 1918 private LAN (`192.168.0.0/16`, `10.0.0.0/8`, `172.16.0.0/12`).
   * `+40` if interface name starts with known physical prefixes (`en`, `eth`, `wlan`, `wlp`, `Wi-Fi`, `Ethernet`).
   * `+25` if IP equals the OS default-route probe IP.
   * `-150` if point-to-point flag is set OR name matches virtual/tunnel/container denylist (`utun`, `wg`, `tun`, `tap`, `tailscale`, `ts`, `zt`, `docker`, `br-`, `veth`, `cni`, `flannel`, `virbr`, `vmnet`, `vboxnet`, `vEthernet`, `lo`).
   * `-50` if in CGNAT range (`100.64.0.0/10`, commonly Tailscale/WireGuard overlays).
5. Sort descending by score (tie-break by `192.168.*` > `10.*` > `172.16.*`, then lexical name).
6. Store the ranked list in `NetworkState`; index `0` is the initial QR target, and interactive `Tab` cycles `(idx + 1) % candidates.len()`.

#### Diagnostics (`src/net/diag.rs`)
* **WSL2 Detection:** On Linux, inspect `/proc/version` for `microsoft` / `WSL2`. If detected and only a Hyper-V private NAT address (`172.16–31.x`) is present without mirrored networking, print a 2-line notice explaining `networkingMode=mirrored` or Windows portproxy.
* **No-Connection Watchdog:** A background timer checks `auth.has_any_peer_connected()` after 20 seconds. If false and not `--quiet`, prints a concise tip about firewall prompts and Wi-Fi AP/client isolation to `stderr`.

### 4.2 Transfer & Archive Engine (`src/transfer/`)

#### `ResourceRegistry` (`src/transfer/registry.rs`)
* At startup, canonicalizes every CLI `[PATHS]...` entry via `std::fs::canonicalize`.
* Assigns each entry an opaque 16-character URL-safe Base62 `ResourceId` (generated from `OsRng`).
* Tracks file size, MIME guess (`mime_guess`), modification time, and `ResourceKind::{File, Directory}`.
* For directories, recursively walks entries strictly on-demand during ZIP generation (skipping symlinks that escape the canonical root directory).

#### Resumable `tus` Upload State Machine (`src/transfer/tus.rs`)
* Staging directory: `<drop_root>/.lanpipe-staging/` (created lazily on first upload, hidden from directory listings, wiped on graceful shutdown).
* Active upload state stored in `DashMap<UploadId, UploadSession>`:
  * `id`: 128-bit random hex ID.
  * `target_rel_path`: Pre-validated sanitized relative `PathBuf` (never contains `..` or root components).
  * `total_length: u64`
  * `committed_offset: AtomicU64`
  * `write_lock: Arc<tokio::sync::Mutex<()>>` (serializes concurrent `PATCH` retries for the same upload ID so two retries can never interleave bytes).
  * `staging_path: PathBuf` (`<drop_root>/.lanpipe-staging/<id>.part`).
  * `created_at / last_activity: Instant`.
* **Quota Accounting:** `UploadManager` tracks `reserved_bytes: AtomicU64`. On `POST /api/uploads`, atomically checks `reserved_bytes + total_length <= max_upload_quota`. Released on `DELETE`, timeout eviction, or finalized rename (where committed bytes stay counted against total session drop quota).
* **Finalization:** When `committed_offset == total_length`, `file.sync_data().await`, resolve final destination via `on_conflict` policy (`rename` / `overwrite` / `reject`), create parent subdirectories inside `<drop_root>`, `tokio::fs::rename(&staging_path, &final_path).await`, register the newly received file in the upload log, broadcast `files_updated`, and trigger `--once` if configured.

#### Streaming Folder ZIP (`src/transfer/zip_stream.rs`)
* Acquires a permit from `AppState.transfer_permits`.
* Creates `let (writer, reader) = tokio::io::duplex(256 * 1024);`.
* Spawns a tracked Tokio task wrapping `writer` in `async_zip::tokio::write::ZipFileWriter::with_tokio(writer)`:
  * Walks the canonical directory iteratively (no unbounded recursion; max depth 64).
  * Uses `Compression::Stored` by default for maximum LAN throughput and minimal CPU overhead (configurable if needed, or Deflate only for known text extensions).
  * Streams each file in `64 KiB` buffers into `entry_writer`, closing cleanly.
* Converts `reader` via `tokio_util::io::ReaderStream::with_capacity(reader, 64 * 1024)` into `axum::body::Body::from_stream(...)`.
* If the client disconnects mid-download, dropping `reader` causes `writer.write()` to return `BrokenPipe`, immediately aborting the producer task and releasing the semaphore permit.

### 4.3 Pipe & Backpressure Broker (`src/pipe/`)
* **Ring Buffer (`ring_buffer.rs`):**
  * Backed by `VecDeque<PipeFrame>` storing `{ seq: u64, ts_ms: i64, text: String }` plus `current_bytes: usize`.
  * Push invariant: while `len >= max_lines || current_bytes + frame.len() > max_bytes`, pop oldest front frame and decrement `current_bytes`. (A single line exceeding `max_bytes` is truncated cleanly at UTF-8 char boundary with `… [truncated]`.)
* **Stdin Reader (`broker.rs`):**
  * Reads `tokio::io::stdin()` into an `8 KiB` reusable buffer.
  * Splits on `
` (decoding lossy UTF-8 so arbitrary binary/ANSI byte streams never crash the reader) AND uses a `50 ms` flush timer (`tokio::select!`) so partial lines without a trailing newline (e.g., interactive progress bars or prompts) still appear promptly in the browser.
  * On `Ok(0)` (EOF), sets `eof = true`, broadcasts `PipeEvent::Eof`, and leaves the server running so connected peers can continue searching/downloading the captured log until the host presses `Ctrl+C` or `--ttl` expires.

### 4.4 Localhost Reverse Proxy (`src/proxy/mod.rs`)
* Parses `--proxy` specs:
  * `3000` -> `{ name: "port-3000", upstream_host: "127.0.0.1", upstream_port: 3000 }`
  * `web=3000` -> `{ name: "web", upstream_host: "127.0.0.1", upstream_port: 3000 }`
* For each target:
  1. Binds a `std::net::TcpListener` on `(bind_ip, 0)` to obtain an OS-assigned ephemeral `lan_port`.
  2. Builds an Axum `Router` backed by `axum_reverse_proxy::ReverseProxy::new("/", format!("http://127.0.0.1:{}", upstream_port))` configured with Host header rewrite (`localhost:<upstream_port>`), hop-by-hop stripping, `X-Forwarded-*` headers, and WebSocket upgrade forwarding.
  3. Wraps the proxy router with the exact same `auth_middleware` (verifying `lanpipe_sid` HMAC cookie) and `CatchPanicLayer`.
  4. Serves via `axum_server::from_tcp` (or `from_tcp_rustls` when `--tls` is active) using the shared shutdown `Handle`.
* A single background health-check task probes `tokio::net::TcpStream::connect(("127.0.0.1", port))` with a `500 ms` timeout every `3 seconds`, broadcasting `ServerEvent::ProxyHealth` only when reachability changes.

---

## 5. Memory Budget & Performance Envelope (`NFR-1`, `NFR-3`)

| Component | Hard Cap / Strategy | Worst-Case RAM |
|---|---|---|
| Tokio runtime + Axum + TLS (`rustls`) + Embedded SPA table | Static binary mapping | `~12 MiB` |
| Pipe Out Ring Buffer | `max_bytes = 10 MiB`, `max_lines = 5,000` | `10 MiB` (`0` if inactive) |
| Broadcast channel backlog | `1024` `Arc<PipeFrame>` pointers (shared with ring buffer) | `< 1 MiB` |
| Scratchpad Store | `500` items / `5 MiB` total hard cap | `5 MiB` (`0` if inactive) |
| Active streaming transfers (`Semaphore(8)`) | `8 × 256 KiB` stream/duplex buffers | `2 MiB` |
| Per-peer metadata & upload session maps | Bounded structs | `< 2 MiB` |
| **Total Steady-State Peak** | **O(1) w.r.t. file sizes** | **`~32 MiB` (ceiling: `60 MiB`)** |

---

## 6. Graceful Shutdown Sequence (`NFR-6`)

```text
Trigger (SIGINT / SIGTERM / --ttl / --idle / --once / recv complete)
  |
  +--> 1. lifecycle.cancel_token.cancel()
  |       Broadcast ServerEvent::SessionClosing { reason, grace_ms: 5000 } to all /ws clients
  |
  +--> 2. Call axum_server::Handle::graceful_shutdown(Some(Duration::from_secs(5)))
  |       on Workspace Server and all Proxy Listeners (stops accepting new sockets)
  |
  +--> 3. Await TaskTracker::wait() bounded by 5-second timeout
  |       (allows in-flight HTTP chunks & final renames to finish)
  |
  +--> 4. Cleanup Phase (runs unconditionally before exit):
  |       - Delete `<drop_root>/.lanpipe-staging/` and any orphaned `.part` files
  |       - Send mDNS goodbye packet (if `--mdns` enabled)
  |       - Restore terminal raw mode (if interactive Tab/TUI listener active)
  |       - Print concise session summary to stderr (unless --quiet)
  |
  +--> 5. Exit process with code 0
```

---

## 7. Canonical Repository Layout

```text
lanpipe/
├── Cargo.toml
├── build.rs                      # Checks web/dist/index.html (respects dev-no-web feature)
├── LICENSE
├── README.md
├── AGENTS.md
├── docs/                         # Full design documentation suite
├── web/                          # Preact + TypeScript + Vite SPA
│   ├── package.json
│   ├── tsconfig.json
│   ├── vite.config.ts            # Outputs pre-compressed .br and .gz into web/dist/
│   ├── index.html
│   └── src/
│       ├── main.tsx
│       ├── App.tsx               # Capability-adaptive tab router
│       ├── api/
│       │   ├── client.ts         # Typed REST client
│       │   ├── tus.ts            # Resumable tus v1.0.0 uploader + retry state machine
│       │   └── ws.ts             # Reconnecting WS multiplexer
│       ├── utils/
│       │   ├── ansi.ts           # Safe SGR ANSI -> DOM token parser (XSS-safe)
│       │   ├── clipboard.ts      # Clipboard API + plain-HTTP execCommand fallback
│       │   └── format.ts         # Bytes, throughput, relative time helpers
│       ├── views/
│       │   ├── FilesView.tsx     # Shared files & streaming folder ZIP downloads + Drop zone
│       │   ├── PipeView.tsx      # Full-screen ANSI log viewer, search, pause, .log export
│       │   ├── RecvView.tsx      # Minimal single-submission "Send to Host Terminal" UI
│       │   ├── ScratchpadView.tsx# Real-time notes/snippets/links cards
│       │   └── ProxyView.tsx     # Localhost preview cards with live health badges
│       └── styles/
│           └── app.css           # Mobile-first semantic CSS with dark/light mode
├── src/
│   ├── main.rs                   # CLI entrypoint, Tokio runtime, signal & stdio wiring
│   ├── lib.rs                    # Library exports for integration testing
│   ├── cli.rs                    # clap definitions, mode resolution, arg validation
│   ├── state.rs                  # AppState, SessionConfig, SessionManifest, ServerEvent
│   ├── error.rs                  # AppError -> HTTP status & JSON error envelope
│   ├── net/
│   │   ├── mod.rs
│   │   ├── interfaces.rs         # if-addrs enumeration & LAN NIC scoring heuristic
│   │   ├── mdns.rs               # Optional RFC 6762 mDNS service announcer
│   │   ├── qr.rs                 # UTF-8 terminal QR printer & interactive Tab switcher
│   │   └── diag.rs               # WSL2 detection & 20s no-connection hint watchdog
│   ├── auth/
│   │   ├── mod.rs
│   │   ├── token.rs              # OsRng capability token, subtle verify, HMAC-SHA256 cookie
│   │   └── middleware.rs         # Cookie auth, Origin/CSWSH check, read-only guard
│   ├── server/
│   │   ├── mod.rs                # Main Axum router builder & axum-server launcher
│   │   ├── tls.rs                # Ephemeral rcgen self-signed cert & PEM loader
│   │   ├── assets.rs             # rust-embed static handler with .br/.gz & ETag 304
│   │   ├── routes.rs             # /join, /api/session, /api/files, /api/receive
│   │   └── ws.rs                 # Multiplexed WS handler, backlog sync, lag recovery
│   ├── transfer/
│   │   ├── mod.rs
│   │   ├── path_guard.rs         # Strict relative-path sanitizer & canonical containment
│   │   ├── registry.rs           # Opaque ResourceId -> canonical host path map
│   │   ├── tus.rs                # tus v1.0.0 handlers, atomic .part staging, quota
│   │   └── zip_stream.rs         # Streaming async_zip directory responder
│   ├── pipe/
│   │   ├── mod.rs
│   │   ├── ring_buffer.rs        # Bounded VecDeque line/byte ring buffer
│   │   └── broker.rs             # Non-blocking stdin reader & broadcast publisher
│   ├── scratchpad/
│   │   └── mod.rs                # Bounded volatile in-memory note store
│   ├── proxy/
│   │   └── mod.rs                # Dedicated ephemeral HTTP+WS reverse proxies & health poll
│   ├── lifecycle/
│   │   └── mod.rs                # TTL, idle, --once watchdogs & 3-stage graceful drain
│   └── tui/
│       └── mod.rs                # Optional ratatui status dashboard
└── tests/
    ├── auth_security.rs          # Token/cookie, Origin/CSWSH, path traversal, proxy auth
    ├── transfer_tus.rs           # Chunked upload, disconnect/resume, conflict, quota, ZIP
    ├── pipe_backpressure.rs      # Late-joiner backlog, lagged subscriber recovery, recv stdout
    ├── proxy_hmr.rs              # HTTP + WebSocket upstream forwarding & Host rewrite
    └── lifecycle_shutdown.rs     # --ttl, --idle, --once, staging cleanup
