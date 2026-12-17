import type { ReceivedFileRecord, SharedResource } from "../api/client";
import { formatBytes, formatRelativeTime } from "../utils/format";

interface FilesViewProps {
  shared: SharedResource[];
  received: ReceivedFileRecord[];
  canSend: boolean;
  canDrop: boolean;
  readOnly: boolean;
  loading: boolean;
  error: string | null;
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

export function FilesView({
  shared,
  received,
  canSend,
  canDrop,
  readOnly,
  loading,
  error,
}: FilesViewProps) {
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
          <h2 class="section-title">Drop Zone</h2>
          <div class="empty-state">
            Resumable tus uploads are enabled in Milestone M2.
          </div>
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
                    <div class="file-name">{rec.name}</div>
                    <div class="file-sub">
                      {formatBytes(rec.size)} · {rec.uploaded_by} ·{" "}
                      {formatRelativeTime(rec.completed_at)}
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
