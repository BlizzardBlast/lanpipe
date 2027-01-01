import { useCallback, useEffect, useRef, useState } from "preact/hooks";
import type { SessionManifest } from "../api/client";
import { type TusUploadItem, TusUploadQueue, type TusUploadSnapshot } from "../api/tus";
import type { ConnectionState } from "../api/ws";

export function useUploadQueue(
  session: SessionManifest | null,
  connState: ConnectionState,
  onQuotaReleased: () => void,
) {
  const [uploads, setUploads] = useState<TusUploadSnapshot[]>([]);
  const queueRef = useRef<TusUploadQueue | null>(null);
  const onQuotaReleasedRef = useRef(onQuotaReleased);
  const connStateRef = useRef(connState);

  useEffect(() => {
    onQuotaReleasedRef.current = onQuotaReleased;
  }, [onQuotaReleased]);

  useEffect(() => {
    connStateRef.current = connState;
  }, [connState]);

  useEffect(() => {
    if (!session?.capabilities.drop || session.read_only) {
      queueRef.current?.dispose();
      queueRef.current = null;
      setUploads([]);
      return;
    }

    const queue = new TusUploadQueue(
      session.session_id,
      (snapshots) => setUploads(snapshots),
      2,
      () => onQuotaReleasedRef.current(),
    );
    queueRef.current = queue;
    if (connStateRef.current === "closed") {
      queue.closeSession();
    }
    return () => {
      queue.dispose();
      if (queueRef.current === queue) {
        queueRef.current = null;
      }
      setUploads([]);
    };
  }, [session?.session_id, session?.capabilities.drop, session?.read_only]);

  useEffect(() => {
    if (connState === "closed") {
      queueRef.current?.closeSession();
    }
  }, [connState]);

  const enqueue = useCallback((items: TusUploadItem[]) => {
    queueRef.current?.enqueue(items);
  }, []);
  const pause = useCallback((id: string) => {
    queueRef.current?.pause(id);
  }, []);
  const resume = useCallback((id: string) => {
    queueRef.current?.resume(id);
  }, []);
  const cancel = useCallback((id: string) => {
    queueRef.current?.cancel(id);
  }, []);
  const clearFinished = useCallback(() => {
    queueRef.current?.clearFinished();
  }, []);

  return { uploads, enqueue, pause, resume, cancel, clearFinished };
}
