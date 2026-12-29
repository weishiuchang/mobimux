import assert from "node:assert/strict";
import { describe, it } from "node:test";
import MarkdownIt from "markdown-it";
import { createMathPlugin, hydrateMath, loadMath, MAX_MATH_LEN, renderTex, resetMathLoaderForTest } from "./math.ts";

function makeMd(engine: Awaited<ReturnType<typeof loadMath>>) {
  const md = new MarkdownIt({ html: false, linkify: true, breaks: false });
  md.use(createMathPlugin(() => engine));
  return md;
}

describe("math markdown parsing and Temml rendering", async () => {
  const temml = await loadMath();
  assert.ok(temml, "Temml should load in Node");
  const md = makeMd(temml);
  const pendingMd = makeMd(null);

  it("renders inline $...$ and \\(...\\) to MathML", () => {
    const out = md.render("symbol **$\\alpha$ (`alpha`)**");
    assert.match(out, /<strong><math><mi>α<\/mi><\/math> \(<code>alpha<\/code>\)<\/strong>/);

    const paren = md.render("value \\(\\frac{1}{137}\\) here");
    assert.match(paren, /<math><mfrac><mn>1<\/mn><mn>137<\/mn><\/mfrac><\/math>/);
  });

  it("renders block $$...$$ and \\[...\\] as .math-block display MathML", () => {
    const multi = md.render("Before\n$$\n\\sum_{i=1}^{n} x_i\n$$\nAfter");
    assert.match(multi, /<p>Before<\/p>\n<div class="math-block" data-math-tex="\\sum_\{i=1\}\^\{n\} x_i"><math display="block"/);
    assert.match(multi, /<p>After<\/p>/);

    const single = md.render("$$E = mc^2$$");
    assert.match(single, /^<div class="math-block" data-math-tex="E = mc\^2"><math display="block"/);

    const bracket = md.render("\\[\n\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}\n\\]");
    assert.match(bracket, /<div class="math-block" data-math-tex="[^"]+"><math display="block".*<mtable>/);
  });

  it("renders inline $$...$$ and \\[...\\] inside a paragraph", () => {
    const out = md.render("Look at $$E = mc^2$$ and \\[a^2 + b^2 = c^2\\] here.");
    assert.match(out, /<span class="math-display"><math display="block"/);
    assert.equal((out.match(/class="math-display"/g) ?? []).length, 2);
  });

  it("works inside tables, blockquotes, and lists", () => {
    const table = md.render("| Symbol | Value |\n| --- | --- |\n| $\\alpha$ | $\\approx 1/137$ |");
    assert.match(table, /<td><math><mi>α<\/mi><\/math><\/td>/);
    assert.match(table, /<td><math>.*≈.*137.*<\/math><\/td>/);

    const quote = md.render("> $$\n> \\alpha + \\beta\n> $$");
    assert.match(quote, /<blockquote>\n<div class="math-block" data-math-tex="\\alpha \+ \\beta"><math display="block"/);

    const list = md.render("- item with $\\pi$\n- item with \\(\\theta\\)");
    assert.match(list, /<math><mi>π<\/mi><\/math>/);
    assert.match(list, /<math><mi>θ<\/mi><\/math>/);
  });

  it("leaves code spans, code blocks, URLs, and escaped delimiters untouched", () => {
    assert.doesNotMatch(md.render("inline `$\\alpha$` and `\\(\\beta\\)`"), /<math/);
    assert.doesNotMatch(md.render("```\n$\\alpha$\n$$\nx^2\n$$\n```"), /<math/);
    assert.doesNotMatch(md.render("    $$\n    x^2\n    $$"), /<math/);
    assert.doesNotMatch(md.render("Visit https://example.com/$a$/$b$ now"), /<math/);
    assert.doesNotMatch(md.render("escaped \\$5 and \\$10 and \\\\(x\\\\)"), /<math/);

    const literalDollar = md.render("price $\\$$ and $a\\$b$");
    assert.equal((literalDollar.match(/<math/g) ?? []).length, 2);
  });

  it("does not misparse currency, shell variables, identifiers, or unclosed delimiters", () => {
    const nonMath = [
      "costs $5 and $10 today",
      "range $5-$10 or $5/$10 or ($5,$10)",
      "from $5.00 to $10.00",
      "costs ($5) or ($10)",
      "path $HOME/$USER or $PATH:$HOME/bin",
      "expand ${FOO}/${BAR} and ${A}:${B}",
      "Set $FOO to `$BAR` now",
      "Java class Outer$Inner$Leaf",
      "single $50 bill",
      "unclosed $x + y\non next line $z",
      "PID is $$\nand still text",
      "$$\nno closing delimiter\n\n| a | b |\n| --- | --- |\n| 1 | 2 |",
      "$$\nunclosed\n```\ncode\n```\n$$",
    ];
    for (const sample of nonMath) {
      const out = md.render(sample);
      assert.doesNotMatch(out, /<math/, `should not parse as math: ${sample}\nGot: ${out}`);
    }
    const splitLines = md.render("unclosed $x + y\non next line $z$");
    assert.match(splitLines, /unclosed \$x \+ y\non next line <math><mi>z<\/mi><\/math>/);
  });

  it("emits pending placeholders before Temml loads and skips oversized formulas", () => {
    const out = pendingMd.render("inline $\\alpha$\n\n$$\n\\beta\n$$");
    assert.match(out, /<span class="math-pending" data-math-display="0" data-math-tex="\\alpha">\$\\alpha\$<\/span>/);
    assert.match(out, /<div class="math-block math-pending" data-math-display="1" data-math-tex="\\beta">/);

    const huge = `$${"x+".repeat(MAX_MATH_LEN)}$`;
    const hugePending = pendingMd.render(huge);
    assert.doesNotMatch(hugePending, /math-pending/);
    assert.doesNotMatch(md.render(huge), /<math/);
  });

  it("falls back to literal source on parse errors and blocks untrusted or DoS inputs", () => {
    assert.equal(renderTex(temml, "\\def\\a{\\a\\a}\\a", false), null);
    assert.equal(renderTex(temml, "\\href{javascript:alert(1)}{click}", false), null);
    assert.equal(renderTex(temml, "\\url{javascript:alert(1)}", false), null);
    assert.equal(renderTex(temml, "\\htmlClass{x}{y}", false), null);
    assert.equal(renderTex(temml, "\\htmlStyle{color:red}{y}", false), null);
    assert.equal(renderTex(temml, "\\includegraphics{http://evil.example/x.png}", false), null);
    assert.equal(renderTex(temml, "\\unknowncommand", false), null);

    const fallbackInline = md.render("bad $\\unknowncommand$ stays literal");
    assert.doesNotMatch(fallbackInline, /<math/);
    assert.match(fallbackInline, /bad \$\\unknowncommand\$ stays literal/);

    const fallbackBlock = md.render("$$\n\\unknowncommand\n$$");
    assert.doesNotMatch(fallbackBlock, /math-block/);
    assert.match(fallbackBlock, /\\unknowncommand/);

    // \gdef must not leak across calls.
    assert.ok(renderTex(temml, "\\gdef\\leaked{42}\\leaked", false));
    assert.equal(renderTex(temml, "\\leaked", false), null);

    // Oversized spacing is clamped by maxSize.
    const spaced = renderTex(temml, "a\\hspace{999999em}b", false);
    assert.ok(spaced);
    assert.doesNotMatch(spaced, /999999/);

    // HTML inside \text is escaped, never raw tags.
    const xss = renderTex(temml, "\\text{<img src=x onerror=alert(1)>}", false);
    assert.ok(xss);
    assert.doesNotMatch(xss, /<img/);
    assert.match(xss, /&lt;img/);
  });

  it("blocks exponential MathML builders while keeping shallow \\cancelto and \\mathllap working", () => {
    // Shallow use still renders cleanly.
    const shallowCancel = renderTex(temml, "\\cancelto{0}{x} + \\cancel{y}", false);
    assert.ok(shallowCancel && shallowCancel.includes("tml-cancelto") && shallowCancel.includes("tml-cancel"));
    const shallowLap = renderTex(temml, "\\mathllap{x}", false);
    assert.ok(shallowLap && shallowLap.includes("<mpadded"));
    const numbered = renderTex(temml, "\\begin{align}a &= b\\end{align}", true);
    assert.ok(numbered && numbered.includes("tml-eqn"));

    // Deeply nested repeated-body builders (3^20 and 2^25) are rejected quickly before MathML build.
    const nestedCancelto = `${"\\cancelto{0}{".repeat(20)}x${"}".repeat(20)}`;
    const macroCancelto = `\\def\\f#1{\\cancelto{0}{#1}}${"\\f{".repeat(20)}x${"}".repeat(20)}`;
    const nestedLlap = `${"\\mathllap{".repeat(25)}x${"}".repeat(25)}`;

    const t0 = performance.now();
    assert.equal(renderTex(temml, nestedCancelto, false), null);
    assert.equal(renderTex(temml, macroCancelto, false), null);
    assert.equal(renderTex(temml, nestedLlap, false), null);
    assert.ok(performance.now() - t0 < 250, "exponential MathML rejection should stay fast");
  });

  it("parses large repeated invalid inline and block delimiters in linear time", () => {
    const t0 = performance.now();
    assert.doesNotMatch(md.render("$x ".repeat(40000)), /<math/);
    assert.doesNotMatch(md.render("\\(x ".repeat(40000)), /<math/);
    assert.doesNotMatch(md.render(`${"\\(x".repeat(20000)}${" ".repeat(20000)}\\)${" ".repeat(0)}`), /<math/);
    assert.doesNotMatch(md.render(`${"\\[x".repeat(20000)}${" ".repeat(20000)}\\]`), /<math/);
    assert.doesNotMatch(md.render(`$$x${" ".repeat(20000)}$$`), /<math/);
    assert.doesNotMatch(md.render(`hi $$x${" ".repeat(20000)}$$`), /<math/);
    assert.doesNotMatch(md.render("$$x\n".repeat(20000)), /<math/);
    assert.doesNotMatch(md.render(`${"$$x\n".repeat(20000)}$$`), /math-block/);
    const elapsed = performance.now() - t0;
    assert.ok(elapsed < 1000, `adversarial non-math inputs took too long: ${elapsed.toFixed(1)}ms`);

    // Blockquote and nested-blockquote bMarks/tShift mutations do not confuse cached block indices.
    const quoted = md.render("$$\nunclosed outer\n\n> $$\n> a\n>\n> $$\n\n> $$\n> \\alpha\n> $$");
    assert.equal((quoted.match(/class="math-block"/g) ?? []).length, 1);
    assert.match(quoted, /<math display="block".*<mi>α<\/mi>/);

    const nestedQuoted = md.render("> $$\n> outer\n>\n> > $$\n> > a\n> >\n> > $$");
    assert.doesNotMatch(nestedQuoted, /<math/, "nested blockquote blank line must prevent math across it");
  });

  it("retries failed loads and hydrates earlier connected roots on recovery", async () => {
    resetMathLoaderForTest();
    const makeFakeRoot = (tex: string, connected: boolean) => {
      let hydratedHtml = "";
      const fakeEl = {
        dataset: { mathTex: tex, mathDisplay: "1" } as Record<string, string>,
        textContent: `$$${tex}$$`,
        classList: {
          set: new Set(["math-block", "math-pending"]),
          contains(c: string) { return this.set.has(c); },
          remove(c: string) { this.set.delete(c); },
        },
        set innerHTML(v: string) { hydratedHtml = v; },
        get innerHTML() { return hydratedHtml; },
      };
      return {
        root: {
          isConnected: connected,
          classList: { contains: () => false },
          querySelectorAll: () => (fakeEl.classList.contains("math-pending") ? [fakeEl] : []),
        } as unknown as HTMLElement,
        getHtml: () => hydratedHtml,
      };
    };

    const earlier = makeFakeRoot("\\alpha", true);
    const detached = makeFakeRoot("\\beta", false);
    const later = makeFakeRoot("\\gamma", true);

    await hydrateMath(earlier.root, (h) => h, undefined, () => Promise.reject(new Error("offline")));
    await hydrateMath(detached.root, (h) => h, undefined, () => Promise.reject(new Error("offline")));
    assert.equal(earlier.getHtml(), "");

    await hydrateMath(later.root, (h) => h, undefined, () => Promise.resolve(temml));
    assert.match(earlier.getHtml(), /<mi>α<\/mi>/, "earlier connected root should hydrate on retry");
    assert.equal(detached.getHtml(), "", "detached root should not hydrate");
    assert.match(later.getHtml(), /<mi>γ<\/mi>/, "later root should hydrate");
  });
});
