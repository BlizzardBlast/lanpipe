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
| `FR-2.1`, `FR-2.2`, `FR-2.3`, `FR-2.4` | `net::interfaces`, `net::qr`, `net::mdns`, `net::diag` | `if-addrs` v0.16, UDP default-route probe, `qr2term` v0.3, `mdns-sd` v0.23 |
| `FR-3.1`, `FR-3.2`, `FR-3.3`, `FR-3.4`, `NFR-1`, `NFR-3`, `NFR-5` | `transfer::tus`, `transfer::registry`, `transfer::zip_stream` | Streaming `tokio::fs::File`, atomic `.part` rename, `Range` responder, `async_zip` v0.0.19 over bounded `mpsc::channel` (`ChannelAsyncWriter`), transfer/download `Semaphore`s |
| `FR-4.1`, `FR-4.2`, `FR-4.3`, `FR-4.4` | `pipe::ring_buffer`, `pipe::broker`, `server::routes`, `server::ws` | Bounded `VecDeque` (`parking_lot::RwLock`), `tokio::sync::broadcast`, single-claim `AtomicBool` -> `tokio::io::stdout()` |
| `FR-5.1`, `FR-5.2`, `FR-5.3` | `scratchpad`, `web/src/utils/clipboard.ts` | Bounded in-memory `VecDeque<ScratchItem>`, WS fan-out, dual Clipboard API + `execCommand` fallback |
| `FR-6.1`, `FR-6.2`, `FR-6.3`, `SEC-5` | `proxy` | Dedicated `axum-server` listener per target, `axum-reverse-proxy` v3, Host header rewrite, 3s TCP health poller |
| `FR-7.1`, `FR-7.2`, `NFR-2`, `NFR-4`, `NFR-7` | `server::assets`, `web/` | Preact + TypeScript + Vite -> `rust-embed` v8 with `.br`/`.gz` & ETag `304` |
| `SEC-1`, `SEC-2`, `SEC-3`, `SEC-4`, `SEC-6`, `NFR-6` | `auth`, `transfer::path_guard`, `server::tls` | `rand::rngs::OsRng`, `subtle`, HMAC-SHA256 (`hmac` + `sha2`), canonical path guard, `rcgen` v0.14 + `axum-server` v0.9 (`tls-rustls`) |

---

## 3. Core Shared State (`src/state.rs`)

All HTTP routers, WebSocket connections, proxy servers, and background watchdogs share `Arc<AppState>`:

