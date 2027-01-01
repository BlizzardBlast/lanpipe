import { render } from "preact";
import { act } from "preact/test-utils";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useCountdown } from "./useCountdown";

function Probe({ expiresAt }: { expiresAt?: string | null }) {
  const value = useCountdown(expiresAt);
  return <span data-testid="val">{value ?? "null"}</span>;
}

let container: HTMLDivElement | null = null;

describe("useCountdown", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-12-17T03:00:00Z"));
    container = document.createElement("div");
    document.body.appendChild(container);
  });

  afterEach(() => {
    if (container) {
      const target = container;
      act(() => {
        render(null, target);
      });
      container = null;
    }
    vi.useRealTimers();
    document.body.innerHTML = "";
  });

  it("returns null and creates no interval when missing or invalid", () => {
    const setIntervalSpy = vi.spyOn(window, "setInterval");
    const target = container as HTMLDivElement;

    act(() => {
      render(<Probe expiresAt={null} />, target);
    });
    expect(target.textContent).toBe("null");
    expect(setIntervalSpy).not.toHaveBeenCalled();

    act(() => {
      render(<Probe expiresAt="not-a-date" />, target);
    });
    expect(target.textContent).toBe("null");
    expect(setIntervalSpy).not.toHaveBeenCalled();
  });

  it("counts down and clears interval upon expiry", () => {
    const clearIntervalSpy = vi.spyOn(window, "clearInterval");
    const target = container as HTMLDivElement;

    act(() => {
      render(<Probe expiresAt="2026-12-17T03:00:02Z" />, target);
    });
    expect(target.textContent).toBe("00:02");

    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(target.textContent).toBe("00:01");

    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(target.textContent).toBe("00:00");
    expect(clearIntervalSpy).toHaveBeenCalled();
  });
});
