import type { JSX } from "preact";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "preact/hooks";
import type { AnsiStyle } from "../utils/ansi";
import {
  filterPipeEntries,
  formatPlainLogExport,
  type PipeLogEntry,
  type PipeLogState,
} from "../utils/pipeLog";

interface PipeViewProps {
  logState: PipeLogState;
  sessionClosed: boolean;
}

const ROW_HEIGHT_PX = 22;
const LAG_ROW_HEIGHT_PX = 42;
const VIEWPORT_PADDING_Y_PX = 16;
const OVERSCAN_ROWS = 12;
const FALLBACK_VIEWPORT_WIDTH = 720;
const FALLBACK_VIEWPORT_HEIGHT = 420;
const SEARCH_DEBOUNCE_MS = 120;
const BLOB_REVOKE_DELAY_MS = 30_000;

function ansiStyleToCss(style: AnsiStyle): JSX.CSSProperties | undefined {
  const out: JSX.CSSProperties = {};
  let hasAny = false;
  if (style.inverse) {
    out.color = style.bg ?? "var(--pipe-bg)";
    out.backgroundColor = style.fg ?? "var(--pipe-fg)";
    hasAny = true;
  } else {
    if (style.fg) {
      out.color = style.fg;
      hasAny = true;
    }
    if (style.bg) {
      out.backgroundColor = style.bg;
      hasAny = true;
    }
  }
  if (style.bold) {
    out.fontWeight = 700;
    hasAny = true;
  }
  if (style.dim) {
    out.opacity = 0.72;
    hasAny = true;
  }
  if (style.italic) {
    out.fontStyle = "italic";
    hasAny = true;
  }
  if (style.underline) {
    out.textDecoration = "underline";
    hasAny = true;
  }
  return hasAny ? out : undefined;
}

function estimateRowHeight(entry: PipeLogEntry, wrapLines: boolean, charsPerLine: number): number {
  if (entry.kind === "lag") {
    return charsPerLine < 44 ? 60 : LAG_ROW_HEIGHT_PX;
  }
  if (!wrapLines || entry.plain.length <= charsPerLine) {
    return ROW_HEIGHT_PX;
  }
  const visualLines = Math.max(1, Math.ceil(entry.plain.length / Math.max(16, charsPerLine)));
  return visualLines * ROW_HEIGHT_PX;
}

