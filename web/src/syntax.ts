// Syntax coloring for the text viewer: a curated highlight.js build, keyed by file extension.
// The viewer shows plain text by default above SYNTAX_DEFAULT_MAX; a per-file choice is remembered.

import hljs from "highlight.js/lib/core";
import bash from "highlight.js/lib/languages/bash";
import c from "highlight.js/lib/languages/c";
import cpp from "highlight.js/lib/languages/cpp";
import css from "highlight.js/lib/languages/css";
import diff from "highlight.js/lib/languages/diff";
import dockerfile from "highlight.js/lib/languages/dockerfile";
import go from "highlight.js/lib/languages/go";
import ini from "highlight.js/lib/languages/ini";
import java from "highlight.js/lib/languages/java";
import javascript from "highlight.js/lib/languages/javascript";
import json from "highlight.js/lib/languages/json";
import kotlin from "highlight.js/lib/languages/kotlin";
import lua from "highlight.js/lib/languages/lua";
import makefile from "highlight.js/lib/languages/makefile";
import markdown from "highlight.js/lib/languages/markdown";
import python from "highlight.js/lib/languages/python";
import ruby from "highlight.js/lib/languages/ruby";
import rust from "highlight.js/lib/languages/rust";
import sql from "highlight.js/lib/languages/sql";
import swift from "highlight.js/lib/languages/swift";
import typescript from "highlight.js/lib/languages/typescript";
import xml from "highlight.js/lib/languages/xml";
import yaml from "highlight.js/lib/languages/yaml";

for (const [name, language] of Object.entries({
  bash,
  c,
  cpp,
  css,
  diff,
  dockerfile,
  go,
  ini,
  java,
  javascript,
  json,
  kotlin,
  lua,
  makefile,
  markdown,
  python,
  ruby,
  rust,
  sql,
  swift,
  typescript,
  xml,
  yaml,
})) {
  hljs.registerLanguage(name, language);
}

/** Files up to this size start with syntax colors on; larger ones start plain. */
export const SYNTAX_DEFAULT_MAX = 256 * 1024;
const KEY = "mobimux.syntaxColors";
const KEEP = 200;

const EXT: Record<string, string> = {
  bash: "bash",
  sh: "bash",
  zsh: "bash",
  ksh: "bash",
  c: "c",
  h: "c",
  cc: "cpp",
  cpp: "cpp",
  cxx: "cpp",
  hpp: "cpp",
  hh: "cpp",
  css: "css",
  diff: "diff",
  patch: "diff",
  go: "go",
  htm: "xml",
  html: "xml",
  xml: "xml",
  svg: "xml",
  ini: "ini",
  toml: "ini",
  cfg: "ini",
  conf: "ini",
  java: "java",
  cjs: "javascript",
  js: "javascript",
  jsx: "javascript",
  mjs: "javascript",
  json: "json",
  jsonl: "json",
  kt: "kotlin",
  kts: "kotlin",
  lua: "lua",
  md: "markdown",
  markdown: "markdown",
  py: "python",
  rb: "ruby",
  rs: "rust",
  sql: "sql",
  swift: "swift",
  ts: "typescript",
  tsx: "typescript",
  yaml: "yaml",
  yml: "yaml",
};

const BASENAME: Record<string, string> = {
  dockerfile: "dockerfile",
  makefile: "makefile",
  "cmakelists.txt": "makefile",
  ".bashrc": "bash",
  ".zshrc": "bash",
  ".profile": "bash",
};

/** The highlight.js language for a path, or null when it has none. */
export function syntaxLanguage(path: string): string | null {
  const base = path.replace(/\/+$/, "").split("/").pop()?.toLowerCase() ?? "";
  if (BASENAME[base]) return BASENAME[base];
  const ext = base.includes(".") ? base.split(".").pop() ?? "" : "";
  return EXT[ext] ?? null;
}

function saved(): Record<string, boolean> {
  try {
    const value = JSON.parse(localStorage.getItem(KEY) ?? "{}") as unknown;
    return value && typeof value === "object" ? (value as Record<string, boolean>) : {};
  } catch {
    return {};
  }
}

/** Whether syntax colors are on for this file: the user's choice, else the size default. */
export function syntaxEnabled(path: string, size: number): boolean {
  const choice = saved()[path];
  return typeof choice === "boolean" ? choice : size <= SYNTAX_DEFAULT_MAX;
}

/** Remembers a choice; one that matches the size default is forgotten again. */
export function setSyntaxEnabled(path: string, on: boolean, size: number) {
  const prefs = saved();
  if (on === (size <= SYNTAX_DEFAULT_MAX)) delete prefs[path];
  else prefs[path] = on;
  const keys = Object.keys(prefs);
  for (const key of keys.slice(0, Math.max(0, keys.length - KEEP))) delete prefs[key];
  try {
    localStorage.setItem(KEY, JSON.stringify(prefs));
  } catch {
    // Storage full or unavailable: the choice still applies to this open viewer.
  }
}

/** A highlighted `<pre>` for `text`, or null when the path has no known language. */
export function highlightText(text: string, path: string): HTMLElement | null {
  const language = syntaxLanguage(path);
  if (!language) return null;
  const pre = document.createElement("pre");
  pre.className = "viewer-text hljs";
  const code = document.createElement("code");
  code.className = `language-${language}`;
  code.textContent = text;
  hljs.highlightElement(code);
  pre.append(code);
  return pre;
}
