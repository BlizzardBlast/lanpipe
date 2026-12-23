import type { JSX } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import type { AnsiStyle } from "../utils/ansi";
import {
  filterPipeEntries,
  formatPlainLogExport,
  type PipeLogEntry,
  type PipeLogState,
} from "../utils/pipeLog";

export interface PipeViewProps {
  logState: PipeLogState;
  sessionClosed: boolean;
}

const ROW_HEIGHT_PX = 22;
const LAG_ROW_HEIGHT_PX = 34;
const OVERSCAN_ROWS = 12;
const FALLBACK_VIEWPORT_HEIGHT = 600;
const FALLBACK_VIEWPORT_WIDTH = 720;

function ansiStyleToCss(style: AnsiStyle): JSX.CSSProperties | undefined {
  const hasAny =
    style.fg !== undefined ||
    style.bg !== undefined ||
    style.bold ||
    style.dim ||
    style.italic ||
    style.underline ||
    style.inverse;
  if (!hasAny) return undefined;

  const css: JSX.CSSProperties = {};
  const fg = style.inverse ? (style.bg ?? "var(--pipe-bg)") : style.fg;
  const bg = style.inverse ? (style.fg ?? "var(--pipe-fg)") : style.bg;

  if (fg) css.color = fg;
  if (bg) css.backgroundColor = bg;
  if (style.bold) css.fontWeight = "700";
  if (style.dim) css.opacity = "0.7";
  if (style.italic) css.fontStyle = "italic";
  if (style.underline) css.textDecoration = "underline";
  return css;
}

function estimateRowHeight(
  entry: PipeLogEntry,
  wrapLines: boolean,
  charsPerLine: number,
): number {
  if (entry.kind === "lag") {
    return LAG_ROW_HEIGHT_PX;
  }
  if (!wrapLines) {
    return ROW_HEIGHT_PX;
  }
  const lines = Math.max(1, Math.ceil(Math.max(1, entry.plain.length) / charsPerLine));
  return lines * ROW_HEIGHT_PX;
}