```rust
pub struct AppState {
    pub session_id: Uuid,                       // Unique session ID (UUID v7)
    pub config: SessionConfig,                  // Immutable CLI flags, modes, limits
    pub auth: AuthService,                      // 256-bit token, HMAC key, peer store
    pub network: NetworkState,                  // Ranked IPv4/IPv6 candidates & active NIC index
    pub origin_policy: OriginPolicy,            // Per-port RFC 6454 Origin allowlist
    pub resources: ResourceRegistry,            // Opaque ResourceId -> Canonical Path
    pub uploads: Option<Arc<UploadManager>>,    // Active when --drop is configured
    pub pipe: Option<Arc<PipeHub>>,             // Active in Pipe Out mode
    pub recv: Option<Arc<RecvGate>>,            // Active in `lanpipe recv` mode
    pub received_files: RwLock<Vec<ReceivedFileRecord>>, // Bounded history of completed uploads
    pub scratchpad: Option<ScratchpadStore>,    // Active unless --no-pad or recv-only
    pub proxies: RwLock<Vec<ProxyStatus>>,      // Configured localhost proxy descriptors
    pub events: broadcast::Sender<ServerEvent>, // Unified fan-out for files/pad/proxy/closing
    pub transfer_permits: Arc<Semaphore>,       // Max 8 concurrent upload/recv streams
    pub download_permits: Arc<Semaphore>,       // Max 8 concurrent file/ZIP download streams
    pub ws_permits: Arc<Semaphore>,             // Max 64 concurrent /ws connections
    pub ws_sync_permits: Arc<Semaphore>,        // Max 4 concurrent initial /ws backlog syncs
    pub join_limiter: JoinFailureLimiter,       // Per-IP /join brute-force failure throttle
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
6. Store the ranked list in `NetworkState`; index `0` is the initial QR target, and interactive `Tab` cycles `(idx + 1) % candidates.len()`. For `--bind ::`, `NetworkState::discover` ranks IPv6 candidates with physical-vs-virtual scoring (probing the default IPv6 route via UDP connect to `[2606:4700:4700::1111]:80`), retains dual-stack IPv4 addresses on Unix for TLS SANs and fallback when no non-link-local IPv6 exists, and exposes `active_iface_name()` and `tls_san_ips()`.

#### Diagnostics (`src/net/diag.rs`)
* **WSL2 Detection:** On Linux, inspect `/proc/version` for `microsoft` / `WSL2`. If detected and only a Hyper-V private NAT address (`172.16–31.x`) is present without mirrored networking, print a 2-line notice explaining `networkingMode=mirrored` or Windows portproxy.
* **No-Connection Watchdog:** A background timer checks `auth.has_any_peer_connected()` after 20 seconds. If false and not `--quiet`, prints a concise tip about firewall prompts and Wi-Fi AP/client isolation to `stderr`.

### 4.2 Transfer & Archive Engine (`src/transfer/`)

#### `ResourceRegistry` (`src/transfer/registry.rs`)
* At startup, canonicalizes every CLI `[PATHS]...` entry via `std::fs::canonicalize`.
* Assigns each entry an opaque 16-character URL-safe Base62 `ResourceId` (generated from `OsRng`).
* Tracks file size, MIME guess (`mime_guess`), modification time, and `ResourceKind::{File, Directory}`.
* For directories, recursively walks entries strictly on-demand during ZIP generation (skipping symlinks that escape the canonical root directory).

#### Resumable `tus` Upload State Machine (`src/transfer/tus.rs` & `upload_manager.rs`)
* Staging directory: `<drop_root>/.lanpipe-staging/` (created lazily on first upload, hidden from directory listings, wiped on graceful shutdown).
* Active upload state stored in `DashMap<UploadId, Arc<UploadSession>>`:
  * `id`: 128-bit random hex ID.
  * `target_rel_path`: Pre-validated sanitized relative `PathBuf` (never contains `..` or root components).
  * `total_length: u64`
  * `committed_offset: AtomicU64`
  * `write_lock: Arc<tokio::sync::Mutex<()>>` (serializes concurrent `PATCH` retries for the same upload ID so two retries can never interleave bytes).
  * `staging_path: PathBuf` (`<drop_root>/.lanpipe-staging/<id>.part`).
  * `raw_metadata: Option<String>` (echoed back on `HEAD /api/uploads/{id}`).
  * `last_activity_ms: AtomicU64` (elapsed ms since `UploadManager::started_at()`).
* **Quota Accounting:** `UploadManager` tracks `used_and_reserved_bytes: AtomicU64` and `active_session_slots: AtomicUsize` (`MAX_ACTIVE_UPLOAD_SESSIONS = 1024`). On `POST /api/uploads`, atomically checks `used_and_reserved_bytes + total_length <= max_upload_quota`. Released on `DELETE`, timeout eviction, or rejected finalization (committed bytes stay counted against total session drop quota after successful rename).
* **Finalization:** When `committed_offset == total_length`, `file.sync_data().await`, resolve final destination via `on_conflict` policy (`rename` / `overwrite` / `reject`), create parent subdirectories inside `<drop_root>`, `tokio::fs::rename(&staging_path, &final_path).await`, register the newly received file in the upload log, broadcast `files_updated`, and trigger `--once` if configured.

#### Streaming Folder ZIP (`src/transfer/zip_stream.rs`)
* Acquires a permit from `AppState.download_permits` and an `ActiveTransferGuard`, moving both into the **producer task** so stall timeouts release them immediately even if Hyper is blocked on a full channel.
* Spawns a tracked Tokio task streaming `async_zip::tokio::write::ZipFileWriter` through a bounded `mpsc::channel` (`ChannelAsyncWriter` + `GuardedZipStream`):
  * Walks the canonical directory iteratively (no unbounded recursion; max depth 64).
  * Uses `Compression::Stored` by default for maximum LAN throughput and minimal CPU overhead; uses `.force_no_zip64()` when total size `< 3.5 GiB` and entry count `< 60,000` for broad archive tool compatibility, and automatically flips `force_zip64` for retries if a directory grows past ZIP32 limits mid-stream.
  * Streams each file in `64 KiB` buffers into `entry_writer` (checking `meta.is_file()` before opening the entry stream), emits zero-byte empty directory entries, preserves Unix permissions and modification timestamps, follows safe in-root file symlinks, and skips directory symlinks, Windows NTFS junctions (`is_symlink_or_junction`), escaping/staging symlinks, and `.lanpipe-staging` entries.
* If the client disconnects mid-download, dropping `GuardedZipStream` closes the channel receiver, immediately aborting the producer task and releasing the permit and active transfer guard.

### 4.3 Pipe & Backpressure Broker (`src/pipe/`)
* **Ring Buffer (`ring_buffer.rs`):**
  * Backed by `VecDeque<PipeFrame>` storing `{ seq: u64, ts_ms: i64, text: String }` plus `current_bytes: usize`.
  * Push invariant: while `len >= max_lines || current_bytes + frame.len() > max_bytes`, pop oldest front frame and decrement `current_bytes`. (A single line exceeding `max_bytes` is truncated cleanly at UTF-8 char boundary with `… [truncated]` and shrunk to fit.)
* **Stdin Reader (`broker.rs`):**
  * Reads `tokio::io::stdin()` into an `8 KiB` reusable buffer.
  * Splits on `\n` (normalizing `\r\n` even across chunk boundaries and decoding lossy UTF-8 while holding back incomplete trailing UTF-8 sequences) AND uses a `50 ms` flush timer (`tokio::select!`) so partial lines without a trailing newline (e.g., interactive progress bars or prompts) still appear promptly in the browser.
  * On `Ok(0)` (EOF), sets `eof = true`, broadcasts `PipeEvent::Eof`, and leaves the server running so connected peers can continue searching/downloading the captured log until the host presses `Ctrl+C` or `--ttl` expires.

### 4.4 Localhost Reverse Proxy (`src/proxy/mod.rs`)
* Parses `--proxy` specs (loopback-only unless `--allow-non-loopback-proxy` is set):
  * `3000` -> `{ name: "port-3000", upstream_host: "127.0.0.1", upstream_port: 3000 }`
  * `web=3000` -> `{ name: "web", upstream_host: "127.0.0.1", upstream_port: 3000 }`
* For each target:
  1. Binds a `tokio::net::TcpListener` on `(bind_ip, 0)` to obtain an OS-assigned ephemeral `lan_port`.
  2. Builds an Axum `Router` backed by `axum_reverse_proxy` (`XForwardedFor::Preserve`, `with_upstream_timeout(30s)`) stripping client-nominated `Connection` hop-by-hop headers (preserving only `upgrade`), setting authoritative `X-Forwarded-For`, `X-Forwarded-Host`, `X-Forwarded-Proto`, RFC 7239 `Forwarded`, and rewriting `Host` to `localhost:<upstream_port>`.
  3. Wraps the proxy router with `require_proxy_auth_middleware` (verifying `lanpipe_sid` HMAC cookie and applying security headers on `401` rejections), `validate_origin_middleware` (`OriginPolicy::for_port(lan_port)`), `touch_activity_middleware`, `rewrite_proxy_headers_middleware` (inserting `TunnelCancellation(cancel)` and stripping `lanpipe_sid` from `Cookie`/`Set-Cookie` while intentionally leaving upstream response security headers unmodified), `DefaultBodyLimit::disable()`, and `CatchPanicLayer` (applying security headers on `500` panic responses).
  4. Serves via `axum_server::from_tcp` (or `from_tcp_rustls` when `--tls` is active) using the shared `configure_http_builder!` settings and shutdown `Handle`.
* A single background health-check task probes the upstream TCP endpoint (racing IPv4 + IPv6 for `localhost`) with a `500 ms` timeout every `3 seconds`, broadcasting `ServerEvent::ProxyHealth` only when reachability changes.

---

## 5. Memory Budget & Performance Envelope (`NFR-1`, `NFR-3`)

| Component | Hard Cap / Strategy | Worst-Case RAM |
|---|---|---|
| Tokio runtime + Axum + TLS (`rustls`) + Embedded SPA table | Static binary mapping | `~12 MiB` |
| Pipe Out Ring Buffer | `max_bytes = 10 MiB`, `max_lines = 5,000` | `10 MiB` (`0` if inactive) |
| Broadcast channel backlog | `1024` `Arc<PipeFrame>` pointers (shared with ring buffer) | `< 1 MiB` |
| Scratchpad Store | `500` items / `5 MiB` total hard cap | `5 MiB` (`0` if inactive) |
| Active uploads (`transfer_permits = 8`) & downloads (`download_permits = 8`) + WS sync (`ws_sync_permits = 4`) | Bounded `64 KiB`–`256 KiB` streaming chunks / `mpsc` queues | `~4–6 MiB` |
| Per-peer metadata (`RwLock<HashMap>`) & upload session maps | Bounded structs | `< 2 MiB` |
| **Total Steady-State Peak** | **O(1) w.r.t. file sizes** | **`~34 MiB` (ceiling: `60 MiB`)** |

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
├── install.sh                    # POSIX release installer (macOS/Linux)
├── install.ps1                   # PowerShell release installer (Windows)
├── LICENSE
├── README.md
├── AGENTS.md
├── docs/                         # Full design documentation suite
├── web/                          # Preact + TypeScript + Vite SPA
│   ├── package.json
│   ├── biome.json                # Formatter & linter configuration
│   ├── tsconfig.json
│   ├── vite.config.ts            # Inline precompressAssets() (.br and .gz into web/dist/)
│   ├── index.html
│   └── src/
│       ├── main.tsx
│       ├── App.tsx               # Capability-adaptive tab router
│       ├── api/
│       │   ├── client.ts         # Typed REST client
│       │   ├── tus.ts            # Resumable tus v1.0.0 uploader + retry state machine
│       │   ├── tusStorage.ts     # Validated sessionStorage persistence helpers
│       │   └── ws.ts             # Reconnecting WS multiplexer
│       ├── components/
│       │   ├── CopyFallbackDialog.tsx
│       │   ├── ErrorBoundary.tsx
│       │   ├── Icons.tsx
│       │   └── UploadQueueSection.tsx
│       ├── utils/
│       │   ├── ansi.ts           # Safe SGR ANSI -> DOM token parser (XSS-safe)
│       │   ├── clipboard.ts      # Clipboard API + plain-HTTP execCommand fallback
│       │   ├── dropEntries.ts    # Directory drag-drop & picker helpers
│       │   ├── format.ts         # Bytes, throughput, relative time, safe links
│       │   ├── pipeLog.ts        # Client ring-buffer state & filtering
│       │   ├── scratchpad.ts     # Bounded scratchpad append helper
│       │   ├── tabs.ts           # Capability-to-tab resolver
│       │   ├── useCopyFeedback.ts
│       │   ├── useCountdown.ts
│       │   ├── useTheme.ts
│       │   ├── useUploadQueue.ts
│       │   └── useWorkspaceSession.ts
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
│   │   ├── qr.rs                 # UTF-8 terminal QR printer
│   │   ├── tty.rs                # Raw-mode key handling & terminal label sanitization
│   │   └── diag.rs               # WSL2 detection & 20s no-connection hint watchdog
│   ├── auth/
│   │   ├── mod.rs
│   │   ├── cookie.rs             # Cookie formatting & multi-header extraction
│   │   ├── join_limiter.rs       # Per-IP /join brute-force failure throttle
│   │   ├── origin.rs             # Per-port Origin allowlist validator
│   │   ├── peer.rs               # Bounded PeerStore (RwLock<HashMap>) & UA labels
│   │   ├── token.rs              # OsRng capability token, subtle verify, HMAC-SHA256 cookie
│   │   └── middleware.rs         # Cookie auth, Origin/Fetch-Metadata/CSWSH, read-only guard
│   ├── server/
│   │   ├── mod.rs                # Main Axum router builder & axum-server launcher
│   │   ├── tls.rs                # Ephemeral rcgen self-signed cert & PEM loader
│   │   ├── assets.rs             # rust-embed static handler with .br/.gz & ETag 304
│   │   ├── routes.rs             # /join, /api/session, /api/files, /api/receive
│   │   └── ws.rs                 # Multiplexed WS handler, backlog sync, lag recovery
│   ├── transfer/
│   │   ├── mod.rs
│   │   ├── conflict.rs           # rename/overwrite/reject filename conflict resolver
│   │   ├── download.rs           # Range/If-Range/ETag single-file streaming downloads
│   │   ├── path_guard.rs         # Strict relative-path sanitizer & canonical containment
│   │   ├── recv.rs               # Single-claim stdout reverse-pipe stream gate
│   │   ├── registry.rs           # Opaque ResourceId -> canonical host path map
│   │   ├── tus.rs                # tus v1.0.0 handlers & atomic finalization
│   │   ├── upload_manager.rs     # Upload sessions, quota accounting, eviction sweep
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
│       ├── mod.rs                # Optional ratatui dashboard loop & terminal guard
│       ├── render.rs             # Pure ratatui layout renderer
│       └── snapshot.rs           # Bounded telemetry snapshot builder
└── tests/
    ├── auth_security.rs          # Token/cookie, Origin/CSWSH, path traversal, proxy auth
    ├── m1_files_scratchpad_spa.rs# SPA assets, Range/ZIP downloads, WS scratchpad
    ├── m5_tui_nic_release.rs     # TUI rendering, NIC cycling, release smoke checks
    ├── pipe_backpressure.rs      # Late-joiner backlog, lagged subscriber recovery, recv stdout
    ├── proxy_hmr.rs              # HTTP + WebSocket upstream forwarding & Host rewrite
    └── transfer_tus.rs           # Chunked upload, disconnect/resume, conflict, quota, ZIP
