# 06 — Embedded Frontend UX & Client Specification

**Product:** `lanpipe` v1.0.0
**Stack:** Preact + TypeScript + Vite (bundled into `web/dist/`, pre-compressed `.br`/`.gz`, embedded via `rust-embed`).
**Target Bundle Budget:** `<= 100 KiB` total gzipped (zero external CDNs, zero web fonts, inline SVG icons only).

---

## 1. Visual & Interaction Principles

* **Instant Utility, Zero Onboarding:** Scanning the QR code lands immediately on the active workspace view with zero splash screens, modals, or tours.
* **Mobile-First Touch Ergonomics:** Minimum `44×44 px` tap targets, sticky bottom/top navigation bar on viewports `< 640 px`, large drag-and-drop / tap-to-pick targets, and automatic dark/light theming (`prefers-color-scheme`) with a manual theme toggle.
* **Persistent Status Header:** Compact top bar displaying:
  * App name (`lanpipe`) + connection dot (`Live` green / `Reconnecting…` amber / `Session Closed` red).
  * Optional TTL countdown pill (`Expires in 14:22`) when `--ttl` is active.
  * `Read-Only` badge when `--read-only` is active.

---

## 2. Context-Adaptive Tab Routing (`FR-7.2`)

On boot, `App.tsx` fetches `GET /api/session` and opens `/ws`. Only enabled capabilities render in the tab bar:

| Capability Flag | Tab Label | Shown When |
|---|---|---|
| `capabilities.send \|\| capabilities.drop` | **Files** | Send paths or `--drop` active |
| `capabilities.pipe_out` | **Logs** | Non-TTY `stdin` piped |
| `capabilities.scratchpad` | **Scratchpad** | Scratchpad enabled |
| `capabilities.proxy` | **Previews** | One or more `--proxy` targets active |
| `capabilities.recv` | *(Dedicated full-screen `RecvView`, no tab bar)* | `lanpipe recv` mode |

Initial active tab uses `session.primary_tab` returned by `/api/session`.

---

## 3. View Specifications

### 3.1 Files & Drop View (`FilesView.tsx`)
* **Shared Section (when `capabilities.send == true`):**
  * Clean card/list showing icon (file vs folder), filename, human-readable size (`48.3 MB` or `Folder · 42 items`), and a single **Download** (or **Download .zip**) action button.
  * Downloads use standard browser navigation (`<a href="/api/files/{id}" download>`) so mobile browsers hand multi-GB transfers directly to the OS download manager without holding blobs in JS RAM.
* **Drop Section (when `capabilities.drop == true` and `!read_only`):**
  * Full-width dropzone supporting:
    1. Drag-and-drop of files AND nested directories (`DataTransferItem.webkitGetAsEntry()` recursive directory traversal).
    2. **Select Files** button (`<input type="file" multiple>`).
    3. **Select Folder** button (`<input type="file" webkitdirectory>` where supported; hidden gracefully on iOS Safari where `webkitdirectory` is unavailable).
  * **Active Transfer Queue:** Per-file progress bar, uploaded/total bytes, live speed (`MB/s`), state pill (`Uploading`, `Paused / Offline — will resume`, `Completed`, `Failed`), and **Pause / Resume / Cancel** buttons.
* **Recently Received List:** Updates live via `files_updated` WebSocket event showing filename, size, uploader label, and timestamp.

