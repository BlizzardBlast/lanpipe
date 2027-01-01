import { render } from "preact";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CopyFallbackDialog } from "./CopyFallbackDialog";

describe("CopyFallbackDialog", () => {
  const containers: HTMLDivElement[] = [];

  afterEach(() => {
    while (containers.length > 0) {
      const c = containers.pop();
      if (c) {
        render(null, c);
        c.remove();
      }
    }
  });

  it("traps Tab focus, dismisses on Escape, and dismisses on backdrop click", async () => {
    const container = document.createElement("div");
    document.body.appendChild(container);
    containers.push(container);
    const onClose = vi.fn();

    render(<CopyFallbackDialog text="secret text" onClose={onClose} />, container);

    const dialog = container.querySelector('[role="dialog"]');
    expect(dialog?.getAttribute("aria-modal")).toBe("true");
    const labelledBy = dialog?.getAttribute("aria-labelledby");
    const describedBy = dialog?.getAttribute("aria-describedby");
    expect(labelledBy).toBeTruthy();
    expect(describedBy).toBeTruthy();
    expect(container.querySelector(`[id="${labelledBy}"]`)?.textContent).toContain("Tap Copy");
    expect(container.querySelector(`[id="${describedBy}"]`)?.textContent).toContain(
      "Clipboard access",
    );

    const closeBtn = container.querySelector(
      "button:not(.copy-fallback-scrim)",
    ) as HTMLButtonElement | null;
    const textarea = container.querySelector("textarea");
    expect(closeBtn).not.toBeNull();
    expect(textarea).not.toBeNull();

    // Wait for Preact's async useEffect to focus the textarea and attach keydown listener.
    await vi.waitFor(() => {
      expect(document.activeElement).toBe(textarea);
    });

    // Forward Tab wraps from textarea -> closeBtn
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", cancelable: true }));
    expect(document.activeElement).toBe(closeBtn);

    // Shift+Tab wraps from closeBtn -> textarea
    window.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Tab", shiftKey: true, cancelable: true }),
    );
    expect(document.activeElement).toBe(textarea);

    // Tab when focus moved outside focusable dialog controls wraps cleanly back into dialog
    closeBtn?.blur();
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", cancelable: true }));
    expect(document.activeElement).toBe(closeBtn);

    // Backdrop scrim click closes dialog
    const scrim = container.querySelector(".copy-fallback-scrim");
    scrim?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    expect(onClose).toHaveBeenCalledTimes(1);

    // Escape closes dialog
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", cancelable: true }));
    expect(onClose).toHaveBeenCalledTimes(2);
  });
});
