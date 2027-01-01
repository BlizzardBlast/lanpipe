import { describe, expect, it } from "vitest";
import { parseAnsiLine, stripAnsi } from "./ansi";

describe("XSS-safe SGR ANSI parser (FR-4.2 / T-FE-01)", () => {
  it("parses standard 16-color, bold, dim, italic, underline, inverse, and reset codes", () => {
    const spans = parseAnsiLine(
      "\x1b[1;31mERROR\x1b[0m \x1b[2;3;4;94mhint\x1b[22;23;24;39m \x1b[7;42minv\x1b[27;49m plain",
    );

    expect(spans).toEqual([
      { text: "ERROR", style: { bold: true, fg: "var(--ansi-red)" }, offset: 7 },
      { text: " ", style: {}, offset: 16 },
      {
        text: "hint",
        style: {
          dim: true,
          italic: true,
          underline: true,
          fg: "var(--ansi-bright-blue)",
        },
        offset: 28,
      },
      { text: " ", style: {}, offset: 46 },
      { text: "inv", style: { inverse: true, bg: "var(--ansi-bg-green)" }, offset: 54 },
      { text: " plain", style: {}, offset: 65 },
    ]);
  });

  it("parses 256-color and 24-bit RGB truecolor SGR sequences and clamps out-of-range values", () => {
    const spans = parseAnsiLine(
      "\x1b[38;5;196mhot\x1b[48;5;240mgray\x1b[38;2;300;16;0mrgb\x1b[48;2;1;2;3mbg\x1b[0m",
    );

    expect(spans[0]).toEqual({ text: "hot", style: { fg: "#ff0000" }, offset: 11 });
    expect(spans[1]).toEqual({
      text: "gray",
      style: { fg: "#ff0000", bg: "#585858" },
      offset: 25,
    });
    expect(spans[2]).toEqual({
      text: "rgb",
      style: { fg: "#ff1000", bg: "#585858" },
      offset: 45,
    });
    expect(spans[3]).toEqual({
      text: "bg",
      style: { fg: "#ff1000", bg: "#010203" },
      offset: 61,
    });
  });

  it("strips non-SGR CSI (including ECMA-48 private/colon params) and OSC sequences while keeping literal XSS payloads unescaped", () => {
    const raw =
      "\x1b]0;Window Title\x07\x1b[2K\x1b[>0q\x1b[=1h\x1b[38:2::255:0:0m\x1b[32m<script>alert(1)</script><img src=x onerror=alert(2)>\x1b[0m";
    const spans = parseAnsiLine(raw);

    expect(spans).toEqual([
      {
        text: "<script>alert(1)</script><img src=x onerror=alert(2)>",
        style: { fg: "var(--ansi-green)" },
        offset: 52,
      },
    ]);
    expect(stripAnsi(raw)).toBe("<script>alert(1)</script><img src=x onerror=alert(2)>");
  });

  it("strips charset designation escapes and ignores truncated truecolor sequences", () => {
    const raw = "\x1b(Bplain\x1b[38;2;255m tail";
    expect(stripAnsi(raw)).toBe("plain tail");
    expect(parseAnsiLine(raw)).toEqual([{ text: "plain tail", style: {}, offset: 3 }]);
  });

  it("preserves empty lines cleanly", () => {
    expect(parseAnsiLine("")).toEqual([{ text: "", style: {}, offset: 0 }]);
    expect(parseAnsiLine("\x1b[31m\x1b[0m")).toEqual([{ text: "", style: {}, offset: 0 }]);
  });
});
