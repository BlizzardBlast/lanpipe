import { render } from "preact";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import type { SessionManifest } from "./api/client";
import { UploadQueueSection } from "./components/UploadQueueSection";
import { appendBoundedScratchItem } from "./utils/scratchpad";
import { enabledTabs } from "./utils/tabs";
import { THEME_STORAGE_KEY } from "./utils/useTheme";
import { FilesView } from "./views/FilesView";
import { buildProxyUrl } from "./views/ProxyView";
import { RecvView } from "./views/RecvView";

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

const mountedContainers: HTMLDivElement[] = [];
const savedDescriptors: Array<{
  target: object;
  key: PropertyKey;
  descriptor: PropertyDescriptor | undefined;
}> = [];

function createContainer(): HTMLDivElement {
  const container = document.createElement("div");
  document.body.appendChild(container);
  mountedContainers.push(container);
  return container;
}

function cleanupTestEnv(): void {
  while (mountedContainers.length > 0) {
    const c = mountedContainers.pop();
    if (c) {
      render(null, c);
      c.remove();
    }
  }
  while (savedDescriptors.length > 0) {
    const entry = savedDescriptors.pop();
    if (!entry) continue;
    if (entry.descriptor) {
      Object.defineProperty(entry.target, entry.key, entry.descriptor);
    } else {
      Reflect.deleteProperty(entry.target, entry.key);
    }
  }
  FakeWebSocket.instances = [];
  document.body.innerHTML = "";
  document.documentElement.removeAttribute("data-theme");
  window.localStorage.removeItem(THEME_STORAGE_KEY);
  vi.useRealTimers();
  vi.restoreAllMocks();
}

function defineTempProp(target: object, key: PropertyKey, descriptor: PropertyDescriptor): void {
  savedDescriptors.push({
    target,
    key,
    descriptor: Object.getOwnPropertyDescriptor(target, key),
  });
  Object.defineProperty(target, key, descriptor);
}

function must<T>(value: T | undefined | null, label: string): T {
  if (value === undefined || value === null) {
    throw new Error(`Expected ${label} to be defined`);
  }
  return value;
}

