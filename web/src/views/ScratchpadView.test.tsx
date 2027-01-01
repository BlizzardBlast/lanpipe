import { render } from "preact";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ScratchpadView } from "./ScratchpadView";

let container: HTMLDivElement | null = null;

describe("ScratchpadView", () => {
  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
  });

  afterEach(() => {
    if (container) {
      render(null, container);
      container = null;
    }
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("flags over-limit draft with aria-invalid, disables Send, and separates error banner", () => {
    const onAdd = vi.fn(() => true);
    const onDelete = vi.fn();
    render(
      <ScratchpadView
        items={[
          {
            id: "s1",
            text: "hello world",
            author: "iPhone",
            ts: "2026-12-17T03:00:00Z",
          },
        ]}
        maxItemBytes={5}
        readOnly={false}
        sessionClosed={false}
        actionsDisabled={false}
        error="Session is in read-only mode"
        draft="too long"
        onAdd={onAdd}
        onDelete={onDelete}
      />,
      container as HTMLDivElement,
    );

    const textarea = container?.querySelector("textarea") as HTMLTextAreaElement;
    expect(textarea.getAttribute("aria-invalid")).toBe("true");
    const sendBtn = Array.from(container?.querySelectorAll("button") ?? []).find(
      (b) => b.textContent === "Send",
    ) as HTMLButtonElement;
    expect(sendBtn.disabled).toBe(true);
    expect(container?.querySelector('[role="alert"]')?.textContent).toContain("read-only");

    const delBtn = Array.from(container?.querySelectorAll("button") ?? []).find(
      (b) => b.textContent === "Delete",
    ) as HTMLButtonElement;
    delBtn.click();
    expect(onDelete).toHaveBeenCalledWith("s1");
  });

  it("submits valid draft on Ctrl+Enter", () => {
    const onAdd = vi.fn(() => true);
    const onDraftChange = vi.fn();
    render(
      <ScratchpadView
        items={[]}
        maxItemBytes={100}
        readOnly={false}
        sessionClosed={false}
        actionsDisabled={false}
        error={null}
        draft="ls -la"
        onDraftChange={onDraftChange}
        onAdd={onAdd}
        onDelete={vi.fn()}
      />,
      container as HTMLDivElement,
    );

    const textarea = container?.querySelector("textarea") as HTMLTextAreaElement;
    textarea.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Enter", ctrlKey: true, bubbles: true }),
    );
    expect(onAdd).toHaveBeenCalledWith("ls -la");
    expect(onDraftChange).toHaveBeenCalledWith("");
  });
});
