import { render } from "preact";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { applyPipeBacklog, createInitialPipeLogState } from "../utils/pipeLog";
import { PipeView } from "./PipeView";

let container: HTMLDivElement | null = null;

describe("PipeView", () => {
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
  });

  it("toggles Wrap lines and surfaces invalid regex with aria-invalid", async () => {
    const state = applyPipeBacklog(
      {
        frames: [
          { seq: 1, ts_ms: 1000, text: "line one" },
          { seq: 2, ts_ms: 1001, text: "line two" },
        ],
        last_seq: 2,
        eof: false,
      },
      100,
    );
    render(<PipeView logState={state} sessionClosed={false} />, container as HTMLDivElement);

    const wrapBtn = Array.from(container?.querySelectorAll("button") ?? []).find(
      (b) => b.textContent === "Wrap lines",
    ) as HTMLButtonElement;
    expect(wrapBtn.getAttribute("aria-pressed")).toBe("false");
    wrapBtn.click();
    await new Promise((r) => setTimeout(r, 0));
    expect(wrapBtn.getAttribute("aria-pressed")).toBe("true");
    expect(container?.querySelector(".pipe-viewport")?.classList.contains("wrap")).toBe(true);

    const regexBtn = container?.querySelector(
      'button[aria-label="Toggle regular expression search"]',
    ) as HTMLButtonElement;
    regexBtn.click();
    const input = container?.querySelector('input[type="search"]') as HTMLInputElement;
    input.value = "[unclosed";
    input.dispatchEvent(new Event("input", { bubbles: true }));

    await new Promise((r) => setTimeout(r, 180));
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(container?.querySelector("#pipe-match-status")?.textContent).toContain("Invalid regex");
  });

  it("shows waiting empty state when log is empty", () => {
    render(
      <PipeView logState={createInitialPipeLogState()} sessionClosed={false} />,
      container as HTMLDivElement,
    );
    expect(container?.textContent).toContain("Waiting for piped stdin output");
  });
});
