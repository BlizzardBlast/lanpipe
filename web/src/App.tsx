import { useRef, useState } from "preact/hooks";
import type { PrimaryTab } from "./api/client";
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

export function App() {
  const [activeTab, setActiveTab] = useState<PrimaryTab>("files");
  const [scratchDraft, setScratchDraft] = useState("");
  const tabRefs = useRef<Record<string, HTMLButtonElement | null>>({});

  const {
    session,
    bootError,
    connState,
    closeReason,
    files,
    filesLoading,
    filesError,
    pipeLog,
    scratchItems,
    scratchError,
    clearScratchError,
    wsError,
    clearWsError,
    socketRef,
    refreshSessionRef,
  } = useWorkspaceSession((manifest) => setActiveTab(manifest.primary_tab));

  const { uploads, enqueue, pause, resume, cancel, clearFinished } = useUploadQueue(
    session,
    connState,
    () => refreshSessionRef.current(),
  );
  const countdown = useCountdown(session?.expires_at);
  const { isEffectiveDark, toggleTheme } = useTheme();

  const tabs = session ? enabledTabs(session.capabilities) : [];
  const effectiveTab = tabs.some((t) => t.id === activeTab) ? activeTab : tabs[0]?.id;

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
    if (!nextTab) return;
    setActiveTab(nextTab.id);
    tabRefs.current[nextTab.id]?.focus();
  }

  const statusLabel =
    connState === "live" ? "Live" : connState === "closed" ? "Session Closed" : "Reconnecting…";

  return (
    <div class="shell">
      <a href="#main-content" class="skip-link">
        Skip to content
      </a>
      <header class="topbar">
        <div class={`topbar-inner ${effectiveTab === "pipe" ? "inner-wide" : ""}`}>
          <div class="brand-group">
            <span class="brand">
              <BrandMark />
              lanpipe
            </span>
            <span class="status-pill" aria-live="polite">
              <span class={`status-dot ${connState}`} aria-hidden="true" />
              {statusLabel}
            </span>
            {countdown && connState !== "closed" && (
              <span class="badge">Expires in {countdown}</span>
            )}
            {session?.read_only && <span class="badge badge-readonly">Read-Only</span>}
          </div>
          <div class="topbar-actions">
            <button
              type="button"
              class="icon-btn"
              aria-label={isEffectiveDark ? "Switch to light theme" : "Switch to dark theme"}
              onClick={toggleTheme}
            >
              {isEffectiveDark ? <SunIcon /> : <MoonIcon />}
              {isEffectiveDark ? "Light" : "Dark"}
            </button>
          </div>
        </div>
      </header>

      {session && tabs.length > 0 && (
        <div class="tabs">
          <div
            class={`tabs-inner ${effectiveTab === "pipe" ? "inner-wide" : ""}`}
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
                aria-selected={effectiveTab === tab.id}
                aria-controls={effectiveTab === tab.id ? `panel-${tab.id}` : undefined}
                tabIndex={effectiveTab === tab.id ? 0 : -1}
                class={`tab-btn ${effectiveTab === tab.id ? "active" : ""}`}
                onClick={() => setActiveTab(tab.id)}
                onKeyDown={(e) => handleTabKeyDown(e, index)}
              >
                {tab.label}
              </button>
            ))}
          </div>
        </div>
      )}

      {connState === "reconnecting" && session && (
        <div class="banner warn" role="status">
          Connection lost — reconnecting…
        </div>
      )}

      {connState === "closed" &&
        (closeReason === "recv_complete" || closeReason === "once_complete" ? (
          <div class="banner info" role="status">
            {closeReason === "recv_complete"
              ? "Transfer complete — session closed."
              : "Single-transfer session complete."}
          </div>
        ) : (
          <div class="banner error" role="alert">
            Session ended on host.
          </div>
        ))}

      {wsError && (
        <div class="banner error banner-dismissible" role="alert">
          <span>{wsError}</span>
          <button type="button" class="btn btn-secondary" onClick={clearWsError}>
            Dismiss
          </button>
        </div>
      )}

      <main
        id="main-content"
        tabIndex={-1}
        class={`content ${effectiveTab === "pipe" ? "content-wide" : ""}`}
      >
        {bootError ? (
          <div class="empty-state" role="alert">
            <h1>Session unavailable</h1>
            <p>{bootError}</p>
            <button type="button" class="btn btn-primary" onClick={() => window.location.reload()}>
              Reload
            </button>
          </div>
        ) : !session ? (
          <div class="empty-state" role="status">
            <h1 class="sr-only">lanpipe</h1>
            Connecting to lanpipe session…
          </div>
        ) : session.capabilities.recv ? (
          <RecvView sessionClosed={connState === "closed"} />
        ) : !effectiveTab ? (
          <div class="empty-state">
            <h1>lanpipe Workspace</h1>
            <p>No workspace tools are enabled in this session.</p>
          </div>
        ) : (
          <>
            <h1 class="sr-only">lanpipe Workspace</h1>
            <div
              id={`panel-${effectiveTab}`}
              role="tabpanel"
              aria-labelledby={`tab-${effectiveTab}`}
              class={effectiveTab === "pipe" ? "pipe-panel-host" : undefined}
            >
              {effectiveTab === "files" ? (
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
                  onEnqueue={enqueue}
                  onPause={pause}
                  onResume={resume}
                  onCancel={cancel}
                  onClearFinished={clearFinished}
                />
              ) : effectiveTab === "scratchpad" ? (
                <ScratchpadView
                  items={scratchItems}
                  maxItemBytes={session.limits.max_scratchpad_item_bytes}
                  readOnly={session.read_only}
                  sessionClosed={connState === "closed"}
                  actionsDisabled={connState !== "live"}
                  error={scratchError}
                  draft={scratchDraft}
                  onDraftChange={(next) => {
                    setScratchDraft(next);
                    if (scratchError) clearScratchError();
                  }}
                  onAdd={(text) => {
                    const ok = socketRef.current?.sendScratchpadAdd(text) ?? false;
                    if (ok && scratchError) clearScratchError();
                    return ok;
                  }}
                  onDelete={(id) => {
                    socketRef.current?.sendScratchpadDelete(id);
                  }}
                />
              ) : effectiveTab === "pipe" ? (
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
