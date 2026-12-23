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

export function loadPersistedUpload(key: string, fingerprint: string): PersistedUpload | null {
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
