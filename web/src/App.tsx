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
  const [theme, setTheme] = useState<"auto" | "light" | "dark">("auto");
  const socketRef = useRef<LanpipeSocket | null>(null);
  const uploadQueueRef = useRef<TusUploadQueue | null>(null);
  const pipeBufferLinesRef = useRef<number>(DEFAULT_PIPE_BUFFER_LINES);
  const refreshSessionRef = useRef<() => void>(() => {});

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

      <main class={`content ${activeTab === "pipe" ? "content-wide" : ""}`}>
        {bootError ? (
          <div class="empty-state" role="alert">
            {bootError}
          </div>
        ) : !session ? (
          <div class="empty-state">Connecting to lanpipe session…</div>
        ) : session.capabilities.recv ? (
          <RecvView sessionClosed={connState === "closed"} />
        ) : activeTab === "files" ? (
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
      </main>
    </div>
  );
}
