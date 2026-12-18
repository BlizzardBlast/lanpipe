import { describe, expect, it } from "vitest";
import {
  applyPipeBacklog,
  applyPipeChunk,
  applyPipeEof,
  applyPipeLagged,
  createInitialPipeLogState,
  filterPipeEntries,
  formatPlainLogExport,
} from "./pipeLog";

describe("pipeLog bounded state and search utilities", () => {
  it("applies backlog, deduplicates chunks, evicts oldest over maxLines, and tracks lag/EOF", () => {
    let state = createInitialPipeLogState();
    state = applyPipeBacklog(
      {
        frames: [
          { seq: 1, ts_ms: 100, text: "\x1b[31mline one\x1b[0m" },
          { seq: 2, ts_ms: 101, text: "line two" },
        ],
        last_seq: 2,
        eof: false,
      },
      3,
    );
    expect(state.lineCount).toBe(2);
    expect(state.lastSeq).toBe(2);

    // Duplicate seq <= 2 must be ignored, seq 3 appended.
    state = applyPipeChunk(
      state,
      [
        { seq: 2, ts_ms: 101, text: "duplicate" },
        { seq: 3, ts_ms: 102, text: "line three" },
      ],
      3,
    );
    expect(state.lineCount).toBe(3);

    state = applyPipeLagged(state, 42, 3);
    expect(state.entries.some((e) => e.kind === "lag" && e.skippedFrames === 42)).toBe(true);

    // Adding seq 4 evicts seq 1 and keeps total lines == 3.
    state = applyPipeChunk(state, [{ seq: 4, ts_ms: 103, text: "line four" }], 3);
    expect(state.lineCount).toBe(3);
    expect(formatPlainLogExport(state.entries)).toBe("line two\nline three\nline four");

    state = applyPipeEof(state, 46);
    expect(state.eof).toBe(true);
    expect(state.totalFrames).toBe(46);
  });

  it("supports case-insensitive substring and regex search without throwing on invalid regex", () => {
    const state = applyPipeBacklog(
      {
        frames: [
          { seq: 1, ts_ms: 1, text: "\x1b[32mINFO\x1b[0m ready on :3000" },
          { seq: 2, ts_ms: 2, text: "\x1b[31mERROR\x1b[0m disk full" },
          { seq: 3, ts_ms: 3, text: "WARN retrying in 5s" },
        ],
        last_seq: 3,
        eof: false,
      },
      100,
    );

    const sub = filterPipeEntries(state.entries, "error", false);
    expect(sub.regexError).toBeNull();
    expect(sub.matchCount).toBe(1);

    const rx = filterPipeEntries(state.entries, "^(info|warn)", true);
    expect(rx.regexError).toBeNull();
    expect(rx.matchCount).toBe(2);

    const bad = filterPipeEntries(state.entries, "[unclosed", true);
    expect(bad.regexError).not.toBeNull();
    expect(bad.matchCount).toBe(0);
  });
});
