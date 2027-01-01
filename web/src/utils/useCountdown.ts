import { useEffect, useState } from "preact/hooks";
import { formatCountdown } from "./format";

export function useCountdown(expiresAt?: string | null): string | null {
  const [countdown, setCountdown] = useState<string | null>(null);

  useEffect(() => {
    if (!expiresAt) {
      setCountdown(null);
      return;
    }
    const target = Date.parse(expiresAt);
    if (Number.isNaN(target)) {
      setCountdown(null);
      return;
    }
    let id: number | null = null;
    const tick = () => {
      setCountdown(formatCountdown(expiresAt));
      if (Date.now() >= target && id !== null) {
        window.clearInterval(id);
        id = null;
      }
    };
    tick();
    if (Date.now() < target) {
      id = window.setInterval(tick, 1000);
    }
    return () => {
      if (id !== null) {
        window.clearInterval(id);
      }
    };
  }, [expiresAt]);

  return countdown;
}
