import fs from "node:fs";
import path from "node:path";
import zlib from "node:zlib";
import preact from "@preact/preset-vite";
import { defineConfig, type Plugin } from "vite";

function precompressAssets(): Plugin {
  const compressible = new Set([".html", ".js", ".css", ".svg", ".json"]);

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
    closeBundle() {
      const distDir = path.resolve(process.cwd(), "dist");
      if (!fs.existsSync(distDir)) return;

      for (const file of walk(distDir)) {
        const ext = path.extname(file).toLowerCase();
        if (!compressible.has(ext)) continue;

        const raw = fs.readFileSync(file);
        const br = zlib.brotliCompressSync(raw, {
          params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 11 },
        });
        const gz = zlib.gzipSync(raw, { level: 9 });

        fs.writeFileSync(`${file}.br`, br);
        fs.writeFileSync(`${file}.gz`, gz);
      }
    },
  };
}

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
      "/api": "http://127.0.0.1:8080",
      "/ws": { target: "ws://127.0.0.1:8080", ws: true },
    },
  },
  test: {
    environment: "jsdom",
    globals: true,
  },
});
