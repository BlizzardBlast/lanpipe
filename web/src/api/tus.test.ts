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
    let fakeNow = 1000;
    vi.spyOn(performance, "now").mockImplementation(() => {
      const current = fakeNow;
      fakeNow += 10;
      return current;
    });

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

    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      if (method === "POST") {
        return new Response(null, {
          status: 201,
          headers: { Location: "/api/uploads/ucancel", "Upload-Offset": "0" },
        });
      }
      if (method === "PATCH") {
        await new Promise<void>((_resolve, reject) => {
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

    const first = latest[0];
    if (!first) throw new Error("expected queued upload");

    queue.pause(first.id);
    expect(latest[0]?.state).toBe("paused");

    queue.resume(first.id);
    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("uploading");
    });

    queue.cancel(first.id);
    expect(latest[0]?.state).toBe("cancelled");

    await vi.waitFor(() => {
      expect(fetchMock.mock.calls.some((c) => c[1]?.method === "DELETE")).toBe(true);
    });
    queue.dispose();
  });

  it("resets upload on HEAD offset overshoot or Upload-Length mismatch", async () => {
    const file = new File([new Uint8Array(100)], "mismatch-head.bin", { lastModified: 9 });
    const key = buildStorageKey("sess-head", "mismatch-head.bin", 100, 9);
    sessionStorage.setItem(
      key,
      JSON.stringify({
        uploadUrl: "/api/uploads/stale-head",
        offset: 50,
        fingerprint: "mismatch-head.bin:100:9",
      }),
    );

    let headCount = 0;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (method === "HEAD" && url === "/api/uploads/stale-head") {
        headCount += 1;
        return new Response(null, {
          status: 200,
          headers: { "Upload-Offset": "250", "Upload-Length": "100" },
        });
      }
      if (method === "POST") {
        return new Response(null, {
          status: 201,
          headers: { Location: "/api/uploads/restarted", "Upload-Offset": "0" },
        });
      }
      if (method === "PATCH" && url === "/api/uploads/restarted") {
        return new Response(null, { status: 204, headers: { "Upload-Offset": "100" } });
      }
      return new Response(null, { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-head", (s) => {
      latest = s;
    });
    queue.enqueue([{ file, relativePath: "mismatch-head.bin" }]);

    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("completed");
    });
    expect(headCount).toBe(1);
    expect(fetchMock.mock.calls.some((c) => c[1]?.method === "POST")).toBe(true);
    queue.dispose();
  });

  it("calls onDeleteSettled when cancelling mid-POST", async () => {
    const file = new File([new Uint8Array(100)], "midpost.bin", { lastModified: 10 });
    const onDeleteSettled = vi.fn();
    let resolvePost!: (resp: Response) => void;

    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      if (method === "POST") {
        return await new Promise<Response>((resolve) => {
          resolvePost = resolve;
        });
      }
      if (method === "DELETE") {
        return new Response(null, { status: 204 });
      }
      return new Response(null, { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue(
      "sess-midpost",
      (s) => {
        latest = s;
      },
      2,
      onDeleteSettled,
    );
    queue.enqueue([{ file, relativePath: "midpost.bin" }]);

    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("creating");
    });
    const first = latest[0];
    if (!first) throw new Error("expected task");
    queue.cancel(first.id);
    resolvePost(
      new Response(null, {
        status: 201,
        headers: { Location: "/api/uploads/late", "Upload-Offset": "0" },
      }),
    );

    await vi.waitFor(() => {
      expect(onDeleteSettled).toHaveBeenCalledTimes(1);
    });
    queue.dispose();
  });

  it("rejects invalid cross-origin Location headers and empty/stagnant/overshoot Upload-Offset", async () => {
    const fBadLoc = new File([new Uint8Array(64)], "badloc.bin");
    const fEmptyOff = new File([new Uint8Array(64)], "emptyoff.bin");
    const fStagnant = new File([new Uint8Array(64)], "stagnant.bin");
    const fOvershoot = new File([new Uint8Array(64)], "overshoot.bin");

    let postCount = 0;
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      if (method === "POST") {
        postCount += 1;
        if (postCount === 1) {
          return new Response(null, {
            status: 201,
            headers: { Location: "https://evil.example/api/uploads/x", "Upload-Offset": "0" },
          });
        }
        return new Response(null, {
          status: 201,
          headers: {
            Location: `/api/uploads/u${postCount}`,
            "Upload-Offset": "0",
          },
        });
      }
      if (method === "PATCH") {
        const url = String(_input);
        if (url.endsWith("/u2")) {
          return new Response(null, { status: 204 });
        }
        if (url.endsWith("/u4")) {
          return new Response(null, { status: 204, headers: { "Upload-Offset": "999999" } });
        }
        return new Response(null, { status: 204, headers: { "Upload-Offset": "0" } });
      }
      return new Response(null, { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-sec", (s) => {
      latest = s;
    });
    queue.enqueue([
      { file: fBadLoc, relativePath: "badloc.bin" },
      { file: fEmptyOff, relativePath: "emptyoff.bin" },
      { file: fStagnant, relativePath: "stagnant.bin" },
      { file: fOvershoot, relativePath: "overshoot.bin" },
    ]);

    await vi.waitFor(() => {
      expect(latest.every((u) => u.state === "failed")).toBe(true);
    });
    expect(latest[0]?.error).toContain("invalid Location");
    expect(latest[1]?.error).toContain("Upload-Offset");
    expect(latest[2]?.error).toContain("non-advancing Upload-Offset");
    expect(latest[3]?.error).toContain("non-advancing Upload-Offset");
    queue.dispose();
  });

  it("resets and restarts upload on HEAD 404, fails terminally on 507, and supports closeSession/clearFinished", async () => {
    const fReset = new File([new Uint8Array(100)], "reset.bin", { lastModified: 1 });
    const fFull = new File([new Uint8Array(100)], "full.bin", { lastModified: 2 });
    const key = buildStorageKey("sess-7", "reset.bin", 100, 1);
    sessionStorage.setItem(
      key,
      JSON.stringify({
        uploadUrl: "/api/uploads/stale",
        offset: 50,
        fingerprint: "reset.bin:100:1",
      }),
    );

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      if (method === "HEAD" && url === "/api/uploads/stale") {
        return new Response(null, { status: 404 });
      }
      if (method === "POST") {
        const meta = new Headers(init?.headers).get("Upload-Metadata") ?? "";
        if (meta.includes(encodeBase64Utf8("full.bin"))) {
          return new Response(
            JSON.stringify({ error: { code: "INSUFFICIENT_STORAGE", message: "Disk full" } }),
            { status: 507, headers: { "Content-Type": "application/json" } },
          );
        }
        return new Response(null, {
          status: 201,
          headers: { Location: "/api/uploads/fresh", "Upload-Offset": "0" },
        });
      }
      if (method === "PATCH" && url === "/api/uploads/fresh") {
        return new Response(null, { status: 204, headers: { "Upload-Offset": "100" } });
      }
      return new Response(null, { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-7", (s) => {
      latest = s;
    });
    queue.enqueue([
      { file: fReset, relativePath: "reset.bin" },
      { file: fFull, relativePath: "full.bin" },
    ]);

    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("completed");
      expect(latest[1]?.state).toBe("failed");
    });
    expect(latest[1]?.error).toBe("Disk full");

    queue.clearFinished();
    expect(latest).toHaveLength(0);

    // closeSession stops retrying/active work immediately
    const fClosed = new File([new Uint8Array(100)], "closed.bin", { lastModified: 3 });
    fetchMock.mockImplementation(async () => new Response(null, { status: 503 }));
    queue.enqueue([{ file: fClosed, relativePath: "closed.bin" }]);
    await vi.waitFor(() => {
      expect(latest[0]?.state).toBe("waiting_retry");
    });
    queue.closeSession();
    expect(latest[0]?.state).toBe("failed");
    queue.dispose();
  });

  it("caps concurrent active uploads at 2", async () => {
    let inflight = 0;
    let maxInflight = 0;
    const resolvers: Array<() => void> = [];

    vi.stubGlobal(
      "fetch",
      vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
        const method = init?.method ?? "GET";
        if (method === "POST") {
          inflight += 1;
          maxInflight = Math.max(maxInflight, inflight);
          await new Promise<void>((resolve) => {
            resolvers.push(resolve);
          });
          inflight -= 1;
          return new Response(null, {
            status: 201,
            headers: {
              Location: `/api/uploads/c${resolvers.length}`,
              "Upload-Offset": "0",
              "X-Lanpipe-Finalized": "true",
            },
          });
        }
        return new Response(null, { status: 404 });
      }),
    );

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-cap", (s) => {
      latest = s;
    });
    queue.enqueue(
      Array.from({ length: 5 }, (_, i) => ({
        file: new File([], `f${i}.txt`, { lastModified: i }),
        relativePath: `f${i}.txt`,
      })),
    );

    await vi.waitFor(() => {
      expect(resolvers).toHaveLength(2);
    });
    expect(maxInflight).toBe(2);

    while (resolvers.length > 0) {
      resolvers.shift()?.();
      await Promise.resolve();
    }
    await vi.waitFor(() => {
      expect(resolvers).toHaveLength(2);
    });
    expect(maxInflight).toBe(2);

    while (resolvers.length > 0) {
      resolvers.shift()?.();
      await Promise.resolve();
    }
    await vi.waitFor(() => {
      expect(resolvers).toHaveLength(1);
    });
    resolvers.shift()?.();

    await vi.waitFor(() => {
      expect(latest.every((u) => u.state === "completed")).toBe(true);
    });
    expect(maxInflight).toBe(2);
    queue.dispose();
  });

  it("isolates re-enqueued duplicate file while failed task holds uploadUrl and deletes remote on clearFinished", async () => {
    const file = new File([new Uint8Array(64)], "retry-dup.bin", { lastModified: 77 });
    const key = buildStorageKey("sess-dup", "retry-dup.bin", 64, 77);
    const deletedUrls: string[] = [];
    let postCount = 0;

    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? "GET";
        if (method === "POST") {
          postCount += 1;
          return new Response(null, {
            status: 201,
            headers: { Location: `/api/uploads/dup${postCount}`, "Upload-Offset": "0" },
          });
        }
        if (method === "PATCH") {
          return new Response(
            JSON.stringify({ error: { code: "OFFSET_MISMATCH", message: "mismatch" } }),
            { status: 409, headers: { "Content-Type": "application/json" } },
          );
        }
        if (method === "HEAD") {
          return new Response(null, {
            status: 200,
            headers: { "Upload-Offset": "0", "Upload-Length": "64" },
          });
        }
        if (method === "DELETE") {
          deletedUrls.push(url);
          return new Response(null, { status: 204 });
        }
        return new Response(null, { status: 404 });
      }),
    );

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-dup", (s) => {
      latest = s;
    });
    queue.enqueue([{ file, relativePath: "retry-dup.bin" }]);
    await vi.waitFor(() => expect(latest[0]?.state).toBe("failed"));
    // Persistent OFFSET_MISMATCH clears persisted upload entry.
    expect(sessionStorage.getItem(key)).toBeNull();
    expect(latest[0]?.uploadUrl).toBe("/api/uploads/dup1");

    // Re-enqueuing creates a separate server session instead of sharing dup1.
    queue.enqueue([{ file, relativePath: "retry-dup.bin" }]);
    await vi.waitFor(() => expect(latest).toHaveLength(2));
    await vi.waitFor(() => expect(latest[1]?.state).toBe("failed"));
    expect(latest[1]?.uploadUrl).toBe("/api/uploads/dup2");

    queue.clearFinished();
    await vi.waitFor(() =>
      expect(deletedUrls.sort()).toEqual(["/api/uploads/dup1", "/api/uploads/dup2"]),
    );
    queue.dispose();
  });

  it("rejects empty /api/uploads/ and query-string Location headers and completes zero-byte upload finalized while paused", async () => {
    const fEmptyLoc = new File([new Uint8Array(10)], "emptyloc.bin");
    const fQueryLoc = new File([new Uint8Array(10)], "queryloc.bin");
    const fZeroPaused = new File([], "zero-paused.txt");
    let resolveZero!: (resp: Response) => void;

    vi.stubGlobal(
      "fetch",
      vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
        const meta = new Headers(init?.headers).get("Upload-Metadata") ?? "";
        if (meta.includes(encodeBase64Utf8("emptyloc.bin"))) {
          return new Response(null, { status: 201, headers: { Location: "/api/uploads/" } });
        }
        if (meta.includes(encodeBase64Utf8("queryloc.bin"))) {
          return new Response(null, { status: 201, headers: { Location: "/api/uploads/abc?x=1" } });
        }
        return await new Promise<Response>((resolve) => {
          resolveZero = resolve;
        });
      }),
    );

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-loc", (s) => {
      latest = s;
    });
    queue.enqueue([
      { file: fEmptyLoc, relativePath: "emptyloc.bin" },
      { file: fQueryLoc, relativePath: "queryloc.bin" },
    ]);
    await vi.waitFor(() => {
      expect(latest.every((u) => u.state === "failed")).toBe(true);
    });

    queue.enqueue([{ file: fZeroPaused, relativePath: "zero-paused.txt" }]);
    await vi.waitFor(() => expect(latest[2]?.state).toBe("creating"));
    const zeroTask = latest[2];
    if (!zeroTask) throw new Error("missing zero task");
    queue.pause(zeroTask.id);
    resolveZero(
      new Response(null, {
        status: 201,
        headers: {
          Location: "/api/uploads/zero1",
          "Upload-Offset": "0",
          "X-Lanpipe-Finalized": "true",
        },
      }),
    );
    await vi.waitFor(() => expect(latest[2]?.state).toBe("completed"));
    queue.dispose();
  });

  it("marks upload completed when paused while the final chunk PATCH succeeds", async () => {
    const file = new File([new Uint8Array(32)], "final-pause.bin", { lastModified: 88 });
    let resolvePatch!: (resp: Response) => void;

    vi.stubGlobal(
      "fetch",
      vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
        const method = init?.method ?? "GET";
        if (method === "POST") {
          return new Response(null, {
            status: 201,
            headers: { Location: "/api/uploads/fp1", "Upload-Offset": "0" },
          });
        }
        if (method === "PATCH") {
          return await new Promise<Response>((resolve) => {
            resolvePatch = resolve;
          });
        }
        return new Response(null, { status: 404 });
      }),
    );

    let latest: TusUploadSnapshot[] = [];
    const queue = new TusUploadQueue("sess-fp", (s) => {
      latest = s;
    });
    queue.enqueue([{ file, relativePath: "final-pause.bin" }]);
    await vi.waitFor(() => expect(latest[0]?.state).toBe("uploading"));
    const task = latest[0];
    if (!task) throw new Error("missing task");
    queue.pause(task.id);
    expect(latest[0]?.state).toBe("paused");

    resolvePatch(new Response(null, { status: 204, headers: { "Upload-Offset": "32" } }));
    await vi.waitFor(() => expect(latest[0]?.state).toBe("completed"));
    expect(latest[0]?.uploadedBytes).toBe(32);
    queue.dispose();
  });
});
