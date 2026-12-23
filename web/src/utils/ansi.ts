export interface AnsiStyle {
  fg?: string;
  bg?: string;
  bold?: boolean;
  dim?: boolean;
  italic?: boolean;
  underline?: boolean;
  inverse?: boolean;
}

export interface AnsiSpan {
  text: string;
  style: AnsiStyle;
}

const STANDARD_FG_VARS: readonly string[] = [
  "var(--ansi-black)",
  "var(--ansi-red)",
  "var(--ansi-green)",
  "var(--ansi-yellow)",
  "var(--ansi-blue)",
  "var(--ansi-magenta)",
  "var(--ansi-cyan)",
  "var(--ansi-white)",
];

const BRIGHT_FG_VARS: readonly string[] = [
  "var(--ansi-bright-black)",
  "var(--ansi-bright-red)",
  "var(--ansi-bright-green)",
  "var(--ansi-bright-yellow)",
  "var(--ansi-bright-blue)",
  "var(--ansi-bright-magenta)",
  "var(--ansi-bright-cyan)",
  "var(--ansi-bright-white)",
];

// Matches OSC sequences (\x1b]...BEL or ST), ECMA-48 CSI sequences (\x1b[...final), or stray ESC.
// biome-ignore lint/suspicious/noControlCharactersInRegex: ANSI parser intentionally matches ESC and BEL control characters.
const ANSI_TOKEN_RE = /\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[([0-?]*[ -/]*[@-~])|\x1b/g;

function clampByte(n: number): number {
  if (!Number.isFinite(n)) return 0;
  return Math.max(0, Math.min(255, Math.trunc(n)));
}

function toHexByte(n: number): string {
  return clampByte(n).toString(16).padStart(2, "0");
}

function rgbToHex(r: number, g: number, b: number): string {
  return `#${toHexByte(r)}${toHexByte(g)}${toHexByte(b)}`;
}

function xterm256Color(index: number): string | undefined {
  if (!Number.isInteger(index) || index < 0 || index > 255) {
    return undefined;
  }
  if (index < 8) {
    return STANDARD_FG_VARS[index];
  }
  if (index < 16) {
    return BRIGHT_FG_VARS[index - 8];
  }
  if (index < 232) {
    const c = index - 16;
    const r = Math.floor(c / 36);
    const g = Math.floor((c % 36) / 6);
    const b = c % 6;
    const level = (v: number) => (v === 0 ? 0 : 55 + v * 40);
    return rgbToHex(level(r), level(g), level(b));
  }
  const gray = 8 + (index - 232) * 10;
  return rgbToHex(gray, gray, gray);
}

function stylesEqual(a: AnsiStyle, b: AnsiStyle): boolean {
  return (
    a.fg === b.fg &&
    a.bg === b.bg &&
    Boolean(a.bold) === Boolean(b.bold) &&
    Boolean(a.dim) === Boolean(b.dim) &&
    Boolean(a.italic) === Boolean(b.italic) &&
    Boolean(a.underline) === Boolean(b.underline) &&
    Boolean(a.inverse) === Boolean(b.inverse)
  );
}

function cloneStyle(style: AnsiStyle): AnsiStyle {
  const next: AnsiStyle = {};
  if (style.fg !== undefined) next.fg = style.fg;
  if (style.bg !== undefined) next.bg = style.bg;
  if (style.bold) next.bold = true;
  if (style.dim) next.dim = true;
  if (style.italic) next.italic = true;
  if (style.underline) next.underline = true;
  if (style.inverse) next.inverse = true;
  return next;
}

function applySgrParams(current: AnsiStyle, paramBody: string): AnsiStyle {
  if (paramBody === "") {
    return {};
  }
  // Ignore private-mode CSI parameter prefixes such as `?` or `>`.
  if (!/^[0-9;]*$/.test(paramBody)) {
    return current;
  }

  const next = cloneStyle(current);
  const parts = paramBody.split(";").map((p) => (p === "" ? 0 : Number.parseInt(p, 10)));

  for (let i = 0; i < parts.length; i += 1) {
    const code = parts[i];
    if (code === 0) {
      delete next.fg;
      delete next.bg;
      delete next.bold;
      delete next.dim;
      delete next.italic;
      delete next.underline;
      delete next.inverse;
    } else if (code === 1) {
      next.bold = true;
    } else if (code === 2) {
      next.dim = true;
    } else if (code === 3) {
      next.italic = true;
    } else if (code === 4) {
      next.underline = true;
    } else if (code === 7) {
      next.inverse = true;
    } else if (code === 22) {
      delete next.bold;
      delete next.dim;
    } else if (code === 23) {
      delete next.italic;
    } else if (code === 24) {
      delete next.underline;
    } else if (code === 27) {
      delete next.inverse;
    } else if (code >= 30 && code <= 37) {
      next.fg = STANDARD_FG_VARS[code - 30];
    } else if (code === 39) {
      delete next.fg;
    } else if (code >= 40 && code <= 47) {
      next.bg = STANDARD_FG_VARS[code - 40];
    } else if (code === 49) {
      delete next.bg;
    } else if (code >= 90 && code <= 97) {
      next.fg = BRIGHT_FG_VARS[code - 90];
    } else if (code >= 100 && code <= 107) {
      next.bg = BRIGHT_FG_VARS[code - 100];
    } else if (code === 38 || code === 48) {
      const isFg = code === 38;
      const mode = parts[i + 1];
      if (mode === 5 && i + 2 < parts.length) {
        const color = xterm256Color(parts[i + 2]);
        if (color) {
          if (isFg) next.fg = color;
          else next.bg = color;
        }
        i += 2;
      } else if (mode === 2 && i + 4 < parts.length) {
        const color = rgbToHex(parts[i + 2], parts[i + 3], parts[i + 4]);
        if (isFg) next.fg = color;
        else next.bg = color;
        i += 4;
      }
    }
  }

  return next;
}

/**
 * Parses SGR ANSI escape codes into immutable styled text spans rendered purely
 * via Preact text nodes (XSS-safe: never interprets HTML tags or URLs).
 */
export function parseAnsiLine(raw: string): AnsiSpan[] {
  const spans: AnsiSpan[] = [];
  let currentStyle: AnsiStyle = {};
  let cursor = 0;

  const pushText = (text: string) => {
    if (text.length === 0) return;
    const prev = spans[spans.length - 1];
    if (prev && stylesEqual(prev.style, currentStyle)) {
      prev.text += text;
    } else {
      spans.push({ text, style: cloneStyle(currentStyle) });
    }
  };

  for (const match of raw.matchAll(ANSI_TOKEN_RE)) {
    const start = match.index ?? 0;
    if (start > cursor) {
      pushText(raw.slice(cursor, start));
    }
    const csiBody = match[1];
    if (csiBody?.endsWith("m")) {
      currentStyle = applySgrParams(currentStyle, csiBody.slice(0, -1));
    }
    cursor = start + match[0].length;
  }

  if (cursor < raw.length) {
    pushText(raw.slice(cursor));
  }

  if (spans.length === 0) {
    return [{ text: "", style: {} }];
  }

  return spans;
}

export function stripAnsi(raw: string): string {
  return raw.replace(ANSI_TOKEN_RE, "");
}
