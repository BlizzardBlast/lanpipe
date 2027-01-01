# 05 — Security Architecture & LAN Threat Model

**Product:** `lanpipe` v1.0.0
**Security Posture:** Zero-Trust Local Network (assume hostile devices share the same office, conference, or café Wi-Fi subnet).

---

## 1. Trust Boundaries & Assets

### Protected Assets
1. **Host Filesystem:** Everything outside explicitly registered Send paths and the canonical `<drop_root>` directory.
2. **Host Loopback Services:** Local dev servers, databases, and admin dashboards bound to `127.0.0.1` (only explicitly listed `--proxy` ports may be reached, and only by authenticated peers).
3. **Session Data in Transit & Memory:** Shared files, live piped terminal logs (which may contain stack traces or tokens), and ephemeral scratchpad snippets.
4. **Host Disk Availability:** Protection against LAN disk-fill denial-of-service.

### Trust Boundaries
* **Boundary 1 (LAN -> Workspace/Proxy TCP Listeners):** Untrusted subnet traffic; must pass capability-token handshake or valid HMAC-signed cookie before accessing any API, file, log, or proxied port.
* **Boundary 2 (Peer Browser -> Other Open Browser Tabs):** A malicious website open in the peer's browser might attempt CSRF, DNS rebinding, or Cross-Site WebSocket Hijacking (CSWSH) against `http://192.168.1.42:<port>`.
* **Boundary 3 (Peer Input -> Host OS):** Filenames, relative paths, ANSI log streams, and HTTP headers are treated as untrusted input.

---

## 2. STRIDE Threat Matrix & Mitigations

