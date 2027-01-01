import { describe, expect, it } from "vitest";
import {
  formatBytes,
  formatCountdown,
  formatRelativeTime,
  tokenizeSafeLinks,
  utf8ByteLength,
} from "./format";

describe("format utilities", () => {
  it("formats human-readable byte sizes", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(512.7)).toBe("513 B");
    expect(formatBytes(1023.6)).toBe("1.0 KB");
    expect(formatBytes(99.96 * 1024)).toBe("100 KB");
    expect(formatBytes(1023.96 * 1024)).toBe("1.0 MB");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(48_291_042)).toBe("46.1 MB");
  });

  it("formats relative timestamps including days", () => {
    const now = Date.parse("2026-12-17T03:00:00Z");
    expect(formatRelativeTime("invalid", now)).toBe("");
    expect(formatRelativeTime("2026-12-17T02:59:55Z", now)).toBe("just now");
    expect(formatRelativeTime("2026-12-17T02:59:20Z", now)).toBe("40s ago");
    expect(formatRelativeTime("2026-12-17T02:45:00Z", now)).toBe("15m ago");
    expect(formatRelativeTime("2026-12-16T22:00:00Z", now)).toBe("5h ago");
    expect(formatRelativeTime("2026-12-15T03:00:00Z", now)).toBe("2d ago");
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
      offset: 6,
    });
    expect(segs.some((s) => s.kind === "text" && s.value.includes("javascript:alert(1)"))).toBe(
      true,
    );
  });

  it("preserves balanced parentheses inside URLs while trimming unmatched trailing parens", () => {
    const segs = tokenizeSafeLinks(
      "(see https://en.wikipedia.org/wiki/Rust_(programming_language)).",
    );
    const links = segs.filter((s) => s.kind === "link");
    expect(links).toHaveLength(1);
    expect(links[0]?.value).toBe("https://en.wikipedia.org/wiki/Rust_(programming_language)");
    expect(segs[segs.length - 1]).toEqual({ kind: "text", value: ").", offset: 62 });
  });

  it("trims unmatched trailing brackets/braces while preserving IPv6 literals", () => {
    const bracketed = tokenizeSafeLinks("[https://example.com]");
    expect(bracketed.filter((s) => s.kind === "link")[0]?.value).toBe("https://example.com");
    expect(bracketed[bracketed.length - 1]?.value).toBe("]");

    const braced = tokenizeSafeLinks("{https://example.com}");
    expect(braced.filter((s) => s.kind === "link")[0]?.value).toBe("https://example.com");
    expect(braced[braced.length - 1]?.value).toBe("}");

    const ipv6 = tokenizeSafeLinks("open http://[::1]:8080/app");
    expect(ipv6.filter((s) => s.kind === "link")[0]?.value).toBe("http://[::1]:8080/app");
  });
});
