# 07 — Architecture Decision Records (ADRs)

This document records the irreversible or high-impact architectural decisions for `lanpipe` v1.0 so the implementing agent understands *why* each design choice was made and avoids re-litigating settled trade-offs.

---

## ADR-001: Dedicated Ephemeral Port per Localhost Reverse Proxy
* **Status:** Accepted
* **Context:** Developers want to preview local dev servers (`localhost:3000`, `localhost:5173`) on phones. Mounting proxies under a subpath (e.g., `http://192.168.1.42:49152/preview/web/`) breaks root-relative asset URLs (`/assets/main.js`), SPA client-side routers, API requests (`/api/...`), root cookies, and Vite/Webpack HMR WebSocket paths.
* **Decision:** Spawn an isolated Axum/Hyper TCP listener on its own ephemeral port (e.g., `:49153`) for each `--proxy` target, rewriting `Host` to `localhost:<upstream_port>` and sharing the exact same `lanpipe_sid` cookie authentication middleware.
* **Consequences:**
  * (+) 100% compatibility with Vite, Next.js, Storybook, and SPAs without modifying user app config.
  * (+) Per RFC 6265, host-only cookies are shared across ports on the same IP, so authenticating once via QR automatically authenticates every proxy port.
  * (-) Requires opening an additional ephemeral port per proxy target on the host firewall (acceptable on LAN; OS firewall prompts apply per executable, not per port, on macOS/Windows).

---

## ADR-002: HTTP `tus` Resumable Uploads + `Range` Downloads over WebRTC
* **Status:** Accepted
* **Context:** Browser-to-browser tools like PairDrop use WebRTC DataChannels, which require signaling/ICE complexity and commonly buffer large files in browser memory, causing crashes on multi-GB mobile transfers.
* **Decision:** Use direct LAN HTTP(S) implementing `tus` v1.0.0 (`POST`/`HEAD`/`PATCH`/`DELETE`) for uploads and standard HTTP `Range` (`206`) + streaming `async_zip` for downloads.
* **Consequences:**
  * (+) Constant O(1) RAM usage on both host and mobile browser; transfers stream straight to disk.
  * (+) Survives iOS/Android screen locks and flaky Wi-Fi seamlessly via byte-offset `HEAD` recovery.
  * (+) Sustains near-wire Gigabit Ethernet throughput (`NFR-3`).
  * (-) Strictly local-network only (matches v1.0 scope).

---

## ADR-003: Capability-Token QR Handshake -> `HttpOnly` HMAC Cookie
* **Status:** Accepted
* **Context:** Shared office/café Wi-Fi is untrusted, yet typing passwords or 6-digit PINs on a phone destroys the spontaneity of LAN transfers.
* **Decision:** Generate a 256-bit random capability token embedded in the QR URL (`/join?t=...`). On first scan, verify in constant time, issue an HMAC-SHA256 signed `HttpOnly; SameSite=Strict` cookie (`lanpipe_sid`), and immediately `303` redirect to `/`.
* **Consequences:**
  * (+) Zero typing for users; cryptographic strength far exceeding PINs.
  * (+) Token is immediately stripped from the URL bar and browser history via `303`.
  * (+) Works automatically across main workspace and all proxy ports.

---

## ADR-004: Embedded Preact/TypeScript SPA via `rust-embed`
* **Status:** Accepted
* **Context:** Requiring native client apps fails spontaneously; plain server-rendered HTML forms cannot handle resumable chunked uploads, recursive folder drops, live ANSI log search, or WebSocket state cleanly.
* **Decision:** Build a lightweight Preact + TypeScript + Vite SPA (`< 100 KiB` gzipped), pre-compress to `.br` and `.gz` at build time, and embed directly into the single Rust binary with `rust-embed`.
* **Consequences:**
  * (+) Zero client installs, zero external CDN dependencies, works on completely air-gapped LANs.
  * (+) Single portable binary under `15 MiB` (`NFR-4`).
  * (-) Requires Node.js/npm during build time (`build.rs` guards against missing `web/dist` and provides a `dev-no-web` Cargo feature for pure-Rust backend tests).