| Threat (STRIDE) | Concrete Attack Scenario | Mitigation & Requirement Trace |
|---|---|---|
| **Spoofing** | Attacker on café Wi-Fi port-scans host, discovers `:49152` or proxy `:49153`, and tries to read files, watch logs, or hit `localhost:3000`. | 256-bit `OsRng` capability token in QR (`SEC-1`), constant-time verification (`subtle`), HMAC-SHA256 `HttpOnly; SameSite=Lax` cookie enforced identically on Workspace and all Proxy ports (`SEC-5`). Unauthenticated responses leak zero metadata. |
| **Tampering (Path Traversal)** | Authenticated (or malicious) peer sends `Upload-Metadata: relativePath ../../.ssh/authorized_keys` or Windows `..\..\Startup\evil.bat` or uploads through a pre-existing symlink inside `<drop_root>`. | Strict `path_guard` component sanitizer (`SEC-3`): decodes Base64, rejects absolute/root/prefix/parent (`..`) components, null bytes, Windows reserved names (`CON`, `NUL`, `COM1`..), and verifies every existing ancestor up to `<drop_root>` via `canonicalize()` starts with `canonical_drop_root`. |
| **Tampering (Cross-Site / DNS Rebinding)** | Malicious webpage open in peer's browser uses JS `fetch()` or `new WebSocket("ws://192.168.1.42:49152/ws")` to exfiltrate logs or upload files using the peer's session cookie. | `SameSite=Lax` cookie blocks cross-site HTTP sends; server-side `Origin` allowlist middleware (`SEC-4`) validates `Origin` on all mutating HTTP requests and all `/ws` upgrades against exact allowed LAN IP / `.local` origins. |
| **Information Disclosure (URL History / Referer)** | Peer scans QR containing `/join?t=<secret>` and later clicks an external URL from Scratchpad, leaking `?t=` via `Referer` or leaving secret in browser history/bookmarks. | `/join?t=<secret>` immediately responds `303 See Other` -> `/` with `Cache-Control: no-store` and `Referrer-Policy: no-referrer` (`SEC-1`). External links in Scratchpad render with `rel="noopener noreferrer"`. |
| **Information Disclosure (Implicit `$PWD`)** | User runs `lanpipe` inside `$HOME` expecting a scratchpad, accidentally exposing SSH keys and `.env` files. | Zero implicit sharing (`SEC-2`). Only paths explicitly passed on CLI are added to `ResourceRegistry` behind random opaque `ResourceId`s. |
| **Information Disclosure (Passive Wi-Fi Sniffing)** | Passive observer on unencrypted/open Wi-Fi sniffs plain HTTP traffic. | `--tls` mode (`SEC-6`) enables TLS 1.2/1.3 via `axum-server` + `rustls` (ephemeral `rcgen` self-signed cert or user's `mkcert` cert) and marks `lanpipe_sid` cookie `Secure`. CLI prints a subtle notice when running plain HTTP on non-TLS sessions. |
| **Information Disclosure (XSS in Logs/Scratchpad)** | Piped build output or a peer scratchpad note contains `<img src=x onerror=...>` or malicious `javascript:` URLs. | Strict CSP header (`default-src 'self'; script-src 'self'; object-src 'none'; frame-ancestors 'none'`), Preact text-node escaping, ANSI parser builds structured span arrays (never `innerHTML`), and Scratchpad auto-linker strictly allows `http://` and `https://` schemes only. |
| **Denial of Service (Disk / RAM Exhaustion)** | Peer initiates `POST /api/uploads` with `Upload-Length: 999999999999` or floods `scratchpad_add` or opens 50 simultaneous folder ZIP streams. | Quota pre-reservation capped at `min(free_disk * 0.80, 100 GiB)` or `--max-upload-size` (`SEC-3`); Scratchpad capped at `500` items / `5 MiB` (`FR-5.1`); Pipe ring buffer capped at `10 MiB` (`FR-4.1`); transfer `Semaphore(8)` (`NFR-1`); idle TCP & header timeouts on `axum-server`. |
| **Elevation of Privilege (SSRF via Proxy)** | Attacker tries to abuse `--proxy` to pivot into internal corporate IPs (`10.0.0.5`). | `--proxy` targets are host-configured CLI flags only (never peer-controlled) and restricted to `127.0.0.1` / `::1` by default (`SEC-5`). |

---

## 3. Cryptographic Primitives & Implementation Rules

| Function | Algorithm / Crate | Implementation Rule |
|---|---|---|
| **Session Capability Token** | 32 random bytes (`rand::rngs::OsRng`) -> 43-char Base64URL (no padding) | Generated once per process startup; held strictly in memory; never written to disk or debug logs. |
| **Cookie Signing Key** | Separate 32 random bytes (`OsRng`) -> HMAC-SHA256 (`hmac` + `sha2`) | Cookie value format: `<peer_id>.<issued_unix>.<b64url(HMAC(key, peer_id || "." || issued_unix))>`. Verified using `subtle::ConstantTimeEq`. |
| **Opaque `ResourceId` / `UploadId`** | Unbiased rejection-sampled `OsRng` -> `r_`/`d_` + 16 Base62 chars (`~95.3` bits) / 16 random bytes hex | Unguessable; carries zero path information. |
| **Ephemeral TLS (`--tls`)** | ECDSA P-256 self-signed X.509 via `rcgen` v0.14 | Subject Alternative Names (SANs) include detected LAN IPv4/IPv6 addresses, `127.0.0.1`, `::1`, `localhost`, and `.local` hostname (if `--mdns` active). Valid for `24 hours` with a `5-minute` `not_before` clock-skew buffer. |

---

## 4. Exact Path Containment Algorithm (`src/transfer/path_guard.rs`)

Every uploaded `relativePath` MUST pass ALL checks before staging or finalization:

1. Reject if empty, `> 1024` UTF-8 bytes, or contains any Unicode control character (`char::is_control`: C0 `0x00..=0x1F`, `0x7F`, and C1 `U+0080..=U+009F`) or a bidirectional formatting character (`U+061C`, `U+200E`, `U+200F`, `U+202A..=U+202E`, `U+2066..=U+2069`) used for extension spoofing (e.g. `photo\u202Egnp.exe`). ZWJ/ZWNJ remain allowed for emoji filenames.
2. Normalize Windows backslashes (`\`) to `/` before splitting into path segments so Windows-origin browsers and Unix servers interpret separators identically.
3. Reject if path starts with `/` or contains a Windows drive prefix (`C:`).
4. Split by `/`; reject empty segments (leading/trailing/double slashes) or any segment equal to `.` or `..` or `.lanpipe-staging`.
5. For each segment:
   * Reject if length `> 255` bytes.
   * On all platforms, reject Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, case-insensitive, with or without extension) and trailing spaces/dots for cross-platform safety.
6. Walk each existing ancestor directory inside `canonical_drop_root`: confirm via `tokio::fs::symlink_metadata` that NO intermediate component is a symlink or Windows NTFS directory junction (`FileType::is_symlink()`, which detects both Windows symlinks and NTFS mount points without false-positiving on cloud placeholder folders), and confirm `canonicalize(existing_ancestor).starts_with(&canonical_drop_root)`.
7. During ZIP streaming (`transfer/zip_stream.rs`), skip any symlink or NTFS junction entry whose `canonicalize()` target does not start with the registered directory's canonical root (and never follow directory symlinks/junctions to prevent cycles).

### Additional Segment Rules
* Windows reserved device names are matched after trimming trailing spaces from the pre-dot stem (`CON .txt` is rejected) and include `CONIN$`, `CONOUT$`, and superscript `COM¹..³` / `LPT¹..³`.
* On Windows hosts, `: < > " | ? *` are rejected with `400 BAD_PATH` before staging instead of failing later at rename time.

## 5. Resource Exhaustion & Abuse Hardening
* **Stalled upload bodies:** `tus` `PATCH` returns `408 REQUEST_TIMEOUT` when no body bytes arrive for `60 s`, releasing the transfer permit, session write lock, and `--idle` activity guard. `lanpipe recv` is deliberately exempt: it is single-claim, holds one permit, and may legitimately stream from slow producers; it remains bounded by `--ttl` and host Ctrl+C.
* **WebSocket fan-out:** At most `64` concurrent `/ws` connections per session (`429 TOO_MANY_REQUESTS` beyond that), bounding per-connection backlog clones.
* **Join brute-force noise:** Per-IP `/join` failure throttle (`10` failures / `60 s`, `4096` tracked IPs).
* **Fetch Metadata:** Cross-site and same-site mutating requests and `/ws` upgrades (`Sec-Fetch-Site: cross-site` or `same-site`) are rejected with `403 FORBIDDEN_ORIGIN` even when `Origin` is absent.
* **Untrusted dropped files:** Downloads of received files (`d_` IDs) always use `Content-Type: application/octet-stream` with `Content-Disposition: attachment` and `nosniff`.
* **Panic isolation:** Panic payloads are logged to host `stderr` only; clients receive the generic `INTERNAL_ERROR` message.
* **TLS key hygiene:** The ephemeral `--tls` private key PEM is held in `Zeroizing<Vec<u8>>` and redacted from `Debug` output.
* **Per-port `OriginPolicy` isolation:** Each listener validates `Origin` strictly against its own port (`OriginPolicy::for_port(lan_port)` for `--proxy` listeners, workspace port only for Workspace/API/WS), preventing a compromised proxied dev app on `:49153` from making cross-port requests or opening `/ws` against the Workspace on `:49152`.
* **Download permit isolation & stall timeouts:** Downloads (`GET /api/files/{id}` and folder `.zip` streams) use a dedicated `download_permits` pool (`8`) separate from upload/`recv` `transfer_permits` (`8`), and time out stalled consumers via `body_read_timeout` (`60 s`), preventing stalled downloads from starving uploads or blocking `--idle` shutdown.
* **Bounded WebSocket initial sync:** At most `4` `/ws` connections serialize initial `ScratchpadSync` / `PipeBacklog` snapshots concurrently (`ws_sync_permits`), preventing burst RSS spikes on reconnect storms.
* **HMAC key zeroization:** The session cookie HMAC-SHA256 signing key is stored directly in `Zeroizing<[u8; 32]>` and wiped on drop; `PeerStore` mutates atomically under a single write lock.
* **Proxy read-only boundary:** `--read-only` restricts lanpipe's own mutation APIs; it intentionally does not apply to proxied `--proxy` apps, whose upstream dev servers own their mutation semantics.

## 6. HTTP Security Response Headers

Every Workspace Server response (excluding transparently proxied responses from user dev servers on Proxy Listeners) MUST include:

* `X-Content-Type-Options: nosniff`
* `Referrer-Policy: no-referrer`
* `X-Frame-Options: DENY`
* `Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'`
