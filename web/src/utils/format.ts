export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (Math.round(bytes) < 1024) return `${Math.round(bytes)} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unitIdx = 0;
  while (unitIdx < units.length - 1) {
    const rounded = Number(value.toFixed(value >= 100 ? 0 : 1));
    if (rounded < 1024) break;
    value /= 1024;
    unitIdx += 1;
  }
  const digits = value >= 100 || Number(value.toFixed(1)) >= 100 ? 0 : 1;
  return `${value.toFixed(digits)} ${units[unitIdx] ?? "TB"}`;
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
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  return `${days}d ago`;
}

export type TextSegment =
  | { kind: "text"; value: string; offset: number }
  | { kind: "link"; value: string; href: string; offset: number };

const HTTP_URL_RE = /https?:\/\/[^\s<>"'`]+/gi;

function trimTrailingPunctuation(rawUrl: string): { url: string; trailing: string } {
  let url = rawUrl;
  let trailing = "";
  while (url.length > 0) {
    const ch = url[url.length - 1];
    if (ch === "." || ch === "," || ch === ";" || ch === ":" || ch === "!" || ch === "?") {
      trailing = ch + trailing;
      url = url.slice(0, -1);
    } else if (ch === ")" || ch === "]" || ch === "}") {
      const openCh = ch === ")" ? "(" : ch === "]" ? "[" : "{";
      let opens = 0;
      let closes = 0;
      for (const c of url) {
        if (c === openCh) opens += 1;
        else if (c === ch) closes += 1;
      }
      if (closes > opens) {
        trailing = ch + trailing;
        url = url.slice(0, -1);
      } else {
        break;
      }
    } else {
      break;
    }
  }
  return { url, trailing };
}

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
      segments.push({ kind: "text", value: input.slice(cursor, start), offset: cursor });
    }

    const { url: rawUrl, trailing } = trimTrailingPunctuation(match[0]);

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
      segments.push({ kind: "link", value: rawUrl, href: validHref, offset: start });
    } else {
      segments.push({ kind: "text", value: rawUrl, offset: start });
    }

    if (trailing) {
      segments.push({ kind: "text", value: trailing, offset: start + rawUrl.length });
    }
    cursor = start + match[0].length;
  }

  if (cursor < input.length) {
    segments.push({ kind: "text", value: input.slice(cursor), offset: cursor });
  }

  return segments;
}
