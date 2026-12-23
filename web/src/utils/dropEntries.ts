import type { TusUploadItem } from "../api/tus";

export interface WebkitFileEntry {
  isFile: boolean;
  isDirectory: boolean;
  name: string;
  file?: (cb: (file: File) => void, err?: (e: unknown) => void) => void;
  createReader?: () => {
    readEntries: (cb: (entries: WebkitFileEntry[]) => void, err?: (e: unknown) => void) => void;
  };
}

export function supportsDirectoryPicker(): boolean {
  if (typeof document === "undefined" || typeof navigator === "undefined") {
    return false;
  }
  const input = document.createElement("input");
  const hasAttr = "webkitdirectory" in input;
  const isIos = /iPad|iPhone|iPod/.test(navigator.userAgent);
  return hasAttr && !isIos;
}

export async function readAllDirectoryEntries(
  reader: NonNullable<WebkitFileEntry["createReader"]> extends () => infer R ? R : never,
): Promise<WebkitFileEntry[]> {
  const all: WebkitFileEntry[] = [];
  while (true) {
    const batch = await new Promise<WebkitFileEntry[]>((resolve, reject) => {
      reader.readEntries(resolve, reject);
    });
    if (batch.length === 0) break;
    all.push(...batch);
  }
  return all;
}

export async function walkEntry(entry: WebkitFileEntry, prefix: string): Promise<TusUploadItem[]> {
  const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
  if (entry.isFile && entry.file) {
    const getFile = entry.file;
    const file = await new Promise<File>((resolve, reject) => {
      getFile.call(entry, resolve, reject);
    });
    return [{ file, relativePath: rel }];
  }
  if (entry.isDirectory && entry.createReader) {
    const children = await readAllDirectoryEntries(entry.createReader());
    const collected: TusUploadItem[] = [];
    for (const child of children) {
      collected.push(...(await walkEntry(child, rel)));
    }
    return collected;
  }
  return [];
}

export function collectSynchronouslyFromDrop(dt: DataTransfer): {
  entries: WebkitFileEntry[];
  fallbackFiles: File[];
} {
  const entries: WebkitFileEntry[] = [];
  if (dt.items) {
    for (let i = 0; i < dt.items.length; i += 1) {
      const item = dt.items[i] as DataTransferItem & {
        webkitGetAsEntry?: () => WebkitFileEntry | null;
      };
      const entry = item.webkitGetAsEntry?.();
      if (entry) {
        entries.push(entry);
      }
    }
  }
  return {
    entries,
    fallbackFiles: Array.from(dt.files ?? []),
  };
}
