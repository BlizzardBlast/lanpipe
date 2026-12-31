# Changelog

All notable changes to `lanpipe` are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- One-line release installers (`install.ps1` for Windows PowerShell and `install.sh` for macOS/Linux) with `SHA256SUMS.txt` verification and `LANPIPE_VERSION` / `LANPIPE_INSTALL_DIR` overrides.
- `Cargo.toml` `include` manifest (bundling prebuilt `web/dist/**`) and `[package.metadata.binstall]` metadata for future crates.io / `cargo-binstall` publishing.
- Install-first `README.md` onboarding leading with prebuilt binaries and `lanpipe` commands instead of `cargo run`.

## [0.1.0] - 2026-12-23

### Added
- **Foundation & Security (M0):** CLI parsing with `clap`, smart LAN interface ranking (`if-addrs`), `stderr`-only UTF-8 QR rendering (`qr2term`), 256-bit `OsRng` capability tokens exchanged for HMAC-SHA256 `HttpOnly; SameSite=Lax` cookies, `Origin` / `--read-only` guards, `/api/session`, graceful shutdown watchdogs (`--ttl`, `--idle`, `--once`), and strict `stdout`/`stderr` separation.
- **Embedded SPA, Downloads & Scratchpad (M1):** Zero-external-asset Preact + TypeScript + Vite SPA embedded via `rust-embed` (`.br`/`.gz` + `ETag` `304`), HTTP `Range` (`206`/`416`) file downloads, streaming directory ZIP archives (`async_zip`), and volatile WebSocket Scratchpad with plain-HTTP clipboard fallback.
- **Resumable Uploads & Reverse Pipe (M2):** Disk-streamed `tus` v1.0.0 chunked uploads (`.lanpipe-staging/` with atomic final rename), strict `path_guard` traversal/symlink-escape defense, conflict policies (`rename`/`overwrite`/`reject`), session quotas (`--max-upload-size`), and single-claim `lanpipe recv` streaming directly to host `stdout`.
- **Live CLI Pipe Out (M3):** Non-blocking `stdin` reader with bounded ring buffer (`--pipe-buffer-lines`, `--pipe-buffer-mb`), broadcast lag recovery (`pipe_lagged`), late-joiner handoff with zero gaps/duplicates, virtualized XSS-safe ANSI log viewer, regex search, and `.log` export.
- **Localhost Previews, TLS & mDNS (M4):** Dedicated ephemeral LAN port per `--proxy` target (loopback-only by default, explicit `--allow-non-loopback-proxy` opt-in), `Host` header rewriting, bidirectional WebSocket HMR tunneling, live `proxy_health` polling, ephemeral self-signed `--tls` / custom `--tls-cert` + `--tls-key` (`rcgen`/`rustls`), and `--mdns` `.local` announcement.
- **Interactive NIC Switcher, Live TUI & Release Benchmarks (M5):** Interactive `Tab` LAN interface cycling without dropping active WebSocket sessions, optional `--tui` Ratatui dashboard on `stderr` with cached QR bounds guard and overflow indicators, `--tui --quiet` conflict validation with non-TTY fallback, live `TUI_ACTIVE` state gating, CRLF-safe raw-mode `stderr` output, and terminal control-character sanitization.
- **Whole-Codebase UI/UX & Accessibility Polish:** Cohesive warm-alabaster / obsidian-slate + signal-teal design system across both the embedded SPA and server-rendered HTML pages (`error.rs`, `assets.rs`), full WAI-ARIA Tabs semantics with keyboard navigation, skip link, single `<h1>` per view, `role="progressbar"` ARIA, contextual action `aria-label`s, persistent theme toggle with live `prefers-color-scheme` sync, safe-area insets, mobile bottom-tab viewport clearance, drag-leave child-hover guard, and focus restoration across plain-HTTP clipboard copy and manual copy fallback dialogs.
- **Release Packaging:** Tag-triggered cross-platform release workflow (`.github/workflows/release.yml`) building stripped release archives for Linux (`x86_64`), macOS (`aarch64`), and Windows (`x86_64`) with `NFR-4` binary size enforcement and `SHA256SUMS.txt`.

