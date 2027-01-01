import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { formatBytes, utf8ByteLength } from "../utils/format";

interface RecvViewProps {
  sessionClosed: boolean;
}

type RecvMode = "file" | "text";
type RecvState =
  | { kind: "ready" }
  | { kind: "sending"; loaded: number; total: number }
  | { kind: "delivered"; bytesWritten: number }
  | { kind: "claimed" }
  | { kind: "error"; message: string };

function parseXhrError(xhr: XMLHttpRequest): { code: string; message: string } {
  let code = `HTTP_${xhr.status}`;
  let message = `Failed to send (${xhr.status || "network error"})`;
  try {
    const parsed: unknown = JSON.parse(xhr.responseText);
    if (typeof parsed === "object" && parsed !== null) {
      const errObj = (parsed as { error?: unknown }).error;
      if (typeof errObj === "object" && errObj !== null) {
        const rec = errObj as Record<string, unknown>;
        if (typeof rec.code === "string") code = rec.code;
        if (typeof rec.message === "string") message = rec.message;
      }
    }
  } catch {
    // Non-JSON response
  }
  return { code, message };
}

export function RecvView({ sessionClosed }: RecvViewProps) {
  const [mode, setMode] = useState<RecvMode>("file");
  const [selectedFile, setSelectedFile] = useState<File | null>(null);
  const [textPayload, setTextPayload] = useState("");
  const [dragOver, setDragOver] = useState(false);
  const [status, setStatus] = useState<RecvState>({ kind: "ready" });
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const fileTabRef = useRef<HTMLButtonElement | null>(null);
  const textTabRef = useRef<HTMLButtonElement | null>(null);
  const xhrRef = useRef<XMLHttpRequest | null>(null);

  useEffect(() => {
    return () => {
      xhrRef.current?.abort();
      xhrRef.current = null;
    };
  }, []);

  const isBusy = status.kind === "sending";
  const isFinished = status.kind === "delivered" || status.kind === "claimed";
  const textBytes = useMemo(() => utf8ByteLength(textPayload), [textPayload]);
  const canSend =
    !sessionClosed &&
    !isBusy &&
    !isFinished &&
    (mode === "file" ? selectedFile !== null : textPayload.length > 0);

  useEffect(() => {
    if (sessionClosed || isBusy) {
      setDragOver(false);
    }
  }, [sessionClosed, isBusy]);

  function handleSend() {
    if (!canSend) return;

    let payload: File | string;
    let total: number;
    const xhr = new XMLHttpRequest();
    xhrRef.current = xhr;
    xhr.open("POST", "/api/receive", true);
    xhr.withCredentials = true;

    if (mode === "file") {
      if (!selectedFile) return;
      payload = selectedFile;
      total = selectedFile.size;
      xhr.setRequestHeader("Content-Type", "application/octet-stream");
      xhr.setRequestHeader("X-Filename", encodeURIComponent(selectedFile.name));
    } else {
      payload = textPayload;
      total = textBytes;
      xhr.setRequestHeader("Content-Type", "text/plain; charset=utf-8");
    }

    setStatus({ kind: "sending", loaded: 0, total });

    xhr.upload.onprogress = (ev) => {
      if (xhrRef.current !== xhr) return;
      const loaded = ev.loaded;
      const progressTotal = ev.lengthComputable && ev.total > 0 ? ev.total : total;
      setStatus({ kind: "sending", loaded, total: progressTotal });
    };

    xhr.onload = () => {
      if (xhrRef.current !== xhr) return;
      xhrRef.current = null;

      if (xhr.status >= 200 && xhr.status < 300) {
        let bytesWritten = total;
        try {
          const parsed: unknown = JSON.parse(xhr.responseText);
          if (
            typeof parsed === "object" &&
            parsed !== null &&
            typeof (parsed as Record<string, unknown>).bytes_written === "number"
          ) {
            bytesWritten = (parsed as { bytes_written: number }).bytes_written;
          }
        } catch {
          // Fallback to total
        }
        setStatus({ kind: "delivered", bytesWritten });
        return;
      }

      const { code, message } = parseXhrError(xhr);
      if (xhr.status === 409 && code === "RECV_ALREADY_CLAIMED") {
        setStatus({ kind: "claimed" });
      } else {
        setStatus({ kind: "error", message });
      }
    };

    xhr.onerror = () => {
      if (xhrRef.current !== xhr) return;
      xhrRef.current = null;
      setStatus({
        kind: "error",
        message: "Network error while streaming to host terminal.",
      });
    };

    xhr.onabort = () => {
      if (xhrRef.current === xhr) {
        xhrRef.current = null;
        setStatus((prev) => (prev.kind === "sending" ? { kind: "ready" } : prev));
      }
    };

    xhr.send(payload);
  }

  function handleCancel() {
    xhrRef.current?.abort();
    xhrRef.current = null;
    setStatus({ kind: "ready" });
  }

  function handleModeKeyDown(e: KeyboardEvent) {
    if (isBusy) return;
    let next: RecvMode | null = null;
    if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
      next = mode === "file" ? "text" : "file";
    } else if (e.key === "Home") {
      next = "file";
    } else if (e.key === "End") {
      next = "text";
    }
    if (!next) return;
    e.preventDefault();
    setMode(next);
    (next === "file" ? fileTabRef : textTabRef).current?.focus();
  }

  const pct =
    status.kind === "sending" && status.total > 0
      ? Math.min(100, Math.round((status.loaded / status.total) * 100))
      : status.kind === "sending"
        ? 100
        : 0;

  return (
    <section class="card recv-card" aria-label="Send to Host Terminal">
      <h1 class="recv-title">Send to Host Terminal</h1>
      <p class="recv-sub">
        Streams raw bytes directly to host <code>stdout</code>. Only the first submission is
        accepted.
      </p>

      {status.kind === "delivered" ? (
        <div class="banner ok banner-rounded" role="status">
          Delivered! Host terminal received {formatBytes(status.bytesWritten)} (
          {status.bytesWritten.toLocaleString()} bytes). You may close this tab.
        </div>
      ) : status.kind === "claimed" ? (
        <div class="banner warn banner-rounded" role="alert">
          Another device already sent data to this session.
        </div>
      ) : (
        <>
          {status.kind === "error" && (
            <div class="banner error banner-inline banner-inline-md" role="alert">
              {status.message}
            </div>
          )}

          <div class="mode-toggle" role="tablist" aria-label="Payload type">
            <button
              id="recv-tab-file"
              ref={fileTabRef}
              type="button"
              role="tab"
              aria-selected={mode === "file"}
              aria-controls={mode === "file" ? "recv-panel-file" : undefined}
              tabIndex={mode === "file" ? 0 : -1}
              class={`btn ${mode === "file" ? "btn-primary" : "btn-secondary"}`}
              disabled={isBusy}
              onClick={() => setMode("file")}
              onKeyDown={handleModeKeyDown}
            >
              File
            </button>
            <button
              id="recv-tab-text"
              ref={textTabRef}
              type="button"
              role="tab"
              aria-selected={mode === "text"}
              aria-controls={mode === "text" ? "recv-panel-text" : undefined}
              tabIndex={mode === "text" ? 0 : -1}
              class={`btn ${mode === "text" ? "btn-primary" : "btn-secondary"}`}
              disabled={isBusy}
              onClick={() => setMode("text")}
              onKeyDown={handleModeKeyDown}
            >
              Text
            </button>
          </div>

          <div id={`recv-panel-${mode}`} role="tabpanel" aria-labelledby={`recv-tab-${mode}`}>
            {mode === "file" ? (
              // biome-ignore lint/a11y/noStaticElementInteractions: dropzone wraps accessible file picker button
              <div
                class={`dropzone ${dragOver ? "drag-over" : ""}`}
                onDragOver={(e) => {
                  e.preventDefault();
                  if (!isBusy && !sessionClosed) setDragOver(true);
                }}
                onDragLeave={(e) => {
                  if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                    setDragOver(false);
                  }
                }}
                onDrop={(e) => {
                  e.preventDefault();
                  setDragOver(false);
                  if (isBusy || sessionClosed) return;
                  const firstItem = e.dataTransfer?.items?.[0] as
                    | (DataTransferItem & {
                        webkitGetAsEntry?: () => { isDirectory?: boolean } | null;
                      })
                    | undefined;
                  if (firstItem?.webkitGetAsEntry?.()?.isDirectory) {
                    setStatus({
                      kind: "error",
                      message: "Folders cannot be streamed to stdout; drop a single file instead.",
                    });
                    return;
                  }
                  const file = e.dataTransfer?.files?.[0] ?? null;
                  if (file) {
                    setSelectedFile(file);
                    if (status.kind === "error") setStatus({ kind: "ready" });
                  }
                }}
              >
                <input
                  ref={fileInputRef}
                  type="file"
                  tabIndex={-1}
                  aria-hidden="true"
                  class="sr-only"
                  disabled={isBusy || sessionClosed}
                  onChange={(e) => {
                    const file = e.currentTarget.files?.[0] ?? null;
                    e.currentTarget.value = "";
                    if (file) {
                      setSelectedFile(file);
                      if (status.kind === "error") setStatus({ kind: "ready" });
                    }
                  }}
                />
                {selectedFile ? (
                  <div class="dropzone-selected">
                    <div class="file-name">{selectedFile.name}</div>
                    <div class="file-sub">{formatBytes(selectedFile.size)}</div>
                  </div>
                ) : (
                  <p class="dropzone-hint">Drop a single file here or tap to choose.</p>
                )}
                <button
                  type="button"
                  class="btn btn-secondary"
                  disabled={isBusy || sessionClosed}
                  onClick={() => fileInputRef.current?.click()}
                >
                  {selectedFile ? "Change File" : "Select File"}
                </button>
              </div>
            ) : (
              <div class="composer recv-composer">
                <textarea
                  aria-label="Text payload to send to host stdout"
                  placeholder="Paste text or JSON to pipe into host stdout… (Ctrl/Cmd + Enter to send)"
                  value={textPayload}
                  disabled={isBusy || sessionClosed}
                  onInput={(e) => {
                    setTextPayload(e.currentTarget.value);
                    if (status.kind === "error") setStatus({ kind: "ready" });
                  }}
                  onKeyDown={(e) => {
                    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                      e.preventDefault();
                      handleSend();
                    }
                  }}
                />
                <div class="byte-counter">{textBytes.toLocaleString()} bytes</div>
              </div>
            )}
          </div>

          {status.kind === "sending" && (
            <div class="recv-progress">
              <div
                class="progress-track"
                role="progressbar"
                aria-label="Send progress"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={pct}
              >
                <div class="progress-fill" style={{ width: `${pct}%` }} />
              </div>
              <div class="file-sub">
                Sending {pct}% ({formatBytes(status.loaded)} / {formatBytes(status.total)})
              </div>
            </div>
          )}

          <div class="recv-actions">
            {isBusy && (
              <button type="button" class="btn btn-danger" onClick={handleCancel}>
                Cancel
              </button>
            )}
            <button type="button" class="btn btn-primary" disabled={!canSend} onClick={handleSend}>
              {isBusy ? "Sending…" : "Send"}
            </button>
          </div>
        </>
      )}
    </section>
  );
}
