import { render } from "preact";
import { act } from "preact/test-utils";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { THEME_STORAGE_KEY, useTheme } from "./useTheme";

let latestTheme!: ReturnType<typeof useTheme>;
let container: HTMLDivElement | null = null;

function Harness() {
  latestTheme = useTheme();
  return <span data-dark={String(latestTheme.isEffectiveDark)} />;
}

describe("useTheme", () => {
  let changeListener: ((ev: MediaQueryListEvent) => void) | null = null;

  beforeEach(() => {
    localStorage.clear();
    document.documentElement.removeAttribute("data-theme");
    changeListener = null;
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: false,
      media: query,
      addEventListener: (_type: string, cb: (ev: MediaQueryListEvent) => void) => {
        changeListener = cb;
      },
      removeEventListener: vi.fn(),
    }));
    container = document.createElement("div");
    document.body.appendChild(container);
  });

  afterEach(() => {
    if (container) {
      render(null, container);
      container = null;
    }
    vi.unstubAllGlobals();
    localStorage.clear();
    document.documentElement.removeAttribute("data-theme");
    document.body.innerHTML = "";
  });

  it("follows system preference in auto mode and updates on matchMedia change", () => {
    act(() => {
      render(<Harness />, container as HTMLDivElement);
    });
    expect(latestTheme.isEffectiveDark).toBe(false);
    expect(document.documentElement.getAttribute("data-theme")).toBeNull();

    act(() => {
      changeListener?.({ matches: true } as MediaQueryListEvent);
    });
    expect(latestTheme.isEffectiveDark).toBe(true);
    expect(document.documentElement.getAttribute("data-theme")).toBeNull();
  });

  it("toggles explicit theme and tolerates localStorage SecurityError", () => {
    const getItemSpy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new DOMException("blocked", "SecurityError");
    });
    const setItemSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("blocked", "SecurityError");
    });

    act(() => {
      render(<Harness />, container as HTMLDivElement);
    });
    expect(latestTheme.isEffectiveDark).toBe(false);

    act(() => {
      latestTheme.toggleTheme();
    });
    expect(latestTheme.isEffectiveDark).toBe(true);
    expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
    expect(setItemSpy).toHaveBeenCalledWith(THEME_STORAGE_KEY, "dark");

    act(() => {
      latestTheme.toggleTheme();
    });
    expect(latestTheme.isEffectiveDark).toBe(false);
    expect(document.documentElement.getAttribute("data-theme")).toBe("light");

    getItemSpy.mockRestore();
    setItemSpy.mockRestore();
  });
});
