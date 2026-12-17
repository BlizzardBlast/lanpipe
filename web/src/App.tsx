import { useEffect, useRef, useState } from "preact/hooks";
import {
  ApiError,
  fetchFiles,
  fetchSession,
  type FilesResponse,
  type PrimaryTab,
  type SessionCapabilities,
  type SessionManifest,
} from "./api/client";
import { LanpipeSocket, type ConnectionState, type ScratchItem } from "./api/ws";
import { formatCountdown, utf8ByteLength } from "./utils/format";
import { FilesView } from "./views/FilesView";
import { ScratchpadView } from "./views/ScratchpadView";

export const MAX_SCRATCHPAD_ITEMS = 500;
export const MAX_SCRATCHPAD_TOTAL_BYTES = 5 * 1024 * 1024;

/**
 * Appends a scratchpad item while mirroring the server's FIFO count and UTF-8 byte caps
 * (`MAX_SCRATCHPAD_ITEMS`, `MAX_SCRATCHPAD_TOTAL_BYTES`) and suppressing duplicates.
 */
export function appendBoundedScratchItem(
  prev: ScratchItem[],
  nextItem: ScratchItem,
  maxItems = MAX_SCRATCHPAD_ITEMS,
  maxTotalBytes = MAX_SCRATCHPAD_TOTAL_BYTES,
): ScratchItem[] {
  if (prev.some((item) => item.id === nextItem.id)) {
    return prev;
  }
  const next = [...prev, nextItem];
  let totalBytes = next.reduce((sum, item) => sum + utf8ByteLength(item.text), 0);
  let dropCount = 0;
  while (
    next.length - dropCount > 1 &&
    (next.length - dropCount > maxItems || totalBytes > maxTotalBytes)
  ) {
    totalBytes -= utf8ByteLength(next[dropCount].text);
    dropCount += 1;
  }
  return dropCount > 0 ? next.slice(dropCount) : next;
}

export interface TabDescriptor {
  id: Exclude<PrimaryTab, "recv">;
  label: string;
}

export function enabledTabs(caps: SessionCapabilities): TabDescriptor[] {
  if (caps.recv) return [];
  const tabs: TabDescriptor[] = [];
  if (caps.send || caps.drop) {
    tabs.push({ id: "files", label: "Files" });
  }
  if (caps.pipe_out) {
    tabs.push({ id: "pipe", label: "Logs" });
  }
  if (caps.scratchpad) {
    tabs.push({ id: "scratchpad", label: "Scratchpad" });
  }
  if (caps.proxy) {
    tabs.push({ id: "proxy", label: "Previews" });
  }
  return tabs;
}

