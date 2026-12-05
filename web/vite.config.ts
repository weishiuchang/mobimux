import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { brotliCompressSync, constants, gzipSync } from "node:zlib";
import { defineConfig, type Plugin } from "vite";

/** Writes a Brotli and a gzip copy beside each built script and style sheet. The server sends the
 * one a browser takes, so a phone downloads a fifth of the bytes after each update. */
function precompress(): Plugin {
  return {
    name: "mobimux-precompress",
    apply: "build",
    writeBundle(options, bundle) {
      for (const name of Object.keys(bundle).filter((n) => /\.(js|css)$/.test(n))) {
        const file = join(options.dir ?? "dist", name);
        const data = readFileSync(file);
        writeFileSync(`${file}.br`, brotliCompressSync(data, { params: { [constants.BROTLI_PARAM_QUALITY]: 11 } }));
        writeFileSync(`${file}.gz`, gzipSync(data, { level: 9 }));
      }
    },
  };
}

export default defineConfig({
  build: { outDir: "dist", emptyOutDir: true, sourcemap: false, target: "es2022" },
  plugins: [precompress()],
  server: { proxy: { "/ws": { target: "ws://127.0.0.1:7820", ws: true } } },
});
