import type { ProxySummary } from "../api/client";
import { CopyFallbackDialog } from "../components/CopyFallbackDialog";
import { useCopyFeedback } from "../utils/useCopyFeedback";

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
  const host = rawHost.includes(":") && !rawHost.startsWith("[") ? `[${rawHost}]` : rawHost;
  return `${protocol}//${host}:${lanPort}/`;
}

export function ProxyView({ proxies, sessionClosed }: ProxyViewProps) {
  const { copiedKey, fallbackText, copy, dismissFallback } = useCopyFeedback();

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
                    <button
                      type="button"
                      class="btn btn-primary"
                      aria-label={`Open ${proxy.name} preview in new tab`}
                      disabled
                    >
                      Open Preview <span aria-hidden="true">↗</span>
                    </button>
                  ) : (
                    <a
                      class="btn btn-primary"
                      href={url}
                      target="_blank"
                      rel="noopener noreferrer"
                      aria-label={`Open ${proxy.name} preview in new tab`}
                    >
                      Open Preview <span aria-hidden="true">↗</span>
                    </a>
                  )}
                  <button
                    type="button"
                    class="btn btn-secondary"
                    aria-label={
                      copiedKey === key
                        ? `Copied URL for ${proxy.name}`
                        : `Copy URL for ${proxy.name}`
                    }
                    onClick={() => void copy(key, url)}
                  >
                    {copiedKey === key ? (
                      <>
                        Copied <span aria-hidden="true">✓</span>
                      </>
                    ) : (
                      "Copy URL"
                    )}
                  </button>
                </div>
              </article>
            );
          })}
        </div>
      )}

      <span class="sr-only" aria-live="polite">
        {copiedKey ? `URL copied to clipboard (${copiedKey})` : ""}
      </span>

      <CopyFallbackDialog text={fallbackText} onClose={dismissFallback} />
    </div>
  );
}