---

## ADR-005: Deterministic Physical-LAN Interface Scoring + Live `Tab` Cycling
* **Status:** Accepted
* **Context:** Developer laptops frequently have 5–15 active interfaces (Docker `br-*`, WireGuard `wg0`, Tailscale `100.64.x`, macOS `utun*`, WSL2 `vEthernet`). Picking the first non-loopback IP produces broken QR codes.
* **Decision:** Combine `if-addrs` interface inspection (flags, name heuristics, RFC 1918 priority) with a non-transmitting UDP default-route probe to rank interfaces deterministically, binding `0.0.0.0` by default while letting the user press `Tab` to cycle advertised IPs live without restarting.
* **Consequences:**
  * (+) Picks the right Wi-Fi/Ethernet IP automatically >95% of the time, with instant 1-key fallback when dual-homed.
  * (-) Heuristic name lists may need occasional updates for exotic VPN adapters (mitigated by `--bind` override and `Tab` cycling).

---

## ADR-006: Strict `stderr` Control Plane / `stdout` Data Plane Discipline
* **Status:** Accepted
* **Context:** In `lanpipe recv > payload.json` or `lanpipe recv | jq .`, any accidental status text, QR code, or tracing log written to `stdout` silently corrupts the piped binary/JSON data.
* **Decision:** Enforce globally (`AGENTS.md` invariant #1) that ALL human output, QR codes, logs, and TUI rendering write strictly to `stderr` (or `/dev/tty`). Only `transfer::recv` writes raw received bytes to `stdout`.
* **Consequences:**
  * (+) Composes cleanly with standard Unix shell pipelines and redirections.
  * (+) Automated test can assert zero bytes on `stdout` for all non-`recv` invocations.

---

## ADR-007: Bounded Ring Buffer + Lossy Broadcast Channel for Pipe Out
* **Status:** Accepted
* **Context:** Slow mobile browsers on weak Wi-Fi can stall TCP writes. If the host `stdin` reader awaits WebSocket delivery, a slow phone stalls the developer's local `cargo build` or `tail -f` pipeline.
* **Decision:** Decouple `stdin` reading from WebSocket writing using a bounded `VecDeque` ring buffer (snapshot for late joiners) plus a bounded `tokio::sync::broadcast` channel (`capacity = 1024`). Slow subscribers receive `RecvError::Lagged(n)`, drop skipped frames, and display a clear UI lag banner.
* **Consequences:**
  * (+) Host CLI pipeline never stalls regardless of client speed or disconnects.
  * (+) Memory usage stays strictly bounded (`<= 10 MiB` default).
  * (-) Slow clients may miss intermediate lines during massive bursts (explicitly surfaced in UI rather than hidden).

---

## ADR-008: `axum-server` + `rustls` + `axum-reverse-proxy` Stack
* **Status:** Accepted
* **Context:** `axum::serve` lacks built-in TLS, granular connection-level drain handles, and live connection controls needed for multi-listener graceful teardown (`Workspace` + `N` Proxy listeners) and `--tls`.
* **Decision:** Use `axum` v0.8 for routing/extractors, `axum-server` v0.9 (`tls-rustls`) for TCP/TLS accept loops and bounded graceful shutdown handles, `rcgen` v0.14 for ephemeral `--tls` certificates, and `axum-reverse-proxy` v2.4 for RFC 9110 HTTP + WebSocket proxying.
* **Consequences:**
  * (+) 100% pure-Rust TLS (no system OpenSSL dependency, easier cross-compilation and static Linux binaries).
  * (+) Shared `axum_server::Handle` cleanly coordinates 5-second bounded drain across all listeners.
  * (-) Sets MSRV to Rust `1.88.0` (acceptable for a 2026 greenfield Rust Edition 2024 project).
