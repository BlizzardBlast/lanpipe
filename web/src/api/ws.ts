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

export class LanpipeSocket {
  private ws: WebSocket | null = null;
  private retryTimer: number | null = null;
  private backoffMs = INITIAL_BACKOFF_MS;
  private stopped = false;
  private hasConnectedOnce = false;

  constructor(private readonly callbacks: SocketCallbacks) {}

  connect(): void {
    this.stopped = false;
    this.openSocket();
  }

  close(): void {
    this.stopped = true;
    if (this.retryTimer !== null) {
      window.clearTimeout(this.retryTimer);
      this.retryTimer = null;
    }
    if (this.ws) {
      this.ws.close();
      this.ws = null;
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
    this.ws.send(JSON.stringify(payload));
    return true;
  }

  private openSocket(): void {
    if (this.stopped) return;
    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    const url = `${protocol}//${window.location.host}/ws`;

    const ws = new WebSocket(url);
    this.ws = ws;

    ws.onopen = () => {
      if (this.ws !== ws) return;
      const wasReconnect = this.hasConnectedOnce;
      this.hasConnectedOnce = true;
      this.backoffMs = INITIAL_BACKOFF_MS;
      this.callbacks.onStateChange("live");
      if (wasReconnect) {
        this.callbacks.onReconnected?.();
      }
    };

    ws.onmessage = (event) => {
      if (this.ws !== ws || typeof event.data !== "string") return;
      try {
        const parsed: unknown = JSON.parse(event.data);
        if (
          parsed === null ||
          typeof parsed !== "object" ||
          typeof (parsed as { type?: unknown }).type !== "string"
        ) {
          return;
        }
        const msg = parsed as ServerWsMessage;
        if (msg.type === "session_closing") {
          this.stopped = true;
          this.callbacks.onStateChange("closed");
        }
        this.callbacks.onMessage(msg);
      } catch {
        // Ignore malformed frames
      }
    };

    ws.onclose = () => {
      if (this.ws !== ws) return;
      this.ws = null;
      if (this.stopped) {
        this.callbacks.onStateChange("closed");
        return;
      }
      this.callbacks.onStateChange("reconnecting");
      this.callbacks.onDisconnect?.();
      if (this.stopped) {
        return;
      }
      const delay = this.backoffMs;
      this.backoffMs = Math.min(this.backoffMs * 2, MAX_BACKOFF_MS);
      this.retryTimer = window.setTimeout(() => {
        this.retryTimer = null;
        this.openSocket();
      }, delay);
    };
  }
}
