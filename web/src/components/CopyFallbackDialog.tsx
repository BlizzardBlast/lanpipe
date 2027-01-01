import { useEffect, useId, useRef } from "preact/hooks";

interface CopyFallbackDialogProps {
  text: string | null;
  onClose: () => void;
}

/**
 * Accessible manual copy dialog shown when browsers restrict clipboard APIs
 * on plain-HTTP LAN origins (`FR-5.2`).
 */
export function CopyFallbackDialog({ text, onClose }: CopyFallbackDialogProps) {
  const titleId = useId();
  const descId = useId();
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const closeBtnRef = useRef<HTMLButtonElement | null>(null);
  const onCloseRef = useRef(onClose);

  useEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);

  useEffect(() => {
    if (text === null) return;
    const prevOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    if (textareaRef.current) {
      textareaRef.current.focus();
      textareaRef.current.select();
      textareaRef.current.setSelectionRange(0, text.length);
    }

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onCloseRef.current();
        return;
      }
      if (e.key === "Tab") {
        const focusables = [closeBtnRef.current, textareaRef.current].filter(
          (el): el is HTMLButtonElement | HTMLTextAreaElement => el !== null,
        );
        if (focusables.length < 2) return;
        const first = focusables[0];
        const last = focusables[focusables.length - 1];
        if (!first || !last) return;
        const active = document.activeElement as HTMLButtonElement | HTMLTextAreaElement | null;
        if (!active || !focusables.includes(active)) {
          e.preventDefault();
          (e.shiftKey ? last : first).focus();
        } else if (e.shiftKey && active === first) {
          e.preventDefault();
          last.focus();
        } else if (!e.shiftKey && active === last) {
          e.preventDefault();
          first.focus();
        }
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.body.style.overflow = prevOverflow;
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [text]);

  if (text === null) {
    return null;
  }

  return (
    <div class="copy-fallback-backdrop">
      <button
        type="button"
        class="copy-fallback-scrim"
        tabIndex={-1}
        aria-hidden="true"
        onClick={onClose}
      />
      <div
        class="copy-fallback-toast"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={descId}
      >
        <div class="copy-fallback-header">
          <h2 id={titleId} class="copy-fallback-title">
            Tap Copy
          </h2>
          <button ref={closeBtnRef} type="button" class="btn btn-secondary" onClick={onClose}>
            Close
          </button>
        </div>
        <p id={descId} class="copy-fallback-hint">
          Clipboard access is restricted on HTTP. Select and copy below.
        </p>
        <textarea
          ref={textareaRef}
          readOnly
          aria-label="Text to copy"
          value={text}
          onClick={(e) => {
            e.currentTarget.select();
            e.currentTarget.setSelectionRange(0, e.currentTarget.value.length);
          }}
          onFocus={(e) => {
            e.currentTarget.select();
            e.currentTarget.setSelectionRange(0, e.currentTarget.value.length);
          }}
        />
      </div>
    </div>
  );
}
