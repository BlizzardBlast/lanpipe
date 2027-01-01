import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import { copyText } from "./clipboard";

export interface CopyFeedbackState {
  copiedKey: string | null;
  fallbackText: string | null;
  copy: (key: string, text: string) => Promise<void>;
  dismissFallback: () => void;
}

/**
 * Shared clipboard feedback hook supporting plain-HTTP fallback,
 * unmount timer/state cleanup, and focus restoration.
 */
export function useCopyFeedback(resetMs = 1500): CopyFeedbackState {
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [fallbackText, setFallbackText] = useState<string | null>(null);
  const timerRef = useRef<number | null>(null);
  const triggerRef = useRef<HTMLElement | null>(null);
  const fallbackOpenRef = useRef(false);
  const mountedRef = useRef(true);
  const copySeqRef = useRef(0);

  const dismissFallback = useCallback(() => {
    fallbackOpenRef.current = false;
    setFallbackText(null);
    const target = triggerRef.current;
    triggerRef.current = null;
    if (target?.isConnected) {
      target.focus();
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
      }
    };
  }, []);

  const copy = useCallback(
    async (key: string, text: string): Promise<void> => {
      const seq = ++copySeqRef.current;
      // Capture trigger before `copyText` runs the hidden-textarea `execCommand` fallback,
      // which otherwise shifts `document.activeElement` to `<body>` before the dialog opens.
      if (!fallbackOpenRef.current) {
        triggerRef.current =
          document.activeElement instanceof HTMLElement ? document.activeElement : null;
      }
      const ok = await copyText(text);
      if (!mountedRef.current || seq !== copySeqRef.current) return;
      if (ok) {
        triggerRef.current = null;
        setCopiedKey(key);
        if (timerRef.current !== null) {
          window.clearTimeout(timerRef.current);
        }
        timerRef.current = window.setTimeout(() => {
          timerRef.current = null;
          if (mountedRef.current) {
            setCopiedKey((current) => (current === key ? null : current));
          }
        }, resetMs);
      } else {
        if (timerRef.current !== null) {
          window.clearTimeout(timerRef.current);
          timerRef.current = null;
        }
        setCopiedKey(null);
        fallbackOpenRef.current = true;
        setFallbackText(text);
      }
    },
    [resetMs],
  );

  return {
    copiedKey,
    fallbackText,
    copy,
    dismissFallback,
  };
}
