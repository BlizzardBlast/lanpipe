import { render } from "preact";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App, appendBoundedScratchItem, enabledTabs } from "./App";
import type { SessionManifest } from "./api/client";

function mockManifest(overrides: Partial<SessionManifest> = {}): SessionManifest {
  return {
    session_id: "0194f1a2-7b3c-7000-8000-1a2b3c4d5e6f",
    peer_id: "p_12345678",
    peer_label: "iPhone Safari",
    read_only: false,
    tls: false,
    primary_tab: "files",
    expires_at: null,
    capabilities: {
      send: true,
      drop: false,
      pipe_out: false,
      recv: false,
      scratchpad: true,
      proxy: false,
    },
    limits: {
      max_upload_bytes: 0,
      remaining_upload_bytes: 0,
      max_scratchpad_item_bytes: 65536,
      on_conflict: "rename",
    },
    proxies: [],
    ...overrides,
  };
}

class FakeWebSocket {
  static OPEN = 1;
  static instances: FakeWebSocket[] = [];
  readyState = FakeWebSocket.OPEN;
  onopen: (() => void) | null = null;
  onmessage: ((ev: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  send = vi.fn();
  close = vi.fn();

  constructor() {
    FakeWebSocket.instances.push(this);
  }
}

describe("Context-adaptive tab routing (FR-7.2 / T-FE-03)", () => {
  afterEach(() => {
    FakeWebSocket.instances = [];
    document.body.innerHTML = "";
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("computes only enabled tabs across all capability combinations", () => {
    expect(
      enabledTabs({
        send: true,
        drop: false,
        pipe_out: false,
        recv: false,
        scratchpad: true,
        proxy: false,
      }).map((t) => t.id),
    ).toEqual(["files", "scratchpad"]);

    expect(
      enabledTabs({
        send: false,
        drop: false,
        pipe_out: true,
        recv: false,
        scratchpad: false,
        proxy: false,
      }).map((t) => t.id),
    ).toEqual(["pipe"]);

    expect(
      enabledTabs({
        send: false,
        drop: false,
        pipe_out: false,
        recv: true,
        scratchpad: false,
        proxy: false,
      }),
    ).toEqual([]);
  });

  it("renders only enabled tabs, activates primary_tab, and shows Read-Only badge", async () => {
    const manifest = mockManifest({
      read_only: true,
      primary_tab: "scratchpad",
      capabilities: {
        send: false,
        drop: false,
        pipe_out: false,
        recv: false,
        scratchpad: true,
        proxy: false,
      },
    });

    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue({
        ok: true,
        json: async () => manifest,
      }),
    );
    vi.stubGlobal("WebSocket", FakeWebSocket);

    const container = document.createElement("div");
    document.body.appendChild(container);
    render(<App />, container);

    await vi.waitFor(() => {
      const tabs = container.querySelectorAll('[role="tab"]');
      expect(tabs).toHaveLength(1);
      expect(tabs[0]?.textContent).toBe("Scratchpad");
      expect(tabs[0]?.getAttribute("aria-selected")).toBe("true");
    });

    expect(container.textContent).toContain("Read-Only");
    // Composer textarea must be hidden in read-only mode
    expect(container.querySelector("textarea")).toBeNull();
  });

  it("stops reconnecting and marks session closed on 401 after host restart (CR-P1-001)", async () => {
    vi.useFakeTimers();
    const manifest = mockManifest({
      primary_tab: "scratchpad",
      capabilities: {
        send: false,
        drop: false,
        pipe_out: false,
        recv: false,
        scratchpad: true,
        proxy: false,
      },
    });

    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        json: async () => manifest,
      })
      .mockResolvedValueOnce({
        ok: false,
        status: 401,
        json: async () => ({
          error: { code: "UNAUTHORIZED", message: "Valid session cookie required." },
        }),
      });
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("WebSocket", FakeWebSocket);

    const container = document.createElement("div");
    document.body.appendChild(container);
    render(<App />, container);

    await vi.waitFor(() => {
      expect(FakeWebSocket.instances).toHaveLength(1);
    });

    const firstSocket = FakeWebSocket.instances[0];
    firstSocket.onopen?.();

    // Host restarted with a new session key -> WS drops without session_closing
    firstSocket.onclose?.();

    await vi.waitFor(() => {
      expect(container.textContent).toContain("Session Closed");
      expect(container.textContent).toContain("Session ended on host.");
    });

    // Advancing timers must not spawn reconnect sockets after 401 closure
    await vi.advanceTimersByTimeAsync(10_000);
    expect(FakeWebSocket.instances).toHaveLength(1);
  });

  it("keeps reconnecting on transient network failure and disables Send until live (CR-P1-001, CR-P2-002)", async () => {
    vi.useFakeTimers();
    const manifest = mockManifest({
      primary_tab: "scratchpad",
      capabilities: {
        send: false,
        drop: false,
        pipe_out: false,
        recv: false,
        scratchpad: true,
        proxy: false,
      },
    });

    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        json: async () => manifest,
      })
      .mockRejectedValueOnce(new TypeError("Failed to fetch"));
    vi.stubGlobal("fetch", fetchMock);
    vi.stubGlobal("WebSocket", FakeWebSocket);

    const container = document.createElement("div");
    document.body.appendChild(container);
    render(<App />, container);

    await vi.waitFor(() => {
      expect(FakeWebSocket.instances).toHaveLength(1);
    });

    // Before ws.onopen fires, textarea is editable but Send button stays disabled
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;
    const sendBtn = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent === "Send",
    ) as HTMLButtonElement;
    expect(textarea.disabled).toBe(false);
    textarea.value = "hello draft";
    textarea.dispatchEvent(new Event("input", { bubbles: true }));
    await vi.waitFor(() => {
      expect(sendBtn.disabled).toBe(true);
    });

    // Once WS opens, Send becomes enabled
    FakeWebSocket.instances[0].onopen?.();
    await vi.waitFor(() => {
      expect(sendBtn.disabled).toBe(false);
    });

    // Transient disconnect (network error, not 401) schedules a reconnect
    FakeWebSocket.instances[0].onclose?.();
    await vi.waitFor(() => {
      expect(container.textContent).toContain("Connection lost — reconnecting…");
      expect(sendBtn.disabled).toBe(true);
      expect(textarea.disabled).toBe(false);
    });

    await vi.advanceTimersByTimeAsync(600);
    expect(FakeWebSocket.instances).toHaveLength(2);
  });

  it("enforces FIFO count and byte caps and deduplicates IDs in appendBoundedScratchItem (CR-P2-004)", () => {
    const mk = (id: string, text: string) => ({
      id,
      text,
      author: "Host",
      ts: "2026-12-17T03:00:00Z",
    });

    let items = appendBoundedScratchItem([], mk("s_01", "aaaa"), 2, 100);
    items = appendBoundedScratchItem(items, mk("s_01", "aaaa"), 2, 100);
    expect(items.map((i) => i.id)).toEqual(["s_01"]);

    items = appendBoundedScratchItem(items, mk("s_02", "bbbb"), 2, 100);
    items = appendBoundedScratchItem(items, mk("s_03", "cccc"), 2, 100);
    expect(items.map((i) => i.id)).toEqual(["s_02", "s_03"]);

    // Byte cap eviction (maxTotalBytes = 6)
    let byBytes = appendBoundedScratchItem([], mk("s_10", "1234"), 10, 6);
    byBytes = appendBoundedScratchItem(byBytes, mk("s_11", "5678"), 10, 6);
    expect(byBytes.map((i) => i.id)).toEqual(["s_11"]);
  });

  it("opens Tap Copy fallback when clipboard fails and dismisses on Escape (CR-P3-003)", async () => {
    const manifest = mockManifest({
      primary_tab: "scratchpad",
      capabilities: {
        send: false,
        drop: false,
        pipe_out: false,
        recv: false,
        scratchpad: true,
        proxy: false,
      },
    });
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue({
        ok: true,
        status: 200,
        json: async () => manifest,
      }),
    );
    vi.stubGlobal("WebSocket", FakeWebSocket);
    Object.defineProperty(window, "isSecureContext", { value: false, configurable: true });
    Object.defineProperty(document, "execCommand", {
      value: vi.fn().mockReturnValue(false),
      configurable: true,
    });

    const container = document.createElement("div");
    document.body.appendChild(container);
    render(<App />, container);

    await vi.waitFor(() => {
      expect(FakeWebSocket.instances).toHaveLength(1);
    });
    const ws = FakeWebSocket.instances[0];
    ws.onopen?.();
    ws.onmessage?.({
      data: JSON.stringify({
        type: "scratchpad_sync",
        payload: {
          items: [
            {
              id: "s_01",
              text: "secret snippet",
              author: "Host",
              ts: "2026-12-17T03:00:00Z",
            },
          ],
        },
      }),
    });

    await vi.waitFor(() => {
      expect(container.textContent).toContain("secret snippet");
    });

    const copyBtn = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent === "Copy",
    ) as HTMLButtonElement;
    copyBtn.click();

    await vi.waitFor(() => {
      expect(container.querySelector('[role="dialog"]')).not.toBeNull();
    });

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await vi.waitFor(() => {
      expect(container.querySelector('[role="dialog"]')).toBeNull();
    });
  });
});
