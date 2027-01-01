import { render } from "preact";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FilesView } from "./FilesView";

let container: HTMLDivElement | null = null;

describe("FilesView", () => {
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

  it("renders locale-formatted directory item counts and error banner", () => {
    render(
      <FilesView
        shared={[
          {
            id: "r_dir1",
            name: "photos",
            kind: "directory",
            size: null,
            item_count: 1420,
            mime: "application/zip",
            modified_at: null,
          },
        ]}
        received={[]}
        canSend
        canDrop={false}
        readOnly={false}
        sessionClosed={false}
        remainingUploadBytes={0}
        onConflict="rename"
        loading={false}
        error="Failed to load files."
        uploads={[]}
        onEnqueue={vi.fn()}
        onPause={vi.fn()}
        onResume={vi.fn()}
        onCancel={vi.fn()}
        onClearFinished={vi.fn()}
      />,
      container as HTMLDivElement,
    );

    expect(container?.querySelector('[role="alert"]')?.textContent).toContain(
      "Failed to load files.",
    );
    expect(container?.textContent).toContain(`${(1420).toLocaleString()} items`);
    expect(container?.textContent).toContain("Download .zip");
  });
});
