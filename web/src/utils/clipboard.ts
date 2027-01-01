export async function copyText(text: string): Promise<boolean> {
  // 1. Modern Clipboard API (works on HTTPS / localhost secure contexts)
  if (
    typeof navigator !== "undefined" &&
    typeof navigator.clipboard?.writeText === "function" &&
    typeof window !== "undefined" &&
    window.isSecureContext
  ) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Fall through to plain-HTTP fallback
    }
  }

  // 2. Fallback for plain http://192.168.x.x on iOS Safari & Android Chrome
  if (typeof document === "undefined" || !document.body) {
    return false;
  }

  const prevActive = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const el = document.createElement("textarea");
  el.value = text;
  el.setAttribute("readonly", "");
  el.setAttribute("aria-hidden", "true");
  el.tabIndex = -1;
  el.style.position = "fixed";
  el.style.top = "0";
  el.style.left = "0";
  el.style.width = "1px";
  el.style.height = "1px";
  el.style.pointerEvents = "none";
  el.style.opacity = "0";
  el.style.fontSize = "16px";
  document.body.appendChild(el);
  el.focus({ preventScroll: true });
  el.select();
  el.setSelectionRange(0, text.length); // Required for iOS Safari

  let ok = false;
  try {
    ok = typeof document.execCommand === "function" && document.execCommand("copy");
  } catch {
    ok = false;
  } finally {
    document.body.removeChild(el);
    if (prevActive?.isConnected) {
      prevActive.focus({ preventScroll: true });
    }
  }
  return ok;
}