describe("Context-adaptive tab routing (FR-7.2 / T-FE-03)", () => {
  afterEach(() => {
    cleanupTestEnv();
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

    const container = createContainer();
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

    const container = createContainer();
    render(<App />, container);

    await vi.waitFor(() => {
      expect(FakeWebSocket.instances).toHaveLength(1);
    });

    const firstSocket = must(FakeWebSocket.instances[0], "firstSocket");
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

    const container = createContainer();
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
    must(FakeWebSocket.instances[0], "ws0").onopen?.();
    await vi.waitFor(() => {
      expect(sendBtn.disabled).toBe(false);
    });

    // Transient disconnect (network error, not 401) schedules a reconnect
    must(FakeWebSocket.instances[0], "ws0").onclose?.();
    await vi.waitFor(() => {
      expect(container.textContent).toContain("Connection lost — reconnecting…");
      expect(sendBtn.disabled).toBe(true);
      expect(textarea.disabled).toBe(false);
    });

    await vi.advanceTimersByTimeAsync(700);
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
    defineTempProp(window, "isSecureContext", { value: false, configurable: true });
    defineTempProp(document, "execCommand", {
      value: vi.fn().mockReturnValue(false),
      configurable: true,
    });

    const container = createContainer();
    render(<App />, container);

    await vi.waitFor(() => {
      expect(FakeWebSocket.instances).toHaveLength(1);
    });
    const ws = must(FakeWebSocket.instances[0], "ws");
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
    copyBtn.focus();
    copyBtn.click();

    await vi.waitFor(() => {
      expect(container.querySelector('[role="dialog"]')).not.toBeNull();
    });

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await vi.waitFor(() => {
      expect(container.querySelector('[role="dialog"]')).toBeNull();
      expect(document.activeElement).toBe(copyBtn);
    });
  });

  it("updates Recently Received list and refreshes authoritative quota on files_updated WS event (CR-P2-002)", async () => {
    const initialManifest = mockManifest({
      primary_tab: "files",
      capabilities: {
        send: false,
        drop: true,
        pipe_out: false,
        recv: false,
        scratchpad: true,
        proxy: false,
      },
      limits: {
        max_upload_bytes: 10 * 1024,
        remaining_upload_bytes: 10 * 1024,
        max_scratchpad_item_bytes: 65536,
        on_conflict: "rename",
      },
    });
    const updatedManifest = mockManifest({
      ...initialManifest,
      limits: {
        ...initialManifest.limits,
        remaining_upload_bytes: 8 * 1024,
      },
    });

    let sessionCalls = 0;
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url === "/api/session") {
          sessionCalls += 1;
          const body = sessionCalls === 1 ? initialManifest : updatedManifest;
          return new Response(JSON.stringify(body), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
        return new Response(JSON.stringify({ shared: [], received: [] }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }),
    );
    vi.stubGlobal("WebSocket", FakeWebSocket);

    const container = createContainer();
    render(<App />, container);

    await vi.waitFor(() => {
      expect(FakeWebSocket.instances).toHaveLength(1);
      expect(container.textContent).toContain("10.0 KB quota left");
    });

    const ws = must(FakeWebSocket.instances[0], "ws");
    ws.onopen?.();
    const frame = JSON.stringify({
      type: "files_updated",
      payload: {
        received: {
          id: "d_abc1234567890123",
          name: "photo.jpg",
          rel_path: "photos/2026/photo.jpg",
          size: 2048,
          uploaded_by: "Android Chrome",
          completed_at: "2026-12-18T00:00:00Z",
        },
      },
    });
    ws.onmessage?.({ data: frame });
    // Duplicate delivery must not double-subtract quota or duplicate the list entry
    ws.onmessage?.({ data: frame });

    await vi.waitFor(() => {
      expect(container.textContent).toContain("Recently Received");
      expect(container.textContent).toContain("photos/2026/photo.jpg");
      expect(container.textContent).toContain("Android Chrome");
      expect(container.textContent).toContain("8.0 KB quota left");
    });
    expect(
      container.querySelectorAll('[aria-label="Recently received files"] .file-row'),
    ).toHaveLength(1);
    const dlLink = container.querySelector(
      '[aria-label="Recently received files"] a[download]',
    ) as HTMLAnchorElement | null;
    expect(dlLink).not.toBeNull();
    expect(dlLink?.getAttribute("href")).toBe("/api/files/d_abc1234567890123");
    expect(dlLink?.textContent).toBe("Download");
  });

  it("preserves in-flight tus uploads across tab switches without aborting (CR-P1-001)", async () => {
    const manifest = mockManifest({
      primary_tab: "files",
      capabilities: {
        send: false,
        drop: true,
        pipe_out: false,
        recv: false,
        scratchpad: true,
        proxy: false,
      },
      limits: {
        max_upload_bytes: 1024 * 1024,
        remaining_upload_bytes: 1024 * 1024,
        max_scratchpad_item_bytes: 65536,
        on_conflict: "rename",
      },
    });

    let patchSignal: AbortSignal | null | undefined;
    let resolvePatch!: (resp: Response) => void;
    const patchPromise = new Promise<Response>((resolve) => {
      resolvePatch = resolve;
    });

    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? "GET";
        if (url === "/api/session") {
          return new Response(JSON.stringify(manifest), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
        if (url === "/api/files") {
          return new Response(JSON.stringify({ shared: [], received: [] }), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
        if (url === "/api/uploads" && method === "POST") {
          return new Response(null, {
            status: 201,
            headers: { Location: "/api/uploads/u-tab", "Upload-Offset": "0" },
          });
        }
        if (url === "/api/uploads/u-tab" && method === "PATCH") {
          patchSignal = init?.signal;
          return patchPromise;
        }
        return new Response(null, { status: 404 });
      }),
    );
    vi.stubGlobal("WebSocket", FakeWebSocket);

    const container = createContainer();
    render(<App />, container);

    await vi.waitFor(() => {
      expect(container.querySelector('[data-testid="file-upload-input"]')).not.toBeNull();
    });

    const input = container.querySelector('[data-testid="file-upload-input"]') as HTMLInputElement;
    const file = new File([new Uint8Array(128)], "keep-alive.bin", { lastModified: 100 });
    Object.defineProperty(input, "files", { value: [file], configurable: true });
    input.dispatchEvent(new Event("change", { bubbles: true }));

    await vi.waitFor(() => {
      expect(patchSignal).toBeDefined();
      expect(container.textContent).toContain("keep-alive.bin");
    });

    // Switch to Scratchpad tab and back while PATCH is still pending
    const scratchTab = Array.from(container.querySelectorAll('[role="tab"]')).find(
      (b) => b.textContent === "Scratchpad",
    ) as HTMLButtonElement;
    scratchTab.click();

    await vi.waitFor(() => {
      expect(container.textContent).toContain("Ephemeral Scratchpad");
    });
    expect(patchSignal?.aborted).toBe(false);

    const filesTab = Array.from(container.querySelectorAll('[role="tab"]')).find(
      (b) => b.textContent === "Files",
    ) as HTMLButtonElement;
    filesTab.click();

    await vi.waitFor(() => {
      expect(container.textContent).toContain("keep-alive.bin");
    });

    resolvePatch(new Response(null, { status: 204, headers: { "Upload-Offset": "128" } }));
    await vi.waitFor(() => {
      expect(container.textContent).toContain("Completed");
    });
  });

  it("renders RecvView without tab bar in recv mode and handles delivery and 409 RECV_ALREADY_CLAIMED", async () => {
    const manifest = mockManifest({
      primary_tab: "recv",
      capabilities: {
        send: false,
        drop: false,
        pipe_out: false,
        recv: true,
        scratchpad: false,
        proxy: false,
      },
    });

    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(JSON.stringify(manifest), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
      ),
    );
    vi.stubGlobal("WebSocket", FakeWebSocket);

    class FakeXHR {
      static nextStatus = 200;
      static nextResponse = JSON.stringify({ bytes_written: 11 });
      static lastHeaders: Record<string, string> = {};
      status = 0;
      responseText = "";
      withCredentials = false;
      upload: { onprogress: ((ev: ProgressEvent) => void) | null } = { onprogress: null };
      onload: (() => void) | null = null;
      onerror: (() => void) | null = null;
      onabort: (() => void) | null = null;

      open() {
        FakeXHR.lastHeaders = {};
      }
      setRequestHeader(k: string, v: string) {
        FakeXHR.lastHeaders[k] = v;
      }
      abort() {
        this.onabort?.();
      }
      send() {
        this.status = FakeXHR.nextStatus;
        this.responseText = FakeXHR.nextResponse;
        this.onload?.();
      }
    }
    vi.stubGlobal("XMLHttpRequest", FakeXHR);

    const container = createContainer();
    render(<App />, container);

    await vi.waitFor(() => {
      expect(container.textContent).toContain("Send to Host Terminal");
    });
    // No workspace tab bar in recv mode
    expect(container.querySelector('[aria-label="Workspace sections"]')).toBeNull();

    // Switch to Text tab and send
    const textTab = Array.from(container.querySelectorAll('[role="tab"]')).find(
      (b) => b.textContent === "Text",
    ) as HTMLButtonElement;
    textTab.click();

    await vi.waitFor(() => {
      expect(container.querySelector("textarea")).not.toBeNull();
    });
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;
    textarea.value = "hello world";
    textarea.dispatchEvent(new Event("input", { bubbles: true }));

    const sendBtn = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent === "Send",
    ) as HTMLButtonElement;
    await vi.waitFor(() => {
      expect(sendBtn.disabled).toBe(false);
    });
    sendBtn.click();

    await vi.waitFor(() => {
      expect(container.textContent).toContain("Delivered!");
      expect(container.textContent).toContain("11 bytes");
    });

    // Render again and simulate 409 RECV_ALREADY_CLAIMED
    render(null, container);
    document.body.innerHTML = "";
    FakeXHR.nextStatus = 409;
    FakeXHR.nextResponse = JSON.stringify({
      error: { code: "RECV_ALREADY_CLAIMED", message: "claimed" },
    });

    const container2 = createContainer();
    render(<App />, container2);

    await vi.waitFor(() => {
      expect(container2.textContent).toContain("Send to Host Terminal");
    });
    const textTab2 = Array.from(container2.querySelectorAll('[role="tab"]')).find(
      (b) => b.textContent === "Text",
    ) as HTMLButtonElement;
    textTab2.click();
    await vi.waitFor(() => {
      expect(container2.querySelector("textarea")).not.toBeNull();
    });
    const ta2 = container2.querySelector("textarea") as HTMLTextAreaElement;
    ta2.value = "second";
    ta2.dispatchEvent(new Event("input", { bubbles: true }));
    const sendBtn2 = Array.from(container2.querySelectorAll("button")).find(
      (b) => b.textContent === "Send",
    ) as HTMLButtonElement;
    await vi.waitFor(() => {
      expect(sendBtn2.disabled).toBe(false);
    });
    sendBtn2.click();

    await vi.waitFor(() => {
      expect(container2.textContent).toContain("Another device already sent data to this session.");
    });
  });

  it("activates PipeView in pipe_out mode, renders ANSI safely, shows lag/EOF, filters, and exports .log (FR-4.1/4.2/4.3)", async () => {
    const manifest = mockManifest({
      primary_tab: "pipe",
      capabilities: {
        send: false,
        drop: false,
        pipe_out: true,
        recv: false,
        scratchpad: true,
        proxy: false,
      },
      limits: {
        max_upload_bytes: 0,
        remaining_upload_bytes: 0,
        max_scratchpad_item_bytes: 65536,
        pipe_buffer_lines: 5000,
        on_conflict: "rename",
      },
    });

    vi.stubGlobal(
      "fetch",
      vi.fn(
        async () =>
          new Response(JSON.stringify(manifest), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
      ),
    );
    vi.stubGlobal("WebSocket", FakeWebSocket);

    const createObjectUrlMock = vi.fn(() => "blob:lanpipe-log");
    const revokeObjectUrlMock = vi.fn();
    defineTempProp(URL, "createObjectURL", {
      value: createObjectUrlMock,
      configurable: true,
      writable: true,
    });
    defineTempProp(URL, "revokeObjectURL", {
      value: revokeObjectUrlMock,
      configurable: true,
      writable: true,
    });

    const container = createContainer();
    render(<App />, container);

    await vi.waitFor(() => {
      expect(FakeWebSocket.instances).toHaveLength(1);
    });
    const ws = must(FakeWebSocket.instances[0], "ws");
    ws.onopen?.();
    ws.onmessage?.({
      data: JSON.stringify({
        type: "pipe_backlog",
        payload: {
          frames: [
            {
              seq: 1,
              ts_ms: 1765941200000,
              text: "\x1b[32mOK\x1b[0m <script>alert(1)</script>",
            },
            {
              seq: 2,
              ts_ms: 1765941200010,
              text: "\x1b[31mFAIL\x1b[0m build step 2",
            },
          ],
          last_seq: 2,
          eof: false,
        },
      }),
    });
    ws.onmessage?.({
      data: JSON.stringify({
        type: "pipe_lagged",
        payload: { skipped_frames: 1420 },
      }),
    });
    ws.onmessage?.({
      data: JSON.stringify({
        type: "pipe_chunk",
        payload: {
          frames: [{ seq: 3, ts_ms: 1765941200050, text: "WARN timeout 42ms" }],
        },
      }),
    });
    ws.onmessage?.({
      data: JSON.stringify({
        type: "pipe_eof",
        payload: { total_frames: 1423 },
      }),
    });

    await vi.waitFor(() => {
      expect(container.textContent).toContain("<script>alert(1)</script>");
      expect(container.textContent).toContain(
        `Skipped ${(1420).toLocaleString()} lines due to slow connection`,
      );
      expect(container.textContent).toContain("WARN timeout 42ms");
      expect(container.textContent).toContain(
        "Stream ended (EOF) — logs remain searchable until session closes",
      );
    });

    // Strict XSS check: no <script> DOM elements were injected.
    const logEl = container.querySelector('[role="log"]') as HTMLElement;
    expect(logEl.querySelector("script")).toBeNull();
    // Green ANSI span rendered via CSS variable.
    const coloredSpan = Array.from(logEl.querySelectorAll("span")).find(
      (s) => s.textContent === "OK",
    );
    expect(coloredSpan?.getAttribute("style")).toContain("--ansi-green");

    const matchCountEl = container.querySelector(".pipe-match-count") as HTMLElement;
    expect(matchCountEl.getAttribute("aria-live")).toBe("off");

    // Search + Regex filter
    const searchInput = container.querySelector('[aria-label="Search logs"]') as HTMLInputElement;
    const regexBtn = container.querySelector(
      '[aria-label="Toggle regular expression search"]',
    ) as HTMLButtonElement;
    regexBtn.click();
    searchInput.value = "^WARN\\s+timeout\\s+\\d+ms$";
    searchInput.dispatchEvent(new Event("input", { bubbles: true }));

    await vi.waitFor(() => {
      expect(matchCountEl.getAttribute("aria-live")).toBe("polite");
      expect(container.textContent).toContain("1 match");
      expect(logEl.textContent).toContain("WARN timeout 42ms");
      expect(logEl.textContent).not.toContain("FAIL build step 2");
    });

    // Clear search and test Auto-scroll toggle -> scroll handling (CR-P1-002)
    searchInput.value = "";
    searchInput.dispatchEvent(new Event("input", { bubbles: true }));
    await vi.waitFor(() => {
      expect(matchCountEl.getAttribute("aria-live")).toBe("off");
    });

    Object.defineProperty(logEl, "clientHeight", { value: 200, configurable: true });
    Object.defineProperty(logEl, "scrollHeight", { value: 1000, configurable: true });
    const autoScrollBtn = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent === "Auto-scroll",
    ) as HTMLButtonElement;
    // Immediately toggle Auto-scroll off before setTimeout(0) reset fires; scroll events must still work.
    autoScrollBtn.click();
    await vi.waitFor(() => {
      expect(autoScrollBtn.getAttribute("aria-pressed")).toBe("false");
      expect(container.textContent).toContain("Jump to live ↓");
    });
    // Wait for any prior programmatic scroll rAF guard to reset, then scroll up and back down to bottom.
    await new Promise((resolve) => window.requestAnimationFrame(() => resolve(undefined)));
    await new Promise((resolve) => window.requestAnimationFrame(() => resolve(undefined)));
    logEl.scrollTop = 200;
    logEl.dispatchEvent(new Event("scroll"));
    logEl.scrollTop = 800; // Scrolled downward to bottom (1000 - 800 - 200 <= 8)
    logEl.dispatchEvent(new Event("scroll"));
    await vi.waitFor(() => {
      expect(autoScrollBtn.getAttribute("aria-pressed")).toBe("true");
    });
    // Allow PipeView's rAF guard reset for the programmatic auto-scroll to finish.
    await new Promise((resolve) => window.requestAnimationFrame(() => resolve(undefined)));
    await new Promise((resolve) => window.requestAnimationFrame(() => resolve(undefined)));
    logEl.scrollTop = 100; // Manual scroll up pauses auto-scroll
    logEl.dispatchEvent(new Event("scroll"));
    await vi.waitFor(() => {
      expect(autoScrollBtn.getAttribute("aria-pressed")).toBe("false");
      expect(container.textContent).toContain("Jump to live ↓");
    });

    // Switching tabs preserves logs when returning to Logs tab
    const scratchTab = Array.from(container.querySelectorAll('[role="tab"]')).find(
      (b) => b.textContent === "Scratchpad",
    ) as HTMLButtonElement;
    scratchTab.click();
    await vi.waitFor(() => {
      expect(container.textContent).toContain("Ephemeral Scratchpad");
    });
    const logsTab = Array.from(container.querySelectorAll('[role="tab"]')).find(
      (b) => b.textContent === "Logs",
    ) as HTMLButtonElement;
    logsTab.click();
    await vi.waitFor(() => {
      expect(container.textContent).toContain("Stream ended (EOF)");
    });

    // Export plain .log triggers Blob creation without navigating jsdom, and revokes URL on unmount
    const anchorClickSpy = vi
      .spyOn(HTMLAnchorElement.prototype, "click")
      .mockImplementation(() => {});
    const downloadBtn = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent === "Download .log",
    ) as HTMLButtonElement;
    downloadBtn.click();
    expect(createObjectUrlMock).toHaveBeenCalledTimes(1);
    expect(anchorClickSpy).toHaveBeenCalledTimes(1);

    // Switching away unmounts PipeView and revokes any pending Blob URL immediately
    scratchTab.click();
    await vi.waitFor(
      () => {
        expect(container.textContent).toContain("Ephemeral Scratchpad");
        expect(revokeObjectUrlMock).toHaveBeenCalledWith("blob:lanpipe-log");
      },
      { timeout: 3000 },
    );
  });
});

