import { render } from "preact";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ErrorBoundary } from "./ErrorBoundary";

function Boom(): never {
  throw new Error("boom");
}

let container: HTMLDivElement | null = null;

describe("ErrorBoundary", () => {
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

  it("renders children normally when no error is thrown", () => {
    const target = container as HTMLDivElement;
    render(
      <ErrorBoundary>
        <p>healthy</p>
      </ErrorBoundary>,
      target,
    );
    expect(target.textContent).toContain("healthy");
  });

  it("renders accessible fallback alert inside main landmark when a child throws", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const target = container as HTMLDivElement;
    render(
      <ErrorBoundary>
        <Boom />
      </ErrorBoundary>,
      target,
    );
    await vi.waitFor(() => {
      const main = target.querySelector("main.content");
      expect(main).not.toBeNull();
      expect(main?.getAttribute("role")).toBeNull();
      const alert = main?.querySelector('[role="alert"]');
      expect(alert).not.toBeNull();
      expect(alert?.textContent).toContain("Something went wrong");
      expect(alert?.querySelector("button")?.textContent).toContain("Reload");
    });
  });
});
