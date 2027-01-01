# `AGENTS.md` — Coding Agent Operating Manual for `lanpipe`

This file defines the non-negotiable engineering rules, architectural invariants, toolchain standards, and verification gates for implementing `lanpipe`. Whenever there is ambiguity during coding, defer to the canonical documents in `docs/` in this precedence order:

1. `docs/05-SECURITY-THREAT-MODEL.md` (security invariants override convenience)
2. `docs/04-API-AND-PROTOCOLS.md` (exact wire formats & status codes)
3. `docs/02-SRS.md` (functional & non-functional acceptance criteria)
4. `docs/03-ARCHITECTURE.md` (module structure & concurrency boundaries)
5. `docs/06-FRONTEND-UX-SPEC.md` (UI behavior & browser edge cases)

---

## 1. Non-Negotiable Architectural Invariants

Violating any invariant below is a blocking defect:

1. **Strict `stdout` / `stderr` Separation (`ADR-006`, `FR-4.4`):**
   - ALL CLI banners, QR codes, logs, transfer progress, warnings, and TUI rendering MUST write exclusively to `stderr` (or `/dev/tty` for interactive key capture).
   - `stdout` is strictly reserved for raw payload bytes in `lanpipe recv` mode. Never call `println!` anywhere in `src/`.
2. **Zero Implicit Filesystem Exposure (`SEC-2`):**
   - Running `lanpipe` with no positional file paths MUST NOT expose `$PWD`.
   - Never construct filesystem paths directly from URL segments. Every shared file or directory MUST be looked up by an opaque `ResourceId` in `ResourceRegistry`.
3. **Constant Memory O(1) Streaming (`NFR-1`, `ADR-002`):**
   - Never buffer an entire uploaded file, downloaded file, ZIP archive, or proxied HTTP body in memory (`Vec<u8>` or `Bytes` collect).
   - All file transfers MUST stream through bounded chunks (`64 KiB`–`256 KiB`) directly to/from `tokio::fs::File` or bounded `tokio::sync::mpsc::channel` (`ChannelAsyncWriter`).
4. **Dedicated Port Per Reverse Proxy (`FR-6.2`, `ADR-001`):**
   - Never mount `--proxy` targets under a subpath like `/preview/3000/`.
   - Each proxy target binds its own ephemeral TCP listener on `0.0.0.0:0` (or user-configured bind IP) and reuses the exact same session cookie auth middleware.
5. **Non-Blocking Pipe Backpressure (`FR-4.3`, `ADR-007`):**
   - Slow or stalled WebSocket clients MUST NEVER slow down or block the `stdin` reader task.
   - Always use a bounded `tokio::sync::broadcast` channel and handle `RecvError::Lagged(n)` by sending a `pipe_lagged` control message.
6. **Zero Runtime External Assets (`FR-7.1`, `ADR-004`):**
   - The embedded SPA MUST NOT load fonts, icons, CSS, or scripts from any external CDN. It must function identically on an air-gapped LAN with zero internet connectivity.
7. **No Unsafe Code:**
   - Place `#![forbid(unsafe_code)]` at the top of `src/main.rs` and `src/lib.rs`.
8. **Panic Isolation (`NFR-5`):**
   - Never use `.unwrap()` or `.expect()` on untrusted input, network I/O, filesystem I/O, or lock acquisitions in request handlers. Return typed `AppError` variants and mount `tower_http::catch_panic::CatchPanicLayer` on every HTTP router.

---

## 2. Toolchain & Language Standards

### Rust Backend
* **Edition & MSRV:** Rust Edition 2024, MSRV `1.88.0` (required by `rcgen 0.14` and `clap 4.6`).
* **Workspace Structure:** Single binary crate (`src/main.rs`) + library crate (`src/lib.rs`) so integration tests in `tests/` can construct full `AppState` and Axum routers in-process.
* **Async Discipline:**
  * Never call blocking `std::fs`, `std::net`, or heavy CPU work on Tokio worker threads. Use `tokio::fs` or `tokio::task::spawn_blocking`.
  * Hold `RwLock` / `Mutex` guards across zero `.await` points (use `std::sync::RwLock` or `parking_lot::RwLock` for short synchronous critical sections like the ring buffer and scratchpad; clone small snapshots before awaiting).
