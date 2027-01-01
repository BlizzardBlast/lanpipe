import { afterEach, describe, expect, it, vi } from "vitest";
import { copyText } from "./clipboard";

describe("copyText plain-HTTP clipboard resilience (FR-5.2)", () => {
  const originalDescriptors: Array<{
    target: object;
    key: string;
    descriptor: PropertyDescriptor | undefined;
  }> = [];

  function defineTempProp(target: object, key: string, value: unknown) {
    originalDescriptors.push({
      target,
      key,
      descriptor: Object.getOwnPropertyDescriptor(target, key),
    });
    Object.defineProperty(target, key, { value, configurable: true });
  }

  afterEach(() => {
    while (originalDescriptors.length > 0) {
      const entry = originalDescriptors.pop();
      if (!entry) break;
      if (entry.descriptor) {
        Object.defineProperty(entry.target, entry.key, entry.descriptor);
      } else {
        delete (entry.target as Record<string, unknown>)[entry.key];
      }
    }
    document.body.innerHTML = "";
    vi.restoreAllMocks();
  });

  it("uses navigator.clipboard.writeText in a secure context", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    defineTempProp(window, "isSecureContext", true);
    defineTempProp(navigator, "clipboard", { writeText });

    const ok = await copyText("hello secure");
    expect(ok).toBe(true);
    expect(writeText).toHaveBeenCalledWith("hello secure");
  });

  it("falls back to execCommand('copy') over plain HTTP and restores focus", async () => {
    defineTempProp(window, "isSecureContext", false);
    const execCommand = vi.fn().mockReturnValue(true);
    defineTempProp(document, "execCommand", execCommand);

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
    defineTempProp(window, "isSecureContext", false);
    defineTempProp(document, "execCommand", vi.fn().mockReturnValue(false));

    const ok = await copyText("fallback");
    expect(ok).toBe(false);
    expect(document.querySelector("textarea")).toBeNull();
  });
});
