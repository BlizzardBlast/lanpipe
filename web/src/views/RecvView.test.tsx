import { render } from "preact";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RecvView } from "./RecvView";

let container: HTMLDivElement | null = null;

class MockXhr {
  static last: MockXhr | null = null;
  status = 0;
  responseText = "";
  withCredentials = false;
  headers: Record<string, string> = {};
  upload = {
    onprogress: null as ((ev: ProgressEvent) => void) | null,
  };
  onload: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onabort: (() => void) | null = null;
  sentBody: unknown = null;

  constructor() {
    MockXhr.last = this;
  }

  open() {}
  setRequestHeader(name: string, value: string) {
    this.headers[name] = value;
  }
  send(body: unknown) {
    this.sentBody = body;
  }
  abort() {
    this.onabort?.();
  }
}

describe("RecvView", () => {
  beforeEach(() => {
    MockXhr.last = null;
    vi.stubGlobal("XMLHttpRequest", MockXhr);
    container = document.createElement("div");
    document.body.appendChild(container);
  });

  afterEach(() => {
    if (container) {
      render(null, container);
      container = null;
    }
    vi.unstubAllGlobals();
    document.body.innerHTML = "";
  });

  it("percent-encodes X-Filename, reports progress/errors, and rejects dropped folders", async () => {
    render(<RecvView sessionClosed={false} />, container as HTMLDivElement);
    const input = container?.querySelector('input[type="file"]') as HTMLInputElement;
    const file = new File([new Uint8Array(10)], "café report.txt");
    Object.defineProperty(input, "files", { value: [file], configurable: true });
    input.dispatchEvent(new Event("change", { bubbles: true }));

    await vi.waitFor(() => {
      expect(container?.textContent).toContain("café report.txt");
    });

    const sendBtn = Array.from(container?.querySelectorAll("button") ?? []).find(
      (b) => b.textContent === "Send",
    ) as HTMLButtonElement;
    sendBtn.click();

    const xhr = MockXhr.last;
    if (!xhr) throw new Error("expected XHR");
    expect(xhr.headers["X-Filename"]).toBe(encodeURIComponent("café report.txt"));

    xhr.upload.onprogress?.({
      loaded: 5,
      total: 10,
      lengthComputable: true,
    } as ProgressEvent);
    await vi.waitFor(() => {
      expect(container?.textContent).toContain("Sending 50%");
    });

    xhr.onerror?.();
    await vi.waitFor(() => {
      expect(container?.querySelector('[role="alert"]')?.textContent).toContain("Network error");
    });

    // Folder drop rejection
    const dropzone = container?.querySelector(".dropzone") as HTMLDivElement;
    const dropEvent = new Event("drop", { bubbles: true, cancelable: true }) as Event & {
      dataTransfer: unknown;
    };
    dropEvent.dataTransfer = {
      items: [{ webkitGetAsEntry: () => ({ isDirectory: true }) }],
      files: [],
    };
    dropzone.dispatchEvent(dropEvent);
    await vi.waitFor(() => {
      expect(container?.querySelector('[role="alert"]')?.textContent).toContain(
        "Folders cannot be streamed",
      );
    });
  });

  it("switches between File and Text tabs with arrow keys", async () => {
    render(<RecvView sessionClosed={false} />, container as HTMLDivElement);
    const fileTab = container?.querySelector("#recv-tab-file") as HTMLButtonElement;
    fileTab.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
    await vi.waitFor(() => {
      expect(container?.querySelector("#recv-tab-text")?.getAttribute("aria-selected")).toBe(
        "true",
      );
    });
    expect(container?.querySelector("textarea")).not.toBeNull();
  });
});
