export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unitIdx = 0;
  while (value >= 1024 && unitIdx < units.length - 1) {
    value /= 1024;
    unitIdx += 1;
  }
  return `${value.toFixed(value >= 100 ? 0 : 1)} ${units[unitIdx]}`;
}

const UTF8_ENCODER = new TextEncoder();

export function utf8ByteLength(text: string): number {
  return UTF8_ENCODER.encode(text).length;
}

export function formatCountdown(expiresAtIso: string, nowMs = Date.now()): string | null {
  const target = Date.parse(expiresAtIso);
  if (Number.isNaN(target)) return null;
  const remainingSec = Math.max(0, Math.floor((target - nowMs) / 1000));
  const hours = Math.floor(remainingSec / 3600);
  const mins = Math.floor((remainingSec % 3600) / 60);
  const secs = remainingSec % 60;
  const mm = String(mins).padStart(2, "0");
  const ss = String(secs).padStart(2, "0");
  return hours > 0 ? `${hours}:${mm}:${ss}` : `${mm}:${ss}`;
}

export function formatRelativeTime(iso: string, nowMs = Date.now()): string {
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return "";
  const diffSec = Math.max(0, Math.floor((nowMs - ts) / 1000));
  if (diffSec < 10) return "just now";
  if (diffSec < 60) return `${diffSec}s ago`;
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  return `${hours}h ago`;
}

export type TextSegment =
  | { kind: "text"; value: string }
  | { kind: "link"; value: string; href: string };

const HTTP_URL_RE = /https?:\/\/[^\s<>"'`]+/gi;
const TRAILING_PUNCT_RE = /[.,;:!?)]+$/;

/**
 * Splits plain text into literal text spans and strictly `http://` / `https://` links.
 * Rejects `javascript:`, `data:`, and raw HTML so callers render safely via JSX text nodes.
 */
export function tokenizeSafeLinks(input: string): TextSegment[] {
  const segments: TextSegment[] = [];
  let cursor = 0;

  for (const match of input.matchAll(HTTP_URL_RE)) {
    const start = match.index ?? 0;
    if (start > cursor) {
      segments.push({ kind: "text", value: input.slice(cursor, start) });
    }

    let rawUrl = match[0];
    let trailing = "";
    const punct = rawUrl.match(TRAILING_PUNCT_RE);
    if (punct) {
      trailing = punct[0];
      rawUrl = rawUrl.slice(0, rawUrl.length - trailing.length);
    }

    let validHref: string | null = null;
    try {
      const parsed = new URL(rawUrl);
      if (parsed.protocol === "http:" || parsed.protocol === "https:") {
        validHref = parsed.href;
      }
    } catch {
      validHref = null;
    }

    if (validHref) {
      segments.push({ kind: "link", value: rawUrl, href: validHref });
    } else {
      segments.push({ kind: "text", value: rawUrl });
    }

    if (trailing) {
      segments.push({ kind: "text", value: trailing });
    }
    cursor = start + match[0].length;
  }

  if (cursor < input.length) {
    segments.push({ kind: "text", value: input.slice(cursor) });
  }

  return segments;
}
