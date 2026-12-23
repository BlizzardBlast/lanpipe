import type { PrimaryTab, SessionCapabilities } from "../api/client";

export interface TabDescriptor {
  id: Exclude<PrimaryTab, "recv">;
  label: string;
}

export function enabledTabs(caps: SessionCapabilities): TabDescriptor[] {
  if (caps.recv) return [];
  const tabs: TabDescriptor[] = [];
  if (caps.send || caps.drop) {
    tabs.push({ id: "files", label: "Files" });
  }
  if (caps.pipe_out) {
    tabs.push({ id: "pipe", label: "Logs" });
  }
  if (caps.scratchpad) {
    tabs.push({ id: "scratchpad", label: "Scratchpad" });
  }
  if (caps.proxy) {
    tabs.push({ id: "proxy", label: "Previews" });
  }
  return tabs;
}
