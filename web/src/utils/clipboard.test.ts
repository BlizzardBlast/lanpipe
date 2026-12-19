import { afterEach, describe, expect, it, vi } from "vitest";
import { copyText } from "./clipboard";

describe("copyText plain-HTTP clipboard resilience (FR-5.2)", () => {
  afterEach(() => {
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("uses navigator.clipboard.writeText in a secure context", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(window, "isSecureContext", { value: true, configurable: true });
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const ok = await copyText("hello secure");
    expect(ok).toBe(true);
    expect(writeText).toHaveBeenCalledWith("hello secure");
  });

  it("falls back to execCommand('copy') over plain HTTP and restores focus", async () => {
    Object.defineProperty(window, "isSecureContext", { value: false, configurable: true });
    const execCommand = vi.fn().mockReturnValue(true);
    Object.defineProperty(document, "execCommand", {
      value: execCommand,
      configurable: true,
    });

    const btn = document.createElement("button");
    document.body.appendChild(btn);
    btn.focus();

    const ok = await copyText("http://192.168.1.42:8080");
    expect(ok).toBe(true);
    expect(execCommand).toHaveBeenCalledWith("copy");
    expect(document.querySelector("textarea")).toBeNull();
    expect(document.activeElement).toBe(btn);
  });

  it("returns false cleanly when both clipboard paths fail", async () => {
    Object.defineProperty(window, "isSecureContext", { value: false, configurable: true });
    Object.defineProperty(document, "execCommand", {
      value: vi.fn().mockReturnValue(false),
      configurable: true,
    });

    const ok = await copyText("fallback");
    expect(ok).toBe(false);
    expect(document.querySelector("textarea")).toBeNull();
  });
});
