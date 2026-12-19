import { useEffect, useState } from "preact/hooks";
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
  onAdd,
  onDelete,
}: ScratchpadViewProps) {
  const [draft, setDraft] = useState("");
  const [nowMs, setNowMs] = useState(() => Date.now());
  const { copiedKey, fallbackText, copy, dismissFallback } = useCopyFeedback();

  useEffect(() => {
    if (items.length === 0) return;
    setNowMs(Date.now());
    const id = window.setInterval(() => setNowMs(Date.now()), 30_000);
    return () => window.clearInterval(id);
  }, [items.length]);

  const draftBytes = utf8ByteLength(draft);
  const isOverLimit = draftBytes > maxItemBytes;
  const canSubmit = !readOnly && !actionsDisabled && draft.trim().length > 0 && !isOverLimit;

  function handleSubmit() {
    if (!canSubmit) return;
    if (onAdd(draft)) {
      setDraft("");
    }
  }

  const ordered = [...items].reverse();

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
            <span class={`byte-counter ${isOverLimit ? "over" : ""}`}>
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
          {ordered.map((item) => (
            <article class="card" key={item.id}>
              <div class="note-header">
                <div class="note-meta">
                  <span class="note-author">{item.author}</span>
                  <span>·</span>
                  <span>{formatRelativeTime(item.ts, nowMs)}</span>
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
                    {copiedKey === item.id ? "Copied ✓" : "Copy"}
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
                {tokenizeSafeLinks(item.text).map((seg, idx) =>
                  seg.kind === "link" ? (
                    <a
                      key={idx}
                      href={seg.href}
                      target="_blank"
                      rel="noopener noreferrer"
                    >
                      {seg.value}
                    </a>
                  ) : (
                    <span key={idx}>{seg.value}</span>
                  ),
                )}
              </pre>
            </article>
          ))}
        </div>
      )}

      <CopyFallbackDialog text={fallbackText} onClose={dismissFallback} />
    </div>
  );
}
