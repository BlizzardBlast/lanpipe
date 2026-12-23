import { useEffect, useRef, useState } from "preact/hooks";
import type { SessionManifest } from "../api/client";
import { TusUploadQueue, type TusUploadSnapshot } from "../api/tus";
import type { ConnectionState } from "../api/ws";

export function useUploadQueue(
  session: SessionManifest | null,
  connState: ConnectionState,
  onUploadFinished: () => void,
) {
  const [uploads, setUploads] = useState<TusUploadSnapshot[]>([]);
  const queueRef = useRef<TusUploadQueue | null>(null);
  const onUploadFinishedRef = useRef(onUploadFinished);
  onUploadFinishedRef.current = onUploadFinished;

  useEffect(() => {
    if (!session || !session.capabilities.drop || session.read_only) {
      queueRef.current?.dispose();
      queueRef.current = null;
      setUploads([]);
      return;
    }

    const queue = new TusUploadQueue(
      session.session_id,
      (snapshots) => setUploads(snapshots),
      2,
      () => onUploadFinishedRef.current(),
    );
    queueRef.current = queue;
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
      queueRef.current?.dispose();
    }
  }, [connState]);

  return { uploads, queueRef };
}
