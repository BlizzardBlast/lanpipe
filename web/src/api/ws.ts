import { isObject, isReceivedFileRecord } from "../utils/guards";
import type { ReceivedFileRecord } from "./client";

export interface ScratchItem {
  id: string;
  text: string;
  author: string;
  ts: string;
}

export interface PipeFrame {
  seq: number;
  ts_ms: number;
  text: string;
}

export type ServerWsMessage =
  | { type: "hello"; payload: { peer_id: string; server_time: string } }
  | {
      type: "pipe_backlog";
      payload: { frames: PipeFrame[]; last_seq: number; eof: boolean };
    }
  | { type: "pipe_chunk"; payload: { frames: PipeFrame[] } }
  | { type: "pipe_lagged"; payload: { skipped_frames: number } }
  | { type: "pipe_eof"; payload: { total_frames: number } }
  | { type: "scratchpad_sync"; payload: { items: ScratchItem[] } }
  | { type: "scratchpad_added"; payload: { item: ScratchItem } }
  | { type: "scratchpad_deleted"; payload: { id: string } }
  | { type: "files_updated"; payload: { received: ReceivedFileRecord } }
  | { type: "files_sync"; payload: { received: ReceivedFileRecord[] } }
  | { type: "proxy_health"; payload: { name: string; lan_port: number; online: boolean } }
  | {
      type: "session_closing";
      payload: { reason: string; grace_ms: number };
    }
  | { type: "pong"; payload: { ts_ms: number } }
  | { type: "error"; payload: { code: string; message: string } };

export type ConnectionState = "live" | "reconnecting" | "closed";

export interface SocketCallbacks {
  onStateChange: (state: ConnectionState) => void;
  onMessage: (message: ServerWsMessage) => void;
  onDisconnect?: () => void;
  onReconnected?: () => void;
}

const INITIAL_BACKOFF_MS = 500;
const MAX_BACKOFF_MS = 5_000;
const HEARTBEAT_INTERVAL_MS = 25_000;
const HEARTBEAT_TIMEOUT_MS = 10_000;
const WAKE_PROBE_TIMEOUT_MS = 4_000;

function isPipeFrame(value: unknown): value is PipeFrame {
  return (
    isObject(value) &&
    typeof value.seq === "number" &&
    typeof value.ts_ms === "number" &&
    typeof value.text === "string"
  );
}

function isScratchItem(value: unknown): value is ScratchItem {
  return (
    isObject(value) &&
    typeof value.id === "string" &&
    typeof value.text === "string" &&
    typeof value.author === "string" &&
    typeof value.ts === "string"
  );
}

export function parseServerWsMessage(raw: string): ServerWsMessage | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!isObject(parsed) || typeof parsed.type !== "string" || !isObject(parsed.payload)) {
    return null;
  }
  const p = parsed.payload;
  switch (parsed.type) {
    case "hello":
      if (typeof p.peer_id === "string" && typeof p.server_time === "string") {
        return { type: "hello", payload: { peer_id: p.peer_id, server_time: p.server_time } };
      }
      return null;
    case "pipe_backlog":
      if (
        Array.isArray(p.frames) &&
        p.frames.every(isPipeFrame) &&
        typeof p.last_seq === "number" &&
        typeof p.eof === "boolean"
      ) {
        return {
          type: "pipe_backlog",
          payload: { frames: p.frames, last_seq: p.last_seq, eof: p.eof },
        };
      }
      return null;
    case "pipe_chunk":
      if (Array.isArray(p.frames) && p.frames.every(isPipeFrame)) {
        return { type: "pipe_chunk", payload: { frames: p.frames } };
      }
      return null;
    case "pipe_lagged":
      if (typeof p.skipped_frames === "number") {
        return { type: "pipe_lagged", payload: { skipped_frames: p.skipped_frames } };
      }
      return null;
    case "pipe_eof":
      if (typeof p.total_frames === "number") {
        return { type: "pipe_eof", payload: { total_frames: p.total_frames } };
      }
      return null;
    case "scratchpad_sync":
      if (Array.isArray(p.items) && p.items.every(isScratchItem)) {
        return { type: "scratchpad_sync", payload: { items: p.items } };
      }
      return null;
    case "scratchpad_added":
      if (isScratchItem(p.item)) {
        return { type: "scratchpad_added", payload: { item: p.item } };
      }
      return null;
    case "scratchpad_deleted":
      if (typeof p.id === "string") {
        return { type: "scratchpad_deleted", payload: { id: p.id } };
      }
      return null;
    case "files_updated":
      if (isReceivedFileRecord(p.received)) {
        return { type: "files_updated", payload: { received: p.received } };
      }
      return null;
    case "files_sync":
      if (Array.isArray(p.received) && p.received.every(isReceivedFileRecord)) {
        return { type: "files_sync", payload: { received: p.received } };
      }
      return null;
    case "proxy_health":
      if (
        typeof p.name === "string" &&
        typeof p.lan_port === "number" &&
        typeof p.online === "boolean"
      ) {
        return {
          type: "proxy_health",
          payload: { name: p.name, lan_port: p.lan_port, online: p.online },
        };
      }
      return null;
    case "session_closing":
      if (typeof p.reason === "string" && typeof p.grace_ms === "number") {
        return { type: "session_closing", payload: { reason: p.reason, grace_ms: p.grace_ms } };
      }
      return null;
    case "pong":
      if (typeof p.ts_ms === "number") {
        return { type: "pong", payload: { ts_ms: p.ts_ms } };
      }
      return null;
    case "error":
      if (typeof p.code === "string" && typeof p.message === "string") {
        return { type: "error", payload: { code: p.code, message: p.message } };
      }
      return null;
    default:
      return null;
  }
}