function findOffsetIndex(offsets: number[], targetY: number): number {
  let lo = 0;
  let hi = offsets.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >>> 1;
    if ((offsets[mid] ?? 0) <= targetY) {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  return lo;
}

export function PipeView({ logState, sessionClosed }: PipeViewProps) {
  const [query, setQuery] = useState("");
  const [debouncedQuery, setDebouncedQuery] = useState("");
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
  const lastScrollTopRef = useRef(0);
  const scrollRafRef = useRef<number | null>(null);
  const scrollResetRafRef = useRef<number | null>(null);
  const pendingRevokesRef = useRef<Array<{ timer: number; url: string }>>([]);

  useEffect(() => {
    if (query === "") {
      setDebouncedQuery("");
      return;
    }
    const timer = window.setTimeout(() => setDebouncedQuery(query), SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [query]);

  const filtered = useMemo(
    () => filterPipeEntries(logState.entries, debouncedQuery, useRegex),
    [logState.entries, debouncedQuery, useRegex],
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
      if (!entry) {
        result[i + 1] = result[i] ?? 0;
        continue;
      }
      const cached = cache.get(entry);
      let rowHeight: number;
      if (cached && cached.wrap === wrapLines && cached.cpl === charsPerLine) {
        rowHeight = cached.h;
      } else {
        rowHeight = estimateRowHeight(entry, wrapLines, charsPerLine);
        cache.set(entry, { wrap: wrapLines, cpl: charsPerLine, h: rowHeight });
      }
      result[i + 1] = (result[i] ?? 0) + rowHeight;
    }
    return result;
  }, [filtered.entries, wrapLines, charsPerLine]);

  const totalHeight = offsets[offsets.length - 1] ?? 0;

  const clearScheduledScrollReset = useCallback(() => {
    if (scrollResetRafRef.current !== null) {
      window.cancelAnimationFrame(scrollResetRafRef.current);
      scrollResetRafRef.current = null;
    }
    programmaticScrollRef.current = false;
  }, []);

  const scheduleProgrammaticScrollReset = useCallback(() => {
    if (scrollResetRafRef.current !== null) {
      window.cancelAnimationFrame(scrollResetRafRef.current);
    }
    scrollResetRafRef.current = window.requestAnimationFrame(() => {
      programmaticScrollRef.current = false;
      scrollResetRafRef.current = null;
    });
  }, []);

  useLayoutEffect(
    () => () => {
      clearScheduledScrollReset();
      if (scrollRafRef.current !== null) {
        window.cancelAnimationFrame(scrollRafRef.current);
        scrollRafRef.current = null;
      }
      for (const entry of pendingRevokesRef.current) {
        window.clearTimeout(entry.timer);
        URL.revokeObjectURL(entry.url);
      }
      pendingRevokesRef.current = [];
    },
    [clearScheduledScrollReset],
  );

  // biome-ignore lint/correctness/useExhaustiveDependencies: re-pin on ring-buffer eviction or search swaps even when totalHeight is unchanged
  useEffect(() => {
    const el = viewportRef.current;
    if (!el || !autoScroll) return;
    programmaticScrollRef.current = true;
    const viewHeight = el.clientHeight > 0 ? el.clientHeight : viewportSize.height;
    const nextTop = Math.max(0, Math.max(el.scrollHeight, totalHeight) - viewHeight);
    el.scrollTop = nextTop;
    lastScrollTopRef.current = el.scrollTop;
    setScrollTop(el.scrollTop);
    scheduleProgrammaticScrollReset();
    return () => {
      clearScheduledScrollReset();
    };
  }, [
    autoScroll,
    filtered.entries,
    totalHeight,
    viewportSize.height,
    clearScheduledScrollReset,
    scheduleProgrammaticScrollReset,
  ]);

  const effectiveHeight = viewportSize.height > 0 ? viewportSize.height : FALLBACK_VIEWPORT_HEIGHT;
  const maxScroll = Math.max(0, totalHeight - effectiveHeight);
  const clampedScrollTop = Math.max(0, Math.min(scrollTop - VIEWPORT_PADDING_Y_PX / 2, maxScroll));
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

  function handleScroll(ev: JSX.TargetedEvent<HTMLDivElement>) {
    const el = ev.currentTarget;
    const nextScrollTop = el.scrollTop;
    if (scrollRafRef.current === null) {
      scrollRafRef.current = window.requestAnimationFrame(() => {
        scrollRafRef.current = null;
        setScrollTop(el.scrollTop);
      });
    }
    const prevScrollTop = lastScrollTopRef.current;
    lastScrollTopRef.current = nextScrollTop;
    if (programmaticScrollRef.current) return;

    if (el.scrollHeight <= el.clientHeight) return;
    const distanceFromBottom = el.scrollHeight - nextScrollTop - el.clientHeight;
    if (distanceFromBottom > 32 && nextScrollTop < prevScrollTop && autoScroll) {
      setAutoScroll(false);
    } else if (distanceFromBottom <= 8 && nextScrollTop > prevScrollTop && !autoScroll) {
      setAutoScroll(true);
    }
  }

  function jumpToLive() {
    setAutoScroll(true);
    const el = viewportRef.current;
    if (!el) return;
    programmaticScrollRef.current = true;
    el.scrollTop = el.scrollHeight;
    lastScrollTopRef.current = el.scrollTop;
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
    }, BLOB_REVOKE_DELAY_MS);
    pendingRevokesRef.current.push(entry);
  }

  const latestLag = useMemo(() => {
    for (let i = logState.entries.length - 1; i >= 0; i -= 1) {
      const entry = logState.entries[i];
      if (entry?.kind === "lag") return entry;
    }
    return null;
  }, [logState.entries]);

  const matchLabel = filtered.regexError
    ? `Invalid regex: ${filtered.regexError}`
    : debouncedQuery !== ""
      ? `${filtered.matchCount.toLocaleString()} ${filtered.matchCount === 1 ? "match" : "matches"}`
      : `${logState.lineCount.toLocaleString()} ${logState.lineCount === 1 ? "line" : "lines"}`;

  return (
    <section class="pipe-shell" aria-label="Live terminal logs">
      <div class="pipe-toolbar">
        <div class="pipe-search-group">
          <input
            type="search"
            class="pipe-search-input"
            aria-label="Search logs"
            aria-invalid={filtered.regexError !== null}
            aria-describedby="pipe-match-status"
            placeholder="Search logs…"
            value={query}
            onInput={(ev) => setQuery(ev.currentTarget.value)}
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
            id="pipe-match-status"
            class={`pipe-match-count ${filtered.regexError ? "error" : ""}`}
            aria-live={debouncedQuery !== "" || filtered.regexError ? "polite" : "off"}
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

      <div class="sr-only" aria-live="polite">
        {latestLag
          ? `Skipped ${latestLag.skippedFrames.toLocaleString()} lines due to slow connection (event ${latestLag.id})`
          : ""}
      </div>

      <div class="pipe-viewport-wrap">
        <div
          ref={viewportRef}
          // biome-ignore lint/a11y/noNoninteractiveTabindex: scrollable log viewport must be keyboard-focusable (WCAG 2.1.1)
          tabIndex={0}
          class={`pipe-viewport ${wrapLines ? "wrap" : "nowrap"}`}
          role="log"
          aria-live="off"
          aria-label="Piped log output"
          onScroll={handleScroll}
        >
          {filtered.entries.length === 0 ? (
            <div class="pipe-empty">
              {debouncedQuery !== "" ? (
                "No matching log lines."
              ) : logState.eof ? (
                "Stream ended with no output."
              ) : (
                <>
                  <div>Waiting for piped stdin output…</div>
                  <div class="pipe-empty-hint">
                    Pipe any command into lanpipe (e.g. npm run dev 2&gt;&amp;1 | lanpipe) to stream
                    live logs here.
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
                    <div key={entry.id} class="pipe-lag-row">
                      <span aria-hidden="true">⚠ </span>
                      Skipped {entry.skippedFrames.toLocaleString()} lines due to slow connection
                    </div>
                  );
                }

                return (
                  <div key={entry.seq} class="pipe-row">
                    {entry.spans.map((span) => {
                      const css = ansiStyleToCss(span.style);
                      return css ? (
                        <span key={`${entry.seq}:${span.offset}`} style={css}>
                          {span.text}
                        </span>
                      ) : (
                        <span key={`${entry.seq}:${span.offset}`}>{span.text}</span>
                      );
                    })}
                  </div>
                );
              })}
            </div>
          )}
        </div>

        {!autoScroll && filtered.entries.length > 0 && (
          <button type="button" class="btn btn-primary pipe-jump-btn" onClick={jumpToLive}>
            Jump to live <span aria-hidden="true">↓</span>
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
