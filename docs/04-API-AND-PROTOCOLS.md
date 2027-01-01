# 04 — API, Protocol & Wire Specification

**Product:** `lanpipe` v1.0.0
**Scope:** Exact HTTP REST endpoints, `tus` v1.0.0 upload protocol headers, HTTP `Range` & streaming ZIP rules, multiplexed WebSocket JSON protocol, error schemas, and CLI exit codes.

---

## 1. Global HTTP Conventions

* **Content-Type:** JSON endpoints use `application/json; charset=utf-8`.
* **Standard Error Envelope:** Every `4xx` / `5xx` JSON API response returns:
  ```json
  {
    "error": {
      "code": "CONFLICT_POLICY_REJECT",
      "message": "File 'report.pdf' already exists and conflict policy is set to reject."
    }
  }
  ```
* **Standard Error Codes:** `UNAUTHORIZED`, `FORBIDDEN_READ_ONLY`, `FORBIDDEN_ORIGIN`, `BAD_REQUEST` (`400`), `NOT_FOUND`, `BAD_PATH`, `CONFLICT_POLICY_REJECT`, `RECV_ALREADY_CLAIMED`, `PRECONDITION_FAILED` (`412`, missing/unsupported/duplicate `Tus-Resumable`), `QUOTA_EXCEEDED`, `PAYLOAD_TOO_LARGE`, `UNSUPPORTED_MEDIA_TYPE` (`415`), `OFFSET_MISMATCH`, `REQUEST_TIMEOUT` (`408`, stalled `tus` `PATCH` body with no bytes for `60 s`; clients re-`HEAD` and resume), `TOO_MANY_REQUESTS` (`429`, `/ws` concurrent connection cap of `64` per session, or `/join` throttle), `INSUFFICIENT_STORAGE` (`507`), `INTERNAL_ERROR` (generic message only; panic and I/O details are logged to host `stderr`, never returned).
  * **Fetch Metadata (CSRF defense-in-depth):** Mutating requests (`POST`/`PUT`/`PATCH`/`DELETE`) and `/ws` upgrades carrying `Sec-Fetch-Site: cross-site` or `Sec-Fetch-Site: same-site` are rejected with `403 FORBIDDEN_ORIGIN` on both Workspace and Proxy listeners (so a proxied dev app on another port of the same LAN IP cannot mutate Workspace APIs). `same-origin`, `none`, and absent headers (CLI clients) are allowed; `Origin`, when present, is still validated against the exact allowlist.
* **Session Cookie:** `lanpipe_sid=<peer_id>.<issued_unix>.<hmac_sha256_b64url>`
  * Attributes: `HttpOnly; SameSite=Lax; Path=/` (+ `Secure` when `--tls` is active).
  * Scope: Host-only (no `Domain` attribute), which RFC 6265 shares automatically across all ports on the same host IP (enabling seamless Workspace + Proxy auth).

---

## 2. Authentication & Session Endpoints

### `GET /join?t=<CAPABILITY_TOKEN>`
* **Throttling:** After `10` missing/invalid tokens from the same client IP within `60 s`, `/join` returns a branded HTML `429 Too Many Requests` with a dynamic `Retry-After` header (`1..=60` remaining window seconds) and `Cache-Control: no-store` (even for valid tokens) until the window expires. A successful join clears the counter. At most `4096` client IPs are tracked.
* **Auth:** Public (validated via query parameter `t`).
* **Behavior:**
  1. Constant-time compare `t` against `AppState.auth.session_secret_b64url`.
  2. If invalid or missing: return `401 Unauthorized` with minimal static HTML ("Invalid or expired join link. Scan the QR code shown in the host terminal.").
  3. If valid: register peer (`PeerId`, parsed friendly `User-Agent` label such as `iPhone Safari`), set `Set-Cookie: lanpipe_sid=...`, and return `303 See Other` with `Location: /` and `Cache-Control: no-store`.

### `GET /healthz`
* **Auth:** Public (used by local health checks/tests; returns zero sensitive data).
* **Response `200 OK`:** `{"status":"ok"}`

