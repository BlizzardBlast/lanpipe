export function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isAbortError(err: unknown): boolean {
  if (typeof DOMException !== "undefined" && err instanceof DOMException) {
    return err.name === "AbortError";
  }
  return err instanceof Error && err.name === "AbortError";
}

export function isReceivedFileRecord(value: unknown): value is {
  id?: string;
  name: string;
  rel_path: string;
  size: number;
  uploaded_by: string;
  completed_at: string;
} {
  return (
    isObject(value) &&
    (value.id === undefined || typeof value.id === "string") &&
    typeof value.name === "string" &&
    typeof value.rel_path === "string" &&
    typeof value.size === "number" &&
    typeof value.uploaded_by === "string" &&
    typeof value.completed_at === "string"
  );
}
