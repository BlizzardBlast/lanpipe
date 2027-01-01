# 01 — Product Requirements Document (PRD)

**Product Name:** LAN Drop & Pipe (`lanpipe`)
**Document Version:** 1.0
**Status:** Approved for Implementation

---

## 1. Executive Summary

`lanpipe` is a single-binary, zero-install, session-scoped local network (LAN) workspace written in Rust. With one terminal command, a host machine spawns an ephemeral, capability-secured local room accessible from any phone, tablet, or laptop browser on the same Wi-Fi/Ethernet subnet via a terminal QR code—requiring zero cloud relays, zero client app installations, and zero login forms.

Inside one cohesive workspace, `lanpipe` unifies four daily local-network workflows that currently force users to juggle disconnected tools:
1. **Resumable File & Folder Transfers** (disk-streamed uploads/downloads and live-streamed folder ZIPs).
2. **Live CLI Piping & Reverse Piping** (streaming `stdin` logs with ANSI color/search to a browser, or piping browser uploads directly into `stdout`).
3. **Ephemeral Bidirectional Scratchpad** (instant snippets, code blocks, and URLs synced across host and peers without cloud messaging apps).
4. **Authenticated Localhost Dev-Server Previews** (proxying `127.0.0.1:<port>` with WebSocket HMR intact, without restarting dev servers or exposing unauthenticated LAN ports).

---

## 2. Problem Statement & Market Gap

Analysis of existing LAN sharing and developer utilities reveals five chronic friction points:

| Pain Point | How Existing Tools Fail | Impact on Users |
|---|---|---|
| **The "Install an App" Barrier** | Native tools (LocalSend, Warpinator) require installing an app on every receiving phone/laptop. | Sending a quick APK, PDF, or screenshot to a coworker or test phone fails spontaneously; users fall back to Slack/WhatsApp/emailing themselves. |
| **External Server Dependency** | Browser tools (PairDrop, `dynpipe`, Snapdrop clones) rely on public signaling servers or hosted web frontends. | Broken on offline/corporate LANs and raises privacy concerns for sensitive internal files. |
| **Unreliable Large & Folder Transfers** | WebRTC browser tools spike RAM on multi-GB files; naive HTTP upload forms lose progress when a phone screen locks; many tools fail on nested directories without manual zipping. | Broken transfers on mobile Wi-Fi, doubled disk usage from pre-zipping, and frustrated retries. |
| **Workflow Fragmentation** | Static servers (`dufs`, `python -m http.server`) only serve folders; pipe relays (`tailcat`) print raw URLs with no viewer UI; previewing `localhost:3000` on mobile requires restarting Vite/Next with `--host` and fighting firewalls. | Developers waste time switching between 3–4 ad-hoc tools for a single debugging/testing session. |
| **Hostile Local Networking & Accidental Exposure** | Running `dufs` without path args exposes `$PWD`; anonymous upload servers allow drive-by LAN writes; naive IP detection advertises Docker (`172.17.x`), VPN (`utun`), or WSL2 virtual IPs. | Security footguns on office/café Wi-Fi and dead QR codes that silently time out. |

---

## 3. Target Personas

### Persona A: The Developer / CLI Host ("Alex")
* **Environment:** macOS, Linux, or Windows terminal running Docker, VPNs, and local dev servers (`localhost:3000`, `localhost:8080`).
* **Jobs to Be Done:**
  * Test a local Vite/Next.js web app on a physical iPhone/Android device with Hot Module Reloading (HMR).
  * Send a freshly compiled `.apk`, `.ipa`, or `.pdf` build artifact to a QA device without installing software on it.
  * Monitor a long-running build or `tail -f` server log from a tablet/phone while walking around the room.
  * Pull a photo, HAR capture, or JSON payload from a phone straight into a local shell pipeline (`lanpipe recv | jq .`).

### Persona B: The Ad-Hoc Peer / Coworker ("Sam")
* **Environment:** iOS Safari, Android Chrome, or a coworker's desktop browser on the same Wi-Fi.
* **Jobs to Be Done:**
  * Scan a QR code on Alex's monitor and immediately download a project folder or upload 20 high-res photos/videos—even if the phone screen sleeps mid-transfer.
  * Paste a link or short note into a shared room without exchanging phone numbers or creating an account.

---

## 4. Core User Journeys

