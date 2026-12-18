import { useEffect, useRef, useState } from "preact/hooks";
import type { ReceivedFileRecord, SharedResource } from "../api/client";
import type {
  TusUploadItem,
  TusUploadSnapshot,
  TusUploadState,
} from "../api/tus";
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

interface WebkitFileEntry {
  isFile: boolean;
  isDirectory: boolean;
  name: string;
  file?: (cb: (file: File) => void, err?: (e: unknown) => void) => void;
  createReader?: () => {
    readEntries: (cb: (entries: WebkitFileEntry[]) => void, err?: (e: unknown) => void) => void;
  };
}

function FileIcon() {
  return (
    <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
      <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z" />
      <polyline points="14 2 14 8 20 8" />
    </svg>
  );
}

function FolderIcon() {
  return (
    <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
      <path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z" />
    </svg>
  );
}

function supportsDirectoryPicker(): boolean {
  if (typeof document === "undefined" || typeof navigator === "undefined") {
    return false;
  }
  const input = document.createElement("input");
  const hasAttr = "webkitdirectory" in input;
  const isIos = /iPad|iPhone|iPod/.test(navigator.userAgent);
  return hasAttr && !isIos;
}

async function readAllDirectoryEntries(
  reader: NonNullable<WebkitFileEntry["createReader"]> extends () => infer R ? R : never,
): Promise<WebkitFileEntry[]> {
  const all: WebkitFileEntry[] = [];
  while (true) {
    const batch = await new Promise<WebkitFileEntry[]>((resolve, reject) => {
      reader.readEntries(resolve, reject);
    });
    if (batch.length === 0) break;
    all.push(...batch);
  }
  return all;
}

async function walkEntry(entry: WebkitFileEntry, prefix: string): Promise<TusUploadItem[]> {
  const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
  if (entry.isFile && entry.file) {
    const file = await new Promise<File>((resolve, reject) => {
      entry.file!(resolve, reject);
    });
    return [{ file, relativePath: rel }];
  }
  if (entry.isDirectory && entry.createReader) {
    const children = await readAllDirectoryEntries(entry.createReader());
    const collected: TusUploadItem[] = [];
    for (const child of children) {
      collected.push(...(await walkEntry(child, rel)));
    }
    return collected;
  }
  return [];
}

function collectSynchronouslyFromDrop(dt: DataTransfer): {
  entries: WebkitFileEntry[];
  fallbackFiles: File[];
} {
  const entries: WebkitFileEntry[] = [];
  if (dt.items) {
    for (let i = 0; i < dt.items.length; i += 1) {
      const item = dt.items[i] as DataTransferItem & {
        webkitGetAsEntry?: () => WebkitFileEntry | null;
      };
      const entry = item.webkitGetAsEntry?.();
      if (entry) {
        entries.push(entry);
      }
    }
  }
  return {
    entries,
    fallbackFiles: Array.from(dt.files ?? []),
  };
}

