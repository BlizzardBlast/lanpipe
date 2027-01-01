import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import {
  ApiError,
  type FilesResponse,
  fetchFiles,
  fetchSession,
  type SessionManifest,
} from "../api/client";
import { type ConnectionState, LanpipeSocket, type ScratchItem } from "../api/ws";
import { isAbortError } from "./guards";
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
  const [closeReason, setCloseReason] = useState<string | null>(null);
  const [files, setFiles] = useState<FilesResponse>({ shared: [], received: [] });
  const [filesLoading, setFilesLoading] = useState(false);
  const [filesError, setFilesError] = useState<string | null>(null);
  const [pipeLog, setPipeLog] = useState<PipeLogState>(() => createInitialPipeLogState());
  const [scratchItems, setScratchItems] = useState<ScratchItem[]>([]);
  const [scratchError, setScratchError] = useState<string | null>(null);
  const [wsError, setWsError] = useState<string | null>(null);
  const socketRef = useRef<LanpipeSocket | null>(null);
  const pipeBufferLinesRef = useRef<number>(DEFAULT_PIPE_BUFFER_LINES);
  const onConflictRef = useRef<SessionManifest["limits"]["on_conflict"]>("rename");
  const refreshSessionRef = useRef<() => void>(() => {});
  const onManifestLoadedRef = useRef(onManifestLoaded);

  useEffect(() => {
    onManifestLoadedRef.current = onManifestLoaded;
  }, [onManifestLoaded]);

  const clearScratchError = useCallback(() => setScratchError(null), []);
  const clearWsError = useCallback(() => setWsError(null), []);

  useEffect(() => {
    const controller = new AbortController();
    let cancelled = false;
    let refreshing = false;
    let refreshPending = false;
    let proxyHealthSeq = 0;
    let sessionFetchSeq = 0;
    let filesFetchSeq = 0;
    let filesUpdatedSeq = 0;

    function mergeRefreshedSession(
      prev: SessionManifest | null,
      fresh: SessionManifest,
      proxySeqAtStart: number,
    ): SessionManifest {
      pipeBufferLinesRef.current = fresh.limits.pipe_buffer_lines ?? DEFAULT_PIPE_BUFFER_LINES;
      onConflictRef.current = fresh.limits.on_conflict;
      if (prev && proxySeqAtStart !== proxyHealthSeq) {
        return { ...fresh, proxies: prev.proxies };
      }
      return fresh;
    }

    function applySessionResponse(fresh: SessionManifest, reqSeq: number, proxySeqAtStart: number) {
      if (cancelled || reqSeq < sessionFetchSeq) return;
      sessionFetchSeq = reqSeq;
      setSession((prev) => mergeRefreshedSession(prev, fresh, proxySeqAtStart));
    }

    function refreshSession() {
      if (cancelled) return;
      if (refreshing) {
        refreshPending = true;
        return;
      }
      refreshing = true;
      const reqSeq = sessionFetchSeq + 1;
      sessionFetchSeq = reqSeq;
      const proxySeqAtStart = proxyHealthSeq;
      void fetchSession(controller.signal)
        .then((fresh) => {
          applySessionResponse(fresh, reqSeq, proxySeqAtStart);
        })
        .catch(() => {
          // Non-fatal background quota refresh
        })
        .finally(() => {
          refreshing = false;
          if (refreshPending && !cancelled) {
            refreshPending = false;
            refreshSession();
          }
        });
    }
    refreshSessionRef.current = refreshSession;

    async function loadFiles(attempt = 0) {
      const reqSeq = ++filesFetchSeq;
      const updatedSeqAtStart = filesUpdatedSeq;
      setFilesLoading(true);
      try {
        const data = await fetchFiles(controller.signal);
        if (cancelled || reqSeq !== filesFetchSeq) return;
        // If `files_updated`/`files_sync` arrived while fetching, re-fetch without overwriting
        // fresher WS state with the stale HTTP snapshot (bounded to prevent infinite loops).
        if (updatedSeqAtStart !== filesUpdatedSeq && attempt < 3) {
          void loadFiles(attempt + 1);
          return;
        }
        setFiles(data);
        setFilesError(null);
      } catch (err) {
        if (!cancelled && reqSeq === filesFetchSeq && !isAbortError(err)) {
          setFilesError(err instanceof Error ? err.message : "Failed to load files.");
        }
      } finally {
        if (!cancelled && reqSeq === filesFetchSeq) {
          setFilesLoading(false);
        }
      }
    }

    async function boot() {
      try {
        const manifest = await fetchSession(controller.signal);
        if (cancelled) return;
        pipeBufferLinesRef.current = manifest.limits.pipe_buffer_lines ?? DEFAULT_PIPE_BUFFER_LINES;
        onConflictRef.current = manifest.limits.on_conflict;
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
                setPipeLog((prev) => applyPipeEof(prev));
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
                filesUpdatedSeq += 1;
                const incoming = msg.payload.received;
                const overwrite = onConflictRef.current === "overwrite";
                setFiles((prev) => {
                  const exists = prev.received.some((r) =>
                    incoming.id
                      ? r.id === incoming.id
                      : r.rel_path === incoming.rel_path &&
                        r.completed_at === incoming.completed_at,
                  );
                  if (exists) return prev;
                  // Match exact `rel_path` (server `files_sync`/reload reconciles case-insensitive FS).
                  const base = overwrite
                    ? prev.received.filter((r) => r.rel_path !== incoming.rel_path)
                    : prev.received;
                  return {
                    ...prev,
                    received: [incoming, ...base].slice(0, MAX_RECEIVED_FILES),
                  };
                });
                refreshSession();
                break;
              }
              case "files_sync": {
                filesUpdatedSeq += 1;
                setFiles((prev) => ({
                  ...prev,
                  received: msg.payload.received.slice(0, MAX_RECEIVED_FILES),
                }));
                refreshSession();
                break;
              }
              case "proxy_health": {
                proxyHealthSeq += 1;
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
                if (
                  msg.payload.code === "PAYLOAD_TOO_LARGE" ||
                  msg.payload.code === "FORBIDDEN_READ_ONLY"
                ) {
                  setScratchError(msg.payload.message);
                } else {
                  setWsError(msg.payload.message);
                }
                break;
              case "session_closing":
                setCloseReason(msg.payload.reason);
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
            const reqSeq = sessionFetchSeq + 1;
            sessionFetchSeq = reqSeq;
            const proxySeqAtStart = proxyHealthSeq;
            void fetchSession(controller.signal)
              .then((fresh) => {
                applySessionResponse(fresh, reqSeq, proxySeqAtStart);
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
            setWsError(null);
            const reqSeq = sessionFetchSeq + 1;
            sessionFetchSeq = reqSeq;
            const proxySeqAtStart = proxyHealthSeq;
            void fetchSession(controller.signal)
              .then((fresh) => {
                if (cancelled) return;
                applySessionResponse(fresh, reqSeq, proxySeqAtStart);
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
        if (cancelled || isAbortError(err)) return;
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
      controller.abort();
      refreshSessionRef.current = () => {};
      socketRef.current?.close();
      socketRef.current = null;
    };
  }, []);

  return {
    session,
    bootError,
    connState,
    closeReason,
    files,
    filesLoading,
    filesError,
    pipeLog,
    scratchItems,
    scratchError,
    clearScratchError,
    wsError,
    clearWsError,
    socketRef,
    refreshSessionRef,
  };
}
