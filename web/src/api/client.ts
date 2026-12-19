export type PrimaryTab = "recv" | "pipe" | "proxy" | "files" | "scratchpad";

export interface SessionCapabilities {
  send: boolean;
  drop: boolean;
  pipe_out: boolean;
  recv: boolean;
  scratchpad: boolean;
  proxy: boolean;
}

export interface SessionLimits {
  max_upload_bytes: number;
  remaining_upload_bytes: number;
  max_scratchpad_item_bytes: number;
  pipe_buffer_lines?: number;
  on_conflict: "rename" | "overwrite" | "reject";
}

export interface ProxySummary {
  name: string;
  upstream_port: number;
  lan_port: number;
  online: boolean;
}

export interface SessionManifest {
  session_id: string;
  peer_id: string;
  peer_label: string;
  read_only: boolean;
  tls: boolean;
  primary_tab: PrimaryTab;
  expires_at: string | null;
  capabilities: SessionCapabilities;
  limits: SessionLimits;
  proxies: ProxySummary[];
}

export interface SharedResource {
  id: string;
  name: string;
  kind: "file" | "directory";
  size: number | null;
  item_count?: number;
  mime: string;
  modified_at: string | null;
}

export interface ReceivedFileRecord {
  id?: string;
  name: string;
  rel_path: string;
  size: number;
  uploaded_by: string;
  completed_at: string;
}

export interface FilesResponse {
  shared: SharedResource[];
  received: ReceivedFileRecord[];
}

export class ApiError extends Error {
  constructor(
    public readonly status: number,
    public readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

async function fetchJson<T>(url: string): Promise<T> {
  const response = await fetch(url, {
    credentials: "same-origin",
    headers: { Accept: "application/json" },
  });
  if (!response.ok) {
    let code = "HTTP_ERROR";
    let message = `Request failed (${response.status})`;
    try {
      const parsed = (await response.json()) as {
        error?: { code?: string; message?: string };
      };
      if (parsed.error?.code) code = parsed.error.code;
      if (parsed.error?.message) message = parsed.error.message;
    } catch {
      // Non-JSON error body
    }
    throw new ApiError(response.status, code, message);
  }
  return (await response.json()) as T;
}

export function fetchSession(): Promise<SessionManifest> {
  return fetchJson<SessionManifest>("/api/session");
}

export function fetchFiles(): Promise<FilesResponse> {
  return fetchJson<FilesResponse>("/api/files");
}
