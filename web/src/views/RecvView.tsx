import { useEffect, useRef, useState } from "preact/hooks";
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
    const parsed = JSON.parse(xhr.responseText) as {
      error?: { code?: string; message?: string };
    };
    if (parsed.error?.code) code = parsed.error.code;
    if (parsed.error?.message) message = parsed.error.message;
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
  const xhrRef = useRef<XMLHttpRequest | null>(null);

  useEffect(() => {
    return () => {
      xhrRef.current?.abort();
      xhrRef.current = null;
    };
  }, []);

  const isBusy = status.kind === "sending";
  const isFinished = status.kind === "delivered" || status.kind === "claimed";
  const canSend =
    !sessionClosed &&
    !isBusy &&
    !isFinished &&
    (mode === "file" ? selectedFile !== null : textPayload.length > 0);

  function handleSend() {
    if (!canSend) return;

    const payload: File | string | null = mode === "file" ? selectedFile : textPayload;
    if (payload === null) return;

    const total = mode === "file" ? (payload as File).size : utf8ByteLength(payload as string);
    setStatus({ kind: "sending", loaded: 0, total });

    const xhr = new XMLHttpRequest();
    xhrRef.current = xhr;
    xhr.open("POST", "/api/receive", true);
    xhr.withCredentials = true;

    if (mode === "file") {
      const file = payload as File;
      xhr.setRequestHeader("Content-Type", "application/octet-stream");
      xhr.setRequestHeader("X-Filename", encodeURIComponent(file.name));
    } else {
      xhr.setRequestHeader("Content-Type", "text/plain; charset=utf-8");
    }

    xhr.upload.onprogress = (ev) => {
      if (xhrRef.current !== xhr) return;
      const loaded = ev.loaded;
      const progressTotal = ev.lengthComputable ? ev.total : total;
      setStatus({ kind: "sending", loaded, total: progressTotal });
    };

    xhr.onload = () => {
      if (xhrRef.current !== xhr) return;
      xhrRef.current = null;

      if (xhr.status >= 200 && xhr.status < 300) {
        let bytesWritten = total;
        try {
          const parsed = JSON.parse(xhr.responseText) as { bytes_written?: number };
          if (typeof parsed.bytes_written === "number") {
            bytesWritten = parsed.bytes_written;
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
      }
    };

    xhr.send(payload);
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
        Streams raw bytes directly to host <code>stdout</code>. Only the first submission is accepted.
      </p>

      {status.kind === "delivered" ? (
        <div class="banner ok" role="status" style="border-radius: 8px;">
          Delivered! Host terminal received {formatBytes(status.bytesWritten)} (
          {status.bytesWritten.toLocaleString()} bytes). You may close this tab.
        </div>
      ) : status.kind === "claimed" ? (
        <div class="banner warn" role="alert" style="border-radius: 8px;">
          Another device already sent data to this session.
        </div>
      ) : (
        <>
          {status.kind === "error" && (
            <div class="banner error" role="alert" style="margin-bottom: 0.9rem; border-radius: 8px;">
              {status.message}
            </div>
          )}

          <div class="mode-toggle" role="tablist" aria-label="Payload type">
            <button
              type="button"
              role="tab"
              aria-selected={mode === "file"}
              class={`btn ${mode === "file" ? "btn-primary" : "btn-secondary"}`}
              disabled={isBusy}
              onClick={() => setMode("file")}
            >
              File
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={mode === "text"}
              class={`btn ${mode === "text" ? "btn-primary" : "btn-secondary"}`}
              disabled={isBusy}
              onClick={() => setMode("text")}
            >
              Text
            </button>
          </div>

          {mode === "file" ? (
            <div
              class={`dropzone ${dragOver ? "drag-over" : ""}`}
              onDragOver={(e) => {
                e.preventDefault();
                if (!isBusy && !sessionClosed) setDragOver(true);
              }}
              onDragLeave={() => setDragOver(false)}
              onDrop={(e) => {
                e.preventDefault();
                setDragOver(false);
                if (isBusy || sessionClosed) return;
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
                class="sr-only"
                aria-label="Choose file to send"
                disabled={isBusy || sessionClosed}
                onChange={(e) => {
                  const file = e.currentTarget.files?.[0] ?? null;
                  setSelectedFile(file);
                  if (status.kind === "error") setStatus({ kind: "ready" });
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
            <div class="composer" style="margin-bottom: 0.75rem;">
              <textarea
                aria-label="Text payload to send to host stdout"
                placeholder="Paste text or JSON to pipe into host stdout…"
                value={textPayload}
                disabled={isBusy || sessionClosed}
                onInput={(e) => {
                  setTextPayload(e.currentTarget.value);
                  if (status.kind === "error") setStatus({ kind: "ready" });
                }}
              />
              <div class="byte-counter">
                {utf8ByteLength(textPayload).toLocaleString()} bytes
              </div>
            </div>
          )}

          {status.kind === "sending" && (
            <div class="recv-progress" aria-live="polite">
              <div class="progress-track">
                <div class="progress-fill" style={`width: ${pct}%`} />
              </div>
              <div class="file-sub">
                Sending {pct}% ({formatBytes(status.loaded)} / {formatBytes(status.total)})
              </div>
            </div>
          )}

          <div class="recv-actions">
            <button
              type="button"
              class="btn btn-primary"
              disabled={!canSend}
              onClick={handleSend}
            >
              {isBusy ? "Sending…" : "Send"}
            </button>
          </div>
        </>
      )}
    </section>
  );
}
