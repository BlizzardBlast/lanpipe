import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LanpipeSocket, parseServerWsMessage } from "./ws";

class MockWebSocket {
  static CONNECTING = 0;
  static OPEN = 1;
  static instances: MockWebSocket[] = [];
  readyState = MockWebSocket.OPEN;
  onopen: (() => void) | null = null;
  onmessage: ((ev: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  send = vi.fn();
  close = vi.fn(() => {
    this.readyState = 3;
  });

  constructor() {
    MockWebSocket.instances.push(this);
  }
}

describe("LanpipeSocket and parseServerWsMessage", () => {
  beforeEach(() => {
    MockWebSocket.instances = [];
    vi.useFakeTimers();
    vi.stubGlobal("WebSocket", MockWebSocket);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("validates incoming WebSocket frames and rejects malformed payloads", () => {
    expect(parseServerWsMessage("not json")).toBeNull();
    expect(parseServerWsMessage("{}")).toBeNull();
    expect(parseServerWsMessage(JSON.stringify({ type: "pipe_chunk", payload: {} }))).toBeNull();
    expect(
      parseServerWsMessage(
        JSON.stringify({
          type: "pipe_chunk",
          payload: { frames: [{ seq: 1, ts_ms: 100, text: "ok" }] },
        }),
      ),
    ).toEqual({
      type: "pipe_chunk",
      payload: { frames: [{ seq: 1, ts_ms: 100, text: "ok" }] },
    });
    expect(
      parseServerWsMessage(
        JSON.stringify({
          type: "proxy_health",
          payload: { name: "web", lan_port: 4000, online: true },
        }),
      ),
    ).toEqual({
      type: "proxy_health",
      payload: { name: "web", lan_port: 4000, online: true },
    });
    expect(
      parseServerWsMessage(
        JSON.stringify({
          type: "files_sync",
          payload: {
            received: [
              {
                id: "d_1",
                name: "a.txt",
                rel_path: "a.txt",
                size: 5,
                uploaded_by: "Peer",
                completed_at: "2026-12-17T03:00:00Z",
              },
            ],
          },
        }),
      ),
    ).toEqual({
      type: "files_sync",
      payload: {
        received: [
          {
            id: "d_1",
            name: "a.txt",
            rel_path: "a.txt",
            size: 5,
            uploaded_by: "Peer",
            completed_at: "2026-12-17T03:00:00Z",
          },
        ],
      },
    });
    expect(
      parseServerWsMessage(JSON.stringify({ type: "unknown_event", payload: { foo: "bar" } })),
    ).toBeNull();

    expect(
      parseServerWsMessage(
        JSON.stringify({
          type: "hello",
          payload: { peer_id: "p1", server_time: "2026-01-01T00:00:00Z" },
        }),
      ),
    ).toEqual({ type: "hello", payload: { peer_id: "p1", server_time: "2026-01-01T00:00:00Z" } });
    expect(
      parseServerWsMessage(
        JSON.stringify({ type: "pipe_backlog", payload: { frames: [], last_seq: 0, eof: true } }),
      ),
    ).toEqual({ type: "pipe_backlog", payload: { frames: [], last_seq: 0, eof: true } });
    expect(
      parseServerWsMessage(JSON.stringify({ type: "pipe_lagged", payload: { skipped_frames: 5 } })),
    ).toEqual({ type: "pipe_lagged", payload: { skipped_frames: 5 } });
    expect(
      parseServerWsMessage(JSON.stringify({ type: "pipe_eof", payload: { total_frames: 42 } })),
    ).toEqual({ type: "pipe_eof", payload: { total_frames: 42 } });
    expect(
      parseServerWsMessage(
        JSON.stringify({
          type: "scratchpad_sync",
          payload: { items: [{ id: "1", text: "hi", author: "Peer", ts: "2026-01-01T00:00:00Z" }] },
        }),
      ),
    ).not.toBeNull();
    expect(
      parseServerWsMessage(
        JSON.stringify({
          type: "scratchpad_added",
          payload: { item: { id: "2", text: "yo", author: "Peer", ts: "2026-01-01T00:00:00Z" } },
        }),
      ),
    ).not.toBeNull();
    expect(
      parseServerWsMessage(JSON.stringify({ type: "scratchpad_deleted", payload: { id: "2" } })),
    ).toEqual({ type: "scratchpad_deleted", payload: { id: "2" } });
    expect(
      parseServerWsMessage(
        JSON.stringify({
          type: "files_updated",
          payload: {
            received: {
              name: "b.txt",
              rel_path: "b.txt",
              size: 1,
              uploaded_by: "Peer",
              completed_at: "2026-01-01T00:00:00Z",
            },
          },
        }),
      ),
    ).not.toBeNull();
    expect(
      parseServerWsMessage(
        JSON.stringify({
          type: "session_closing",
          payload: { reason: "ttl_expired", grace_ms: 5000 },
        }),
      ),
    ).toEqual({ type: "session_closing", payload: { reason: "ttl_expired", grace_ms: 5000 } });
    expect(parseServerWsMessage(JSON.stringify({ type: "pong", payload: { ts_ms: 123 } }))).toEqual(
      { type: "pong", payload: { ts_ms: 123 } },
    );
    expect(
      parseServerWsMessage(
        JSON.stringify({ type: "error", payload: { code: "BAD", message: "nope" } }),
      ),
    ).toEqual({ type: "error", payload: { code: "BAD", message: "nope" } });
  });

  it("returns false from send helpers when closed, recycles CONNECTING on visibility wake, and stops on session_closing", () => {
    const onStateChange = vi.fn();
    const onMessage = vi.fn();
    const sock = new LanpipeSocket({ onStateChange, onMessage });
    expect(sock.sendScratchpadAdd("x")).toBe(false);
    expect(sock.sendScratchpadDelete("1")).toBe(false);
    expect(sock.sendPing()).toBe(false);

    sock.connect();
    const ws1 = MockWebSocket.instances[0];
    if (!ws1) throw new Error("missing socket");
    ws1.readyState = MockWebSocket.CONNECTING;
    Object.defineProperty(document, "visibilityState", {
      value: "visible",
      configurable: true,
    });
    document.dispatchEvent(new Event("visibilitychange"));
    expect(ws1.close).toHaveBeenCalledTimes(1);
    expect(MockWebSocket.instances).toHaveLength(2);

    const ws2 = MockWebSocket.instances[1];
    if (!ws2) throw new Error("missing socket 2");
    ws2.onopen?.();
    ws2.onmessage?.({
      data: JSON.stringify({
        type: "session_closing",
        payload: { reason: "recv_complete", grace_ms: 5000 },
      }),
    });
    expect(onStateChange).toHaveBeenCalledWith("closed");
    ws2.onclose?.();
    vi.advanceTimersByTime(60_000);
    expect(MockWebSocket.instances).toHaveLength(2);
  });

  it("reconnects with backoff, fires onReconnected, and cleans up timers on close", () => {
    const onStateChange = vi.fn();
    const onMessage = vi.fn();
    const onReconnected = vi.fn();
    const sock = new LanpipeSocket({ onStateChange, onMessage, onReconnected });
    sock.connect();
    expect(MockWebSocket.instances).toHaveLength(1);

    const ws1 = MockWebSocket.instances[0];
    if (!ws1) throw new Error("missing socket");
    ws1.onopen?.();
    expect(onStateChange).toHaveBeenCalledWith("live");

    // Simulate disconnect and reconnect after backoff
    ws1.onclose?.();
    expect(onStateChange).toHaveBeenCalledWith("reconnecting");
    vi.advanceTimersByTime(700);
    expect(MockWebSocket.instances).toHaveLength(2);
    const ws2 = MockWebSocket.instances[1];
    if (!ws2) throw new Error("missing reconnect socket");
    ws2.onopen?.();
    expect(onReconnected).toHaveBeenCalledTimes(1);

    // Calling close stops heartbeats and prevents further reconnects
    sock.close();
    ws2.onclose?.();
    vi.advanceTimersByTime(60_000);
    expect(MockWebSocket.instances).toHaveLength(2);
  });

  it("sends periodic ping, closes stale socket, and transitions to reconnecting without onclose", () => {
    const onStateChange = vi.fn();
    const sock = new LanpipeSocket({ onStateChange, onMessage: vi.fn() });
    sock.connect();
    const ws = MockWebSocket.instances[0];
    if (!ws) throw new Error("missing socket");
    ws.onopen?.();

    vi.advanceTimersByTime(25_000);
    expect(ws.send).toHaveBeenCalledTimes(1);
    expect(ws.send.mock.calls[0]?.[0]).toContain('"type":"ping"');

    // Heartbeat timeout fires even if dead TCP socket never invokes onclose.
    vi.advanceTimersByTime(10_000);
    expect(ws.close).toHaveBeenCalledTimes(1);
    expect(onStateChange).toHaveBeenCalledWith("reconnecting");

    vi.advanceTimersByTime(700);
    expect(MockWebSocket.instances).toHaveLength(2);
    sock.close();
  });

  it("probes an open socket on online wake and recycles half-open connections within 4s", () => {
    const onStateChange = vi.fn();
    const sock = new LanpipeSocket({ onStateChange, onMessage: vi.fn() });
    sock.connect();
    const ws = MockWebSocket.instances[0];
    if (!ws) throw new Error("missing socket");
    ws.onopen?.();

    window.dispatchEvent(new Event("online"));
    expect(ws.send).toHaveBeenCalledTimes(1);
    expect(ws.send.mock.calls[0]?.[0]).toContain('"type":"ping"');

    // No pong received -> socket recycled after wake probe timeout (4s).
    vi.advanceTimersByTime(4_000);
    expect(ws.close).toHaveBeenCalledTimes(1);
    expect(onStateChange).toHaveBeenCalledWith("reconnecting");

    vi.advanceTimersByTime(700);
    expect(MockWebSocket.instances).toHaveLength(2);
    sock.close();
  });
});
