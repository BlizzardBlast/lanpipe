# lanpipe

[![CI](https://github.com/BlizzardBlast/lanpipe/actions/workflows/ci.yml/badge.svg)](https://github.com/BlizzardBlast/lanpipe/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust 1.88+](https://img.shields.io/badge/Rust-1.88%2B-orange.svg)](https://www.rust-lang.org/)

**Zero-install, session-scoped LAN workspace in a single Rust binary.**

With one terminal command, `lanpipe` spawns an ephemeral, capability-secured local room reachable from any phone, tablet, or laptop browser on the same Wi-Fi/Ethernet subnet via a terminal QR code—with zero cloud relays, zero client app installs, and zero login forms.

---

## Core Workflows

`lanpipe` composes four local-network developer workflows inside one ephemeral session:

1. **Resumable File & Folder Transfers** — Disk-streamed `tus` v1.0.0 chunked uploads, HTTP `Range` downloads, and on-the-fly streamed folder ZIP archives with O(1) memory footprint.
2. **Live CLI Pipe & Reverse Pipe** — Stream `stdin` build/server logs with ANSI color rendering and non-blocking backpressure (`cmd | lanpipe`), or receive browser uploads straight into `stdout` (`lanpipe recv > out.bin`).
3. **Ephemeral Bidirectional Scratchpad** — Volatile, memory-only snippets, code blocks, and auto-linked URLs synced over WebSockets with plain-HTTP mobile clipboard resilience.
4. **Authenticated Localhost Previews (`--proxy`)** — Expose `127.0.0.1:<port>` dev servers on dedicated ephemeral LAN ports with full root-path preservation, `Host` header rewriting, and WebSocket HMR intact—protected by the same session cookie.

---

## Security-by-Default Posture

`lanpipe` assumes hostile devices may share the same office, conference, or café Wi-Fi subnet:

* **256-bit Capability Token → Signed Cookie (`SEC-1`):** Fresh `OsRng` capability token in `/join?t=...` verified in constant time (`subtle`), immediately exchanged for an HMAC-SHA256 `HttpOnly; SameSite=Strict; Path=/` cookie (`+ Secure` with `--tls`) via `303 See Other` with `Cache-Control: no-store`.
* **Zero Implicit Filesystem Exposure (`SEC-2`):** Running `lanpipe` with no positional paths never exposes `$PWD`.
* **Cross-Site & DNS-Rebinding Defense (`SEC-4`):** Strict server-side `Origin` allowlist on authenticated API and WebSocket requests, plus `CSP`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, and `X-Content-Type-Options: nosniff`.
* **Strict `stdout` / `stderr` Separation (`ADR-006`):** All banners, QR codes, diagnostics, and tracing logs write exclusively to `stderr`; `stdout` is strictly reserved for raw payload bytes in `lanpipe recv`.
* **Memory Safety & Panic Isolation:** `#![forbid(unsafe_code)]` crate-wide, zero `.unwrap()`/`.expect()` on untrusted or I/O paths, and `CatchPanicLayer` returning sanitized `500` JSON envelopes.

---

## Quick Start (Current Milestone: M1)

> **Status:** Milestones **M0** and **M1** (Foundation, Embedded Preact/TypeScript SPA via `rust-embed`, HTTP `Range` downloads, streaming folder ZIPs via `async_zip`, and real-time volatile Scratchpad over `/ws`) are complete. See the [Roadmap](#milestone-roadmap) below for upcoming milestones.

### Prerequisites

* Rust toolchain `1.88.0` or newer (Edition 2024)
* Node.js `20+` and npm (to build the embedded `web/` SPA, or pass `--features dev-no-web` for backend-only compilation)

### Build & Run

```bash
# 1. Build the embedded SPA once
cd web && npm ci && npm run build && cd ..

# 2. Build & share files/folders (prints QR code & join URL strictly to stderr)
cargo run -- ./report.pdf ./project-folder --ttl 15m

# Scratchpad-only room with read-only lock and no QR
cargo run -- --read-only --bind 127.0.0.1 --port 8080 --no-qr

# Script-friendly quiet mode (emits only the join URL to stderr)
cargo run -- --quiet --ttl 5m
```

### Key CLI Flags

```text
USAGE:
    lanpipe [OPTIONS] [PATHS]...
    lanpipe recv [OPTIONS]

OPTIONS:
    -d, --drop <DIR>                   Enable uploads into target directory
    -p, --proxy <[NAME=][HOST:]PORT>   Reverse-proxy localhost:<PORT> on an ephemeral LAN port
        --allow-non-loopback-proxy     Permit non-loopback upstream hosts in --proxy
        --pad / --no-pad               Explicitly enable or disable Scratchpad tab
    -r, --read-only                    Disallow all uploads, peer scratchpad writes, and recv
        --ttl <DURATION>               Auto-shutdown after wall-clock duration (e.g., 15m, 2h)
        --idle <DURATION>              Auto-shutdown after inactivity duration (e.g., 10m)
        --once                         Auto-shutdown after first completed download or upload
        --on-conflict <POLICY>         rename | overwrite | reject [default: rename]
        --max-upload-size <SIZE>       Max total upload quota (e.g., 5GB, 500MB)
        --bind <IP>                    Specific IP address to bind [default: 0.0.0.0]
        --port <PORT>                  Workspace TCP port [default: 0 = ephemeral]
        --mdns                         Announce session on LAN via mDNS (.local)
        --tls                          Enable HTTPS with ephemeral self-signed certificate
        --no-qr                        Suppress terminal QR code rendering
    -q, --quiet                        Print only the join URL to stderr
    -v, --verbose                      Enable debug tracing to stderr (never logs secrets)
```

---

## Repository Structure

```text
lanpipe/
├── AGENTS.md                 # Architectural invariants, coding standards & verification gates
├── Cargo.toml                # Rust crate manifest (Edition 2024, MSRV 1.88)
├── build.rs                  # Verifies web/dist/index.html (respects dev-no-web feature)
├── CONTRIBUTING.md           # Contribution workflow & standards
├── LICENSE                   # MIT License
├── SECURITY.md               # Security policy & threat posture
├── .github/                  # CI workflows, PR & issue templates
├── docs/                     # Complete design specification (PRD, SRS, Architecture, API, ADRs)
├── web/                      # Preact + TypeScript + Vite embedded SPA (< 100 KiB gzipped)
├── src/
│   ├── main.rs               # CLI entrypoint, Tokio runtime, signal & stdio wiring
│   ├── lib.rs                # Library exports for in-process integration testing
│   ├── cli.rs                # clap definitions, mode resolution & usage validation
│   ├── error.rs              # Typed AppError -> HTTP status & JSON error envelope
│   ├── state.rs              # Shared AppState & ServerEvent broadcast channel
│   ├── auth/                 # OsRng token, HMAC cookies, PeerStore, OriginPolicy & middleware
│   ├── net/                  # LAN interface scoring, stderr QR renderer & diagnostics
│   ├── transfer/             # Opaque ResourceRegistry, HTTP Range download & streaming ZIP
│   ├── scratchpad/           # Volatile memory-bounded note store
│   ├── server/               # Axum router, rust-embed assets, WebSocket hub & server lifecycle
│   └── lifecycle/            # TTL/idle watchdogs, signal handling & 5s graceful drain
└── tests/
    ├── auth_security.rs          # Auth, security headers, Origin, read-only, lifecycle & CLI tests
    └── m1_files_scratchpad_spa.rs # Range 206/416, streaming ZIP, Scratchpad WS & embedded SPA tests
```

---

## Milestone Roadmap

| Milestone | Scope | Status |
|---|---|---|
| **M0** | Foundation, CLI parsing, LAN NIC scoring, QR (`stderr`), capability-token → HMAC cookie auth, `Origin`/`--read-only` guards, `/api/session`, graceful lifecycle | **Complete** |
| **M1** | Embedded Preact/TypeScript SPA (`rust-embed`), Send files with HTTP `Range`, streaming folder ZIPs (`async_zip`), real-time Scratchpad (`/ws`) | **Complete** |
| **M2** | Resumable `tus` v1.0.0 uploads, strict `path_guard` traversal/symlink defense, upload quotas, `lanpipe recv` reverse pipe | Planned |
| **M3** | Live CLI Pipe Out (`stdin` bounded ring buffer, non-blocking broadcast lag recovery, XSS-safe ANSI viewer) | Planned |
| **M4** | Authenticated multi-port localhost reverse proxy (`--proxy`), WebSocket HMR, `--tls` (`rcgen`/`rustls`), `--mdns` | Planned |
| **M5** | Interactive `Tab` NIC switcher, optional `--tui`, performance/memory benchmarks, cross-platform release packaging | Planned |

Full design specifications live in [`docs/`](docs/README.md) and [`AGENTS.md`](AGENTS.md).

---

## Development & Verification

Before opening or updating a pull request, run all verification gates:

```bash
cd web && npm ci && npm run typecheck && npm run test && npm run build && cd ..
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) for engineering invariants and conventions.

---

## License

Licensed under the [MIT License](LICENSE).
