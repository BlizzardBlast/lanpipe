import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import type { ReceivedFileRecord, SharedResource } from "../api/client";
import type { TusUploadItem, TusUploadSnapshot } from "../api/tus";
import { FileIcon, FolderIcon } from "../components/Icons";
import { UploadQueueSection } from "../components/UploadQueueSection";
import {
  collectSynchronouslyFromDrop,
  supportsDirectoryPicker,
  walkEntry,
} from "../utils/dropEntries";
import { formatBytes, formatRelativeTime } from "../utils/format";

interface FilesViewProps {
  shared: SharedResource[];
  received: ReceivedFileRecord[];
  canSend: boolean;
  canDrop: boolean;
  readOnly: boolean;
  sessionClosed: boolean;
  remainingUploadBytes: number;
  onConflict: "rename" | "overwrite" | "reject";
  loading: boolean;
  error: string | null;
  uploads: TusUploadSnapshot[];
  onEnqueue: (items: TusUploadItem[]) => void;
  onPause: (id: string) => void;
  onResume: (id: string) => void;
  onCancel: (id: string) => void;
  onClearFinished: () => void;
}

export function FilesView({
  shared,
  received,
  canSend,
  canDrop,
  readOnly,
  sessionClosed,
  remainingUploadBytes,
  onConflict,
  loading,
  error,
  uploads,
  onEnqueue,
  onPause,
  onResume,
  onCancel,
  onClearFinished,
}: FilesViewProps) {
  const [dragOver, setDragOver] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const filePickerRef = useRef<HTMLInputElement | null>(null);
  const folderPickerRef = useRef<HTMLInputElement | null>(null);
  const mountedRef = useRef(true);
  const closedRef = useRef(sessionClosed);
  const showFolderPicker = useMemo(() => supportsDirectoryPicker(), []);

  useEffect(() => {
    closedRef.current = sessionClosed;
    if (sessionClosed) {
      setDragOver(false);
    }
  }, [sessionClosed]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const hasReceived = received.length > 0;
  useEffect(() => {
    if (!hasReceived) return;
    setNowMs(Date.now());
    const id = window.setInterval(() => setNowMs(Date.now()), 30_000);
    return () => window.clearInterval(id);
  }, [hasReceived]);

  function enqueueFileList(fileList: FileList | null) {
    if (!fileList || fileList.length === 0 || sessionClosed) return;
    const items: TusUploadItem[] = Array.from(fileList).map((file) => {
      const rel =
        file.webkitRelativePath && file.webkitRelativePath.length > 0
          ? file.webkitRelativePath
          : file.name;
      return { file, relativePath: rel };
    });
    onEnqueue(items);
  }

  async function handleDrop(e: DragEvent) {
    e.preventDefault();
    setDragOver(false);
    if (sessionClosed || !e.dataTransfer) return;

    const { entries, fallbackFiles } = collectSynchronouslyFromDrop(e.dataTransfer);
    if (entries.length > 0) {
      const shouldContinue = () => mountedRef.current && !closedRef.current;
      const items: TusUploadItem[] = [];
      for (const entry of entries) {
        if (!shouldContinue()) break;
        try {
          items.push(...(await walkEntry(entry, "", shouldContinue)));
        } catch {
          // Skip unreadable dropped entry without aborting the remaining batch
        }
      }
      if (items.length > 0 && shouldContinue()) {
        onEnqueue(items);
      }
      // Always return when `entries` was populated so empty folders never fall through to pseudo-Files.
      return;
    }

    if (fallbackFiles.length > 0 && mountedRef.current && !closedRef.current) {
      onEnqueue(fallbackFiles.map((file) => ({ file, relativePath: file.name })));
    }
  }

  return (
    <div>
      {error && (
        <div class="banner error banner-inline banner-inline-lg" role="alert">
          {error}
        </div>
      )}

      {canSend && (
        <section aria-label="Shared files" class="view-section">
          <h2 class="section-title">Shared Files</h2>
          {loading && shared.length === 0 ? (
            <div class="empty-state">Loading shared files…</div>
          ) : shared.length === 0 ? (
            <div class="empty-state">No files shared in this session.</div>
          ) : (
            <div class="card-list">
              {shared.map((item) => {
                const isDir = item.kind === "directory";
                const subtitle = isDir
                  ? item.item_count === undefined
                    ? "Folder"
                    : `Folder · ${item.item_count.toLocaleString()} ${item.item_count === 1 ? "item" : "items"}`
                  : `${formatBytes(item.size ?? 0)} · ${item.mime}`;
                const href = `/api/files/${encodeURIComponent(item.id)}`;
                return (
                  <div class="card file-row" key={item.id}>
                    <div class="file-info">
                      <span class="file-icon">{isDir ? <FolderIcon /> : <FileIcon />}</span>
                      <div class="file-meta">
                        <div class="file-name">{item.name}</div>
                        <div class="file-sub">{subtitle}</div>
                      </div>
                    </div>
                    {sessionClosed ? (
                      <button
                        type="button"
                        class="btn btn-primary"
                        aria-label={
                          isDir ? `Download ${item.name} as zip` : `Download ${item.name}`
                        }
                        disabled
                      >
                        {isDir ? "Download .zip" : "Download"}
                      </button>
                    ) : (
                      <a
                        class="btn btn-primary"
                        href={href}
                        download
                        aria-label={
                          isDir ? `Download ${item.name} as zip` : `Download ${item.name}`
                        }
                      >
                        {isDir ? "Download .zip" : "Download"}
                      </a>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </section>
      )}

      {canDrop && !readOnly && (
        <section aria-label="Drop uploads" class="view-section">
          <div class="section-header-row">
            <h2 class="section-title">Drop Zone</h2>
            <span class="file-sub">
              {formatBytes(remainingUploadBytes)} quota left · conflict: {onConflict}
            </span>
          </div>

          {/* biome-ignore lint/a11y/noStaticElementInteractions: dropzone wraps accessible file picker buttons */}
          <div
            class={`dropzone ${dragOver ? "drag-over" : ""}`}
            onDragOver={(e) => {
              e.preventDefault();
              if (!sessionClosed) setDragOver(true);
            }}
            onDragLeave={(e) => {
              if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                setDragOver(false);
              }
            }}
            onDrop={(e) => void handleDrop(e)}
          >
            <input
              ref={filePickerRef}
              data-testid="file-upload-input"
              type="file"
              multiple
              tabIndex={-1}
              aria-hidden="true"
              class="sr-only"
              disabled={sessionClosed}
              onChange={(e) => {
                enqueueFileList(e.currentTarget.files);
                e.currentTarget.value = "";
              }}
            />
            {showFolderPicker && (
              <input
                ref={folderPickerRef}
                type="file"
                multiple
                tabIndex={-1}
                aria-hidden="true"
                class="sr-only"
                disabled={sessionClosed}
                {...({ webkitdirectory: "" } as Record<string, string>)}
                onChange={(e) => {
                  enqueueFileList(e.currentTarget.files);
                  e.currentTarget.value = "";
                }}
              />
            )}
            <p class="dropzone-hint">
              Drag and drop files or folders here — uploads resume automatically if interrupted.
            </p>
            <div class="dropzone-actions">
              <button
                type="button"
                class="btn btn-primary"
                disabled={sessionClosed}
                onClick={() => filePickerRef.current?.click()}
              >
                Select Files
              </button>
              {showFolderPicker && (
                <button
                  type="button"
                  class="btn btn-secondary"
                  disabled={sessionClosed}
                  onClick={() => folderPickerRef.current?.click()}
                >
                  Select Folder
                </button>
              )}
            </div>
          </div>

          <UploadQueueSection
            uploads={uploads}
            sessionClosed={sessionClosed}
            onPause={onPause}
            onResume={onResume}
            onCancel={onCancel}
            onClearFinished={onClearFinished}
          />
        </section>
      )}

      {received.length > 0 && (
        <section aria-label="Recently received files">
          <h2 class="section-title">Recently Received</h2>
          <div class="card-list">
            {received.map((rec) => {
              const relTime = formatRelativeTime(rec.completed_at, nowMs);
              return (
                <div class="card file-row" key={rec.id ?? `${rec.rel_path}-${rec.completed_at}`}>
                  <div class="file-info">
                    <span class="file-icon">
                      <FileIcon />
                    </span>
                    <div class="file-meta">
                      <div class="file-name">{rec.rel_path || rec.name}</div>
                      <div class="file-sub">
                        {formatBytes(rec.size)} · {rec.uploaded_by}
                        {relTime ? ` · ${relTime}` : ""}
                      </div>
                    </div>
                  </div>
                  {rec.id ? (
                    sessionClosed ? (
                      <button
                        type="button"
                        class="btn btn-secondary"
                        aria-label={`Download ${rec.name || rec.rel_path}`}
                        disabled
                      >
                        Download
                      </button>
                    ) : (
                      <a
                        class="btn btn-secondary"
                        href={`/api/files/${encodeURIComponent(rec.id)}`}
                        download
                        aria-label={`Download ${rec.name || rec.rel_path}`}
                      >
                        Download
                      </a>
                    )
                  ) : (
                    <span class="state-pill">Saved on host</span>
                  )}
                </div>
              );
            })}
          </div>
        </section>
      )}
    </div>
  );
}