describe("Localhost Previews View (M4 / FR-6 / T-FE-05)", () => {
  afterEach(() => {
    cleanupTestEnv();
  });

  it("formats proxy URLs across IPv4, hostnames, and IPv6 addresses", () => {
    expect(buildProxyUrl(49155, { protocol: "http:", hostname: "192.168.1.42" })).toBe(
      "http://192.168.1.42:49155/",
    );
    expect(buildProxyUrl(49156, { protocol: "https:", hostname: "lanpipe-a4f2.local" })).toBe(
      "https://lanpipe-a4f2.local:49156/",
    );
    expect(buildProxyUrl(49157, { protocol: "http:", hostname: "::1" })).toBe(
      "http://[::1]:49157/",
    );
    expect(buildProxyUrl(49158, { protocol: "https:", hostname: "[fd00::1]" })).toBe(
      "https://[fd00::1]:49158/",
    );
  });

  it("renders proxy cards, updates badges live via proxy_health WS events, and supports Open/Copy/fallback", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    defineTempProp(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });
    defineTempProp(window, "isSecureContext", {
      value: true,
      configurable: true,
    });

    const manifest = mockManifest({
      primary_tab: "proxy",
      capabilities: {
        send: false,
        drop: false,
        pipe_out: false,
        recv: false,
        scratchpad: true,
        proxy: true,
      },
      proxies: [
        { name: "vite", upstream_port: 5173, lan_port: 49201, online: true },
        { name: "api", upstream_port: 8080, lan_port: 49202, online: false },
      ],
    });

    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue({
        ok: true,
        json: async () => manifest,
      }),
    );
    vi.stubGlobal("WebSocket", FakeWebSocket);

    const container = createContainer();
    render(<App />, container);

    await vi.waitFor(() => {
      expect(container.textContent).toContain("Localhost Previews");
      expect(container.textContent).toContain("vite");
      expect(container.textContent).toContain("localhost:5173");
      expect(container.textContent).toContain("api");
      expect(container.textContent).toContain("localhost:8080");
    });

    const activeTab = container.querySelector('[role="tab"][aria-selected="true"]');
    expect(activeTab?.textContent).toBe("Previews");

    const ws = must(FakeWebSocket.instances[0], "ws");
    ws.onopen?.();

    const cards = Array.from(container.querySelectorAll(".proxy-card"));
    expect(cards.length).toBe(2);
    const card0 = must(cards[0], "card0");
    const card1 = must(cards[1], "card1");
    expect(card0.querySelector(".proxy-badge")?.textContent).toBe("vite: Online");
    expect(card1.querySelector(".proxy-badge")?.textContent).toBe("api: Offline");

    const previewLink = card0.querySelector("a.btn-primary") as HTMLAnchorElement;
    expect(previewLink).not.toBeNull();
    expect(previewLink.getAttribute("href")).toBe(buildProxyUrl(49201, window.location));
    expect(previewLink.getAttribute("target")).toBe("_blank");
    expect(previewLink.getAttribute("rel")).toBe("noopener noreferrer");

    // Live proxy_health WS messages toggle badges without touching sibling cards
    ws.onmessage?.({
      data: JSON.stringify({
        type: "proxy_health",
        payload: { name: "vite", lan_port: 49201, online: false },
      }),
    });
    ws.onmessage?.({
      data: JSON.stringify({
        type: "proxy_health",
        payload: { name: "api", lan_port: 49202, online: true },
      }),
    });

    await vi.waitFor(() => {
      expect(card0.querySelector(".proxy-badge")?.textContent).toBe("vite: Offline");
      expect(card1.querySelector(".proxy-badge")?.textContent).toBe("api: Online");
    });

    // Copy URL copies preview link and shows temporary Copied feedback
    const copyBtn = Array.from(card0.querySelectorAll("button")).find(
      (b) => b.textContent === "Copy URL",
    ) as HTMLButtonElement;
    copyBtn.click();
    await vi.waitFor(() => {
      expect(writeText).toHaveBeenCalledWith(buildProxyUrl(49201, window.location));
      expect(copyBtn.textContent).toBe("Copied ✓");
    });

    // When clipboard fails (e.g. plain HTTP non-secure context), opens manual Tap Copy dialog dismissible via Escape
    defineTempProp(window, "isSecureContext", {
      value: false,
      configurable: true,
    });
    const execMock = vi.fn(() => false);
    defineTempProp(document, "execCommand", {
      value: execMock,
      configurable: true,
    });

    const apiCopyBtn = Array.from(card1.querySelectorAll("button")).find(
      (b) => b.textContent === "Copy URL",
    ) as HTMLButtonElement;
    apiCopyBtn.click();
    await vi.waitFor(() => {
      const dialog = container.querySelector('[role="dialog"]');
      expect(dialog).not.toBeNull();
      const ta = dialog?.querySelector("textarea") as HTMLTextAreaElement;
      expect(ta.value).toBe(buildProxyUrl(49202, window.location));
      expect(document.activeElement).toBe(ta);
    });

    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await vi.waitFor(() => {
      expect(container.querySelector('[role="dialog"]')).toBeNull();
    });

    // Session closing disables Open Preview buttons
    ws.onmessage?.({
      data: JSON.stringify({
        type: "session_closing",
        payload: { reason: "ttl_expired", grace_ms: 2000 },
      }),
    });

    await vi.waitFor(() => {
      const disabledBtns = Array.from(
        container.querySelectorAll(".proxy-actions button.btn-primary"),
      ) as HTMLButtonElement[];
      expect(disabledBtns.length).toBe(2);
      expect(disabledBtns.every((b) => b.disabled)).toBe(true);
    });
  });

  it("supports skip link, WAI-ARIA tabs keyboard navigation, and upload progressbar ARIA (CR-P2-005)", async () => {
    const manifest = mockManifest({
      primary_tab: "files",
      capabilities: {
        send: true,
        drop: true,
        pipe_out: false,
        recv: false,
        scratchpad: true,
        proxy: true,
      },
      limits: {
        max_upload_bytes: 1024 * 1024,
        remaining_upload_bytes: 1024 * 1024,
        max_scratchpad_item_bytes: 65536,
        on_conflict: "rename",
      },
      proxies: [{ name: "web", upstream_port: 3000, lan_port: 49300, online: true }],
    });

    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? "GET";
        if (url === "/api/session") {
          return new Response(JSON.stringify(manifest), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
        if (url === "/api/files") {
          return new Response(JSON.stringify({ shared: [], received: [] }), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          });
        }
        if (url === "/api/uploads" && method === "POST") {
          return new Response(null, {
            status: 201,
            headers: { Location: "/api/uploads/u-aria", "Upload-Offset": "0" },
          });
        }
        if (url === "/api/uploads/u-aria" && method === "PATCH") {
          return new Response(null, { status: 204, headers: { "Upload-Offset": "64" } });
        }
        return new Response(null, { status: 404 });
      }),
    );
    vi.stubGlobal("WebSocket", FakeWebSocket);

    const container = createContainer();
    render(<App />, container);

    await vi.waitFor(() => {
      expect(container.querySelectorAll('[role="tab"]')).toHaveLength(3);
    });

    const skipLink = container.querySelector('a.skip-link[href="#main-content"]');
    expect(skipLink).not.toBeNull();
    const headings = container.querySelectorAll("h1");
    expect(headings).toHaveLength(1);
    expect(must(headings[0], "h1").textContent).toBe("lanpipe Workspace");

    const tabs = Array.from(container.querySelectorAll('[role="tab"]')) as HTMLButtonElement[];
    const tab0 = must(tabs[0], "tab0");
    const tab1 = must(tabs[1], "tab1");
    const tab2 = must(tabs[2], "tab2");
    expect(tab0.id).toBe("tab-files");
    expect(tab0.getAttribute("aria-controls")).toBe("panel-files");
    expect(tab0.getAttribute("tabindex")).toBe("0");
    expect(tab1.getAttribute("tabindex")).toBe("-1");
    expect(container.querySelector('[role="tabpanel"]')?.getAttribute("aria-labelledby")).toBe(
      "tab-files",
    );

    // ArrowRight moves to Scratchpad and moves focus
    tab0.focus();
    tab0.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
    await vi.waitFor(() => {
      expect(tab1.getAttribute("aria-selected")).toBe("true");
      expect(document.activeElement).toBe(tab1);
      expect(container.querySelector('[role="tabpanel"]')?.id).toBe("panel-scratchpad");
    });

    // End jumps to Previews, Home jumps back to Files, ArrowLeft wraps to Previews
    tab1.dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true }));
    await vi.waitFor(() => {
      expect(tab2.getAttribute("aria-selected")).toBe("true");
      expect(document.activeElement).toBe(tab2);
    });
    tab2.dispatchEvent(new KeyboardEvent("keydown", { key: "Home", bubbles: true }));
    await vi.waitFor(() => {
      expect(tab0.getAttribute("aria-selected")).toBe("true");
      expect(document.activeElement).toBe(tab0);
    });

    // Enqueue upload and assert progressbar ARIA attributes
    const input = container.querySelector('[data-testid="file-upload-input"]') as HTMLInputElement;
    const file = new File([new Uint8Array(64)], "aria-check.bin", { lastModified: 1 });
    Object.defineProperty(input, "files", { value: [file], configurable: true });
    input.dispatchEvent(new Event("change", { bubbles: true }));

    await vi.waitFor(() => {
      const bar = container.querySelector('[role="progressbar"]');
      expect(bar).not.toBeNull();
      expect(bar?.getAttribute("aria-valuemin")).toBe("0");
      expect(bar?.getAttribute("aria-valuemax")).toBe("100");
      expect(bar?.getAttribute("aria-valuenow")).toBe("100");
    });
  });

  it("persists manual theme toggle in localStorage and restores it on reload (CR-P3-005)", async () => {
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
      vi.fn(
        async () =>
          new Response(JSON.stringify(manifest), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          }),
      ),
    );
    vi.stubGlobal("WebSocket", FakeWebSocket);

    const container = createContainer();
    render(<App />, container);

    await vi.waitFor(() => {
      expect(container.querySelector('button[aria-label="Switch to dark theme"]')).not.toBeNull();
    });
    const toggleBtn = container.querySelector(
      'button[aria-label="Switch to dark theme"]',
    ) as HTMLButtonElement;
    toggleBtn.click();

    await vi.waitFor(() => {
      expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
      expect(window.localStorage.getItem(THEME_STORAGE_KEY)).toBe("dark");
      expect(container.querySelector('button[aria-label="Switch to light theme"]')).not.toBeNull();
    });

    // Re-mount App to confirm stored theme is restored cleanly
    render(null, container);
    document.documentElement.removeAttribute("data-theme");
    render(<App />, container);

    await vi.waitFor(() => {
      expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
    });
  });

  it("disables download buttons in FilesView when session is closed and marks upload errors as alerts", () => {
    const container = createContainer();
    render(
      <FilesView
        shared={[
          {
            id: "f_abc",
            name: "report.pdf",
            kind: "file",
            size: 1024,
            mime: "application/pdf",
            modified_at: null,
          },
        ]}
        received={[
          {
            id: "d_xyz",
            name: "photo.jpg",
            rel_path: "photo.jpg",
            size: 2048,
            uploaded_by: "Android Chrome",
            completed_at: new Date().toISOString(),
          },
        ]}
        canSend={true}
        canDrop={true}
        readOnly={false}
        sessionClosed={true}
        remainingUploadBytes={1024}
        onConflict="rename"
        loading={false}
        error={null}
        uploads={[]}
        onEnqueue={() => {}}
        onPause={() => {}}
        onResume={() => {}}
        onCancel={() => {}}
        onClearFinished={() => {}}
      />,
      container,
    );

    const downloadLinks = container.querySelectorAll("a[download]");
    expect(downloadLinks.length).toBe(0);
    const disabledButtons = container.querySelectorAll("button[disabled]");
    expect(disabledButtons.length).toBeGreaterThanOrEqual(2);

    render(
      <UploadQueueSection
        uploads={[
          {
            id: "u_1",
            filename: "broken.bin",
            relativePath: "broken.bin",
            totalBytes: 100,
            uploadedBytes: 0,
            bytesPerSec: 0,
            chunkSize: 1024,
            state: "failed",
            error: "Quota exceeded",
            uploadUrl: null,
          },
        ]}
        sessionClosed={false}
        onPause={() => {}}
        onResume={() => {}}
        onCancel={() => {}}
        onClearFinished={() => {}}
      />,
      container,
    );
    const errEl = container.querySelector(".upload-error");
    expect(errEl?.getAttribute("role")).toBe("alert");
    expect(errEl?.textContent).toBe("Quota exceeded");
  });

  it("allows cancelling an in-flight RecvView upload", async () => {
    const abortSpy = vi.fn();
    class HangingXhr {
      upload: { onprogress: ((ev: ProgressEvent) => void) | null } = { onprogress: null };
      onload: (() => void) | null = null;
      onerror: (() => void) | null = null;
      onabort: (() => void) | null = null;
      withCredentials = false;
      status = 0;
      responseText = "";
      open() {}
      setRequestHeader() {}
      send() {}
      abort() {
        abortSpy();
        this.onabort?.();
      }
    }
    vi.stubGlobal("XMLHttpRequest", HangingXhr);

    const container = createContainer();
    render(<RecvView sessionClosed={false} />, container);

    const tabs = container.querySelectorAll('[role="tab"]');
    (tabs[1] as HTMLButtonElement).click();
    await vi.waitFor(() => {
      expect(container.querySelector("textarea")).not.toBeNull();
    });
    const textarea = container.querySelector("textarea") as HTMLTextAreaElement;
    textarea.value = "hello host";
    textarea.dispatchEvent(new Event("input", { bubbles: true }));

    await vi.waitFor(() => {
      const sendBtn = Array.from(container.querySelectorAll("button")).find(
        (b) => b.textContent === "Send",
      );
      expect(sendBtn?.disabled).toBe(false);
    });
    const sendBtn = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent === "Send",
    ) as HTMLButtonElement;
    sendBtn.click();

    await vi.waitFor(() => {
      const cancelBtn = Array.from(container.querySelectorAll("button")).find(
        (b) => b.textContent === "Cancel",
      );
      expect(cancelBtn).toBeDefined();
    });
    const cancelBtn = Array.from(container.querySelectorAll("button")).find(
      (b) => b.textContent === "Cancel",
    ) as HTMLButtonElement;
    cancelBtn.click();

    expect(abortSpy).toHaveBeenCalledTimes(1);
    await vi.waitFor(() => {
      const sendAfter = Array.from(container.querySelectorAll("button")).find(
        (b) => b.textContent === "Send",
      );
      expect(sendAfter).toBeDefined();
    });
  });
});
