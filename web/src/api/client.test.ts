import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, fetchFiles, fetchSession } from "./client";

describe("API client runtime validation and ApiError", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("sets ApiError name and parses JSON error envelopes", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ error: { code: "UNAUTHORIZED", message: "No cookie" } }), {
          status: 401,
          headers: { "Content-Type": "application/json" },
        }),
      ),
    );

    await expect(fetchSession()).rejects.toMatchObject({
      name: "ApiError",
      status: 401,
      code: "UNAUTHORIZED",
      message: "No cookie",
    });
  });

  it("wraps malformed JSON and unexpected payload shapes into ApiError", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(new Response("<html>captive portal</html>", { status: 200 })),
    );
    await expect(fetchFiles()).rejects.toBeInstanceOf(ApiError);

    vi.stubGlobal(
      "fetch",
      vi
        .fn()
        .mockResolvedValue(new Response(JSON.stringify({ unexpected: true }), { status: 200 })),
    );
    await expect(fetchFiles()).rejects.toMatchObject({
      code: "INVALID_RESPONSE",
      status: 200,
    });

    // Reject malformed element shapes inside shared/received/proxies arrays.
    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ shared: [{ id: 123 }], received: [] }), {
          status: 200,
        }),
      ),
    );
    await expect(fetchFiles()).rejects.toMatchObject({ code: "INVALID_RESPONSE" });

    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ shared: [], received: [{ rel_path: null }] }), {
          status: 200,
        }),
      ),
    );
    await expect(fetchFiles()).rejects.toMatchObject({ code: "INVALID_RESPONSE" });

    vi.stubGlobal(
      "fetch",
      vi.fn().mockResolvedValue(
        new Response(
          JSON.stringify({
            session_id: "s1",
            peer_id: "p1",
            peer_label: "Browser",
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
            proxies: [{ name: "web", lan_port: "bad" }],
          }),
          { status: 200 },
        ),
      ),
    );
    await expect(fetchSession()).rejects.toMatchObject({ code: "INVALID_RESPONSE" });
  });
});