export class LanpipeSocket {
  private readonly callbacks: SocketCallbacks;
  private ws: WebSocket | null = null;
  private retryTimer: number | null = null;
  private heartbeatTimer: number | null = null;
  private pongTimer: number | null = null;
  private backoffMs = INITIAL_BACKOFF_MS;
  private stopped = false;
  private hasConnectedOnce = false;
  private listenersAttached = false;

  private readonly onOnline = () => this.retryImmediately();
  private readonly onVisibility = () => {
    if (typeof document !== "undefined" && document.visibilityState === "visible") {
      this.retryImmediately();
    }
  };

  constructor(callbacks: SocketCallbacks) {
    this.callbacks = callbacks;
  }

  private detachAndClose(ws: WebSocket): void {
    ws.onopen = null;
    ws.onmessage = null;
    ws.onclose = null;
    try {
      ws.close();
    } catch {
      // Ignore close errors on already-dead sockets.
    }
  }

  connect(): void {
    this.clearTimers();
    if (this.ws) {
      const old = this.ws;
      this.ws = null;
      this.detachAndClose(old);
    }
    this.stopped = false;
    this.backoffMs = INITIAL_BACKOFF_MS;
    this.hasConnectedOnce = false;
    this.attachWakeListeners();
    this.openSocket();
  }

  close(): void {
    this.stopped = true;
    this.clearTimers();
    this.detachWakeListeners();
    if (this.ws) {
      const old = this.ws;
      this.ws = null;
      this.detachAndClose(old);
    }
  }

  sendScratchpadAdd(text: string): boolean {
    return this.send({ type: "scratchpad_add", payload: { text } });
  }

  sendScratchpadDelete(id: string): boolean {
    return this.send({ type: "scratchpad_delete", payload: { id } });
  }

  sendPing(): boolean {
    return this.send({ type: "ping", payload: { ts_ms: Date.now() } });
  }

