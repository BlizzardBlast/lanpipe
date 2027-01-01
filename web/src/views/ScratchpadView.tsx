import { useEffect, useMemo, useState } from "preact/hooks";
import type { ScratchItem } from "../api/ws";
import { CopyFallbackDialog } from "../components/CopyFallbackDialog";
import { formatRelativeTime, tokenizeSafeLinks, utf8ByteLength } from "../utils/format";
import { useCopyFeedback } from "../utils/useCopyFeedback";

interface ScratchpadViewProps {
  items: ScratchItem[];
  maxItemBytes: number;
  readOnly: boolean;
  sessionClosed: boolean;
  actionsDisabled: boolean;
  error: string | null;
  draft?: string;
  onDraftChange?: (next: string) => void;
  onAdd: (text: string) => boolean;
  onDelete: (id: string) => void;
}

export function ScratchpadView({
  items,
  maxItemBytes,
  readOnly,
  sessionClosed,
  actionsDisabled,
  error,
  draft: controlledDraft,
  onDraftChange,
  onAdd,
  onDelete,
}: ScratchpadViewProps) {
  const [localDraft, setLocalDraft] = useState("");
  const draft = controlledDraft ?? localDraft;
  const setDraft = onDraftChange ?? setLocalDraft;
  const [nowMs, setNowMs] = useState(() => Date.now());
  const { copiedKey, fallbackText, copy, dismissFallback } = useCopyFeedback();

  const hasItems = items.length > 0;
  useEffect(() => {
    if (!hasItems) return;
    setNowMs(Date.now());
    const id = window.setInterval(() => setNowMs(Date.now()), 30_000);
    return () => window.clearInterval(id);
  }, [hasItems]);

  const draftBytes = useMemo(() => utf8ByteLength(draft), [draft]);
  const isOverLimit = draftBytes > maxItemBytes;
  const canSubmit = !readOnly && !actionsDisabled && draft.trim().length > 0 && !isOverLimit;

  function handleSubmit() {
    if (!canSubmit) return;
    if (onAdd(draft)) {
      setDraft("");
    }
  }

  const ordered = useMemo(
    () =>
      [...items].reverse().map((item) => ({
        item,
        segments: tokenizeSafeLinks(item.text),
      })),
    [items],
  );

  return (
    <div>
      <h2 class="section-title">Ephemeral Scratchpad</h2>

      {error && (
        <div class="banner error banner-inline" role="alert">
          {error}
        </div>
      )}

      {!readOnly && (
        <div class="card composer">
          <textarea
            aria-label="New scratchpad note"
            aria-invalid={isOverLimit}
            aria-describedby="scratchpad-byte-counter"
            placeholder="Paste a snippet, command, or URL… (Ctrl/Cmd + Enter to send)"
            value={draft}
            disabled={sessionClosed}
            onInput={(e) => setDraft(e.currentTarget.value)}
            onKeyDown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                e.preventDefault();
                handleSubmit();
              }
            }}
          />
          <div class="composer-footer">
            <span id="scratchpad-byte-counter" class={`byte-counter ${isOverLimit ? "over" : ""}`}>
              {draftBytes.toLocaleString()} / {maxItemBytes.toLocaleString()} bytes
            </span>
            <button
              type="button"
              class="btn btn-primary"
              disabled={!canSubmit}
              onClick={handleSubmit}
            >
              Send
            </button>
          </div>
        </div>
      )}

      {ordered.length === 0 ? (
        <div class="empty-state">
          No notes yet. Snippets stay strictly in memory and vanish when the session ends.
        </div>
      ) : (
        <div class="card-list">
          {ordered.map(({ item, segments }) => {
            const relTime = formatRelativeTime(item.ts, nowMs);
            return (
              <article class="card" key={item.id}>
                <div class="note-header">
                  <div class="note-meta">
                    <span class="note-author">{item.author}</span>
                    {relTime && (
                      <>
                        <span aria-hidden="true">·</span>
                        <span>{relTime}</span>
                      </>
                    )}
                  </div>
                  <div class="note-actions">
                    <button
                      type="button"
                      class="btn btn-secondary"
                      aria-label={
                        copiedKey === item.id ? "Copied note" : `Copy note from ${item.author}`
                      }
                      onClick={() => void copy(item.id, item.text)}
                    >
                      {copiedKey === item.id ? (
                        <>
                          Copied <span aria-hidden="true">✓</span>
                        </>
                      ) : (
                        "Copy"
                      )}
                    </button>
                    {!readOnly && (
                      <button
                        type="button"
                        class="btn btn-danger"
                        aria-label={`Delete note from ${item.author}`}
                        disabled={actionsDisabled}
                        onClick={() => onDelete(item.id)}
                      >
                        Delete
                      </button>
                    )}
                  </div>
                </div>
                <pre class="note-body">
                  {segments.map((seg) =>
                    seg.kind === "link" ? (
                      <a
                        key={`${item.id}:${seg.offset}`}
                        href={seg.href}
                        target="_blank"
                        rel="noopener noreferrer"
                      >
                        {seg.value}
                      </a>
                    ) : (
                      <span key={`${item.id}:${seg.offset}`}>{seg.value}</span>
                    ),
                  )}
                </pre>
              </article>
            );
          })}
        </div>
      )}

      <span class="sr-only" aria-live="polite">
        {copiedKey ? `Note ${copiedKey} copied to clipboard` : ""}
      </span>
      <span class="sr-only" aria-live="polite">
        {!readOnly && isOverLimit
          ? `Note exceeds maximum size of ${maxItemBytes.toLocaleString()} bytes`
          : ""}
      </span>

      <CopyFallbackDialog text={fallbackText} onClose={dismissFallback} />
    </div>
  );
}
