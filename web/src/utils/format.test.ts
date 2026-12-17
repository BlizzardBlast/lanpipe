import { describe, expect, it } from "vitest";
import { formatBytes, formatCountdown, tokenizeSafeLinks, utf8ByteLength } from "./format";

describe("format utilities", () => {
  it("formats human-readable byte sizes", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(48_291_042)).toBe("46.1 MB");
  });

  it("measures UTF-8 byte lengths accurately", () => {
    expect(utf8ByteLength("abc")).toBe(3);
    expect(utf8ByteLength("✓")).toBe(3);
    expect(utf8ByteLength("🚀")).toBe(4);
  });

  it("formats TTL countdown cleanly", () => {
    const now = Date.parse("2026-12-17T03:00:00Z");
    expect(formatCountdown("2026-12-17T03:14:22Z", now)).toBe("14:22");
    expect(formatCountdown("2026-12-17T04:05:09Z", now)).toBe("1:05:09");
  });

  it("auto-links strictly http(s) URLs and leaves XSS/javascript schemes as plain text", () => {
    const segs = tokenizeSafeLinks(
      "Visit https://example.com/a?x=1, or javascript:alert(1) and <script>alert(2)</script>.",
    );
    const links = segs.filter((s) => s.kind === "link");
    expect(links).toHaveLength(1);
    expect(links[0]).toEqual({
      kind: "link",
      value: "https://example.com/a?x=1",
      href: "https://example.com/a?x=1",
    });
    expect(segs.some((s) => s.kind === "text" && s.value.includes("javascript:alert(1)"))).toBe(
      true,
    );
  });
});
