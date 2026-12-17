import { useEffect, useRef, useState } from "preact/hooks";
import type { ScratchItem } from "../api/ws";
import { copyText } from "../utils/clipboard";
import { formatRelativeTime, tokenizeSafeLinks, utf8ByteLength } from "../utils/format";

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
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [fallbackText, setFallbackText] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const fallbackRef = useRef<HTMLTextAreaElement | null>(null);
  const copyTimerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    if (items.length === 0) return;
    setNowMs(Date.now());
    const id = window.setInterval(() => setNowMs(Date.now()), 30_000);
    return () => window.clearInterval(id);
  }, [items.length]);

  useEffect(() => {
    if (fallbackText === null) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setFallbackText(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [fallbackText]);

  const draftBytes = utf8ByteLength(draft);
  const isOverLimit = draftBytes > maxItemBytes;
  const canSubmit = !readOnly && !actionsDisabled && draft.trim().length > 0 && !isOverLimit;

  useEffect(() => {
    if (fallbackText !== null && fallbackRef.current) {
      fallbackRef.current.focus();
      fallbackRef.current.select();
      fallbackRef.current.setSelectionRange(0, fallbackText.length);
    }
  }, [fallbackText]);

  function handleSubmit() {
    if (!canSubmit) return;
    if (onAdd(draft)) {
      setDraft("");
    }
  }

  async function handleCopy(item: ScratchItem) {
    const ok = await copyText(item.text);
    if (ok) {
      setCopiedId(item.id);
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        copyTimerRef.current = null;
        setCopiedId((current) => (current === item.id ? null : current));
      }, 1500);
    } else {
      setFallbackText(item.text);
    }
  }

  const ordered = [...items].reverse();

  return (
    <div>
      <h2 class="section-title">Ephemeral Scratchpad</h2>

      {error && (
        <div class="banner error" role="alert" style="margin-bottom: 0.75rem; border-radius: 8px;">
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
                    onClick={() => void handleCopy(item)}
                  >
                    {copiedId === item.id ? "Copied ✓" : "Copy"}
                  </button>
                  {!readOnly && (
                    <button
                      type="button"
                      class="btn btn-danger"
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

      {fallbackText !== null && (
        <div class="copy-fallback-toast" role="dialog" aria-label="Manual copy fallback">
          <div style="display:flex;justify-content:space-between;align-items:center;gap:0.5rem;">
            <strong>Tap Copy</strong>
            <button
              type="button"
              class="btn btn-secondary"
              onClick={() => setFallbackText(null)}
            >
              Close
            </button>
          </div>
          <textarea ref={fallbackRef} readOnly value={fallbackText} />
        </div>
      )}
    </div>
  );
}