  private send(payload: unknown): boolean {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      return false;
    }
    try {
      this.ws.send(JSON.stringify(payload));
      return true;
    } catch {
      return false;
    }
  }

  private attachWakeListeners(): void {
    if (this.listenersAttached || typeof window === "undefined") return;
    this.listenersAttached = true;
    window.addEventListener("online", this.onOnline);
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", this.onVisibility);
    }
  }

  private detachWakeListeners(): void {
    if (!this.listenersAttached || typeof window === "undefined") return;
    this.listenersAttached = false;
    window.removeEventListener("online", this.onOnline);
    if (typeof document !== "undefined") {
      document.removeEventListener("visibilitychange", this.onVisibility);
    }
  }

  private clearHeartbeat(): void {
    if (this.heartbeatTimer !== null) {
      window.clearInterval(this.heartbeatTimer);
      this.heartbeatTimer = null;
    }
    if (this.pongTimer !== null) {
      window.clearTimeout(this.pongTimer);
      this.pongTimer = null;
    }
  }

  private clearTimers(): void {
    if (this.retryTimer !== null) {
      window.clearTimeout(this.retryTimer);
      this.retryTimer = null;
    }
    this.clearHeartbeat();
  }

  private armPongTimeout(ws: WebSocket, timeoutMs: number): void {
    if (this.pongTimer !== null) {
      window.clearTimeout(this.pongTimer);
    }
    this.pongTimer = window.setTimeout(() => {
      this.pongTimer = null;
      if (this.ws === ws) {
        this.ws = null;
        this.clearHeartbeat();
        this.detachAndClose(ws);
        this.handleSocketDisconnected();
      }
    }, timeoutMs);
  }

  private startHeartbeat(ws: WebSocket): void {
    this.clearHeartbeat();
    this.heartbeatTimer = window.setInterval(() => {
      if (this.ws !== ws || ws.readyState !== WebSocket.OPEN) return;
      this.sendPing();
      this.armPongTimeout(ws, HEARTBEAT_TIMEOUT_MS);
    }, HEARTBEAT_INTERVAL_MS);
  }

  private retryImmediately(): void {
    if (this.stopped) return;
    if (this.ws !== null) {
      if (this.ws.readyState === WebSocket.OPEN) {
        // Probe half-open sockets left behind after mobile screen sleep/backgrounding.
        if (!this.sendPing()) {
          const dead = this.ws;
          this.ws = null;
          this.clearHeartbeat();
          this.detachAndClose(dead);
          this.handleSocketDisconnected();
          return;
        }
        // Always tighten any existing 10s pong timeout to WAKE_PROBE_TIMEOUT_MS on wake.
        this.armPongTimeout(this.ws, WAKE_PROBE_TIMEOUT_MS);
      } else if (this.ws.readyState === WebSocket.CONNECTING) {
        // Recycle wedged CONNECTING sockets after sleep/network change.
        const stale = this.ws;
        this.ws = null;
        this.clearHeartbeat();
        this.detachAndClose(stale);
        this.backoffMs = INITIAL_BACKOFF_MS;
        this.openSocket();
      }
      return;
    }
    if (this.retryTimer === null) return;
    window.clearTimeout(this.retryTimer);
    this.retryTimer = null;
    this.backoffMs = INITIAL_BACKOFF_MS;
    this.openSocket();
  }

  private openSocket(): void {
    if (this.stopped) return;
    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    const url = `${protocol}//${window.location.host}/ws`;

    let ws: WebSocket;
    try {
      ws = new WebSocket(url);
    } catch {
      this.handleSocketDisconnected();
      return;
    }
    this.ws = ws;

    ws.onopen = () => {
      if (this.ws !== ws) return;
      const wasReconnect = this.hasConnectedOnce;
      this.hasConnectedOnce = true;
      this.backoffMs = INITIAL_BACKOFF_MS;
      this.startHeartbeat(ws);
      this.callbacks.onStateChange("live");
      if (wasReconnect) {
        this.callbacks.onReconnected?.();
      }
    };

    ws.onmessage = (event) => {
      if (this.ws !== ws || typeof event.data !== "string") return;
      if (this.pongTimer !== null) {
        window.clearTimeout(this.pongTimer);
        this.pongTimer = null;
      }
      const msg = parseServerWsMessage(event.data);
      if (!msg) return;
      if (msg.type === "session_closing") {
        this.stopped = true;
        this.clearTimers();
        this.detachWakeListeners();
        this.callbacks.onStateChange("closed");
      }
      this.callbacks.onMessage(msg);
    };

    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      this.clearHeartbeat();
      this.handleSocketDisconnected();
    };
  }

  private handleSocketDisconnected(): void {
    if (this.stopped) {
      this.detachWakeListeners();
      this.callbacks.onStateChange("closed");
      return;
    }
    this.callbacks.onStateChange("reconnecting");
    this.callbacks.onDisconnect?.();
    if (this.stopped) {
      this.detachWakeListeners();
      return;
    }
    const base = this.backoffMs;
    const jitter = Math.round(base * (0.8 + Math.random() * 0.4));
    this.backoffMs = Math.min(this.backoffMs * 2, MAX_BACKOFF_MS);
    this.retryTimer = window.setTimeout(() => {
      this.retryTimer = null;
      this.openSocket();
    }, jitter);
  }
}
