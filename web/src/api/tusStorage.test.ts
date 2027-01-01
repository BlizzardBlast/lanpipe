import { afterEach, describe, expect, it } from "vitest";
import {
  buildStorageKey,
  loadPersistedUpload,
  removePersistedUpload,
  savePersistedUpload,
} from "./tusStorage";

describe("tusStorage", () => {
  const key = buildStorageKey("sess-1", "a/b.bin", 1024, 123);

  afterEach(() => {
    removePersistedUpload(key);
  });

  it("round-trips valid entries and rejects mismatched or invalid records", () => {
    savePersistedUpload(key, {
      uploadUrl: "/api/uploads/abc123",
      offset: 512,
      fingerprint: "a/b.bin:1024:123",
    });
    expect(loadPersistedUpload(key, "a/b.bin:1024:123")).toEqual({
      uploadUrl: "/api/uploads/abc123",
      offset: 512,
      fingerprint: "a/b.bin:1024:123",
    });
    expect(loadPersistedUpload(key, "different:1024:123")).toBeNull();

    sessionStorage.setItem(
      key,
      JSON.stringify({
        uploadUrl: "https://evil.test/x",
        offset: 0,
        fingerprint: "a/b.bin:1024:123",
      }),
    );
    expect(loadPersistedUpload(key, "a/b.bin:1024:123")).toBeNull();

    sessionStorage.setItem(
      key,
      JSON.stringify({ uploadUrl: "/api/uploads/x", offset: -5, fingerprint: "a/b.bin:1024:123" }),
    );
    expect(loadPersistedUpload(key, "a/b.bin:1024:123")).toBeNull();

    sessionStorage.setItem(key, "null");
    expect(loadPersistedUpload(key, "a/b.bin:1024:123")).toBeNull();

    sessionStorage.setItem(key, "{bad json");
    expect(loadPersistedUpload(key, "a/b.bin:1024:123")).toBeNull();
  });
});