function findOffsetIndex(offsets: number[], targetPx: number): number {
  let lo = 0;
  let hi = offsets.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >>> 1;
    if (offsets[mid] <= targetPx) {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  return lo;
}

export function PipeView({ logState, sessionClosed }: PipeViewProps) {
  const [query, setQuery] = useState("");
  const [useRegex, setUseRegex] = useState(false);
  const [wrapLines, setWrapLines] = useState(false);
  const [autoScroll, setAutoScroll] = useState(true);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportSize, setViewportSize] = useState({
    width: FALLBACK_VIEWPORT_WIDTH,
    height: FALLBACK_VIEWPORT_HEIGHT,
  });

  const viewportRef = useRef<HTMLDivElement | null>(null);
  const programmaticScrollRef = useRef(false);
  const scrollResetTimerRef = useRef<number | null>(null);
  const pendingRevokesRef = useRef<Array<{ timer: number; url: string }>>([]);

  const filtered = useMemo(
    () => filterPipeEntries(logState.entries, query, useRegex),
    [logState.entries, query, useRegex],
  );

  useEffect(() => {
    const el = viewportRef.current;
    if (!el) return;

    const measure = () => {
      const width = el.clientWidth > 0 ? el.clientWidth : FALLBACK_VIEWPORT_WIDTH;
      const height = el.clientHeight > 0 ? el.clientHeight : FALLBACK_VIEWPORT_HEIGHT;
      setViewportSize((prev) =>
        prev.width === width && prev.height === height ? prev : { width, height },
      );
    };

    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const charsPerLine = Math.max(24, Math.floor((viewportSize.width - 28) / 7.8));

  const rowHeightCacheRef = useRef(
    new WeakMap<PipeLogEntry, { wrap: boolean; cpl: number; h: number }>(),
  );

  const offsets = useMemo(() => {
    const cache = rowHeightCacheRef.current;
    const result = new Array<number>(filtered.entries.length + 1);
    result[0] = 0;
    for (let i = 0; i < filtered.entries.length; i += 1) {
      const entry = filtered.entries[i];
      const cached = cache.get(entry);
      let rowHeight: number;
      if (cached && cached.wrap === wrapLines && cached.cpl === charsPerLine) {
        rowHeight = cached.h;
      } else {
        rowHeight = estimateRowHeight(entry, wrapLines, charsPerLine);
        cache.set(entry, { wrap: wrapLines, cpl: charsPerLine, h: rowHeight });
      }
      result[i + 1] = result[i] + rowHeight;
    }
    return result;
  }, [filtered.entries, wrapLines, charsPerLine]);

  const totalHeight = offsets[offsets.length - 1] ?? 0;

  function clearScheduledScrollReset() {
    if (scrollResetTimerRef.current !== null) {
      window.clearTimeout(scrollResetTimerRef.current);
      scrollResetTimerRef.current = null;
    }
    programmaticScrollRef.current = false;
  }

  function scheduleProgrammaticScrollReset() {
    if (scrollResetTimerRef.current !== null) {
      window.clearTimeout(scrollResetTimerRef.current);
    }
    scrollResetTimerRef.current = window.setTimeout(() => {
      programmaticScrollRef.current = false;
      scrollResetTimerRef.current = null;
    }, 0);
  }

  useEffect(
    () => () => {
      clearScheduledScrollReset();
      for (const entry of pendingRevokesRef.current) {
        window.clearTimeout(entry.timer);
        URL.revokeObjectURL(entry.url);
      }
      pendingRevokesRef.current = [];
    },
    [],
  );

  useEffect(() => {
    const el = viewportRef.current;
    if (!el || !autoScroll) return;
    programmaticScrollRef.current = true;
    const nextTop = Math.max(0, Math.max(el.scrollHeight, totalHeight) - el.clientHeight);
    el.scrollTop = nextTop;
    setScrollTop(el.scrollTop);
    scheduleProgrammaticScrollReset();
    return () => {
      clearScheduledScrollReset();
    };
  }, [autoScroll, filtered.entries, totalHeight, wrapLines]);

  const effectiveHeight = viewportSize.height > 0 ? viewportSize.height : FALLBACK_VIEWPORT_HEIGHT;
  const maxScroll = Math.max(0, totalHeight - effectiveHeight);
  const clampedScrollTop = Math.min(scrollTop, maxScroll);
  const overscanPx = OVERSCAN_ROWS * ROW_HEIGHT_PX;

  const startIdx =
    filtered.entries.length === 0
      ? 0
      : Math.min(
          filtered.entries.length,
          findOffsetIndex(offsets, Math.max(0, clampedScrollTop - overscanPx)),
        );
  const endIdx =
    filtered.entries.length === 0
      ? 0
      : Math.min(
          filtered.entries.length,
          findOffsetIndex(offsets, clampedScrollTop + effectiveHeight + overscanPx) + 1,
        );

  const paddingTop = offsets[startIdx] ?? 0;
  const paddingBottom = Math.max(0, totalHeight - (offsets[endIdx] ?? totalHeight));
  const visibleEntries = filtered.entries.slice(startIdx, endIdx);

  function handleScroll(ev: Event) {
    const el = ev.currentTarget as HTMLDivElement;
    setScrollTop(el.scrollTop);
    if (programmaticScrollRef.current) return;

    if (el.scrollHeight <= el.clientHeight) return;
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
    if (distanceFromBottom > 32 && autoScroll) {
      setAutoScroll(false);
    } else if (distanceFromBottom <= 8 && !autoScroll) {
      setAutoScroll(true);
    }
  }

  function jumpToLive() {
    setAutoScroll(true);
    const el = viewportRef.current;
    if (!el) return;
    programmaticScrollRef.current = true;
    el.scrollTop = el.scrollHeight;
    setScrollTop(el.scrollTop);
    scheduleProgrammaticScrollReset();
  }

  function handleDownloadLog() {
    const content = formatPlainLogExport(logState.entries);
    const blob = new Blob([content], { type: "text/plain;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = "lanpipe.log";
    document.body.appendChild(link);
    link.click();
    document.body.removeChild(link);
    const entry = {
      timer: 0,
      url,
    };
    entry.timer = window.setTimeout(() => {
      URL.revokeObjectURL(url);
      pendingRevokesRef.current = pendingRevokesRef.current.filter((item) => item !== entry);
    }, 1000);
    pendingRevokesRef.current.push(entry);
  }

  const matchLabel = filtered.regexError
    ? `Invalid regex: ${filtered.regexError}`
    : query !== ""
      ? `${filtered.matchCount} ${filtered.matchCount === 1 ? "match" : "matches"}`
      : `${logState.lineCount.toLocaleString("en-US")} ${logState.lineCount === 1 ? "line" : "lines"}`;

  return (
    <section class="pipe-shell" aria-label="Live terminal logs">
      <div class="pipe-toolbar">
        <div class="pipe-search-group">
          <input
            type="search"
            class="pipe-search-input"
            aria-label="Search logs"
            placeholder="Search logs…"
            value={query}
            onInput={(ev) => setQuery((ev.currentTarget as HTMLInputElement).value)}
          />
          <button
            type="button"
            class={`icon-btn pipe-toggle ${useRegex ? "active" : ""}`}
            aria-label="Toggle regular expression search"
            aria-pressed={useRegex}
            onClick={() => setUseRegex((v) => !v)}
          >
            .*
          </button>
          <span
            class={`pipe-match-count ${filtered.regexError ? "error" : ""}`}
            aria-live={query !== "" || filtered.regexError ? "polite" : "off"}
          >
            {matchLabel}
          </span>
        </div>

        <div class="pipe-toolbar-actions">
          <button
            type="button"
            class={`icon-btn pipe-toggle ${wrapLines ? "active" : ""}`}
            aria-pressed={wrapLines}
            onClick={() => setWrapLines((v) => !v)}
          >
            Wrap lines
          </button>
          <button
            type="button"
            class={`icon-btn pipe-toggle ${autoScroll ? "active" : ""}`}
            aria-pressed={autoScroll}
            onClick={() => {
              if (autoScroll) {
                setAutoScroll(false);
              } else {
                jumpToLive();
              }
            }}
          >
            Auto-scroll
          </button>
          <button
            type="button"
            class="btn btn-secondary"
            disabled={logState.lineCount === 0}
            onClick={handleDownloadLog}
          >
            Download .log
          </button>
        </div>
      </div>

      <div class="pipe-viewport-wrap">
        <div
          ref={viewportRef}
          class={`pipe-viewport ${wrapLines ? "wrap" : "nowrap"}`}
          role="log"
          aria-label="Piped log output"
          onScroll={handleScroll}
        >
          {filtered.entries.length === 0 ? (
            <div class="pipe-empty">
              {query !== "" ? (
                "No matching log lines."
              ) : logState.eof ? (
                "Stream ended with no output."
              ) : (
                <>
                  <div>Waiting for piped stdin output…</div>
                  <div class="pipe-empty-hint">
                    Pipe any command into lanpipe (e.g. npm run dev 2&gt;&amp;1 | lanpipe) to stream live logs here.
                  </div>
                </>
              )}
            </div>
          ) : (
            <div
              class="pipe-spacer"
              style={{
                paddingTop: `${paddingTop}px`,
                paddingBottom: `${paddingBottom}px`,
              }}
            >
              {visibleEntries.map((entry) => {
                if (entry.kind === "lag") {
                  return (
                    <div key={entry.id} class="pipe-lag-row" role="status">
                      ⚠ Skipped {entry.skippedFrames.toLocaleString("en-US")} lines due to slow
                      connection
                    </div>
                  );
                }

                return (
                  <div key={entry.seq} class="pipe-row">
                    {entry.spans.map((span, idx) => {
                      const css = ansiStyleToCss(span.style);
                      return css ? (
                        <span key={idx} style={css}>
                          {span.text}
                        </span>
                      ) : (
                        <span key={idx}>{span.text}</span>
                      );
                    })}
                  </div>
                );
              })}
            </div>
          )}
        </div>

        {!autoScroll && filtered.entries.length > 0 && (
          <button
            type="button"
            class="btn btn-primary pipe-jump-btn"
            onClick={jumpToLive}
          >
            Jump to live ↓
          </button>
        )}
      </div>

      {logState.eof && (
        <div class="pipe-eof-banner" role="status">
          Stream ended (EOF) — logs remain searchable until session closes
          {sessionClosed ? " (session closed)" : ""}
        </div>
      )}
    </section>
  );
}