### `GET /api/session`
* **Auth:** `lanpipe_sid` cookie required.
* **Response `200 OK`:**
  ```json
  {
    "session_id": "0194f1a2-7b3c-7000-8000-1a2b3c4d5e6f",
    "peer_id": "p_9f2a4c",
    "peer_label": "iPhone Safari",
    "read_only": false,
    "tls": false,
    "primary_tab": "files",
    "expires_at": "2026-12-17T04:03:00Z",
    "capabilities": {
      "send": true,
      "drop": true,
      "pipe_out": false,
      "recv": false,
      "scratchpad": true,
      "proxy": true
    },
    "limits": {
      "max_upload_bytes": 5368709120,
      "remaining_upload_bytes": 5368709120,
      "max_scratchpad_item_bytes": 65536,
      "pipe_buffer_lines": 5000,
      "on_conflict": "rename"
    },
    "proxies": [
      {
        "name": "web",
        "upstream_port": 3000,
        "lan_port": 49153,
        "online": true
      }
    ]
  }
  ```
  * **`primary_tab` resolution order:** `"recv"` (if `recv` mode) -> `"pipe"` (if `pipe_out` and no `send`/`drop`) -> `"proxy"` (if `proxy` and no `send`/`drop`/`pipe_out`) -> `"files"` (if `send` or `drop`) -> `"scratchpad"`.

---

## 3. File Listing & Download Endpoints (`FR-3.3`, `SEC-2`)

### `GET /api/files`
* **Auth:** Cookie required.
* **Response `200 OK`:**
  ```json
  {
    "shared": [
      {
        "id": "r_7Kp2mN9qX4vB1wZt",
        "name": "app-release.apk",
        "kind": "file",
        "size": 48291042,
        "mime": "application/vnd.android.package-archive",
        "modified_at": "2026-12-17T03:20:00Z"
      },
      {
        "id": "r_3Lm8xR2cF9nQ6yHp",
        "name": "dist",
        "kind": "directory",
        "size": null,
        "item_count": 42,
        "mime": "application/zip",
        "modified_at": "2026-12-17T03:25:12Z"
      }
    ],
    "received": [
      {
        "id": "d_9a8b7c6d5e4f3g2h",
        "name": "crash-recording.mp4",
        "rel_path": "crash-recording.mp4",
        "size": 124910293,
        "uploaded_by": "Android Chrome",
        "completed_at": "2026-12-17T03:35:01Z"
      }
    ]
  }
  ```
  *Note: Completed drop-zone uploads are registered under opaque `d_` IDs so peers can re-download them safely as `application/octet-stream` attachments (`X-Content-Type-Options: nosniff`); arbitrary filesystem paths remain inaccessible (`SEC-2`).*

### `GET /api/files/{id}` (and `HEAD /api/files/{id}`)
* **Auth:** Cookie required.
* **When `kind == "file"`:**
  * Supports RFC 9110 single byte-range requests (`Range: bytes=START-END`, `bytes=START-`, `bytes=-SUFFIX`) and strong `If-Range` validation. Invalid `Range` syntax falls back to `200 OK` (full body); syntactically valid out-of-bounds ranges return `416 Range Not Satisfiable` with `Content-Range: bytes */<total>`.
  * Returns `200 OK` (full), `206 Partial Content` (range), or `416 Range Not Satisfiable`.
  * Headers:
    * `Accept-Ranges: bytes`
    * `ETag` and `Last-Modified`
    * `Content-Type: <detected MIME or application/octet-stream>` (received drop-zone files with `d_` IDs are always served as `application/octet-stream`)
    * `Content-Disposition: attachment; filename="<ascii-safe>"; filename*=UTF-8''<rfc5987-encoded>`
    * `X-Content-Type-Options: nosniff`
* **When `kind == "directory"`:**
  * Streams an on-the-fly ZIP archive (`Transfer-Encoding: chunked`, no `Content-Length`).
  * Headers:
    * `Content-Type: application/zip`
    * `Content-Disposition: attachment; filename="<dir_name>.zip"; filename*=UTF-8''<encoded>.zip`
    * `X-Content-Type-Options: nosniff`
  * `HEAD /api/files/{id}` on a directory returns `200 OK` with `Content-Type: application/zip` and no `Accept-Ranges`.

---

## 4. Resumable Upload Endpoints (`tus` v1.0.0 — `FR-3.1`, `FR-3.2`, `FR-3.4`)

All `/api/uploads*` endpoints require valid `lanpipe_sid` cookie, valid `Origin` (`SEC-4`), active `--drop` mode, and `!read_only` (`FR-1.3`). All responses include `Tus-Resumable: 1.0.0`.

### `OPTIONS /api/uploads`
* **Response `204 No Content`:**
  * `Tus-Resumable: 1.0.0`
  * `Tus-Version: 1.0.0`
  * `Tus-Extension: creation,termination`
  * `Tus-Max-Size: <remaining_quota_bytes>`

