export const MIN_CHUNK_SIZE = 1 * 1024 * 1024;
export const DEFAULT_CHUNK_SIZE = 4 * 1024 * 1024;
export const MID_CHUNK_SIZE = 8 * 1024 * 1024;
export const MAX_CHUNK_SIZE = 16 * 1024 * 1024;
export const RETRY_BACKOFF_MS = [1000, 2000, 4000, 8000, 15000] as const;

export type TusUploadState =
  | "queued"
  | "creating"
  | "uploading"
  | "paused"
  | "waiting_retry"
  | "completed"
  | "failed"
  | "cancelled";

export interface TusUploadItem {
  file: File;
  relativePath: string;
}

export interface TusUploadSnapshot {
  id: string;
  filename: string;
  relativePath: string;
  totalBytes: number;
  uploadedBytes: number;
  bytesPerSec: number;
  chunkSize: number;
  state: TusUploadState;
  error: string | null;
  uploadUrl: string | null;
}

interface PersistedUpload {
  uploadUrl: string;
  offset: number;
  fingerprint: string;
}

interface ApiErrorPayload {
  error?: {
    code?: string;
    message?: string;
  };
}

export function encodeBase64Utf8(input: string): string {
  const bytes = new TextEncoder().encode(input);
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

export function buildUploadMetadata(filename: string, relativePath: string): string {
  return `filename ${encodeBase64Utf8(filename)},relativePath ${encodeBase64Utf8(relativePath)}`;
}

export function buildStorageKey(
  sessionId: string,
  relativePath: string,
  size: number,
  lastModified: number,
): string {
  return `lanpipe:tus:${sessionId}:${relativePath}:${size}:${lastModified}`;
}

function loadPersistedUpload(key: string, fingerprint: string): PersistedUpload | null {
  try {
    if (typeof sessionStorage === "undefined") return null;
    const raw = sessionStorage.getItem(key);
    if (!raw) return null;
    const parsed = JSON.parse(raw) as Partial<PersistedUpload>;
    if (
      typeof parsed.uploadUrl === "string" &&
      parsed.uploadUrl.startsWith("/api/uploads/") &&
      typeof parsed.offset === "number" &&
      parsed.fingerprint === fingerprint
    ) {
      return {
        uploadUrl: parsed.uploadUrl,
        offset: parsed.offset,
        fingerprint: parsed.fingerprint,
      };
    }
    return null;
  } catch {
    return null;
  }
}

function savePersistedUpload(key: string, data: PersistedUpload): void {
  try {
    if (typeof sessionStorage !== "undefined") {
      sessionStorage.setItem(key, JSON.stringify(data));
    }
  } catch {
    // Ignore storage quota or private-browsing restrictions
  }
}

function removePersistedUpload(key: string): void {
  try {
    if (typeof sessionStorage !== "undefined") {
      sessionStorage.removeItem(key);
    }
  } catch {
    // Ignore storage errors
  }
}

async function parseErrorResponse(
  resp: Response,
): Promise<{ code: string; message: string }> {
  let code = `HTTP_${resp.status}`;
  let message = `Upload failed (${resp.status})`;
  try {
    const body = (await resp.json()) as ApiErrorPayload;
    if (body.error?.code) code = body.error.code;
    if (body.error?.message) message = body.error.message;
  } catch {
    // Non-JSON response body
  }
  return { code, message };
}

function isRetryableStatus(status: number, code: string): boolean {
  if (status === 409) {
    return code === "OFFSET_MISMATCH";
  }
  if (status === 408 || status === 429) return true;
  if (status === 507) return false;
  return status >= 500;
}

class TerminalUploadError extends Error {
  constructor(
    public readonly status: number,
    public readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

class OffsetMismatchError extends Error {}
class UploadNotFoundError extends Error {}

interface InternalTask {
  id: string;
  file: File;
  filename: string;
  relativePath: string;
  storageKey: string;
  fingerprint: string;
  totalBytes: number;
  uploadedBytes: number;
  bytesPerSec: number;
  chunkSize: number;
  state: TusUploadState;
  error: string | null;
  uploadUrl: string | null;
  abortController: AbortController | null;
  cancelWait: (() => void) | null;
  retryAttempt: number;
  running: boolean;
}

export class TusUploadQueue {
  private readonly tasks: InternalTask[] = [];
  private activeCount = 0;
  private disposed = false;
  private nextId = 1;

  constructor(
    private readonly sessionId: string,
    private readonly onUpdate: (snapshots: TusUploadSnapshot[]) => void,
    private readonly concurrency = 2,
    private readonly onDeleteSettled?: () => void,
  ) {}

  enqueue(items: TusUploadItem[]): void {
    if (this.disposed || items.length === 0) return;

    for (const item of items) {
      const relativePath = item.relativePath || item.file.name;
      const fingerprint = `${relativePath}:${item.file.size}:${item.file.lastModified}`;
      const key = buildStorageKey(
        this.sessionId,
        relativePath,
        item.file.size,
        item.file.lastModified,
      );
      const saved = loadPersistedUpload(key, fingerprint);

      const id = `u_${this.nextId++}`;
      this.tasks.push({
        id,
        file: item.file,
        filename: item.file.name,
        relativePath,
        storageKey: key,
        fingerprint,
        totalBytes: item.file.size,
        uploadedBytes: saved ? Math.min(saved.offset, item.file.size) : 0,
        bytesPerSec: 0,
        chunkSize: DEFAULT_CHUNK_SIZE,
        state: "queued",
        error: null,
        uploadUrl: saved?.uploadUrl ?? null,
        abortController: null,
        cancelWait: null,
        retryAttempt: 0,
        running: false,
      });
    }

    this.emit();
    this.pump();
  }

  getSnapshots(): TusUploadSnapshot[] {
    return this.tasks.map((t) => ({
      id: t.id,
      filename: t.filename,
      relativePath: t.relativePath,
      totalBytes: t.totalBytes,
      uploadedBytes: t.uploadedBytes,
      bytesPerSec: t.bytesPerSec,
      chunkSize: t.chunkSize,
      state: t.state,
      error: t.error,
      uploadUrl: t.uploadUrl,
    }));
  }

  pause(id: string): void {
    const task = this.tasks.find((t) => t.id === id);
    if (!task) return;
    if (
      task.state !== "queued" &&
      task.state !== "creating" &&
      task.state !== "uploading" &&
      task.state !== "waiting_retry"
    ) {
      return;
    }
    task.state = "paused";
    task.bytesPerSec = 0;
    task.abortController?.abort();
    task.cancelWait?.();
    this.emit();
    this.pump();
  }

  resume(id: string): void {
    const task = this.tasks.find((t) => t.id === id);
    if (!task) return;
    if (task.state !== "paused" && task.state !== "failed") return;
    task.state = "queued";
    task.error = null;
    task.retryAttempt = 0;
    this.emit();
    this.pump();
  }

  cancel(id: string): void {
    const task = this.tasks.find((t) => t.id === id);
    if (!task) return;
    if (task.state === "completed" || task.state === "cancelled") return;

    task.state = "cancelled";
    task.bytesPerSec = 0;
    task.abortController?.abort();
    task.cancelWait?.();
    removePersistedUpload(task.storageKey);

    const urlToDelete = task.uploadUrl;
    task.uploadUrl = null;
    if (urlToDelete) {
      void fetch(urlToDelete, {
        method: "DELETE",
        credentials: "same-origin",
        headers: { "Tus-Resumable": "1.0.0" },
      })
        .catch(() => {
          // Best-effort server cleanup
        })
        .finally(() => {
          if (!this.disposed) {
            this.onDeleteSettled?.();
          }
        });
    }

    this.emit();
    this.pump();
  }

  clearFinished(): void {
    for (let i = this.tasks.length - 1; i >= 0; i -= 1) {
      const state = this.tasks[i].state;
      if (state === "completed" || state === "cancelled" || state === "failed") {
        this.tasks.splice(i, 1);
      }
    }
    this.emit();
  }

  dispose(): void {
    this.disposed = true;
    for (const task of this.tasks) {
      task.abortController?.abort();
      task.cancelWait?.();
    }
  }

  private emit(): void {
    this.onUpdate(this.getSnapshots());
  }

  private pump(): void {
    if (this.disposed) return;
    while (this.activeCount < this.concurrency) {
      const next = this.tasks.find((t) => t.state === "queued" && !t.running);
      if (!next) break;
      next.running = true;
      this.activeCount += 1;
      void this.runTask(next).finally(() => {
        next.running = false;
        this.activeCount -= 1;
        this.pump();
      });
    }
  }

  private isTaskStopped(task: InternalTask): boolean {
    return this.disposed || task.state === "paused" || task.state === "cancelled";
  }

  private async runTask(task: InternalTask): Promise<void> {
    let offsetMismatchRetries = 0;
    let needsHeadSync = task.uploadUrl !== null;

    while (!this.isTaskStopped(task)) {
      try {
        if (!task.uploadUrl) {
          const finalizedImmediately = await this.createUpload(task);
          needsHeadSync = false;
          if (finalizedImmediately) {
            removePersistedUpload(task.storageKey);
            task.uploadedBytes = task.totalBytes;
            task.bytesPerSec = 0;
            task.state = "completed";
            this.emit();
            return;
          }
        } else if (needsHeadSync) {
          await this.syncOffsetWithHead(task);
          needsHeadSync = false;
        }

        if (task.uploadedBytes >= task.totalBytes) {
          removePersistedUpload(task.storageKey);
          task.bytesPerSec = 0;
          task.state = "completed";
          this.emit();
          return;
        }

        await this.uploadChunks(task);
        removePersistedUpload(task.storageKey);
        task.bytesPerSec = 0;
        task.state = "completed";
        this.emit();
        return;
      } catch (err) {
        if (
          this.isTaskStopped(task) ||
          (err instanceof DOMException && err.name === "AbortError")
        ) {
          return;
        }
        if (err instanceof UploadNotFoundError) {
          task.uploadUrl = null;
          task.uploadedBytes = 0;
          needsHeadSync = false;
          removePersistedUpload(task.storageKey);
          continue;
        }
        if (err instanceof OffsetMismatchError) {
          offsetMismatchRetries += 1;
          if (offsetMismatchRetries <= 1 && task.uploadUrl) {
            needsHeadSync = true;
            continue;
          }
          task.state = "failed";
          task.error = "Upload offset mismatch persisted after resync.";
          task.bytesPerSec = 0;
          this.emit();
          return;
        }
        if (err instanceof TerminalUploadError) {
          removePersistedUpload(task.storageKey);
          task.state = "failed";
          task.error = err.message;
          task.bytesPerSec = 0;
          this.emit();
          return;
        }

        // Retryable network or server error -> step down chunk size & exponential backoff
        task.chunkSize = MIN_CHUNK_SIZE;
        task.bytesPerSec = 0;
        task.state = "waiting_retry";
        task.error =
          typeof navigator !== "undefined" && navigator.onLine === false
            ? "Offline — waiting to resume"
            : err instanceof Error
              ? `${err.message} — retrying…`
              : "Connection interrupted — retrying…";
        this.emit();

        const delayMs =
          RETRY_BACKOFF_MS[Math.min(task.retryAttempt, RETRY_BACKOFF_MS.length - 1)];
        task.retryAttempt += 1;
        await this.waitForRetryOrWake(task, delayMs);

        if (this.disposed || task.state !== "waiting_retry") {
          return;
        }
        needsHeadSync = task.uploadUrl !== null;
        task.state = "uploading";
        this.emit();
      }
    }
  }

  private async createUpload(task: InternalTask): Promise<boolean> {
    task.state = "creating";
    this.emit();

    const controller = new AbortController();
    task.abortController = controller;
    try {
      const resp = await fetch("/api/uploads", {
        method: "POST",
        credentials: "same-origin",
        signal: controller.signal,
        headers: {
          "Tus-Resumable": "1.0.0",
          "Upload-Length": String(task.totalBytes),
          "Upload-Metadata": buildUploadMetadata(task.filename, task.relativePath),
        },
      });

      if (!resp.ok) {
        const { code, message } = await parseErrorResponse(resp);
        if (!isRetryableStatus(resp.status, code)) {
          throw new TerminalUploadError(resp.status, code, message);
        }
        throw new Error(message);
      }

      const location = resp.headers.get("Location");
      if (!location) {
        throw new TerminalUploadError(500, "INTERNAL_ERROR", "Server missing Location header.");
      }

      task.uploadUrl = location;
      task.uploadedBytes = 0;
      task.retryAttempt = 0;
      savePersistedUpload(task.storageKey, {
        uploadUrl: location,
        offset: 0,
        fingerprint: task.fingerprint,
      });

      const finalized = resp.headers.get("X-Lanpipe-Finalized") === "true";
      return finalized;
    } finally {
      if (task.abortController === controller) {
        task.abortController = null;
      }
    }
  }

  private async syncOffsetWithHead(task: InternalTask): Promise<void> {
    if (!task.uploadUrl) return;
    const controller = new AbortController();
    task.abortController = controller;
    try {
      const resp = await fetch(task.uploadUrl, {
        method: "HEAD",
        credentials: "same-origin",
        signal: controller.signal,
        headers: {
          "Tus-Resumable": "1.0.0",
        },
      });

      if (resp.status === 404) {
        throw new UploadNotFoundError();
      }
      if (!resp.ok) {
        const { code, message } = await parseErrorResponse(resp);
        if (!isRetryableStatus(resp.status, code)) {
          throw new TerminalUploadError(resp.status, code, message);
        }
        throw new Error(message);
      }

      const offsetRaw = resp.headers.get("Upload-Offset");
      const parsed = offsetRaw !== null ? Number(offsetRaw) : Number.NaN;
      if (!Number.isFinite(parsed) || parsed < 0) {
        throw new TerminalUploadError(500, "INTERNAL_ERROR", "Invalid Upload-Offset from server.");
      }

      task.uploadedBytes = Math.min(parsed, task.totalBytes);
      savePersistedUpload(task.storageKey, {
        uploadUrl: task.uploadUrl,
        offset: task.uploadedBytes,
        fingerprint: task.fingerprint,
      });
      this.emit();
    } finally {
      if (task.abortController === controller) {
        task.abortController = null;
      }
    }
  }

  private async uploadChunks(task: InternalTask): Promise<void> {
    task.state = "uploading";
    task.error = null;
    this.emit();

    while (
      !this.disposed &&
      task.state === "uploading" &&
      task.uploadedBytes < task.totalBytes &&
      task.uploadUrl
    ) {
      const start = task.uploadedBytes;
      const end = Math.min(start + task.chunkSize, task.totalBytes);
      const slice = task.file.slice(start, end);
      const chunkBytes = end - start;

      const controller = new AbortController();
      task.abortController = controller;
      const startedAt = performance.now();

      try {
        const resp = await fetch(task.uploadUrl, {
          method: "PATCH",
          credentials: "same-origin",
          signal: controller.signal,
          headers: {
            "Tus-Resumable": "1.0.0",
            "Content-Type": "application/offset+octet-stream",
            "Upload-Offset": String(start),
          },
          body: slice,
        });

        if (!resp.ok) {
          const { code, message } = await parseErrorResponse(resp);
          if (resp.status === 404) {
            throw new UploadNotFoundError();
          }
          if (resp.status === 409 && code === "OFFSET_MISMATCH") {
            throw new OffsetMismatchError(message);
          }
          if (!isRetryableStatus(resp.status, code)) {
            throw new TerminalUploadError(resp.status, code, message);
          }
          throw new Error(message);
        }

        const serverOffsetRaw = resp.headers.get("Upload-Offset");
        const parsedOffset =
          serverOffsetRaw !== null ? Number(serverOffsetRaw) : end;
        task.uploadedBytes = Number.isFinite(parsedOffset)
          ? Math.min(parsedOffset, task.totalBytes)
          : end;

        const elapsedSec = Math.max(0.001, (performance.now() - startedAt) / 1000);
        const speed = chunkBytes / elapsedSec;
        task.bytesPerSec = speed;
        task.retryAttempt = 0;

        // Adapt chunk size based on observed link throughput
        if (speed >= 12 * 1024 * 1024) {
          task.chunkSize = MAX_CHUNK_SIZE;
        } else if (speed >= 4 * 1024 * 1024) {
          task.chunkSize = MID_CHUNK_SIZE;
        } else if (speed >= 1.5 * 1024 * 1024) {
          task.chunkSize = DEFAULT_CHUNK_SIZE;
        } else {
          task.chunkSize = MIN_CHUNK_SIZE;
        }

        savePersistedUpload(task.storageKey, {
          uploadUrl: task.uploadUrl,
          offset: task.uploadedBytes,
          fingerprint: task.fingerprint,
        });
        this.emit();
      } finally {
        if (task.abortController === controller) {
          task.abortController = null;
        }
      }
    }
  }

  private waitForRetryOrWake(task: InternalTask, delayMs: number): Promise<void> {
    return new Promise((resolve) => {
      let settled = false;
      let timerId: number | null = null;

      const cleanup = () => {
        if (settled) return;
        settled = true;
        if (timerId !== null) {
          window.clearTimeout(timerId);
          timerId = null;
        }
        window.removeEventListener("online", onOnline);
        if (typeof document !== "undefined") {
          document.removeEventListener("visibilitychange", onVisibility);
        }
        if (task.cancelWait === cleanup) {
          task.cancelWait = null;
        }
        resolve();
      };

      const onOnline = () => cleanup();
      const onVisibility = () => {
        if (document.visibilityState === "visible") {
          cleanup();
        }
      };

      task.cancelWait = cleanup;
      window.addEventListener("online", onOnline);
      if (typeof document !== "undefined") {
        document.addEventListener("visibilitychange", onVisibility);
      }
      timerId = window.setTimeout(cleanup, delayMs);
    });
  }
}
