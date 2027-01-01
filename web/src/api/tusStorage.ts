export interface PersistedUpload {
  uploadUrl: string;
  offset: number;
  fingerprint: string;
}

export function buildStorageKey(
  sessionId: string,
  relativePath: string,
  size: number,
  lastModified: number,
): string {
  return `lanpipe:tus:${sessionId}:${relativePath}:${size}:${lastModified}`;
}

export const VALID_UPLOAD_URL = /^\/api\/uploads\/[^/?#]+$/;

export function loadPersistedUpload(key: string, fingerprint: string): PersistedUpload | null {
  try {
    if (typeof sessionStorage === "undefined") return null;
    const raw = sessionStorage.getItem(key);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null) {
      return null;
    }
    const record = parsed as Record<string, unknown>;
    if (
      typeof record.uploadUrl === "string" &&
      VALID_UPLOAD_URL.test(record.uploadUrl) &&
      typeof record.offset === "number" &&
      Number.isSafeInteger(record.offset) &&
      record.offset >= 0 &&
      record.fingerprint === fingerprint
    ) {
      return {
        uploadUrl: record.uploadUrl,
        offset: record.offset,
        fingerprint: record.fingerprint,
      };
    }
    return null;
  } catch {
    return null;
  }
}

export function savePersistedUpload(key: string, data: PersistedUpload): void {
  try {
    if (typeof sessionStorage !== "undefined") {
      sessionStorage.setItem(key, JSON.stringify(data));
    }
  } catch {
    // Ignore storage quota or private-browsing restrictions
  }
}

export function removePersistedUpload(key: string): void {
  try {
    if (typeof sessionStorage !== "undefined") {
      sessionStorage.removeItem(key);
    }
  } catch {
    // Ignore storage errors
  }
}