export function App() {
  const [session, setSession] = useState<SessionManifest | null>(null);
  const [bootError, setBootError] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<PrimaryTab>("files");
  const [connState, setConnState] = useState<ConnectionState>("reconnecting");
  const [files, setFiles] = useState<FilesResponse>({ shared: [], received: [] });
  const [filesLoading, setFilesLoading] = useState(false);
  const [filesError, setFilesError] = useState<string | null>(null);
  const [scratchItems, setScratchItems] = useState<ScratchItem[]>([]);
  const [scratchError, setScratchError] = useState<string | null>(null);
  const [countdown, setCountdown] = useState<string | null>(null);
  const [theme, setTheme] = useState<"auto" | "light" | "dark">("auto");
  const socketRef = useRef<LanpipeSocket | null>(null);

  useEffect(() => {
    const root = document.documentElement;
    if (theme === "auto") {
      root.removeAttribute("data-theme");
    } else {
      root.setAttribute("data-theme", theme);
    }
  }, [theme]);

  useEffect(() => {
    let cancelled = false;

    async function loadFiles() {
      setFilesLoading(true);
      try {
        const data = await fetchFiles();
        if (!cancelled) {
          setFiles(data);
          setFilesError(null);
        }
      } catch (err) {
        if (!cancelled) {
          setFilesError(err instanceof Error ? err.message : "Failed to load files.");
        }
      } finally {
        if (!cancelled) {
          setFilesLoading(false);
        }
      }
    }

    async function boot() {
      try {
        const manifest = await fetchSession();
        if (cancelled) return;
        setSession(manifest);
        setActiveTab(manifest.primary_tab);
        setBootError(null);

        if (manifest.capabilities.send || manifest.capabilities.drop) {
          void loadFiles();
        }

        let probingSession = false;

        const sock = new LanpipeSocket({
          onStateChange: (next) => {
            if (!cancelled) setConnState(next);
          },
          onMessage: (msg) => {
            if (cancelled) return;
            switch (msg.type) {
              case "scratchpad_sync":
                setScratchItems(msg.payload.items);
                setScratchError(null);
                break;
              case "scratchpad_added":
                setScratchItems((prev) => appendBoundedScratchItem(prev, msg.payload.item));
                setScratchError(null);
                break;
              case "scratchpad_deleted":
                setScratchItems((prev) => prev.filter((i) => i.id !== msg.payload.id));
                break;
              case "error":
                setScratchError(msg.payload.message);
                break;
              case "session_closing":
                setConnState("closed");
                break;
              case "hello":
              case "pong":
                break;
            }
          },
          onDisconnect: () => {
            if (cancelled || probingSession) return;
            probingSession = true;
            void fetchSession()
              .then((fresh) => {
                if (!cancelled) setSession(fresh);
              })
              .catch((err) => {
                if (!cancelled && err instanceof ApiError && err.status === 401) {
                  sock.close();
                  setConnState("closed");
                }
              })
              .finally(() => {
                probingSession = false;
              });
          },
          onReconnected: () => {
            void fetchSession()
              .then((fresh) => {
                if (cancelled) return;
                setSession(fresh);
                if (fresh.capabilities.send || fresh.capabilities.drop) {
                  void loadFiles();
                }
              })
              .catch((err) => {
                if (!cancelled && err instanceof ApiError && err.status === 401) {
                  setConnState("closed");
                  sock.close();
                }
              });
          },
        });
        socketRef.current = sock;
        sock.connect();
      } catch (err) {
        if (cancelled) return;
        if (err instanceof ApiError && err.status === 401) {
          setConnState("closed");
          setBootError("Session ended on host. Scan the new QR code to reconnect.");
        } else {
          setBootError(err instanceof Error ? err.message : "Failed to load session.");
        }
      }
    }

    void boot();
    return () => {
      cancelled = true;
      socketRef.current?.close();
      socketRef.current = null;
    };
  }, []);

  useEffect(() => {
    if (!session?.expires_at) {
      setCountdown(null);
      return;
    }
    const expiresAt = session.expires_at;
    const tick = () => setCountdown(formatCountdown(expiresAt));
    tick();
    const id = window.setInterval(tick, 1000);
    return () => window.clearInterval(id);
  }, [session?.expires_at]);

  const isEffectiveDark =
    theme === "dark" ||
    (theme === "auto" &&
      typeof window !== "undefined" &&
      typeof window.matchMedia === "function" &&
      window.matchMedia("(prefers-color-scheme: dark)").matches);

  function toggleTheme() {
    setTheme(isEffectiveDark ? "light" : "dark");
  }

  const tabs = session ? enabledTabs(session.capabilities) : [];
  const statusLabel =
    connState === "live"
      ? "Live"
      : connState === "closed"
        ? "Session Closed"
        : "Reconnecting…";

  return (
    <div class="shell">
      <header class="topbar">
        <div class="brand-group">
          <span class="brand">lanpipe</span>
          <span class="status-pill" aria-live="polite">
            <span class={`status-dot ${connState}`} />
            {statusLabel}
          </span>
          {countdown && <span class="badge">Expires in {countdown}</span>}
          {session?.read_only && <span class="badge badge-readonly">Read-Only</span>}
        </div>
        <div class="topbar-actions">
          <button
            type="button"
            class="icon-btn"
            aria-label="Toggle color theme"
            onClick={toggleTheme}
          >
            {isEffectiveDark ? "Light" : "Dark"}
          </button>
        </div>
      </header>

      {session && tabs.length > 0 && (
        <nav class="tabs" role="tablist" aria-label="Workspace sections">
          {tabs.map((tab) => (
            <button
              key={tab.id}
              type="button"
              role="tab"
              aria-selected={activeTab === tab.id}
              class={`tab-btn ${activeTab === tab.id ? "active" : ""}`}
              onClick={() => setActiveTab(tab.id)}
            >
              {tab.label}
            </button>
          ))}
        </nav>
      )}

      {connState === "reconnecting" && session && (
        <div class="banner warn" role="status">
          Connection lost — reconnecting…
        </div>
      )}

      {connState === "closed" && (
        <div class="banner error" role="alert">
          Session ended on host.
        </div>
      )}

      <main class="content">
        {bootError ? (
          <div class="empty-state" role="alert">
            {bootError}
          </div>
        ) : !session ? (
          <div class="empty-state">Connecting to lanpipe session…</div>
        ) : session.capabilities.recv ? (
          <div class="empty-state">Reverse Pipe (recv) UI arrives in Milestone M2.</div>
        ) : activeTab === "files" ? (
          <FilesView
            shared={files.shared}
            received={files.received}
            canSend={session.capabilities.send}
            canDrop={session.capabilities.drop}
            readOnly={session.read_only}
            loading={filesLoading}
            error={filesError}
          />
        ) : activeTab === "scratchpad" ? (
          <ScratchpadView
            items={scratchItems}
            maxItemBytes={session.limits.max_scratchpad_item_bytes}
            readOnly={session.read_only}
            sessionClosed={connState === "closed"}
            actionsDisabled={connState !== "live"}
            error={scratchError}
            onAdd={(text) => socketRef.current?.sendScratchpadAdd(text) ?? false}
            onDelete={(id) => {
              socketRef.current?.sendScratchpadDelete(id);
            }}
          />
        ) : activeTab === "pipe" ? (
          <div class="empty-state">Live ANSI Log Viewer arrives in Milestone M3.</div>
        ) : (
          <div class="empty-state">Localhost Previews arrive in Milestone M4.</div>
        )}
      </main>
    </div>
  );
}