function stateLabel(state: TusUploadState): string {
  switch (state) {
    case "queued":
      return "Queued";
    case "creating":
      return "Starting…";
    case "uploading":
      return "Uploading";
    case "paused":
      return "Paused";
    case "waiting_retry":
      return "Paused / Offline — will resume";
    case "completed":
      return "Completed";
    case "failed":
      return "Failed";
    case "cancelled":
      return "Cancelled";
  }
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
  const showFolderPicker = supportsDirectoryPicker();

  useEffect(() => {
    if (received.length === 0) return;
    setNowMs(Date.now());
    const id = window.setInterval(() => setNowMs(Date.now()), 30_000);
    return () => window.clearInterval(id);
  }, [received.length]);

  function enqueueFileList(fileList: FileList | null) {
    if (!fileList || fileList.length === 0 || sessionClosed) return;
    const items: TusUploadItem[] = Array.from(fileList).map((file) => {
      const withRel = file as File & { webkitRelativePath?: string };
      const rel =
        withRel.webkitRelativePath && withRel.webkitRelativePath.length > 0
          ? withRel.webkitRelativePath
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
      const items: TusUploadItem[] = [];
      for (const entry of entries) {
        try {
          items.push(...(await walkEntry(entry, "")));
        } catch {
          // Skip unreadable dropped entry without aborting the remaining batch
        }
      }
      onEnqueue(items);
      return;
    }

    if (fallbackFiles.length > 0) {
      onEnqueue(fallbackFiles.map((file) => ({ file, relativePath: file.name })));
    }
  }

  const hasFinished = uploads.some(
    (u) => u.state === "completed" || u.state === "failed" || u.state === "cancelled",
  );

  return (
    <div>
      {error && (
        <div class="banner error" role="alert" style="margin-bottom: 1rem; border-radius: 8px;">
          {error}
        </div>
      )}

      {canSend && (
        <section aria-label="Shared files" style="margin-bottom: 1.5rem;">
          <h2 class="section-title">Shared Files</h2>
          {loading ? (
            <div class="empty-state">Loading shared files…</div>
          ) : shared.length === 0 ? (
            <div class="empty-state">No files shared in this session.</div>
          ) : (
            <div class="card-list">
              {shared.map((item) => {
                const isDir = item.kind === "directory";
                const subtitle = isDir
                  ? `Folder · ${item.item_count ?? 0} ${item.item_count === 1 ? "item" : "items"}`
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
                    <a class="btn btn-primary" href={href} download>
                      {isDir ? "Download .zip" : "Download"}
                    </a>
                  </div>
                );
              })}
            </div>
          )}
        </section>
      )}

      {canDrop && !readOnly && (
        <section aria-label="Drop uploads" style="margin-bottom: 1.5rem;">
          <div class="section-header-row">
            <h2 class="section-title">Drop Zone</h2>
            <span class="file-sub">
              {formatBytes(remainingUploadBytes)} quota left · conflict: {onConflict}
            </span>
          </div>

          <div
            class={`dropzone ${dragOver ? "drag-over" : ""}`}
            onDragOver={(e) => {
              e.preventDefault();
              if (!sessionClosed) setDragOver(true);
            }}
            onDragLeave={() => setDragOver(false)}
            onDrop={(e) => void handleDrop(e)}
          >
            <input
              ref={filePickerRef}
              type="file"
              multiple
              class="sr-only"
              aria-label="Select files to upload"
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
                class="sr-only"
                aria-label="Select folder to upload"
                disabled={sessionClosed}
                {...({ webkitdirectory: "" } as Record<string, string>)}
                onChange={(e) => {
                  enqueueFileList(e.currentTarget.files);
                  e.currentTarget.value = "";
                }}
              />
            )}
            <p class="dropzone-hint">
              Drag and drop files or folders here — uploads resume automatically across drops.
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

          {uploads.length > 0 && (
            <div style="margin-top: 1rem;">
              <div class="section-header-row">
                <h3 class="section-title" style="margin: 0;">
                  Upload Queue
                </h3>
                {hasFinished && (
                  <button
                    type="button"
                    class="btn btn-secondary"
                    onClick={onClearFinished}
                  >
                    Clear Finished
                  </button>
                )}
              </div>

              <div class="card-list" style="margin-top: 0.6rem;">
                {uploads.map((u) => {
                  const pct =
                    u.totalBytes > 0
                      ? Math.min(100, Math.round((u.uploadedBytes / u.totalBytes) * 100))
                      : u.state === "completed"
                        ? 100
                        : 0;
                  const canPause =
                    u.state === "queued" ||
                    u.state === "creating" ||
                    u.state === "uploading" ||
                    u.state === "waiting_retry";
                  const canResume = u.state === "paused" || u.state === "failed";
                  const canCancel =
                    u.state !== "completed" && u.state !== "cancelled";

                  return (
                    <div class="card upload-card" key={u.id}>
                      <div class="upload-top">
                        <div class="file-meta">
                          <div class="file-name">{u.relativePath}</div>
                          <div class="file-sub">
                            {formatBytes(u.uploadedBytes)} / {formatBytes(u.totalBytes)} ({pct}%)
                            {u.bytesPerSec > 0 ? ` · ${formatBytes(u.bytesPerSec)}/s` : ""}
                          </div>
                        </div>
                        <span class={`state-pill state-${u.state}`}>
                          {stateLabel(u.state)}
                        </span>
                      </div>

                      <div class="progress-track" aria-hidden="true">
                        <div class="progress-fill" style={`width: ${pct}%`} />
                      </div>

                      {u.error && <div class="upload-error">{u.error}</div>}

                      {(canPause || canResume || canCancel) && (
                        <div class="upload-actions">
                          {canPause && (
                            <button
                              type="button"
                              class="btn btn-secondary"
                              onClick={() => onPause(u.id)}
                            >
                              Pause
                            </button>
                          )}
                          {canResume && (
                            <button
                              type="button"
                              class="btn btn-primary"
                              disabled={sessionClosed}
                              onClick={() => onResume(u.id)}
                            >
                              Resume
                            </button>
                          )}
                          {canCancel && (
                            <button
                              type="button"
                              class="btn btn-danger"
                              onClick={() => onCancel(u.id)}
                            >
                              Cancel
                            </button>
                          )}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          )}
        </section>
      )}

      {received.length > 0 && (
        <section aria-label="Recently received files">
          <h2 class="section-title">Recently Received</h2>
          <div class="card-list">
            {received.map((rec) => (
              <div class="card file-row" key={`${rec.rel_path}-${rec.completed_at}`}>
                <div class="file-info">
                  <span class="file-icon">
                    <FileIcon />
                  </span>
                  <div class="file-meta">
                    <div class="file-name">{rec.rel_path || rec.name}</div>
                    <div class="file-sub">
                      {formatBytes(rec.size)} · {rec.uploaded_by} ·{" "}
                      {formatRelativeTime(rec.completed_at, nowMs)}
                    </div>
                  </div>
                </div>
              </div>
            ))}
          </div>
        </section>
      )}
    </div>
  );
}
