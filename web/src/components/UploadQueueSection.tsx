import type { TusUploadSnapshot, TusUploadState } from "../api/tus";
import { formatBytes } from "../utils/format";

interface UploadQueueSectionProps {
  uploads: TusUploadSnapshot[];
  sessionClosed: boolean;
  onPause: (id: string) => void;
  onResume: (id: string) => void;
  onCancel: (id: string) => void;
  onClearFinished: () => void;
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

export function UploadQueueSection({
  uploads,
  sessionClosed,
  onPause,
  onResume,
  onCancel,
  onClearFinished,
}: UploadQueueSectionProps) {
  if (uploads.length === 0) {
    return null;
  }

  const hasFinished = uploads.some(
    (u) => u.state === "completed" || u.state === "failed" || u.state === "cancelled",
  );

  return (
    <div class="upload-queue">
      <div class="section-header-row">
        <h3 class="section-title">Upload Queue</h3>
        {hasFinished && (
          <button type="button" class="btn btn-secondary" onClick={onClearFinished}>
            Clear Finished
          </button>
        )}
      </div>

      <div class="card-list upload-queue-list">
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
          const canCancel = u.state !== "completed" && u.state !== "cancelled";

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
                <span class={`state-pill state-${u.state}`} aria-live="polite">
                  <span class="sr-only">{u.relativePath}: </span>
                  {stateLabel(u.state)}
                </span>
              </div>

              <div
                class="progress-track"
                role="progressbar"
                aria-label={`Upload progress for ${u.relativePath}`}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={pct}
              >
                <div class="progress-fill" style={{ width: `${pct}%` }} />
              </div>

              {u.error && (
                <div class="upload-error" role={u.state === "failed" ? "alert" : "status"}>
                  {u.error}
                </div>
              )}

              {(canPause || canResume || canCancel) && (
                <div class="upload-actions">
                  {canPause && (
                    <button
                      type="button"
                      class="btn btn-secondary"
                      aria-label={`Pause ${u.relativePath}`}
                      disabled={sessionClosed}
                      onClick={() => onPause(u.id)}
                    >
                      Pause
                    </button>
                  )}
                  {canResume && (
                    <button
                      type="button"
                      class="btn btn-primary"
                      aria-label={`Resume ${u.relativePath}`}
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
                      aria-label={`Cancel ${u.relativePath}`}
                      disabled={sessionClosed}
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
  );
}
