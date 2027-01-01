import fs from "node:fs";
import path from "node:path";
import zlib from "node:zlib";
import preact from "@preact/preset-vite";
import type { Plugin } from "vite";
import { defineConfig } from "vitest/config";

function precompressAssets(): Plugin {
  const compressible = new Set([".html", ".js", ".css", ".svg", ".json"]);
  let resolvedOutDir = path.resolve(process.cwd(), "dist");

  function walk(dir: string): string[] {
    const results: string[] = [];
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        results.push(...walk(full));
      } else if (entry.isFile()) {
        results.push(full);
      }
    }
    return results;
  }

  return {
    name: "lanpipe-precompress",
    apply: "build",
    configResolved(config) {
      resolvedOutDir = path.resolve(config.root, config.build.outDir);
    },
    closeBundle() {
      if (!fs.existsSync(resolvedOutDir)) return;

      for (const file of walk(resolvedOutDir)) {
        const ext = path.extname(file).toLowerCase();
        if (!compressible.has(ext)) continue;

        const raw = fs.readFileSync(file);
        const br = zlib.brotliCompressSync(raw, {
          params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 11 },
        });
        const gz = zlib.gzipSync(raw, { level: 9 });

        if (br.length < raw.length) {
          fs.writeFileSync(`${file}.br`, br);
        }
        if (gz.length < raw.length) {
          fs.writeFileSync(`${file}.gz`, gz);
        }
      }
    },
  };
}

const devPort = process.env.LANPIPE_DEV_PORT ?? "8080";

export default defineConfig({
  plugins: [preact(), precompressAssets()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
    target: "es2022",
    cssCodeSplit: false,
  },
  server: {
    proxy: {
      "/api": `http://127.0.0.1:${devPort}`,
      "/join": `http://127.0.0.1:${devPort}`,
      "/healthz": `http://127.0.0.1:${devPort}`,
      "/ws": { target: `ws://127.0.0.1:${devPort}`, ws: true },
    },
  },
  test: {
    environment: "jsdom",
    globals: false,
    unstubGlobals: true,
    restoreMocks: true,
  },
});
