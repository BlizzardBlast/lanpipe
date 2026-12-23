import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import { copyText } from "./clipboard";

export interface CopyFeedbackState {
  copiedKey: string | null;
  fallbackText: string | null;
  copy: (key: string, text: string) => Promise<void>;
  dismissFallback: () => void;
}

/**
 * Shared clipboard feedback hook (`CR-P2-002`) supporting plain-HTTP fallback
 * (`FR-5.2`), unmount timer cleanup, and Escape-key dismissal.
 */
export function useCopyFeedback(resetMs = 1500): CopyFeedbackState {
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [fallbackText, setFallbackText] = useState<string | null>(null);
  const timerRef = useRef<number | null>(null);
  const triggerRef = useRef<HTMLElement | null>(null);

  const dismissFallback = useCallback(() => {
    setFallbackText(null);
    const target = triggerRef.current;
    triggerRef.current = null;
    if (target?.isConnected) {
      target.focus();
    }
  }, []);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    if (fallbackText === null) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        dismissFallback();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [fallbackText, dismissFallback]);

  async function copy(key: string, text: string): Promise<void> {
    // Capture trigger before `copyText` runs the hidden-textarea `execCommand` fallback,
    // which otherwise shifts `document.activeElement` to `<body>` before the dialog opens.
    if (fallbackText === null) {
      triggerRef.current =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
    }
    const ok = await copyText(text);
    if (ok) {
      triggerRef.current = null;
      setCopiedKey(key);
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
      timerRef.current = window.setTimeout(() => {
        timerRef.current = null;
        setCopiedKey((current) => (current === key ? null : current));
      }, resetMs);
    } else {
      setFallbackText(text);
    }
  }

  return {
    copiedKey,
    fallbackText,
    copy,
    dismissFallback,
  };
}