### 3.2 Resumable `tus` Upload Client State Machine (`web/src/api/tus.ts`)
* **Chunk Size:** Adaptive—`4 MiB` default (`1 MiB` on slow/mobile retries, `8 MiB` on fast desktop links).
* **Persistence Key:** Stores `{ uploadUrl, offset, fingerprint }` in `sessionStorage` keyed by `lanpipe:tus:${sessionId}:${relativePath}:${size}:${lastModified}` so resuming works seamlessly across brief network drops without leaking filenames across sessions.
* **State Transitions:**
  1. `QUEUED` -> `CREATING` (`POST /api/uploads` with Base64-encoded `filename` and `relativePath`).
  2. `CREATING` -> `UPLOADING` (sequential `PATCH` chunks with `Content-Type: application/offset+octet-stream` and `Upload-Offset`).
  3. On network error / `navigator.onLine === false` / mobile screen sleep wake (`visibilitychange` event): transition to `WAITING_RETRY`, apply exponential backoff (`1s, 2s, 4s, 8s, max 15s`, also immediately nudged on `window.online` and `document.visibilitychange`), issue `HEAD /api/uploads/{id}` to resync exact `Upload-Offset` from server disk, and resume `PATCH`.
  4. On `409 OFFSET_MISMATCH`: issue `HEAD` to resync offset and retry once automatically.
  5. On `409 CONFLICT_POLICY_REJECT` or `413 QUOTA_EXCEEDED`: mark `FAILED` with clear actionable error message (do not retry).
  6. On `Cancel`: abort active `AbortController` and send `DELETE /api/uploads/{id}`.

### 3.3 Live ANSI Log Viewer (`PipeView.tsx` — `FR-4.1`, `FR-4.2`, `FR-4.3`)
* **Toolbar:**
  * Live search input with **Regex (`.*`)** toggle and match count (`14 matches`).
  * **Auto-scroll** toggle (automatically pauses when the user scrolls up manually; displays a floating **"Jump to live ↓"** pill when paused).
  * **Wrap lines** toggle.
  * **Download `.log`** button (generates clean stripped-ANSI plain text Blob locally from retained lines).
* **Backpressure Banner (`pipe_lagged`):** Inline amber alert row inserted directly in the log stream: `"⚠ Skipped 1,420 lines due to slow connection"`.
* **EOF Banner (`pipe_eof`):** Subtle footer badge: `"Stream ended (EOF) — logs remain searchable until session closes"`.
* **XSS-Safe ANSI Parser (`web/src/utils/ansi.ts`):**
  * Parses SGR sequences (`\x1b[...m`) into immutable `{ text: string, style: AnsiStyle }[]` tokens rendered as Preact JSX `<span>` elements (never `dangerouslySetInnerHTML`).
  * Supports reset (`0`), bold (`1`), dim (`2`), italic (`3`), underline (`4`), standard 8/16 foreground & background colors (`30–37`, `40–47`, `90–97`, `100–107`), 256-color (`38;5;N`, `48;5;N`), and 24-bit RGB (`38;2;R;G;B`, `48;2;R;G;B`).
* **Performance:** Caps client DOM list to the configured ring buffer (e.g., `5,000` lines) with lightweight viewport windowing/virtualization so scrolling stays 60 FPS on mid-range mobile phones.

### 3.4 Reverse Pipe View (`RecvView.tsx` — `FR-4.4`)
* Minimal focused single-card screen: **"Send to Host Terminal"**.
* Two tabs inside the card: **File** (drag-and-drop / tap to select one file) and **Text** (monospace textarea).
* Clicking **Send** streams `POST /api/receive` via `XMLHttpRequest` (for reliable upload progress events on all mobile browsers).
* States:
  * `Ready` -> `Sending (progress %)` -> `Delivered! Host terminal received X bytes. You may close this tab.`
  * If another peer already claimed the stream (`409 RECV_ALREADY_CLAIMED`): displays `"Another device already sent data to this session."`

### 3.5 Ephemeral Scratchpad View (`ScratchpadView.tsx` — `FR-5.1`, `FR-5.2`, `FR-5.3`)
* Composer bar at top (hidden when `read_only == true`): vertically resizable textarea (`resize: vertical`, up to `320px`), character/byte counter (`64 KiB` max), `Cmd/Ctrl + Enter` shortcut + **Send** button.
* Reverse-chronological list of cards showing:
  * Author label (`Host`, `iPhone Safari`) + relative timestamp.
  * Rendered content: preserves whitespace/monospace for multi-line snippets; safely auto-links `https?://...` tokens with `target="_blank" rel="noopener noreferrer"`.
  * **Copy** button (turns to `"Copied ✓"` for 1.5s) and **Delete** button (hidden when `read_only`).

