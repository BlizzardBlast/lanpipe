import { afterEach, describe, expect, it, vi } from "vitest";
import {
  collectSynchronouslyFromDrop,
  readAllDirectoryEntries,
  supportsDirectoryPicker,
  type WebkitFileEntry,
  walkEntry,
} from "./dropEntries";

describe("dropEntries", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("detects directory picker support across desktop, iPhone, and iPadOS", () => {
    const origUa = Object.getOwnPropertyDescriptor(navigator, "userAgent");
    const origTp = Object.getOwnPropertyDescriptor(navigator, "maxTouchPoints");
    const origCreate = document.createElement.bind(document);
    vi.spyOn(document, "createElement").mockImplementation((tag: string) => {
      const el = origCreate(tag);
      if (tag === "input") {
        Object.defineProperty(el, "webkitdirectory", { value: false, configurable: true });
      }
      return el;
    });

    try {
      Object.defineProperty(navigator, "userAgent", {
        value: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)",
        configurable: true,
      });
      Object.defineProperty(navigator, "maxTouchPoints", { value: 0, configurable: true });
      expect(supportsDirectoryPicker()).toBe(true);

      Object.defineProperty(navigator, "userAgent", {
        value: "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)",
        configurable: true,
      });
      expect(supportsDirectoryPicker()).toBe(false);

      Object.defineProperty(navigator, "userAgent", {
        value: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
        configurable: true,
      });
      Object.defineProperty(navigator, "maxTouchPoints", { value: 5, configurable: true });
      expect(supportsDirectoryPicker()).toBe(false);
    } finally {
      if (origUa) Object.defineProperty(navigator, "userAgent", origUa);
      else delete (navigator as unknown as Record<string, unknown>).userAgent;
      if (origTp) Object.defineProperty(navigator, "maxTouchPoints", origTp);
      else delete (navigator as unknown as Record<string, unknown>).maxTouchPoints;
    }
  });

  it("collects entries and fallback files synchronously from DataTransfer", () => {
    const file = new File(["x"], "x.txt");
    const entry: WebkitFileEntry = { isFile: true, isDirectory: false, name: "x.txt" };
    const dt = {
      items: [{ webkitGetAsEntry: () => entry }],
      files: [file],
    } as unknown as DataTransfer;

    const result = collectSynchronouslyFromDrop(dt);
    expect(result.entries).toEqual([entry]);
    expect(result.fallbackFiles).toEqual([file]);
  });

  it("isolates unreadable child entries without aborting dropped folder and honors shouldContinue", async () => {
    const goodFile = new File(["ok"], "ok.txt");
    const root: WebkitFileEntry = {
      isFile: false,
      isDirectory: true,
      name: "batch",
      createReader: () => {
        let done = false;
        return {
          readEntries: (cb) => {
            if (done) {
              cb([]);
              return;
            }
            done = true;
            cb([
              {
                isFile: true,
                isDirectory: false,
                name: "bad.txt",
                file: (_ok, err) => err?.(new Error("permission denied")),
              },
              {
                isFile: true,
                isDirectory: false,
                name: "ok.txt",
                file: (ok) => ok(goodFile),
              },
            ]);
          },
        };
      },
    };

    const items = await walkEntry(root, "");
    expect(items.map((i) => i.relativePath)).toEqual(["batch/ok.txt"]);

    const cancelled = await walkEntry(root, "", () => false);
    expect(cancelled).toEqual([]);
  });

  it("reads paginated directory batches until empty array", async () => {
    const batches: WebkitFileEntry[][] = [
      [{ isFile: true, isDirectory: false, name: "a.txt" }],
      [{ isFile: true, isDirectory: false, name: "b.txt" }],
      [],
    ];
    let idx = 0;
    const reader = {
      readEntries: (cb: (entries: WebkitFileEntry[]) => void) => {
        cb(batches[idx++] ?? []);
      },
    };
    const entries = await readAllDirectoryEntries(reader);
    expect(entries.map((e) => e.name)).toEqual(["a.txt", "b.txt"]);
  });

  it("recursively walks nested folders preserving relative paths", async () => {
    const fileA = new File(["hello"], "a.txt");
    const root: WebkitFileEntry = {
      isFile: false,
      isDirectory: true,
      name: "docs",
      createReader: () => {
        let done = false;
        return {
          readEntries: (cb) => {
            if (done) {
              cb([]);
              return;
            }
            done = true;
            cb([
              {
                isFile: true,
                isDirectory: false,
                name: "a.txt",
                file: (ok) => ok(fileA),
              },
            ]);
          },
        };
      },
    };

    const items = await walkEntry(root, "");
    expect(items).toHaveLength(1);
    expect(items[0]?.relativePath).toBe("docs/a.txt");
    expect(items[0]?.file).toBe(fileA);
  });
});
