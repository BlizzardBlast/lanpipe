import { useEffect, useRef } from "preact/hooks";

interface CopyFallbackDialogProps {
  text: string | null;
  onClose: () => void;
}

/**
 * Accessible manual copy dialog shown when browsers restrict clipboard APIs
 * on plain-HTTP LAN origins (`FR-5.2`, `CR-P2-002`).
 */
export function CopyFallbackDialog({ text, onClose }: CopyFallbackDialogProps) {
  const ref = useRef<HTMLTextAreaElement | null>(null);

  useEffect(() => {
    if (text !== null && ref.current) {
      ref.current.focus();
      ref.current.select();
      ref.current.setSelectionRange(0, text.length);
    }
  }, [text]);

  if (text === null) {
    return null;
  }

  return (
    <div
      class="copy-fallback-toast"
      role="dialog"
      aria-modal="true"
      aria-label="Manual copy fallback"
    >
      <div class="copy-fallback-header">
        <strong>Tap Copy</strong>
        <button type="button" class="btn btn-secondary" onClick={onClose}>
          Close
        </button>
      </div>
      <p class="copy-fallback-hint">
        Clipboard access is restricted on HTTP. Select and copy below.
      </p>
      <textarea ref={ref} readOnly aria-label="Text to copy" value={text} />
    </div>
  );
}
