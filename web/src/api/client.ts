import { isAbortError, isObject, isReceivedFileRecord } from "../utils/guards";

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
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
  }
}

const VALID_PRIMARY_TABS = new Set<string>(["recv", "pipe", "proxy", "files", "scratchpad"]);
const VALID_CONFLICT_POLICIES = new Set<string>(["rename", "overwrite", "reject"]);

function isSessionCapabilities(value: unknown): value is SessionCapabilities {
  return (
    isObject(value) &&
    typeof value.send === "boolean" &&
    typeof value.drop === "boolean" &&
    typeof value.pipe_out === "boolean" &&
    typeof value.recv === "boolean" &&
    typeof value.scratchpad === "boolean" &&
    typeof value.proxy === "boolean"
  );
}

function isSessionLimits(value: unknown): value is SessionLimits {
  return (
    isObject(value) &&
    typeof value.max_upload_bytes === "number" &&
    typeof value.remaining_upload_bytes === "number" &&
    typeof value.max_scratchpad_item_bytes === "number" &&
    (value.pipe_buffer_lines === undefined || typeof value.pipe_buffer_lines === "number") &&
    typeof value.on_conflict === "string" &&
    VALID_CONFLICT_POLICIES.has(value.on_conflict)
  );
}

function isProxySummary(value: unknown): value is ProxySummary {
  return (
    isObject(value) &&
    typeof value.name === "string" &&
    typeof value.upstream_port === "number" &&
    typeof value.lan_port === "number" &&
    typeof value.online === "boolean"
  );
}

function isSharedResource(value: unknown): value is SharedResource {
  return (
    isObject(value) &&
    typeof value.id === "string" &&
    typeof value.name === "string" &&
    (value.kind === "file" || value.kind === "directory") &&
    (value.size === null || typeof value.size === "number") &&
    (value.item_count === undefined || typeof value.item_count === "number") &&
    typeof value.mime === "string" &&
    (value.modified_at === null || typeof value.modified_at === "string")
  );
}

function isSessionManifest(value: unknown): value is SessionManifest {
  if (!isObject(value)) return false;
  return (
    typeof value.session_id === "string" &&
    typeof value.peer_id === "string" &&
    typeof value.peer_label === "string" &&
    typeof value.read_only === "boolean" &&
    typeof value.tls === "boolean" &&
    typeof value.primary_tab === "string" &&
    VALID_PRIMARY_TABS.has(value.primary_tab) &&
    (value.expires_at === null || typeof value.expires_at === "string") &&
    isSessionCapabilities(value.capabilities) &&
    isSessionLimits(value.limits) &&
    Array.isArray(value.proxies) &&
    value.proxies.every(isProxySummary)
  );
}

function isFilesResponse(value: unknown): value is FilesResponse {
  if (!isObject(value)) return false;
  return (
    Array.isArray(value.shared) &&
    value.shared.every(isSharedResource) &&
    Array.isArray(value.received) &&
    value.received.every(isReceivedFileRecord)
  );
}

async function fetchJson<T>(
  url: string,
  validate: (value: unknown) => value is T,
  signal?: AbortSignal,
): Promise<T> {
  const response = await fetch(url, {
    credentials: "same-origin",
    cache: "no-store",
    headers: { Accept: "application/json" },
    signal,
  });
  if (!response.ok) {
    let code = "HTTP_ERROR";
    let message = `Request failed (${response.status})`;
    try {
      const parsed: unknown = await response.json();
      if (isObject(parsed) && isObject(parsed.error)) {
        if (typeof parsed.error.code === "string") code = parsed.error.code;
        if (typeof parsed.error.message === "string") message = parsed.error.message;
      }
    } catch (err) {
      if (signal?.aborted || isAbortError(err)) {
        throw err;
      }
      // Non-JSON error body
    }
    throw new ApiError(response.status, code, message);
  }
  let data: unknown;
  try {
    data = await response.json();
  } catch (err) {
    if (signal?.aborted || isAbortError(err)) {
      throw err;
    }
    throw new ApiError(response.status, "INVALID_RESPONSE", "Server returned malformed JSON.");
  }
  if (!validate(data)) {
    throw new ApiError(
      response.status,
      "INVALID_RESPONSE",
      "Server returned an unexpected payload shape.",
    );
  }
  return data;
}

export function fetchSession(signal?: AbortSignal): Promise<SessionManifest> {
  return fetchJson<SessionManifest>("/api/session", isSessionManifest, signal);
}

export function fetchFiles(signal?: AbortSignal): Promise<FilesResponse> {
  return fetchJson<FilesResponse>("/api/files", isFilesResponse, signal);
}