### `POST /api/uploads` (Creation)
* **Required Headers:**
  * `Tus-Resumable: 1.0.0`
  * `Upload-Length: <non-negative integer bytes>`
  * `Upload-Metadata: filename <b64>,relativePath <b64_optional>` (standard `tus` key-value base64 metadata; `relativePath` falls back to `filename`).
* **Validation:**
  1. Verify `Tus-Resumable == "1.0.0"` (else `412 Precondition Failed`).
  2. Sanitize `relativePath` via `transfer::path_guard` (else `400 Bad Request` with `BAD_PATH`).
  3. Check `on_conflict == reject` early if target path already exists (`409 Conflict` with `CONFLICT_POLICY_REJECT`).
  4. Reserve `Upload-Length` bytes against `UploadManager` quota (else `413 Payload Too Large` with `QUOTA_EXCEEDED`).
  5. Create `<drop_root>/.lanpipe-staging/<upload_id>.part`.
* **Special Case (`Upload-Length: 0`):** Immediately finalize zero-byte file atomically and return `201 Created` with `Upload-Offset: 0` and `X-Lanpipe-Finalized: true`.
* **Response `201 Created`:**
  * `Location: /api/uploads/<upload_id>`
  * `Tus-Resumable: 1.0.0`
  * `Upload-Offset: 0`

### `HEAD /api/uploads/{upload_id}` (Resume Offset Inquiry)
* **Response `200 OK`:**
  * `Tus-Resumable: 1.0.0`
  * `Upload-Offset: <committed_bytes>`
  * `Upload-Length: <total_bytes>`
  * `Upload-Metadata: <original metadata>` (echoed when present)
  * `Cache-Control: no-store`
* **If unknown/expired:** `404 Not Found`.

### `PATCH /api/uploads/{upload_id}` (Chunk Append)
* **Required Headers:**
  * `Tus-Resumable: 1.0.0`
  * `Content-Type: application/offset+octet-stream`
  * `Upload-Offset: <expected_current_offset>`
* **Behavior:**
  1. Acquire per-upload async `write_lock`.
  2. If `Upload-Offset != committed_offset`, return `409 Conflict` with `OFFSET_MISMATCH`.
  3. Stream request body directly into `<upload_id>.part` at `committed_offset`. If incoming bytes would exceed `total_length`, abort stream and return `413 Payload Too Large`.
  4. Atomically advance `committed_offset` after each written chunk (`write_all`) so even if TCP resets mid-`PATCH`, a subsequent `HEAD` immediately returns the exact bytes safely committed on disk. Emit progress telemetry to host terminal (throttled to `<= 4 Hz`).
  5. When `committed_offset == total_length`: `sync_data()`, resolve final path per `on_conflict`, create parent dirs under `<drop_root>`, atomically rename `.part` -> final path, remove upload session, broadcast `files_updated` over `/ws`, and trigger `--once` if active.
* **Response `204 No Content`:**
  * `Tus-Resumable: 1.0.0`
  * `Upload-Offset: <new_committed_offset>`

### `DELETE /api/uploads/{upload_id}` (Termination)
* **Behavior:** Acquire `write_lock`, remove upload session, delete `.part` file, release reserved quota bytes.
* **Response `204 No Content`** with `Tus-Resumable: 1.0.0` (or `404 Not Found` if unknown/already finalized).

---

## 5. Reverse Pipe Endpoint (`lanpipe recv` — `FR-4.4`)

### `POST /api/receive`
* **Auth:** Cookie required, `Origin` validated, active ONLY in `recv` mode.
* **Headers:**
  * `Content-Type: application/octet-stream` or `text/plain; charset=utf-8`
  * Optional `X-Filename: <utf8-percent-encoded>` (logged to `stderr` for host confirmation only; never written to `stdout`).
* **Behavior:**
  1. Atomically claim single-use `AtomicBool` gate (`compare_exchange(false, true)`). If already claimed by another peer, immediately return `409 Conflict` (`RECV_ALREADY_CLAIMED`).
  2. Stream request body chunk-by-chunk directly into `tokio::io::stdout()` (`64 KiB` buffer).
  3. Flush `stdout`.
  4. Return `200 OK` with `{"bytes_written": 123456}`.
  5. Trigger `lifecycle.cancel_token.cancel()` after response flushes so the process exits cleanly with code `0`.

---

## 6. Multiplexed WebSocket Protocol (`GET /ws`)

