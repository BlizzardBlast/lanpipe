# lanpipe

[![CI](https://github.com/BlizzardBlast/lanpipe/actions/workflows/ci.yml/badge.svg)](https://github.com/BlizzardBlast/lanpipe/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust 1.88+](https://img.shields.io/badge/Rust-1.88%2B-orange.svg)](https://www.rust-lang.org/)

**Zero-install, session-scoped LAN workspace in a single Rust binary.**

With one terminal command, `lanpipe` spawns an ephemeral, capability-secured local room reachable from any phone, tablet, or laptop browser on the same Wi-Fi/Ethernet subnet via a terminal QR code—with zero cloud relays, zero client app installs, and zero login forms.

---

## Core Workflows

`lanpipe` composes four local-network developer workflows inside one ephemeral session:

1. **Resumable File & Folder Transfers** — Disk-streamed `tus` v1.0.0 chunked uploads with strict path/symlink containment, HTTP `Range` downloads, and on-the-fly streamed folder ZIP archives with O(1) memory footprint.
2. **Live CLI Pipe & Reverse Pipe** — Stream `stdin` build/server logs with XSS-safe ANSI color rendering and non-blocking backpressure (`cmd | lanpipe`), or receive browser uploads straight into `stdout` (`lanpipe recv > out.bin`).
3. **Ephemeral Bidirectional Scratchpad** — Volatile, memory-only snippets, code blocks, and auto-linked URLs synced over WebSockets with plain-HTTP mobile clipboard resilience and manual copy fallback.
4. **Authenticated Localhost Previews (`--proxy`)** — Expose `127.0.0.1:<port>` dev servers on dedicated ephemeral LAN ports with full root-path preservation, `Host` header rewriting, and WebSocket HMR intact—protected by the same session cookie.

---

## Security-by-Default Posture

`lanpipe` assumes hostile devices may share the same office, conference, or café Wi-Fi subnet:

* **256-bit Capability Token → Signed Cookie (`SEC-1`):** Fresh `OsRng` capability token in `/join?t=...` verified in constant time (`subtle`), immediately exchanged for an HMAC-SHA256 `HttpOnly; SameSite=Lax; Path=/` cookie (`+ Secure` with `--tls`) via `303 See Other` with `Cache-Control: no-store`.
* **Zero Implicit Filesystem Exposure (`SEC-2`):** Running `lanpipe` with no positional paths never exposes `$PWD`.
* **Upload Path Containment & Quotas (`SEC-3`):** Strict `path_guard` defense against path traversal, reserved device names, and symlink escapes; staging under `.lanpipe-staging/` with atomic final rename and enforced session quotas.
* **Cross-Site & DNS-Rebinding Defense (`SEC-4`):** Strict server-side `Origin` allowlist on authenticated API and WebSocket requests, plus `CSP`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, and `X-Content-Type-Options: nosniff`.
* **Authenticated Reverse Proxy (`SEC-5`):** Loopback-only upstreams by default (explicit opt-in required otherwise) protected by the same `lanpipe_sid` cookie middleware.
* **Strict `stdout` / `stderr` Separation (`ADR-006`):** All banners, QR codes, TUI rendering, diagnostics, and tracing logs write exclusively to `stderr`; `stdout` is strictly reserved for raw payload bytes in `lanpipe recv`.
* **Memory Safety & Panic Isolation:** `#![forbid(unsafe_code)]` crate-wide, zero `.unwrap()`/`.expect()` on untrusted or I/O paths, and `CatchPanicLayer` returning sanitized `500` JSON envelopes.

---

## Install

No Rust, Node.js, or build step required. Both installers download the latest prebuilt release binary and verify it against `SHA256SUMS.txt`.

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/BlizzardBlast/lanpipe/main/install.ps1 | iex
```

**macOS (Apple Silicon) & Linux (`x86_64`):**

```sh
curl -fsSL https://raw.githubusercontent.com/BlizzardBlast/lanpipe/main/install.sh | sh
```

**Manual download:** Grab the archive for your platform from [GitHub Releases](https://github.com/BlizzardBlast/lanpipe/releases/latest), extract it, and run `lanpipe.exe` (Windows) or `lanpipe` (macOS/Linux).

> Both installers support `LANPIPE_VERSION` (e.g. `0.1.0`) and `LANPIPE_INSTALL_DIR` overrides. On Windows, you can also pass `-Version`, `-InstallDir`, or `-NoModifyPath` (`LANPIPE_NO_MODIFY_PATH=1`) using `& ([scriptblock]::Create((irm https://raw.githubusercontent.com/BlizzardBlast/lanpipe/main/install.ps1))) -Version 0.1.0 -NoModifyPath` (or after downloading `install.ps1`).

---

## Quick Start

> **Status:** All planned engineering milestones (**M0–M5**) are complete and passing CI on Linux, macOS, and Windows.

```bash
# Start a scratchpad room + QR code (prints URL strictly to stderr)
lanpipe

# Share files or folders
lanpipe ./report.pdf ./project-folder --ttl 15m

# Receive resumable file/folder uploads into a directory with a quota
lanpipe --drop ./inbox --max-upload-size 2GB

# Stream live CLI logs to LAN browsers (ANSI colors, search, lag recovery)
npm run dev 2>&1 | lanpipe --ttl 30m

# Reverse pipe: receive one browser upload directly to host stdout
lanpipe recv > received.bin

# Authenticated localhost previews with ephemeral TLS & mDNS
lanpipe --proxy web=5173 --proxy api=8080 --tls --mdns

# Interactive live terminal dashboard (stderr/tty)
lanpipe --tui --drop ./inbox

# Scratchpad-only room with read-only lock and no QR
lanpipe --read-only --bind 127.0.0.1 --port 8080 --no-qr

# Script-friendly quiet mode (emits only the join URL to stderr)
lanpipe --quiet --ttl 5m
```

### Key CLI Flags

```text
USAGE:
    lanpipe [OPTIONS] [PATHS]...
    lanpipe recv [OPTIONS]

OPTIONS:
    -d, --drop <DIR>                   Enable uploads into target directory (created if missing)
    -p, --proxy <[NAME=][HOST:]PORT>   Reverse-proxy localhost:<PORT> on an ephemeral LAN port (repeatable)
        --allow-non-loopback-proxy     Permit non-loopback upstream hosts in --proxy (SEC-5)
        --pad / --no-pad               Explicitly enable or disable Scratchpad tab
    -r, --read-only                    Disallow all uploads, peer scratchpad writes, and recv
        --ttl <DURATION>               Auto-shutdown after wall-clock duration (e.g., 15m, 2h)
        --idle <DURATION>              Auto-shutdown after inactivity duration (e.g., 10m)
        --once                         Auto-shutdown after first completed download or upload
        --on-conflict <POLICY>         rename | overwrite | reject [default: rename]
        --max-upload-size <SIZE>       Max total upload quota (e.g., 5GB, 500MB)
        --pipe-buffer-lines <N>        Max lines retained in Pipe Out ring buffer [default: 5000]
        --pipe-buffer-mb <N>           Max MiB retained in Pipe Out ring buffer [default: 10]
        --bind <IP>                    Specific IP address to bind [default: 0.0.0.0]
        --port <PORT>                  Workspace TCP port [default: 0 = ephemeral]
        --mdns                         Announce session on LAN via mDNS (.local)
        --tls                          Enable HTTPS using an ephemeral self-signed cert (rustls)
        --tls-cert <PATH>              PEM certificate file (requires --tls-key)
        --tls-key <PATH>               PEM private key file (requires --tls-cert)
        --no-qr                        Suppress terminal QR code rendering
        --tui                          Launch interactive terminal dashboard (stderr/tty)
    -q, --quiet                        Print only the join URL to stderr
    -v, --verbose                      Enable debug tracing to stderr (never logs secrets)
```

On interactive terminals with multiple ranked LAN interfaces bound to `0.0.0.0`, press **`Tab`** to cycle the active QR code interface without dropping connected HTTP/WebSocket sessions.

---

## Verified Performance & Footprint

Measured on the stripped Windows `x86_64` release binary (`lto = "thin"`, `opt-level = "z"`):

| Metric | Requirement | Measured |
|---|---|---|
| Stripped release binary size | `<= 15 MiB` (`NFR-4`) | **`4.85 MiB`** |
| Cold startup to QR (median of 10 runs) | `<= 150 ms` (`NFR-2`) | **`30.8 ms`** (min `26.21 ms`, max `73.86 ms`) |
| 2 GiB download + 2 GiB `tus` upload RSS | Idle `<= 25 MiB`, Peak `<= 60 MiB` (`NFR-1`) | Idle **`8.04 MiB`**, Peak **`11.42 MiB`** |
| Loopback throughput | Baseline (`NFR-3`) | Download **`520.4 MiB/s`**, disk-synced `tus` upload **`91.8 MiB/s`** |
| Embedded Preact SPA bundle (gzipped) | `< 100 KiB` | **`30.61 KiB`** (`31.34 kB`, zero external assets) |

---

## Repository Structure

```text
lanpipe/
├── AGENTS.md                 # Architectural invariants, coding standards & verification gates
├── CHANGELOG.md              # Release history and unreleased changes
├── Cargo.toml                # Rust crate manifest (Edition 2024, MSRV 1.88)
├── build.rs                  # Verifies web/dist/index.html (respects dev-no-web feature)
├── install.ps1               # Windows one-line installer (SHA-256 verified)
├── install.sh                # macOS/Linux one-line installer (SHA-256 verified)
├── CONTRIBUTING.md           # Contribution workflow & standards
├── LICENSE                   # MIT License
├── SECURITY.md               # Security policy & threat posture
├── .github/                  # CI & release workflows, PR & issue templates
│   └── workflows/
│       ├── ci.yml            # Format, Scripts, Frontend, MSRV 1.88, Linux/macOS/Windows clippy & test, Audit
│       └── release.yml       # Tag-triggered cross-platform release builds & SHA-256 sums
├── docs/                     # Complete design specification (PRD, SRS, Architecture, API, ADRs)
├── web/                      # Preact + TypeScript + Vite embedded SPA (30.61 KiB gzipped)
├── src/
│   ├── main.rs               # CLI entrypoint, Tokio runtime, signal & stdio wiring
│   ├── lib.rs                # Library exports for in-process integration testing
│   ├── cli.rs                # clap definitions, mode resolution & usage validation
│   ├── error.rs              # Typed AppError, JSON envelopes & branded light/dark HTML
│   ├── state.rs              # Shared AppState & ServerEvent broadcast channel
│   ├── auth/                 # OsRng token, HMAC cookies, PeerStore, OriginPolicy & middleware
│   ├── net/                  # LAN interface scoring, stderr QR, interactive tty & mDNS
│   ├── transfer/             # ResourceRegistry, Range downloads, streaming ZIP, tus, recv & path_guard
│   ├── pipe/                 # Bounded ring buffer, stdin reader & non-blocking broadcast hub
│   ├── proxy/                # Dedicated-port HTTP/WS reverse proxy & upstream health poller
│   ├── scratchpad/           # Volatile memory-bounded note store
│   ├── server/               # Axum router, rust-embed assets, TLS, WS hub & lifecycle
│   ├── tui/                  # Optional Ratatui live dashboard on stderr
│   └── lifecycle/            # TTL/idle watchdogs, signal handling & 5s graceful drain
└── tests/
    ├── auth_security.rs          # Auth, security headers, Origin, read-only, lifecycle & CLI tests
    ├── m1_files_scratchpad_spa.rs # Range 206/416, streaming ZIP, Scratchpad WS & embedded SPA tests
    ├── transfer_tus.rs           # Resumable tus v1.0.0, path_guard, quotas & recv reverse pipe tests
    ├── pipe_backpressure.rs      # Ring buffer handoff, 500k-line lag recovery & stdin TTL exit tests
    ├── proxy_hmr.rs              # Multi-port reverse proxy, WS HMR, TLS & health poll tests
    └── m5_tui_nic_release.rs     # Tab NIC cycling, quiet stdout discipline & --tui fallback tests
```

---

## Milestone Roadmap

| Milestone | Scope | Status |
|---|---|---|
| **M0** | Foundation, CLI parsing, LAN NIC scoring, QR (`stderr`), capability-token → HMAC cookie auth, `Origin`/`--read-only` guards, `/api/session`, graceful lifecycle | **Complete** |
| **M1** | Embedded Preact/TypeScript SPA (`rust-embed`), Send files with HTTP `Range`, streaming folder ZIPs (`async_zip`), real-time Scratchpad (`/ws`) | **Complete** |
| **M2** | Resumable `tus` v1.0.0 uploads, strict `path_guard` traversal/symlink defense, upload quotas, `lanpipe recv` reverse pipe | **Complete** |
| **M3** | Live CLI Pipe Out (`stdin` bounded ring buffer, non-blocking broadcast lag recovery, XSS-safe ANSI viewer) | **Complete** |
| **M4** | Authenticated multi-port localhost reverse proxy (`--proxy`), WebSocket HMR, `--tls` (`rcgen`/`rustls`), `--mdns` | **Complete** |
| **M5** | Interactive `Tab` NIC switcher, optional `--tui`, performance/memory benchmarks, UI/UX & accessibility polish, release packaging | **Complete** |

Full design specifications live in [`docs/`](docs/README.md) and [`AGENTS.md`](AGENTS.md).

---

## Development & Verification

### Build & Install from Source

Requires Rust `1.88.0+` (Edition 2024) and Node.js `24+` with npm (or pass `--features dev-no-web` for backend-only compilation):

```bash
# 1. Build the embedded SPA once
npm --prefix web ci && npm --prefix web run build

# 2. Install the release binary onto your PATH (~/.cargo/bin)
cargo install --path . --locked
```

### Verification Gates

Before opening or updating a pull request, run all verification gates:

```bash
cd web && npm ci && npm run check && npm run typecheck && npm run test && npm run build && cd ..
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets
cargo test --locked --all-targets --features dev-no-web
cargo test --doc --locked
# Installer scripts (when modified):
sh -n install.sh && shellcheck -s sh install.sh
# Plus PowerShell AST parse of install.ps1
# Security audits (when dependencies change):
# cargo audit && cd web && npm audit --omit=dev --audit-level=high
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) for engineering invariants and conventions.

---

## License

Licensed under the [MIT License](LICENSE).
