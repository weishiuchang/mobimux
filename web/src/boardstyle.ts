// Takes out of an agent's styles whatever would load from an address: an image named in CSS is
// fetched as the user, from this server or another.

/** Whether a CSS value names an address other than a place in the page or a picture carried in it.
 * A value the browser keeps as written (with `var()`) can spell `url` with escapes: outside its
 * strings, those are refused too. */
export function leadsOut(css: string): boolean {
  const rest = css.replace(/url\(\s*(?:"data:image\/(?:[^"\\]|\\.)*"|'data:image\/(?:[^'\\]|\\.)*'|data:image\/[^\s"'()\\]*)\s*\)/gi, "");
  if (/(?:url|src)\((?!\s*["']?#(?!\/))|image-set\(|image\(/i.test(rest)) return true;
  return rest.replace(/"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'/g, "").includes("\\");
}

function cleanDeclarations(style: CSSStyleDeclaration): boolean {
  if (!leadsOut(style.cssText)) return false;
  for (const name of [...style]) if (leadsOut(style.getPropertyValue(name))) style.removeProperty(name);
  // One that hides in a shorthand shows only in the whole.
  if (leadsOut(style.cssText)) style.cssText = "";
  return true;
}

/** Cleans the rules of a sheet or of a group in it; says whether anything went. */
function cleanRules(owner: { cssRules: CSSRuleList; deleteRule(i: number): void }): boolean {
  let gone = false;
  for (let i = owner.cssRules.length - 1; i >= 0; i--) {
    const rule = owner.cssRules[i];
    if (/^@(import|font-face|namespace|property)/i.test(rule.cssText)) {
      owner.deleteRule(i);
      gone = true;
      continue;
    }
    if ("style" in rule) gone = cleanDeclarations(rule.style as CSSStyleDeclaration) || gone;
    if (rule instanceof CSSKeyframesRule) {
      for (const frame of rule.cssRules) gone = cleanDeclarations((frame as CSSKeyframeRule).style) || gone;
    } else if ("cssRules" in rule && "deleteRule" in rule) gone = cleanRules(rule as CSSGroupingRule) || gone;
  }
  return gone;
}

/** Cleans every style in `root`, which is not in the page yet, so none has loaded anything. */
export function cleanStyles(root: DocumentFragment): boolean {
  let gone = false;
  for (const el of root.querySelectorAll("style")) {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(el.textContent ?? "");
    gone = cleanRules(sheet) || gone;
    el.textContent = [...sheet.cssRules].map((r) => r.cssText).join("\n");
  }
  for (const el of root.querySelectorAll<HTMLElement | SVGElement>("[style]")) gone = cleanDeclarations(el.style) || gone;
  return gone;
}
