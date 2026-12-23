import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  buildStorageKey,
  buildUploadMetadata,
  DEFAULT_CHUNK_SIZE,
  encodeBase64Utf8,
  MAX_CHUNK_SIZE,
  MIN_CHUNK_SIZE,
  TusUploadQueue,
  type TusUploadSnapshot,
} from "./tus";

describe("tus resumable upload client", () => {
  beforeEach(() => {
    sessionStorage.clear();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
    sessionStorage.clear();
  });

  it("encodes UTF-8 metadata cleanly without ASCII btoa errors", () => {
    const meta = buildUploadMetadata("résumé 🚀.pdf", "docs/café/résumé 🚀.pdf");
    const [fnPart, relPart] = meta.split(",");
    expect(fnPart).toBe(`filename ${encodeBase64Utf8("résumé 🚀.pdf")}`);
    expect(relPart).toBe(`relativePath ${encodeBase64Utf8("docs/café/résumé 🚀.pdf")}`);
  });

  it("uploads multi-chunk file and clears sessionStorage on completion", async () => {
    const size = DEFAULT_CHUNK_SIZE + 512 * 1024;
    const file = new File([new Uint8Array(size)], "big.bin", { lastModified: 100 });
    const key = buildStorageKey("sess-1", "big.bin", size, 100);

    const calls: Array<{ method: string; url: string; offset?: string }> = [];
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      const headers = new Headers(init?.headers);
      calls.push({ method, url, offset: headers.get("Upload-Offset") ?? undefined });

      if (method === "POST" && url === "/api/uploads") {
        return new Response(null, {
          status: 201,
          headers: {
            Location: "/api/uploads/u1",
            "Upload-Offset": "0",
          },
        });
      }
      if (method === "PATCH" && url === "/api/uploads/u1") {
        const start = Number(headers.get("Upload-Offset"));
        const bodyLen = (init?.body as Blob | undefined)?.size ?? 0;
        return new Response(null, {
          status: 204,
          headers: {
            "Upload-Offset": String(start + bodyLen),
          },
        });
      }
      return new Response(null, { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-1", (s) => {
      latest = s;
    });
    queue.enqueue([{ file, relativePath: "big.bin" }]);

    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("completed");
    });

    expect(calls.map((c) => `${c.method}:${c.offset ?? ""}`)).toEqual([
      "POST:",
      "PATCH:0",
      `PATCH:${DEFAULT_CHUNK_SIZE}`,
    ]);
    expect(latest[0]?.uploadedBytes).toBe(size);
    expect(latest[0]?.chunkSize).toBe(MAX_CHUNK_SIZE);
    expect(sessionStorage.getItem(key)).toBeNull();
    queue.dispose();
  });

  it("finalizes zero-byte uploads immediately on 201 X-Lanpipe-Finalized", async () => {
    const file = new File([], "empty.txt", { lastModified: 200 });
    const fetchMock = vi.fn(async () => {
      return new Response(null, {
        status: 201,
        headers: {
          Location: "/api/uploads/u0",
          "Upload-Offset": "0",
          "X-Lanpipe-Finalized": "true",
        },
      });
    });
    vi.stubGlobal("fetch", fetchMock);

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-2", (s) => {
      latest = s;
    });
    queue.enqueue([{ file, relativePath: "empty.txt" }]);

    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("completed");
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    queue.dispose();
  });

  it("steps down chunk size on network drop, wakes on online event, and resumes via HEAD", async () => {
    const size = 256 * 1024;
    const file = new File([new Uint8Array(size)], "drop.bin", { lastModified: 300 });
    let patchAttempt = 0;

    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const method = init?.method ?? "GET";

      if (method === "POST") {
        return new Response(null, {
          status: 201,
          headers: { Location: "/api/uploads/udrop", "Upload-Offset": "0" },
        });
      }
      if (method === "PATCH") {
        patchAttempt += 1;
        if (patchAttempt === 1) {
          throw new TypeError("Network dropped");
        }
        const start = Number(new Headers(init?.headers).get("Upload-Offset"));
        const bodyLen = (init?.body as Blob | undefined)?.size ?? 0;
        return new Response(null, {
          status: 204,
          headers: { "Upload-Offset": String(start + bodyLen) },
        });
      }
      if (method === "HEAD") {
        return new Response(null, {
          status: 200,
          headers: { "Upload-Offset": "65536", "Upload-Length": String(size) },
        });
      }
      return new Response(null, { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-3", (s) => {
      latest = s;
    });
    queue.enqueue([{ file, relativePath: "drop.bin" }]);

    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("waiting_retry");
    });
    expect(latest[0]?.chunkSize).toBe(MIN_CHUNK_SIZE);

    window.dispatchEvent(new Event("online"));

    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("completed");
    });
    expect(fetchMock.mock.calls.some((c) => c[1]?.method === "HEAD")).toBe(true);
    queue.dispose();
  });

  it("resyncs once via HEAD on 409 OFFSET_MISMATCH", async () => {
    const file = new File([new Uint8Array(1000)], "resync.bin", { lastModified: 400 });
    let patchCount = 0;

    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      if (method === "POST") {
        return new Response(null, {
          status: 201,
          headers: { Location: "/api/uploads/umismatch", "Upload-Offset": "0" },
        });
      }
      if (method === "PATCH") {
        patchCount += 1;
        if (patchCount === 1) {
          return new Response(
            JSON.stringify({ error: { code: "OFFSET_MISMATCH", message: "mismatch" } }),
            { status: 409, headers: { "Content-Type": "application/json" } },
          );
        }
        return new Response(null, {
          status: 204,
          headers: { "Upload-Offset": "1000" },
        });
      }
      if (method === "HEAD") {
        return new Response(null, {
          status: 200,
          headers: { "Upload-Offset": "400", "Upload-Length": "1000" },
        });
      }
      return new Response(null, { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-4", (s) => {
      latest = s;
    });
    queue.enqueue([{ file, relativePath: "resync.bin" }]);

    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("completed");
    });
    expect(patchCount).toBe(2);
    queue.dispose();
  });

  it("fails immediately without retrying on 409 CONFLICT_POLICY_REJECT and 413 QUOTA_EXCEEDED", async () => {
    const f1 = new File([new Uint8Array(10)], "dup.txt");
    const f2 = new File([new Uint8Array(20)], "huge.bin");

    let callNum = 0;
    const fetchMock = vi.fn(async () => {
      callNum += 1;
      if (callNum === 1) {
        return new Response(
          JSON.stringify({ error: { code: "CONFLICT_POLICY_REJECT", message: "Already exists" } }),
          { status: 409, headers: { "Content-Type": "application/json" } },
        );
      }
      return new Response(
        JSON.stringify({ error: { code: "QUOTA_EXCEEDED", message: "Quota exceeded" } }),
        { status: 413, headers: { "Content-Type": "application/json" } },
      );
    });
    vi.stubGlobal("fetch", fetchMock);

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-5", (s) => {
      latest = s;
    });
    queue.enqueue([
      { file: f1, relativePath: "dup.txt" },
      { file: f2, relativePath: "huge.bin" },
    ]);

    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("failed");
      expect(latest[1]?.state).toBe("failed");
    });
    expect(latest[0]?.error).toBe("Already exists");
    expect(latest[1]?.error).toBe("Quota exceeded");
    expect(fetchMock).toHaveBeenCalledTimes(2);
    queue.dispose();
  });

  it("supports pause, resume, and cancel sending DELETE", async () => {
    const file = new File([new Uint8Array(500)], "cancel.bin", { lastModified: 500 });
    let resolvePatch!: () => void;

    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      if (method === "POST") {
        return new Response(null, {
          status: 201,
          headers: { Location: "/api/uploads/ucancel", "Upload-Offset": "0" },
        });
      }
      if (method === "PATCH") {
        await new Promise<void>((resolve, reject) => {
          resolvePatch = resolve;
          init?.signal?.addEventListener("abort", () => {
            reject(new DOMException("Aborted", "AbortError"));
          });
        });
        return new Response(null, { status: 204, headers: { "Upload-Offset": "500" } });
      }
      if (method === "HEAD") {
        return new Response(null, {
          status: 200,
          headers: { "Upload-Offset": "0", "Upload-Length": "500" },
        });
      }
      if (method === "DELETE") {
        return new Response(null, { status: 204 });
      }
      return new Response(null, { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-6", (s) => {
      latest = s;
    });
    queue.enqueue([{ file, relativePath: "cancel.bin" }]);

    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("uploading");
    });

    queue.pause(latest[0].id);
    expect(latest[0]?.state).toBe("paused");

    queue.resume(latest[0].id);
    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("uploading");
    });

    queue.cancel(latest[0].id);
    expect(latest[0]?.state).toBe("cancelled");

    await vi.waitFor(() => {
      expect(fetchMock.mock.calls.some((c) => c[1]?.method === "DELETE")).toBe(true);
    });
    void resolvePatch;
    queue.dispose();
  });
});
