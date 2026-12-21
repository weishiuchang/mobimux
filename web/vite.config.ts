import { copyFileSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { brotliCompressSync, constants, gzipSync } from "node:zlib";
import { build, defineConfig, type Plugin } from "vite";

const TEMML_NOTICE = [
  "/*! Temml — Copyright (c) 2020 Ron Kok (MIT License); forked from KaTeX — Copyright (c) 2013-2020 Khan Academy and other contributors (MIT License).",
  " * Includes portions adapted from mhchem for MathJax (Copyright (c) 2011-2015 The MathJax Consortium,",
  " * Copyright (c) 2015-2018 Martin Hensel), MathJax-third-party-extensions (Copyright (c) 2015-2016 Kolen Cheung),",
  " * and React, under the Apache License, Version 2.0. Full notices and license text: /THIRD-PARTY-LICENSES.txt */",
  "",
].join("\n");

/** Preserves required third-party license notices and writes a Brotli and a gzip copy beside each
 * built script and style sheet. The server sends the one a browser takes, so a phone downloads a
 * fifth of the bytes after each update. */
function precompress(): Plugin {
  return {
    name: "mobimux-precompress",
    apply: "build",
    writeBundle(options, bundle) {
      const outDir = options.dir ?? "dist";
      copyFileSync(resolve(import.meta.dirname, "../THIRD-PARTY-LICENSES.txt"), join(outDir, "THIRD-PARTY-LICENSES.txt"));
      for (const name of Object.keys(bundle).filter((n) => /\.(js|css)$/.test(n))) {
        const file = join(outDir, name);
        let data = readFileSync(file);
        if (/\/temml-[\w-]+\.js$/.test(name)) {
          data = Buffer.concat([Buffer.from(TEMML_NOTICE, "utf8"), data]);
          writeFileSync(file, data);
        }
        writeFileSync(`${file}.br`, brotliCompressSync(data, { params: { [constants.BROTLI_PARAM_QUALITY]: 11 } }));
        writeFileSync(`${file}.gz`, gzipSync(data, { level: 9 }));
      }
    },
  };
}

/** Builds the service worker on its own into `/sw.js`: one file with all it uses (the secure
 * channel's code too), as a classic script, since not every browser runs a service worker that is
 * a module. Its name never changes: the browser checks it for updates by that name. */
function serviceWorker(): Plugin {
  return {
    name: "mobimux-service-worker",
    apply: "build",
    async closeBundle() {
      await build({
        configFile: false,
        logLevel: "warn",
        build: {
          outDir: "dist",
          emptyOutDir: false,
          copyPublicDir: false,
          target: "es2022",
          lib: { entry: "src/sw.ts", formats: ["iife"], name: "mobimuxServiceWorker", fileName: () => "sw.js" },
        },
      });
    },
  };
}

export default defineConfig({
  build: { outDir: "dist", emptyOutDir: true, sourcemap: false, target: "es2022" },
  plugins: [precompress(), serviceWorker()],
  server: { proxy: { "/ws": { target: "ws://127.0.0.1:7820", ws: true } } },
});
