import { useEffect, useRef, useState } from "preact/hooks";
import {
  ApiError,
  type FilesResponse,
  fetchFiles,
  fetchSession,
  type SessionManifest,
} from "../api/client";
import { type ConnectionState, LanpipeSocket, type ScratchItem } from "../api/ws";
import {
  applyPipeBacklog,
  applyPipeChunk,
  applyPipeEof,
  applyPipeLagged,
  createInitialPipeLogState,
  DEFAULT_PIPE_BUFFER_LINES,
  type PipeLogState,
} from "./pipeLog";
import { appendBoundedScratchItem } from "./scratchpad";

export const MAX_RECEIVED_FILES = 1000;

export function useWorkspaceSession(onManifestLoaded: (manifest: SessionManifest) => void) {
  const [session, setSession] = useState<SessionManifest | null>(null);
  const [bootError, setBootError] = useState<string | null>(null);
  const [connState, setConnState] = useState<ConnectionState>("reconnecting");
  const [files, setFiles] = useState<FilesResponse>({ shared: [], received: [] });
  const [filesLoading, setFilesLoading] = useState(false);
  const [filesError, setFilesError] = useState<string | null>(null);
  const [pipeLog, setPipeLog] = useState<PipeLogState>(() => createInitialPipeLogState());
  const [scratchItems, setScratchItems] = useState<ScratchItem[]>([]);
  const [scratchError, setScratchError] = useState<string | null>(null);
  const socketRef = useRef<LanpipeSocket | null>(null);
  const pipeBufferLinesRef = useRef<number>(DEFAULT_PIPE_BUFFER_LINES);
  const refreshSessionRef = useRef<() => void>(() => {});
  const onManifestLoadedRef = useRef(onManifestLoaded);
  onManifestLoadedRef.current = onManifestLoaded;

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
        pipeBufferLinesRef.current = manifest.limits.pipe_buffer_lines ?? DEFAULT_PIPE_BUFFER_LINES;
        setSession(manifest);
        onManifestLoadedRef.current(manifest);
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
                  applyPipeLagged(prev, msg.payload.skipped_frames, pipeBufferLinesRef.current),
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
                  const exists = prev.received.some((r) =>
                    incoming.id
                      ? r.id === incoming.id
                      : r.rel_path === incoming.rel_path &&
                        r.completed_at === incoming.completed_at,
                  );
                  if (exists) return prev;
                  return {
                    ...prev,
                    received: [incoming, ...prev.received].slice(0, MAX_RECEIVED_FILES),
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

  return {
    session,
    setSession,
    bootError,
    connState,
    files,
    filesLoading,
    filesError,
    pipeLog,
    scratchItems,
    scratchError,
    socketRef,
    refreshSessionRef,
  };
}
