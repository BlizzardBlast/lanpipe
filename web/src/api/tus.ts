import { isAbortError } from "../utils/guards";
import {
  buildStorageKey,
  loadPersistedUpload,
  removePersistedUpload,
  savePersistedUpload,
  VALID_UPLOAD_URL,
} from "./tusStorage";

export { buildStorageKey };

export const MIN_CHUNK_SIZE = 1 * 1024 * 1024;
export const DEFAULT_CHUNK_SIZE = 4 * 1024 * 1024;
export const MAX_CHUNK_SIZE = 8 * 1024 * 1024;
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

interface ApiErrorPayload {
  error?: {
    code?: string;
    message?: string;
  };
}

const UTF8_ENCODER = new TextEncoder();

export function encodeBase64Utf8(input: string): string {
  const bytes = UTF8_ENCODER.encode(input);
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

async function parseErrorResponse(resp: Response): Promise<{ code: string; message: string }> {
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

function parseStrictOffset(raw: string | null): number | null {
  if (raw === null) return null;
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const value = Number(trimmed);
  return Number.isSafeInteger(value) ? value : null;
}

function validateUploadLocation(raw: string): string | null {
  try {
    const origin =
      typeof window !== "undefined" && window.location?.origin
        ? window.location.origin
        : "http://localhost";
    const resolved = new URL(raw, origin);
    if (
      resolved.origin !== origin ||
      resolved.search !== "" ||
      !VALID_UPLOAD_URL.test(resolved.pathname)
    ) {
      return null;
    }
    return resolved.pathname;
  } catch {
    return null;
  }
}

class TerminalUploadError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "TerminalUploadError";
    this.status = status;
    this.code = code;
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
  private readonly sessionId: string;
  private readonly onUpdate: (snapshots: TusUploadSnapshot[]) => void;
  private readonly concurrency: number;
  private readonly onDeleteSettled?: () => void;
  private readonly tasks: InternalTask[] = [];
  private activeCount = 0;
  private disposed = false;
  private nextId = 1;

  constructor(
    sessionId: string,
    onUpdate: (snapshots: TusUploadSnapshot[]) => void,
    concurrency = 2,
    onDeleteSettled?: () => void,
  ) {
    this.sessionId = sessionId;
    this.onUpdate = onUpdate;
    this.concurrency = concurrency;
    this.onDeleteSettled = onDeleteSettled;
  }

  enqueue(items: TusUploadItem[]): void {
    if (this.disposed || items.length === 0) return;

    for (const item of items) {
      const relativePath = item.relativePath || item.file.name;
      const fingerprint = `${relativePath}:${item.file.size}:${item.file.lastModified}`;
      const baseKey = buildStorageKey(
        this.sessionId,
        relativePath,
        item.file.size,
        item.file.lastModified,
      );
      // Avoid sharing an active or resumable failed upload URL when the same file is enqueued again.
      const keyInUse = this.tasks.some(
        (t) => t.storageKey === baseKey && t.state !== "completed" && t.state !== "cancelled",
      );
      const id = `u_${this.nextId++}`;
      const key = keyInUse ? `${baseKey}:${id}` : baseKey;
      const saved = keyInUse ? null : loadPersistedUpload(key, fingerprint);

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
    if (this.disposed) return;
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
    if (this.disposed) return;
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
    if (this.disposed) return;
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
      this.deleteRemoteUpload(urlToDelete);
    }

    this.emit();
    this.pump();
  }

  private deleteRemoteUpload(url: string): void {
    void fetch(url, {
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

  clearFinished(): void {
    for (let i = this.tasks.length - 1; i >= 0; i -= 1) {
      const task = this.tasks[i];
      if (
        task &&
        (task.state === "completed" || task.state === "cancelled" || task.state === "failed")
      ) {
        if (task.state === "failed" && task.uploadUrl) {
          removePersistedUpload(task.storageKey);
          const urlToDelete = task.uploadUrl;
          task.uploadUrl = null;
          this.deleteRemoteUpload(urlToDelete);
        }
        this.tasks.splice(i, 1);
      }
    }
    this.emit();
  }

  closeSession(): void {
    if (this.disposed) return;
    this.disposed = true;
    let changed = false;
    for (const task of this.tasks) {
      if (
        task.state === "queued" ||
        task.state === "creating" ||
        task.state === "uploading" ||
        task.state === "waiting_retry" ||
        task.state === "paused"
      ) {
        task.state = "failed";
        task.error = "Session ended on host.";
        task.bytesPerSec = 0;
        changed = true;
      }
      task.abortController?.abort();
      task.cancelWait?.();
    }
    if (changed) {
      this.emit();
    }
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

  private isTaskCancelled(task: InternalTask): boolean {
    return task.state === "cancelled";
  }

  private async runTask(task: InternalTask): Promise<void> {
    let offsetMismatchRetries = 0;
    let needsHeadSync = task.uploadUrl !== null;

    while (!this.isTaskStopped(task)) {
      try {
        if (!task.uploadUrl) {
          const finalizedImmediately = await this.createUpload(task);
          needsHeadSync = false;
          // Handle zero-byte immediate finalization before checking `paused` so resuming
          // later cannot re-upload a duplicate file after the server already completed it.
          if (finalizedImmediately && !this.disposed && !this.isTaskCancelled(task)) {
            removePersistedUpload(task.storageKey);
            task.uploadedBytes = task.totalBytes;
            task.bytesPerSec = 0;
            task.state = "completed";
            this.emit();
            return;
          }
          if (this.isTaskStopped(task)) {
            return;
          }
        } else if (needsHeadSync) {
          await this.syncOffsetWithHead(task);
          needsHeadSync = false;
          if (this.isTaskStopped(task)) {
            return;
          }
        }

        if (task.uploadedBytes >= task.totalBytes) {
          removePersistedUpload(task.storageKey);
          task.bytesPerSec = 0;
          task.state = "completed";
          this.emit();
          return;
        }

        const progressed = await this.uploadChunks(task, () => {
          offsetMismatchRetries = 0;
        });
        if (
          progressed &&
          task.uploadedBytes >= task.totalBytes &&
          !this.disposed &&
          !this.isTaskCancelled(task)
        ) {
          removePersistedUpload(task.storageKey);
          task.bytesPerSec = 0;
          task.state = "completed";
          this.emit();
          return;
        }
        if (this.isTaskStopped(task) || !progressed || task.uploadedBytes < task.totalBytes) {
          return;
        }

        removePersistedUpload(task.storageKey);
        task.bytesPerSec = 0;
        task.state = "completed";
        this.emit();
        return;
      } catch (err) {
        if (this.isTaskStopped(task) || isAbortError(err)) {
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
          removePersistedUpload(task.storageKey);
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

        const idx = Math.min(task.retryAttempt, RETRY_BACKOFF_MS.length - 1);
        const delayMs = RETRY_BACKOFF_MS[idx] ?? 15_000;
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

      const rawLocation = resp.headers.get("Location");
      if (!rawLocation) {
        throw new TerminalUploadError(500, "INTERNAL_ERROR", "Server missing Location header.");
      }
      const location = validateUploadLocation(rawLocation);
      if (!location) {
        throw new TerminalUploadError(
          500,
          "INTERNAL_ERROR",
          "Server returned invalid Location header.",
        );
      }

      const finalizedImmediately = resp.headers.get("X-Lanpipe-Finalized") === "true";
      if (this.isTaskCancelled(task)) {
        if (!finalizedImmediately) {
          this.deleteRemoteUpload(location);
        }
        return false;
      }

      task.uploadUrl = location;
      task.uploadedBytes = 0;
      task.retryAttempt = 0;
      if (!this.isTaskStopped(task)) {
        savePersistedUpload(task.storageKey, {
          uploadUrl: location,
          offset: 0,
          fingerprint: task.fingerprint,
        });
      }

      return finalizedImmediately;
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

      const parsed = parseStrictOffset(resp.headers.get("Upload-Offset"));
      if (parsed === null || parsed > task.totalBytes) {
        throw new UploadNotFoundError();
      }
      const rawLength = resp.headers.get("Upload-Length");
      if (rawLength !== null) {
        const declaredLength = parseStrictOffset(rawLength);
        if (declaredLength !== task.totalBytes) {
          throw new UploadNotFoundError();
        }
      }

      if (this.isTaskStopped(task)) return;

      task.uploadedBytes = parsed;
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

  private async uploadChunks(task: InternalTask, onChunkProgress: () => void): Promise<boolean> {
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
        if (serverOffsetRaw === null) {
          throw new TerminalUploadError(
            500,
            "INTERNAL_ERROR",
            "Server missing Upload-Offset header.",
          );
        }
        const parsed = parseStrictOffset(serverOffsetRaw);
        if (parsed === null || parsed <= start || parsed > end) {
          throw new TerminalUploadError(
            500,
            "INTERNAL_ERROR",
            "Server returned invalid or non-advancing Upload-Offset.",
          );
        }
        const nextOffset = parsed;

        // If the final chunk completed on the server while paused, finalize locally so
        // resuming later cannot hit 404 and re-upload a duplicate file.
        if (nextOffset >= task.totalBytes && !this.disposed && !this.isTaskCancelled(task)) {
          task.uploadedBytes = nextOffset;
          onChunkProgress();
          return true;
        }

        if (this.isTaskStopped(task)) {
          return false;
        }

        task.uploadedBytes = nextOffset;
        onChunkProgress();

        const elapsedSec = Math.max(0.001, (performance.now() - startedAt) / 1000);
        const committedBytes = nextOffset - start;
        const speed = committedBytes / elapsedSec;
        task.bytesPerSec = speed;
        task.retryAttempt = 0;

        // Adapt chunk size based on observed link throughput
        if (speed >= 8 * 1024 * 1024) {
          task.chunkSize = MAX_CHUNK_SIZE;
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

    return task.uploadedBytes >= task.totalBytes;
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
