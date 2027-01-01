import { render } from "preact";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { copyText } from "./clipboard";
import { useCopyFeedback } from "./useCopyFeedback";

vi.mock("./clipboard", () => ({
  copyText: vi.fn(),
}));

let latestCopy!: ReturnType<typeof useCopyFeedback>;
let container: HTMLDivElement | null = null;

function Harness() {
  latestCopy = useCopyFeedback(500);
  return <span />;
}

describe("useCopyFeedback", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.mocked(copyText).mockReset();
    container = document.createElement("div");
    document.body.appendChild(container);
  });

  afterEach(() => {
    if (container) {
      render(null, container);
      container = null;
    }
    vi.useRealTimers();
    document.body.innerHTML = "";
  });

  it("sets copiedKey, resets after timeout, and ignores stale concurrent copy results", async () => {
    let resolveFirst!: (ok: boolean) => void;
    let resolveSecond!: (ok: boolean) => void;
    vi.mocked(copyText)
      .mockImplementationOnce(
        () =>
          new Promise((r) => {
            resolveFirst = r;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise((r) => {
            resolveSecond = r;
          }),
      );

    render(<Harness />, container as HTMLDivElement);

    const p1 = latestCopy.copy("a", "text-a");
    const p2 = latestCopy.copy("b", "text-b");
    resolveSecond(true);
    await p2;
    await vi.waitFor(() => expect(latestCopy.copiedKey).toBe("b"));

    // Late resolution of first copy must not overwrite "b" or open fallback dialog.
    resolveFirst(false);
    await p1;
    expect(latestCopy.copiedKey).toBe("b");
    expect(latestCopy.fallbackText).toBeNull();

    vi.advanceTimersByTime(500);
    await vi.waitFor(() => expect(latestCopy.copiedKey).toBeNull());
  });
});
