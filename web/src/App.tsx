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
import {
  TusUploadQueue,
  type TusUploadItem,
  type TusUploadSnapshot,
} from "./api/tus";
import { LanpipeSocket, type ConnectionState, type ScratchItem } from "./api/ws";
import { formatCountdown, utf8ByteLength } from "./utils/format";
import {
  applyPipeBacklog,
  applyPipeChunk,
  applyPipeEof,
  applyPipeLagged,
  createInitialPipeLogState,
  DEFAULT_PIPE_BUFFER_LINES,
  type PipeLogState,
} from "./utils/pipeLog";
import { FilesView } from "./views/FilesView";
import { PipeView } from "./views/PipeView";
import { ProxyView } from "./views/ProxyView";
import { RecvView } from "./views/RecvView";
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

const THEME_STORAGE_KEY = "lanpipe.theme";
type ThemePreference = "auto" | "light" | "dark";

function readStoredTheme(): ThemePreference {
  try {
    const raw = window.localStorage.getItem(THEME_STORAGE_KEY);
    return raw === "light" || raw === "dark" ? raw : "auto";
  } catch {
    return "auto";
  }
}

function storeTheme(theme: "light" | "dark"): void {
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, theme);
  } catch {
    // Storage unavailable (private mode / strict browser policy)
  }
}

function readSystemDark(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-color-scheme: dark)").matches
  );
}

