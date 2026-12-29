import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { type BoxElementLike, extractBoxCopy } from "./boxcopy.ts";

function fakeCodePre(text: string): BoxElementLike {
  return {
    tagName: "PRE",
    textContent: text,
    firstElementChild: { tagName: "CODE" },
    classList: { contains: () => false },
  };
}

function fakeRawPre(text: string, cls = "tool-result"): BoxElementLike {
  return {
    tagName: "PRE",
    textContent: text,
    firstElementChild: null,
    classList: { contains: (c) => c === cls },
  };
}

function fakeMath(tex: string | undefined, text: string): BoxElementLike {
  return {
    tagName: "DIV",
    textContent: text,
    classList: { contains: (c) => c === "math-block" },
    dataset: tex !== undefined ? { mathTex: tex } : {},
  };
}

function fakeTable(rows: string[][], outerHTML?: string): BoxElementLike {
  const el: BoxElementLike = {
    tagName: "TABLE",
    textContent: rows.flat().join(" "),
    className: "zoom-content",
    style: { transform: "translate(-40px, 0px) scale(1)" },
    classList: { contains: () => false },
    querySelectorAll: (sel) =>
      sel === "tr"
        ? rows.map((cells) => ({
            querySelectorAll: () => cells.map((textContent) => ({ textContent })),
          }))
        : [],
  };
  if (outerHTML) {
    el.cloneNode = () => ({
      ...el,
      className: el.className,
      style: { transform: el.style?.transform ?? "" },
      get outerHTML() {
        return outerHTML;
      },
    });
  }
  return el;
}

describe("extractBoxCopy", () => {
  it("copies fenced code blocks and diffs cleanly without a synthetic trailing newline while preserving raw tool output", () => {
    const oneLine = extractBoxCopy(fakeCodePre("A very long copy/paste description sentence.\n"));
    assert.deepEqual(oneLine, {
      kind: "text",
      text: "A very long copy/paste description sentence.",
      label: "Copied",
    });

    const crlf = extractBoxCopy(fakeCodePre("echo hello\r\n"));
    assert.equal(crlf.text, "echo hello");

    // Preserves internal newlines, indentation, and intentional extra blank lines.
    const multi = extractBoxCopy(fakeCodePre("  line 1\n\n  line 2\n\n"));
    assert.equal(multi.text, "  line 1\n\n  line 2\n");

    // Diffs append a synthetic "\n" per line, so the trailing one is trimmed.
    const diff = extractBoxCopy(fakeRawPre("+ added line\n", "diff"));
    assert.equal(diff.text, "+ added line");

    // Direct tool input/output and screens keep genuine trailing newlines intact.
    const rawTool = extractBoxCopy(fakeRawPre("line 1\nline 2\n", "tool-result"));
    assert.equal(rawTool.text, "line 1\nline 2\n");
  });

  it("copies tables as clean TSV plain text and rendered HTML", () => {
    const res = extractBoxCopy(
      fakeTable(
        [
          [" Name ", "Notes"],
          ["api", "line 1\nline 2\tmore"],
        ],
        "<table><tr><th>Name</th><th>Notes</th></tr></table>",
      ),
    );
    assert.equal(res.kind, "rendered");
    assert.equal(res.label, "Table copied");
    assert.equal(res.text, "Name\tNotes\napi\tline 1 line 2 more");
    assert.equal(res.html, "<table><tr><th>Name</th><th>Notes</th></tr></table>");
  });

  it("copies display math blocks from their preserved LaTeX source", () => {
    const withTex = extractBoxCopy(fakeMath("E = mc^2", "Emc2"));
    assert.deepEqual(withTex, { kind: "text", text: "E = mc^2", label: "Formula copied" });

    const fallback = extractBoxCopy(fakeMath(undefined, "  x + y  "));
    assert.deepEqual(fallback, { kind: "text", text: "x + y", label: "Formula copied" });
  });
});
