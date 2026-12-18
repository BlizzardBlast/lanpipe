import type { PipeFrame } from "../api/ws";
import { parseAnsiLine, type AnsiSpan } from "./ansi";

export const DEFAULT_PIPE_BUFFER_LINES = 5000;
const MAX_LAG_BANNERS = 64;

export interface PipeLogLineEntry {
  kind: "line";
  seq: number;
  tsMs: number;
  plain: string;
  spans: AnsiSpan[];
}

export interface PipeLogLagEntry {
  kind: "lag";
  id: string;
  skippedFrames: number;
}

export type PipeLogEntry = PipeLogLineEntry | PipeLogLagEntry;

export interface PipeLogState {
  entries: PipeLogEntry[];
  lineCount: number;
  lastSeq: number;
  eof: boolean;
  totalFrames: number | null;
  nextLagId: number;
}

export interface FilteredPipeResult {
  entries: PipeLogEntry[];
  matchCount: number;
  regexError: string | null;
}

export function createInitialPipeLogState(): PipeLogState {
  return {
    entries: [],
    lineCount: 0,
    lastSeq: 0,
    eof: false,
    totalFrames: null,
    nextLagId: 1,
  };
}

function buildLineEntry(frame: PipeFrame): PipeLogLineEntry {
  const spans = parseAnsiLine(frame.text);
  const plain = spans.map((s) => s.text).join("");
  return {
    kind: "line",
    seq: frame.seq,
    tsMs: frame.ts_ms,
    plain,
    spans,
  };
}

function trimToMaxLines(
  entries: PipeLogEntry[],
  lineCount: number,
  maxLines: number,
): { entries: PipeLogEntry[]; lineCount: number } {
  const safeMax = Math.max(1, maxLines);
  let remainingLines = lineCount;
  let dropIdx = 0;

  while (dropIdx < entries.length && remainingLines > safeMax) {
    if (entries[dropIdx].kind === "line") {
      remainingLines -= 1;
    }
    dropIdx += 1;
  }

  // Avoid keeping orphaned lag banners ahead of the earliest surviving line.
  while (dropIdx < entries.length && entries[dropIdx].kind === "lag" && remainingLines > 0) {
    dropIdx += 1;
  }

  let trimmed = dropIdx > 0 ? entries.slice(dropIdx) : entries;

  // Bound lag entries independently so repeated lag events cannot grow memory unbounded.
  let lagCount = 0;
  for (const entry of trimmed) {
    if (entry.kind === "lag") lagCount += 1;
  }
  if (lagCount > MAX_LAG_BANNERS) {
    let toDrop = lagCount - MAX_LAG_BANNERS;
    trimmed = trimmed.filter((entry) => {
      if (entry.kind === "lag" && toDrop > 0) {
        toDrop -= 1;
        return false;
      }
      return true;
    });
  }

  return { entries: trimmed, lineCount: remainingLines };
}

export function applyPipeBacklog(
  payload: { frames: PipeFrame[]; last_seq: number; eof: boolean },
  maxLines = DEFAULT_PIPE_BUFFER_LINES,
): PipeLogState {
  const rawEntries: PipeLogEntry[] = payload.frames.map(buildLineEntry);
  const { entries, lineCount } = trimToMaxLines(rawEntries, rawEntries.length, maxLines);
  const maxFrameSeq =
    payload.frames.length > 0 ? payload.frames[payload.frames.length - 1].seq : 0;
  const lastSeq = Math.max(payload.last_seq, maxFrameSeq);

  return {
    entries,
    lineCount,
    lastSeq,
    eof: payload.eof,
    totalFrames: payload.eof ? lastSeq : null,
    nextLagId: 1,
  };
}

export function applyPipeChunk(
  prev: PipeLogState,
  frames: PipeFrame[],
  maxLines = DEFAULT_PIPE_BUFFER_LINES,
): PipeLogState {
  if (frames.length === 0) return prev;

  let nextLastSeq = prev.lastSeq;
  const appended: PipeLogEntry[] = [];
  for (const frame of frames) {
    if (frame.seq <= nextLastSeq) continue;
    nextLastSeq = frame.seq;
    appended.push(buildLineEntry(frame));
  }

  if (appended.length === 0) return prev;

  const combined = [...prev.entries, ...appended];
  const { entries, lineCount } = trimToMaxLines(
    combined,
    prev.lineCount + appended.length,
    maxLines,
  );

  return {
    ...prev,
    entries,
    lineCount,
    lastSeq: nextLastSeq,
  };
}

export function applyPipeLagged(
  prev: PipeLogState,
  skippedFrames: number,
  maxLines = DEFAULT_PIPE_BUFFER_LINES,
): PipeLogState {
  const lagEntry: PipeLogLagEntry = {
    kind: "lag",
    id: `lag-${prev.nextLagId}`,
    skippedFrames,
  };
  const { entries, lineCount } = trimToMaxLines(
    [...prev.entries, lagEntry],
    prev.lineCount,
    maxLines,
  );

  return {
    ...prev,
    entries,
    lineCount,
    nextLagId: prev.nextLagId + 1,
  };
}

export function applyPipeEof(prev: PipeLogState, totalFrames: number): PipeLogState {
  return {
    ...prev,
    eof: true,
    totalFrames,
  };
}

export function filterPipeEntries(
  entries: PipeLogEntry[],
  query: string,
  useRegex: boolean,
): FilteredPipeResult {
  if (query === "") {
    let totalLines = 0;
    for (const entry of entries) {
      if (entry.kind === "line") totalLines += 1;
    }
    return { entries, matchCount: totalLines, regexError: null };
  }

  if (useRegex) {
    let regex: RegExp;
    try {
      regex = new RegExp(query, "i");
    } catch (err) {
      return {
        entries,
        matchCount: 0,
        regexError: err instanceof Error ? err.message : "Invalid regular expression",
      };
    }

    const matched = entries.filter(
      (entry): entry is PipeLogLineEntry => entry.kind === "line" && regex.test(entry.plain),
    );
    return { entries: matched, matchCount: matched.length, regexError: null };
  }

  const needle = query.toLowerCase();
  const matched = entries.filter(
    (entry): entry is PipeLogLineEntry =>
      entry.kind === "line" && entry.plain.toLowerCase().includes(needle),
  );
  return { entries: matched, matchCount: matched.length, regexError: null };
}

export function formatPlainLogExport(entries: PipeLogEntry[]): string {
  const lines: string[] = [];
  for (const entry of entries) {
    if (entry.kind === "line") {
      lines.push(entry.plain);
    }
  }
  return lines.join("\n");
}
