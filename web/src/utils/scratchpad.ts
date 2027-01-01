import type { ScratchItem } from "../api/ws";
import { utf8ByteLength } from "./format";

export const MAX_SCRATCHPAD_ITEMS = 500;
export const MAX_SCRATCHPAD_TOTAL_BYTES = 5 * 1024 * 1024;

/**
 * Appends a scratchpad item while mirroring the server's FIFO count and UTF-8 byte caps
 * (`MAX_SCRATCHPAD_ITEMS`, `MAX_SCRATCHPAD_TOTAL_BYTES`) and suppressing duplicates.
 */
export function appendBoundedScratchItem(
  prev: ScratchItem[],
  nextItem: ScratchItem,
  maxItems = MAX_SCRATCHPAD_ITEMS,
  maxTotalBytes = MAX_SCRATCHPAD_TOTAL_BYTES,
): ScratchItem[] {
  if (prev.some((item) => item.id === nextItem.id)) {
    return prev;
  }
  const next = [...prev, nextItem];
  let totalBytes = next.reduce((sum, item) => sum + utf8ByteLength(item.text), 0);
  let dropCount = 0;
  while (
    next.length - dropCount > 1 &&
    (next.length - dropCount > maxItems || totalBytes > maxTotalBytes)
  ) {
    const oldest = next[dropCount];
    if (!oldest) break;
    totalBytes -= utf8ByteLength(oldest.text);
    dropCount += 1;
  }
  return dropCount > 0 ? next.slice(dropCount) : next;
}