### Security
- `tus` `PATCH` body stall timeout (`60 s`, `408 REQUEST_TIMEOUT`) releases transfer permits, write locks, and `--idle` guards held by stalled or malicious peers.
- Concurrent `/ws` connection cap (`64` per session, `429 TOO_MANY_REQUESTS`).
- Upload path hardening: rejects C1 controls and Unicode BiDi override/isolate characters, trims pre-dot spaces for Windows reserved names (`CON .txt`), adds `CONIN$`/`CONOUT$`/superscript `COM`/`LPT` names, and rejects `< > " | ? *` on Windows hosts as `400 BAD_PATH`.
- Fetch Metadata CSRF defense-in-depth: rejects `Sec-Fetch-Site: cross-site` on mutating requests and `/ws` upgrades.
- Per-IP `/join` failure throttle (`10` failures / `60 s`, branded HTML `429` with `Retry-After`).
- Received drop-zone files are always served as `application/octet-stream`.
- Ephemeral TLS private key is zeroized on drop and redacted from `Debug`.
- Per-port `OriginPolicy` isolation prevents `--proxy` listeners from sending cross-port `Origin` requests or `/ws` connections to the Workspace listener (`F-1`).
- Separate `download_permits` pool (`8`) and `60 s` stalled-consumer timeouts on file and streaming ZIP downloads (`F-2`).
- Bounded concurrent `/ws` initial backlog/scratchpad sync (`ws_sync_permits = 4`) to prevent reconnect-burst RSS spikes (`F-3`).
- Stored cookie HMAC key in `Zeroizing<[u8; 32]>` so it is wiped on drop (`F-4`); made `PeerStore` eviction/insertion atomic under one lock (`F-6`).
- Bounded client `files.received` list (`1000`, dedup by `id`) and added runtime validation on inbound WebSocket JSON frames (`F-5`).

### Changed
- Removed unmaintained `humantime` dependency (`RUSTSEC-2026-0542`) in favor of a built-in `parse_human_duration` parser (`ns`/`us`/`ms`/`s`/`m`/`h`/`d`).
- Added `[profile.dev] debug = "line-tables-only"` to drastically reduce `target/debug` disk footprint and avoid Windows pagefile exhaustion.
- Added Biome (`web/biome.json`) linting and formatting (`npm run lint`, `npm run format`, `npm run check`) wired into CI.
- Extracted `web/src/api/tusStorage.ts` and `web/src/components/UploadQueueSection.tsx`; disabled download buttons when the session is closed; added `role="alert"` on upload errors and a Cancel button during `RecvView` uploads.
- Split `transfer/tus.rs` into `upload_manager.rs` (session/quota/eviction state with encapsulated accessors) and `conflict.rs` (conflict resolution and rename candidates); split `tui/mod.rs` into `snapshot.rs` and `render.rs`.
- Extracted `useWorkspaceSession`, `useUploadQueue`, `useTheme`, and `useCountdown` hooks plus `scratchpad`/`tabs` utilities and shared icons from `App.tsx`; cached virtualized log row heights in the Logs view.
- Deduplicated panic payload extraction across Workspace and Proxy panic handlers.
- Silenced cargo's `unused_dependencies` warning for `rust-embed` under `--features dev-no-web`.
- CI: added a `Security Audit` job running `cargo audit` and `npm audit --omit=dev --audit-level=high`.

### Verified Benchmarks
- Stripped release binary size: `4.85 MiB` (`NFR-4 <= 15 MiB`)
- Cold startup to QR (median of 10 runs): `30.8 ms` (`NFR-2 <= 150 ms`)
- 2 GiB streaming download + 2 GiB `tus` upload RSS: idle `8.04 MiB`, peak `11.42 MiB` (`NFR-1 <= 60 MiB`)
- Loopback throughput: download `520.4 MiB/s`, disk-synced `tus` upload `91.8 MiB/s`
- Embedded SPA bundle size: `25.31 kB` gzipped (`< 100 KiB`)

[Unreleased]: https://github.com/BlizzardBlast/lanpipe/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/BlizzardBlast/lanpipe/releases/tag/v0.1.0