* **Error Handling:**
  * Use `thiserror` for structured domain errors (`src/error.rs`) mapping cleanly to HTTP status codes and JSON `{"error": {"code": "...", "message": "..."}}`.
  * Use `anyhow` only at the top-level CLI boundary (`main.rs`).
* **Logging & Telemetry:**
  * Use `tracing` + `tracing-subscriber` configured to write strictly to `std::io::stderr`.
  * Never log raw session capability tokens (`?t=...`) or `lanpipe_sid` cookie values, even at `DEBUG`/`TRACE` level.

### Embedded Web Frontend (`web/`)
* **Framework:** Preact + TypeScript + Vite (targeting `< 100 KiB` total gzipped bundle).
* **Styling:** Lightweight semantic CSS with CSS custom properties (dark/light mode via `prefers-color-scheme`), mobile-first touch targets (`>= 44px`). No heavy UI component libraries.
* **Build Pipeline:** `npm run build` outputs pre-compressed `.br` and `.gz` assets into `web/dist/`. `build.rs` verifies `web/dist/index.html` exists (providing a clear error message if the frontend hasn't been built yet, or an optional placeholder mode behind `--features dev-no-web` for backend-only CI).

---

## 3. Forbidden Anti-Patterns

* Do NOT use `println!` or `print!` outside `transfer/recv` stdout piping.
* Do NOT bind `axum_server` with `.http1_only()` or `.http2_only()` (keep auto-detection enabled so HTTP/1.1 WebSocket upgrades work alongside HTTP/2).
* Do NOT store uploaded `.part` files directly under the destination filename before completion; always stage under `<drop_root>/.lanpipe-staging/<upload_id>.part` and atomically rename on completion.
* Do NOT rely solely on `navigator.clipboard.writeText()` in the browser UI; plain `http://192.168.x.x` is not a secure context on mobile browsers. Always implement the fallback copy flow specified in `docs/06-FRONTEND-UX-SPEC.md`.
* Do NOT compare capability tokens or HMAC digests with `==`; always use `subtle::ConstantTimeEq`.
* Do NOT forward the `Host` header of the LAN IP to `127.0.0.1:<port>` in Preview Mode; rewrite `Host` to `localhost:<port>` so Vite/Next.js host checks pass.

---

## 4. Milestone Workflow & Verification Gates

Implement strictly in milestone order (`M0` -> `M1` -> `M2` -> `M3` -> `M4` -> `M5`) as detailed in `docs/08-IMPLEMENTATION-PLAN.md`.

Before declaring ANY milestone complete, run and pass ALL commands below with zero warnings/errors:

```bash
# 1. Frontend linting, typecheck, unit tests & production build
cd web && npm ci && npm run check && npm run typecheck && npm run test && npm run build && cd ..

# 2. Rust formatting & strict linting
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --all-features -- -D warnings

# 3. Unit, integration & doc tests
cargo test --locked --all-targets
cargo test --locked --all-targets --features dev-no-web
cargo test --doc --locked

# 4. Installer script lint & syntax checks (when modified)
sh -n install.sh && shellcheck -s sh install.sh
# Plus PowerShell AST parse of install.ps1

# 5. Security & audit checks (when cargo-audit / npm audit are available)
# cargo audit
# cd web && npm audit --omit=dev --audit-level=high
```

### Definition of Done (v1.0 Release)
- [x] All milestones `M0` through `M5` completed and passing CI gates.
- [ ] Every `FR-*`, `NFR-*`, and `SEC-*` requirement in `docs/02-SRS.md` has passing automated or documented manual verification per `docs/09-TEST-AND-QA-PLAN.md` (manual `NFR-7` real-device QA checklist pending).
- [x] Release binary built with `--release` (`lto = "thin"`, `strip = true`) is under `15 MiB` (`NFR-4`).
- [x] Cold startup to QR print measured under `150 ms` (`NFR-2`).
- [x] 2+ GiB upload/download stress test completes with peak RSS under `60 MiB` (`NFR-1`).