#### Plain-HTTP Clipboard Fallback (`web/src/utils/clipboard.ts` — `FR-5.2`)
```ts
export async function copyText(text: string): Promise<boolean> {
  // 1. Modern Clipboard API (works on HTTPS / localhost)
  if (navigator.clipboard && window.isSecureContext) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch { /* fall through */ }
  }
  // 2. Fallback for plain http://192.168.x.x on iOS Safari & Android Chrome
  const prevActive = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const el = document.createElement("textarea");
  el.value = text;
  el.setAttribute("readonly", "");
  el.setAttribute("aria-hidden", "true");
  el.tabIndex = -1;
  el.style.position = "fixed";
  el.style.top = "0";
  el.style.left = "0";
  el.style.width = "1px";
  el.style.height = "1px";
  el.style.pointerEvents = "none";
  el.style.opacity = "0";
  el.style.fontSize = "16px";
  document.body.appendChild(el);
  el.focus({ preventScroll: true });
  el.select();
  el.setSelectionRange(0, text.length); // Required for iOS Safari
  let ok = false;
  try {
    ok = typeof document.execCommand === "function" && document.execCommand("copy");
  } catch {
    ok = false;
  } finally {
    document.body.removeChild(el);
    if (prevActive?.isConnected) {
      prevActive.focus({ preventScroll: true });
    }
  }
  return ok;
}
```
If both return `false`, the UI opens an accessible pre-selected `"Tap Copy"` modal dialog (`CopyFallbackDialog.tsx`).

### 3.6 Localhost Preview View (`ProxyView.tsx` — `FR-6.3`)
* Grid of cards—one per `--proxy` target:
  * Name (`web`), upstream (`localhost:3000`), live status badge (`Online` green / `Offline` gray), and LAN preview URL (`http(s)://<current-host>:<lan_port>/`).
  * Primary **Open Preview ↗** button (`target="_blank" rel="noopener"` — note: omits `noreferrer` only if needed, though auth relies on the host-scoped `lanpipe_sid` cookie, not Referer, so `rel="noopener noreferrer"` is safe and preferred).
  * **Copy URL** button using `copyText()`.

---

## 4. Error & Disconnected States

* **WebSocket Disconnect:** Shows non-blocking amber banner `"Connection lost — reconnecting…"` with exponential backoff (`500 ms` -> `5 s`). On reconnect, automatically re-syncs `pipe_backlog`, `scratchpad_sync`, and `/api/session`.
* **Session Closed (`session_closing` or `401` after restart):** Switches header to `"Session ended on host"` and disables mutating controls gracefully without spamming reconnect loops.

---

## 5. Frontend Build Toolchain Contract (`web/package.json`)

Keep dependencies minimal so builds are fast, reproducible, and strictly under `100 KiB` gzipped:

* **Runtime dependencies:** `preact` (only runtime dependency; zero icon/CSS/state frameworks).
* **Dev dependencies:** `typescript`, `vite`, `@preact/preset-vite` (with a zero-dependency inline `precompressAssets()` plugin in `web/vite.config.ts` using `node:zlib` to emit both `.br` and `.gz` into `web/dist/`), `@biomejs/biome`, `vitest`, `jsdom`.
* **Required npm scripts:**
  * `npm run dev` — Local Vite dev server with proxy to local `lanpipe` port for UI iteration.
  * `npm run check` / `npm run format:check` — Biome linting and formatting verification.
  * `npm run typecheck` — `tsc --noEmit` (zero errors required in CI).
  * `npm run test` — `vitest run` (runs `App.test.tsx`, `ansi.test.ts`, `client.test.ts`, `clipboard.test.ts`, `CopyFallbackDialog.test.tsx`, `dropEntries.test.ts`, `ErrorBoundary.test.tsx`, `format.test.ts`, `pipeLog.test.ts`, `tus.test.ts`, `tusStorage.test.ts`, `useCopyFeedback.test.tsx`, `useCountdown.test.tsx`, `ws.test.ts`).
  * `npm run build` — `vite build` producing hashed static assets + `.br`/`.gz` compressed outputs into `web/dist/`.