### Journey 1: Share a Build Artifact & Collect Crash Logs
1. Alex runs `lanpipe ./dist/app-release.apk --drop ./qa-uploads --ttl 30m`.
2. Terminal renders a compact QR code in under 150 ms targeting Alex's real Wi-Fi IP (ignoring Alex's active WireGuard VPN and Docker bridges).
3. Sam scans the QR code on an Android test phone. The browser immediately opens the authenticated workspace showing **Files** (`app-release.apk`) and **Drop** (`qa-uploads`).
4. Sam downloads the APK, reproduces a bug, and drops a 1.2 GiB screen recording into the Drop tab. Sam's phone screen locks at 55%; upon unlocking, the browser resumes from byte 55% automatically via `tus` and finishes cleanly.
5. After 30 minutes, `lanpipe` automatically closes the session and cleans up temporary staging files.

### Journey 2: Live Log Monitoring via Unix Pipe
1. Alex runs `cargo test --workspace 2>&1 | lanpipe`.
2. `lanpipe` detects non-TTY `stdin`, activates Pipe Out mode, prints the QR code to `stderr`, and begins buffering lines in a bounded ring buffer.
3. Alex scans the QR code on an iPad 2 minutes later. The browser opens straight to the full-screen ANSI-colored Log Viewer, displaying the recent backlog immediately followed by live streaming lines with regex search and auto-scroll pause.

### Journey 3: Phone-to-Terminal Reverse Pipe
1. Alex runs `lanpipe recv > receipt.jpg` (or `lanpipe recv | jq .`).
2. `lanpipe` prints the QR code exclusively to `stderr` so `stdout` remains clean.
3. Alex scans the QR code on a phone, sees a single minimal "Send to Host Terminal" screen, selects a photo or pastes JSON, and taps **Send**.
4. Bytes stream directly into `stdout`, the browser shows "Delivered", and `lanpipe` exits with code `0`.

### Journey 4: Authenticated Mobile Preview of `localhost:3000`
1. Alex has Vite running strictly on `127.0.0.1:3000`.
2. Alex runs `lanpipe --proxy web=3000 --proxy api=8080`.
3. Alex scans the QR code on an iPhone and taps the **Preview `web`** card.
4. A new browser tab opens `http://192.168.1.42:<proxy_port>/` (authenticated automatically via the shared host cookie). All root-relative paths (`/assets/...`), API calls, and WebSocket HMR connections work unchanged.

---

## 5. Product Scope & Explicit Non-Goals (v1.0)

### In Scope (v1.0)
* Single self-contained Rust CLI binary with prebuilt release archives for Linux (`x86_64`), macOS (`aarch64`), and Windows (`x86_64`), plus source builds for other targets (`aarch64` Linux, `x86_64` macOS, etc.).
* Embedded offline-capable responsive web UI (`< 100 KiB` gzipped).
* Composable session modes: Send (files/folders), Drop (resumable uploads), Pipe Out (`stdin`), Pipe In (`recv` -> `stdout`), Scratchpad, and Localhost Reverse Proxy (`--proxy`).
* Smart physical LAN NIC selection + interactive interface cycling + optional mDNS (`.local`).
* Capability-token QR handshake -> `HttpOnly` signed session cookie, strict path containment, `--read-only`, `--ttl`, `--idle`, `--once`, and optional `--tls`.

### Explicitly Out of Scope (v1.0 Non-Goals)
* **Internet / Cloud Relaying or NAT Traversal (P2P over WAN):** v1.0 is strictly local-network only. (May be considered as an opt-in v2.0 plugin.)
* **Persistent Background Daemon / NAS Server:** No system service installation, no config database, no persistent user accounts or RBAC.
* **Media Transcoding or In-Browser File Editing:** Files transfer bit-for-bit untouched.
* **End-to-End Browser-to-Browser WebRTC Mesh:** All traffic flows between Peers and the Host binary on the LAN.

---

## 6. Success Metrics (v1.0 Acceptance Targets)

| Metric | Target |
|---|---|
| **Time to First Byte (QR Scan -> Ready UI)** | `< 500 ms` on standard Wi-Fi 5/6 LAN |
| **Cold CLI Launch to QR Display** | `< 150 ms` |
| **Steady-State Idle / Active Transfer RAM** | `< 25 MiB` idle / `< 60 MiB` during 10 GiB concurrent transfers |
| **Transfer Throughput Efficiency** | `>= 90%` of raw TCP LAN throughput (`>= 800 Mbps` on 1 GbE) |
| **Mobile Upload Resumability** | 100% recovery after a 60-second Wi-Fi drop or mobile screen lock |
| **Single Binary Size (Release, Stripped)** | `< 15 MiB` including embedded frontend |
