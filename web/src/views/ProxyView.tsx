import { useEffect, useRef, useState } from "preact/hooks";
import type { ProxySummary } from "../api/client";
import { copyText } from "../utils/clipboard";

interface ProxyViewProps {
  proxies: ProxySummary[];
  sessionClosed: boolean;
}

/**
 * Formats the dedicated LAN preview URL for a reverse-proxied upstream port (`ADR-001`),
 * preserving IPv6 bracket notation cleanly.
 */
export function buildProxyUrl(
  lanPort: number,
  loc: Pick<Location, "protocol" | "hostname"> = window.location,
): string {
  const protocol = loc.protocol === "https:" ? "https:" : "http:";
  const rawHost = loc.hostname || "localhost";
  const host =
    rawHost.includes(":") && !rawHost.startsWith("[") ? `[${rawHost}]` : rawHost;
  return `${protocol}//${host}:${lanPort}/`;
}

export function ProxyView({ proxies, sessionClosed }: ProxyViewProps) {
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [fallbackUrl, setFallbackUrl] = useState<string | null>(null);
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
    if (fallbackUrl === null) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        setFallbackUrl(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [fallbackUrl]);

  useEffect(() => {
    if (fallbackUrl !== null && fallbackRef.current) {
      fallbackRef.current.focus();
      fallbackRef.current.select();
      fallbackRef.current.setSelectionRange(0, fallbackUrl.length);
    }
  }, [fallbackUrl]);

  async function handleCopy(key: string, url: string) {
    const ok = await copyText(url);
    if (ok) {
      setCopiedKey(key);
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
      copyTimerRef.current = window.setTimeout(() => {
        copyTimerRef.current = null;
        setCopiedKey((current) => (current === key ? null : current));
      }, 1500);
    } else {
      setFallbackUrl(url);
    }
  }

  return (
    <div>
      <h2 class="section-title">Localhost Previews</h2>

      {proxies.length === 0 ? (
        <div class="empty-state">No localhost services are currently proxied in this session.</div>
      ) : (
        <div class="proxy-grid">
          {proxies.map((proxy) => {
            const key = `${proxy.name}-${proxy.lan_port}`;
            const url = buildProxyUrl(proxy.lan_port);
            return (
              <article class="card proxy-card" key={key}>
                <div class="proxy-card-header">
                  <div>
                    <h3 class="proxy-title">{proxy.name}</h3>
                    <div class="proxy-meta">localhost:{proxy.upstream_port}</div>
                  </div>
                  <span
                    class={`proxy-badge ${proxy.online ? "online" : "offline"}`}
                    aria-live="polite"
                  >
                    <span class="proxy-badge-dot" aria-hidden="true" />
                    <span class="sr-only">{proxy.name}: </span>
                    {proxy.online ? "Online" : "Offline"}
                  </span>
                </div>

                <code class="proxy-url">{url}</code>

                <div class="proxy-actions">
                  {sessionClosed ? (
                    <button type="button" class="btn btn-primary" disabled>
                      Open Preview ↗
                    </button>
                  ) : (
                    <a
                      class="btn btn-primary"
                      href={url}
                      target="_blank"
                      rel="noopener noreferrer"
                    >
                      Open Preview ↗
                    </a>
                  )}
                  <button
                    type="button"
                    class="btn btn-secondary"
                    onClick={() => void handleCopy(key, url)}
                  >
                    {copiedKey === key ? "Copied ✓" : "Copy URL"}
                  </button>
                </div>
              </article>
            );
          })}
        </div>
      )}

      {fallbackUrl !== null && (
        <div class="copy-fallback-toast" role="dialog" aria-label="Manual copy fallback">
          <div style="display:flex;justify-content:space-between;align-items:center;gap:0.5rem;">
            <strong>Tap Copy</strong>
            <button
              type="button"
              class="btn btn-secondary"
              onClick={() => setFallbackUrl(null)}
            >
              Close
            </button>
          </div>
          <textarea ref={fallbackRef} readOnly value={fallbackUrl} />
        </div>
      )}
    </div>
  );
}
