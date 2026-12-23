import { useRef, useState } from "preact/hooks";
import type { PrimaryTab } from "./api/client";
import type { TusUploadItem } from "./api/tus";
import { BrandMark, MoonIcon, SunIcon } from "./components/Icons";
import { enabledTabs } from "./utils/tabs";
import { useCountdown } from "./utils/useCountdown";
import { useTheme } from "./utils/useTheme";
import { useUploadQueue } from "./utils/useUploadQueue";
import { useWorkspaceSession } from "./utils/useWorkspaceSession";
import { FilesView } from "./views/FilesView";
import { PipeView } from "./views/PipeView";
import { ProxyView } from "./views/ProxyView";
import { RecvView } from "./views/RecvView";
import { ScratchpadView } from "./views/ScratchpadView";

export {
  appendBoundedScratchItem,
  MAX_SCRATCHPAD_ITEMS,
  MAX_SCRATCHPAD_TOTAL_BYTES,
} from "./utils/scratchpad";
export { enabledTabs, type TabDescriptor } from "./utils/tabs";

export function App() {
  const [activeTab, setActiveTab] = useState<PrimaryTab>("files");
  const tabRefs = useRef<Record<string, HTMLButtonElement | null>>({});

  const {
    session,
    bootError,
    connState,
    files,
    filesLoading,
    filesError,
    pipeLog,
    scratchItems,
    scratchError,
    socketRef,
    refreshSessionRef,
  } = useWorkspaceSession((manifest) => setActiveTab(manifest.primary_tab));

  const { uploads, queueRef: uploadQueueRef } = useUploadQueue(session, connState, () =>
    refreshSessionRef.current(),
  );
  const countdown = useCountdown(session?.expires_at);
  const { isEffectiveDark, toggleTheme } = useTheme();

  const tabs = session ? enabledTabs(session.capabilities) : [];

  function handleTabKeyDown(e: KeyboardEvent, index: number) {
    if (tabs.length === 0) return;
    let nextIndex = -1;
    if (e.key === "ArrowRight") {
      nextIndex = (index + 1) % tabs.length;
    } else if (e.key === "ArrowLeft") {
      nextIndex = (index - 1 + tabs.length) % tabs.length;
    } else if (e.key === "Home") {
      nextIndex = 0;
    } else if (e.key === "End") {
      nextIndex = tabs.length - 1;
    } else {
      return;
    }
    e.preventDefault();
    const nextTab = tabs[nextIndex];
    setActiveTab(nextTab.id);
    tabRefs.current[nextTab.id]?.focus();
  }

  const statusLabel =
    connState === "live"
      ? "Live"
      : connState === "closed"
        ? "Session Closed"
        : "Reconnecting…";

  return (
    <div class="shell">
      <a href="#main-content" class="skip-link">
        Skip to content
      </a>
      <header class="topbar">
        <div class={`topbar-inner ${activeTab === "pipe" ? "inner-wide" : ""}`}>
          <div class="brand-group">
            <span class="brand">
              <BrandMark />
              lanpipe
            </span>
            <span class="status-pill" aria-live="polite">
              <span class={`status-dot ${connState}`} />
              {statusLabel}
            </span>
            {countdown && <span class="badge">Expires in {countdown}</span>}
            {session?.read_only && <span class="badge badge-readonly">Read-Only</span>}
          </div>
          <div class="topbar-actions">
            <button
              type="button"
              class="icon-btn"
              aria-label="Toggle color theme"
              onClick={toggleTheme}
            >
              {isEffectiveDark ? <SunIcon /> : <MoonIcon />}
              {isEffectiveDark ? "Light" : "Dark"}
            </button>
          </div>
        </div>
      </header>

      {session && tabs.length > 0 && (
        <nav class="tabs">
          <div
            class={`tabs-inner ${activeTab === "pipe" ? "inner-wide" : ""}`}
            role="tablist"
            aria-label="Workspace sections"
          >
            {tabs.map((tab, index) => (
              <button
                key={tab.id}
                id={`tab-${tab.id}`}
                ref={(el) => {
                  tabRefs.current[tab.id] = el;
                }}
                type="button"
                role="tab"
                aria-selected={activeTab === tab.id}
                aria-controls={`panel-${tab.id}`}
                tabIndex={activeTab === tab.id ? 0 : -1}
                class={`tab-btn ${activeTab === tab.id ? "active" : ""}`}
                onClick={() => setActiveTab(tab.id)}
                onKeyDown={(e) => handleTabKeyDown(e, index)}
              >
                {tab.label}
              </button>
            ))}
          </div>
        </nav>
      )}

      {connState === "reconnecting" && session && (
        <div class="banner warn" role="status">
          Connection lost — reconnecting…
        </div>
      )}

      {connState === "closed" && (
        <div class="banner error" role="alert">
          Session ended on host.
        </div>
      )}

      <main
        id="main-content"
        tabIndex={-1}
        class={`content ${activeTab === "pipe" ? "content-wide" : ""}`}
      >
        {bootError ? (
          <div class="empty-state" role="alert">
            {bootError}
          </div>
        ) : !session ? (
          <div class="empty-state">Connecting to lanpipe session…</div>
        ) : session.capabilities.recv ? (
          <RecvView sessionClosed={connState === "closed"} />
        ) : (
          <>
            <h1 class="sr-only">lanpipe Workspace</h1>
            <div
              id={`panel-${activeTab}`}
              role="tabpanel"
              aria-labelledby={`tab-${activeTab}`}
              class={activeTab === "pipe" ? "pipe-panel-host" : undefined}
            >
              {activeTab === "files" ? (
                <FilesView
                  shared={files.shared}
                  received={files.received}
                  canSend={session.capabilities.send}
                  canDrop={session.capabilities.drop}
                  readOnly={session.read_only}
                  sessionClosed={connState === "closed"}
                  remainingUploadBytes={session.limits.remaining_upload_bytes}
                  onConflict={session.limits.on_conflict}
                  loading={filesLoading}
                  error={filesError}
                  uploads={uploads}
                  onEnqueue={(items: TusUploadItem[]) => uploadQueueRef.current?.enqueue(items)}
                  onPause={(id: string) => uploadQueueRef.current?.pause(id)}
                  onResume={(id: string) => uploadQueueRef.current?.resume(id)}
                  onCancel={(id: string) => uploadQueueRef.current?.cancel(id)}
                  onClearFinished={() => uploadQueueRef.current?.clearFinished()}
                />
              ) : activeTab === "scratchpad" ? (
                <ScratchpadView
                  items={scratchItems}
                  maxItemBytes={session.limits.max_scratchpad_item_bytes}
                  readOnly={session.read_only}
                  sessionClosed={connState === "closed"}
                  actionsDisabled={connState !== "live"}
                  error={scratchError}
                  onAdd={(text) => socketRef.current?.sendScratchpadAdd(text) ?? false}
                  onDelete={(id) => {
                    socketRef.current?.sendScratchpadDelete(id);
                  }}
                />
              ) : activeTab === "pipe" ? (
                <PipeView logState={pipeLog} sessionClosed={connState === "closed"} />
              ) : (
                <ProxyView proxies={session.proxies} sessionClosed={connState === "closed"} />
              )}
            </div>
          </>
        )}
      </main>
    </div>
  );
}