* **Auth:** Cookie `lanpipe_sid` + strict `Origin` check (`SEC-4`).
* **Framing:** UTF-8 JSON text frames using a tagged envelope: `{"type": "<event_name>", "payload": { ... }}`.
* **Max Inbound Frame Size:** `256 KiB` (larger frames close socket with `1009 Message Too Big`).

### Server -> Client Messages

| `type` | Payload Schema | When Sent |
|---|---|---|
| `hello` | `{"peer_id": "p_9f2a4c", "server_time": "ISO-8601"}` | Immediately after WS upgrade. |
| `pipe_backlog` | `{"frames": [{"seq": 101, "ts_ms": 1765941200123, "text": "..."}], "last_seq": 101, "eof": false}` | On connect when Pipe Out is active. |
| `pipe_chunk` | `{"frames": [{"seq": 102, "ts_ms": 1765941200456, "text": "..."}]}` | Live batched stdout/stderr lines (batched up to 25 ms or 32 frames to reduce mobile JS wakeups). |
| `pipe_lagged` | `{"skipped_frames": 1420}` | When subscriber receives `RecvError::Lagged(n)` (`FR-4.3`). |
| `pipe_eof` | `{"total_frames": 8412}` | When host `stdin` reaches EOF. |
| `files_sync` | `{"received": [...]}` | Sent on `events` broadcast lag to re-sync recently received uploads. |
| `scratchpad_sync` | `{"items": [{"id": "s_01", "text": "...", "author": "Host", "ts": "ISO-8601"}]}` | On connect when Scratchpad is active. |
| `scratchpad_added` | `{"item": {"id": "s_02", "text": "...", "author": "iPhone Safari", "ts": "ISO-8601"}}` | Whenever any peer adds a scratchpad item. |
| `scratchpad_deleted` | `{"id": "s_02"}` | Whenever an item is deleted. |
| `files_updated` | `{"received": {...}}` | When a `tus` upload finishes finalization. |
| `proxy_health` | `{"name": "web", "lan_port": 49153, "online": true}` | When a proxied upstream changes reachability. |
| `session_closing` | `{"reason": "ttl_expired \| idle_timeout \| once_complete \| host_signal \| recv_complete \| recv_error", "grace_ms": 5000}` | Immediately on graceful shutdown initiation. |
| `pong` | `{"ts_ms": 1765941205000}` | Reply to client `ping` heartbeat. |
| `error` | `{"code": "FORBIDDEN_READ_ONLY \| PAYLOAD_TOO_LARGE \| INVALID_MESSAGE", "message": "..."}` | In response to an invalid client frame. |

### Client -> Server Messages

| `type` | Payload Schema | Validation & Behavior |
|---|---|---|
| `scratchpad_add` | `{"text": "https://localhost:3000/callback"}` | Rejected if `read_only`, `!capabilities.scratchpad`, empty/whitespace-only, or `text.len() > 65536`. Appends to volatile store (evicting oldest if `> 500` items or `> 5 MiB` total) and broadcasts `scratchpad_added`. |
| `scratchpad_delete` | `{"id": "s_02"}` | Rejected if `read_only`. Removes item if found and broadcasts `scratchpad_deleted`. |
| `ping` | `{"ts_ms": 1765941205000}` | Updates `lifecycle.touch_activity()` and replies `{"type": "pong", "payload": {"ts_ms": ...}}`. |

---

## 7. CLI Exit Codes

| Exit Code | Meaning |
|---|---|
| `0` | Clean exit (`SIGINT`/`SIGTERM`, `--ttl`, `--idle`, `--once`, or `recv` completed). |
| `1` | Runtime error (port bind failure, I/O error, missing TLS cert file, stdout broken pipe). |
| `2` | CLI argument / usage error (invalid flag combination such as `--read-only --drop`, nonexistent Send path, invalid `--proxy` port). |

---

## 8. Proxy Listener Authentication & Unauthenticated Responses (`SEC-5`)

* Every `--proxy` listener applies the exact same `lanpipe_sid` HMAC cookie middleware before forwarding traffic to `127.0.0.1:<upstream_port>`.
* Unauthenticated requests to a Proxy port NEVER touch the upstream service:
  * If `Accept` includes `text/html`, return `401 Unauthorized` with the minimal static HTML page ("Scan the QR code shown in the host terminal to join this session.").
  * Otherwise, return `401 Unauthorized` with JSON `{"error":{"code":"UNAUTHORIZED","message":"Valid session cookie required."}}`.
