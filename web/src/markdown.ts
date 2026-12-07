// Agent text as Markdown. Agent output is untrusted: raw HTML is off, and the result is
// sanitized before it reaches the page.

import DOMPurify from "dompurify";
import MarkdownIt from "markdown-it";
import { zoomBox } from "./zoom";

const md = new MarkdownIt({ html: false, linkify: true, breaks: false });

/** The sanitized rendered Markdown, with the chat's links and images, in `div`. */
function renderBody(div: HTMLElement, text: string) {
  div.innerHTML = DOMPurify.sanitize(md.render(text));
  // A web address written as code (`https://…`) is still a link: agents often write them so.
  for (const code of div.querySelectorAll("code")) {
    if (code.closest("pre, a")) continue;
    const url = webAddress(code.textContent ?? "");
    if (!url) continue;
    const link = document.createElement("a");
    link.href = url;
    code.replaceWith(link);
    link.append(code);
  }
  for (const a of div.querySelectorAll("a")) {
    a.target = "_blank";
    a.rel = "noopener noreferrer";
  }
  // An image named by a path is a file on the server: `linkFiles` loads it once it knows the path
  // is one. Web images are left to the page's policy (which blocks them).
  for (const img of div.querySelectorAll("img")) {
    const src = img.getAttribute("src") ?? "";
    if (!src || /^[a-z][\w+.-]*:/i.test(src)) continue;
    img.removeAttribute("src");
    try {
      img.dataset.path = decodeURI(src);
    } catch {
      img.replaceWith(img.alt);
    }
  }
}

export function renderMarkdown(text: string, scroller: () => HTMLElement | null): HTMLElement {
  const div = document.createElement("div");
  div.className = "md";
  renderBody(div, text);
  for (const el of div.querySelectorAll<HTMLElement>("table, pre")) {
    const parent = el.parentNode;
    if (!parent) continue;
    const marker = document.createComment("");
    parent.replaceChild(marker, el);
    parent.replaceChild(zoomBox(el, scroller), marker);
  }
  return div;
}

/** A reply as it is shown, for sharing: the same rendered HTML without the chat's zoom boxes, and
 * images as their alt text, since a shared copy cannot reach mobimux's files or load what the
 * page's policy blocks. */
export function renderSharedMarkdown(text: string): HTMLElement {
  const div = document.createElement("div");
  div.className = "md";
  renderBody(div, text);
  for (const img of div.querySelectorAll("img")) img.replaceWith(img.alt || "");
  return div;
}

/** The text as a web address when it is exactly one (http or https), else null. */
function webAddress(text: string): string | null {
  const t = text.trim();
  if (!/^https?:\/\/\S+$/i.test(t)) return null;
  try {
    const u = new URL(t);
    return u.protocol === "http:" || u.protocol === "https:" ? u.href : null;
  } catch {
    return null;
  }
}