export function App() {
  const [session, setSession] = useState<SessionManifest | null>(null);
  const [bootError, setBootError] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<PrimaryTab>("files");
  const [connState, setConnState] = useState<ConnectionState>("reconnecting");
  const [files, setFiles] = useState<FilesResponse>({ shared: [], received: [] });
  const [filesLoading, setFilesLoading] = useState(false);
  const [filesError, setFilesError] = useState<string | null>(null);
  const [uploads, setUploads] = useState<TusUploadSnapshot[]>([]);
  const [pipeLog, setPipeLog] = useState<PipeLogState>(() => createInitialPipeLogState());
  const [scratchItems, setScratchItems] = useState<ScratchItem[]>([]);
  const [scratchError, setScratchError] = useState<string | null>(null);
  const [countdown, setCountdown] = useState<string | null>(null);
  const [theme, setTheme] = useState<ThemePreference>(readStoredTheme);
  const [systemDark, setSystemDark] = useState<boolean>(readSystemDark);
  const socketRef = useRef<LanpipeSocket | null>(null);
  const uploadQueueRef = useRef<TusUploadQueue | null>(null);
  const pipeBufferLinesRef = useRef<number>(DEFAULT_PIPE_BUFFER_LINES);
  const refreshSessionRef = useRef<() => void>(() => {});
  const tabRefs = useRef<Record<string, HTMLButtonElement | null>>({});

  useEffect(() => {
    const root = document.documentElement;
    if (theme === "auto") {
      root.removeAttribute("data-theme");
    } else {
      root.setAttribute("data-theme", theme);
    }
  }, [theme]);

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
      return;
    }
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    setSystemDark(mq.matches);
    if (typeof mq.addEventListener !== "function") {
      return;
    }
    const onChange = (e: MediaQueryListEvent) => setSystemDark(e.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);

  useEffect(() => {
    let cancelled = false;
    let refreshing = false;

    function refreshSession() {
      if (cancelled || refreshing) return;
      refreshing = true;
      void fetchSession()
        .then((fresh) => {
          if (!cancelled) setSession(fresh);
        })
        .catch(() => {
          // Non-fatal background quota refresh
        })
        .finally(() => {
          refreshing = false;
        });
    }
    refreshSessionRef.current = refreshSession;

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
        pipeBufferLinesRef.current =
          manifest.limits.pipe_buffer_lines ?? DEFAULT_PIPE_BUFFER_LINES;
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
              case "pipe_backlog":
                setPipeLog(applyPipeBacklog(msg.payload, pipeBufferLinesRef.current));
                break;
              case "pipe_chunk":
                setPipeLog((prev) =>
                  applyPipeChunk(prev, msg.payload.frames, pipeBufferLinesRef.current),
                );
                break;
              case "pipe_lagged":
                setPipeLog((prev) =>
                  applyPipeLagged(
                    prev,
                    msg.payload.skipped_frames,
                    pipeBufferLinesRef.current,
                  ),
                );
                break;
              case "pipe_eof":
                setPipeLog((prev) => applyPipeEof(prev, msg.payload.total_frames));
                break;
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
              case "files_updated": {
                const incoming = msg.payload.received;
                setFiles((prev) => {
                  const exists = prev.received.some(
                    (r) =>
                      r.rel_path === incoming.rel_path &&
                      r.completed_at === incoming.completed_at,
                  );
                  if (exists) return prev;
                  return {
                    ...prev,
                    received: [incoming, ...prev.received],
                  };
                });
                refreshSession();
                break;
              }
              case "proxy_health": {
                const update = msg.payload;
                setSession((prev) => {
                  if (!prev) return prev;
                  return {
                    ...prev,
                    proxies: prev.proxies.map((proxy) =>
                      proxy.lan_port === update.lan_port && proxy.name === update.name
                        ? { ...proxy, online: update.online }
                        : proxy,
                    ),
                  };
                });
                break;
              }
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
      refreshSessionRef.current = () => {};
      socketRef.current?.close();
      socketRef.current = null;
    };
  }, []);

  useEffect(() => {
    if (!session || !session.capabilities.drop || session.read_only) {
      uploadQueueRef.current?.dispose();
      uploadQueueRef.current = null;
      setUploads([]);
      return;
    }

    const queue = new TusUploadQueue(
      session.session_id,
      (snapshots) => setUploads(snapshots),
      2,
      () => refreshSessionRef.current(),
    );
    uploadQueueRef.current = queue;
    return () => {
      queue.dispose();
      if (uploadQueueRef.current === queue) {
        uploadQueueRef.current = null;
      }
      setUploads([]);
    };
  }, [session?.session_id, session?.capabilities.drop, session?.read_only]);

  useEffect(() => {
    if (connState === "closed") {
      uploadQueueRef.current?.dispose();
    }
  }, [connState]);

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

  const isEffectiveDark = theme === "dark" || (theme === "auto" && systemDark);

  function toggleTheme() {
    const next: "light" | "dark" = isEffectiveDark ? "light" : "dark";
    setTheme(next);
    storeTheme(next);
  }

  const tabs = session ? enabledTabs(session.capabilities) : [];

  function handleTabKeyDown(e: KeyboardEvent, index: number) {
    if (tabs.length === 0) return;
    let nextIndex = -1;
    if (e.key === "ArrowRight") {
      nextIndex = (index + 1) % tabs.length;
    } else if (e.key === "ArrowLeft") {
      nextIndex = (index - 1 + tabs.length) % tabs.length;
    } else if (e.key === "Home") {
      nextIndex = 0;
    } else if (e.key === "End") {
      nextIndex = tabs.length - 1;
    } else {
      return;
    }
    e.preventDefault();
    const nextTab = tabs[nextIndex];
    setActiveTab(nextTab.id);
    tabRefs.current[nextTab.id]?.focus();
  }

  const statusLabel =
    connState === "live"
      ? "Live"
      : connState === "closed"
        ? "Session Closed"
        : "Reconnecting…";

  return (
    <div class="shell">
      <a href="#main-content" class="skip-link">
        Skip to content
      </a>
      <header class="topbar">
        <div class={`topbar-inner ${activeTab === "pipe" ? "inner-wide" : ""}`}>
          <div class="brand-group">
            <span class="brand">
              <svg
                class="brand-mark"
                width="18"
                height="18"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                stroke-width="2.2"
                stroke-linecap="round"
                stroke-linejoin="round"
                aria-hidden="true"
              >
                <path d="M4 12h6" />
                <path d="M14 12h6" />
                <circle cx="12" cy="12" r="2.25" />
                <path d="M7.5 6.5a8 8 0 0 1 9 0" />
                <path d="M7.5 17.5a8 8 0 0 0 9 0" />
              </svg>
              lanpipe
            </span>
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
              {isEffectiveDark ? (
                <svg
                  width="16"
                  height="16"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="2"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  aria-hidden="true"
                >
                  <circle cx="12" cy="12" r="4" />
                  <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
                </svg>
              ) : (
                <svg
                  width="16"
                  height="16"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="2"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  aria-hidden="true"
                >
                  <path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z" />
                </svg>
              )}
              {isEffectiveDark ? "Light" : "Dark"}
            </button>
          </div>
        </div>
      </header>

      {session && tabs.length > 0 && (
        <nav class="tabs">
          <div
            class={`tabs-inner ${activeTab === "pipe" ? "inner-wide" : ""}`}
            role="tablist"
            aria-label="Workspace sections"
          >
            {tabs.map((tab, index) => (
              <button
                key={tab.id}
                id={`tab-${tab.id}`}
                ref={(el) => {
                  tabRefs.current[tab.id] = el;
                }}
                type="button"
                role="tab"
                aria-selected={activeTab === tab.id}
                aria-controls={`panel-${tab.id}`}
                tabIndex={activeTab === tab.id ? 0 : -1}
                class={`tab-btn ${activeTab === tab.id ? "active" : ""}`}
                onClick={() => setActiveTab(tab.id)}
                onKeyDown={(e) => handleTabKeyDown(e, index)}
              >
                {tab.label}
              </button>
            ))}
          </div>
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

      <main
        id="main-content"
        tabIndex={-1}
        class={`content ${activeTab === "pipe" ? "content-wide" : ""}`}
      >
        {bootError ? (
          <div class="empty-state" role="alert">
            {bootError}
          </div>
        ) : !session ? (
          <div class="empty-state">Connecting to lanpipe session…</div>
        ) : session.capabilities.recv ? (
          <RecvView sessionClosed={connState === "closed"} />
        ) : (
          <>
            <h1 class="sr-only">lanpipe Workspace</h1>
            <div
              id={`panel-${activeTab}`}
              role="tabpanel"
              aria-labelledby={`tab-${activeTab}`}
              class={activeTab === "pipe" ? "pipe-panel-host" : undefined}
            >
              {activeTab === "files" ? (
                <FilesView
                  shared={files.shared}
                  received={files.received}
                  canSend={session.capabilities.send}
                  canDrop={session.capabilities.drop}
                  readOnly={session.read_only}
                  sessionClosed={connState === "closed"}
                  remainingUploadBytes={session.limits.remaining_upload_bytes}
                  onConflict={session.limits.on_conflict}
                  loading={filesLoading}
                  error={filesError}
                  uploads={uploads}
                  onEnqueue={(items: TusUploadItem[]) => uploadQueueRef.current?.enqueue(items)}
                  onPause={(id: string) => uploadQueueRef.current?.pause(id)}
                  onResume={(id: string) => uploadQueueRef.current?.resume(id)}
                  onCancel={(id: string) => uploadQueueRef.current?.cancel(id)}
                  onClearFinished={() => uploadQueueRef.current?.clearFinished()}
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
                <PipeView logState={pipeLog} sessionClosed={connState === "closed"} />
              ) : (
                <ProxyView proxies={session.proxies} sessionClosed={connState === "closed"} />
              )}
            </div>
          </>
        )}
      </main>
    </div>
  );
}
