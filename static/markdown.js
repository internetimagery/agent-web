// markdown.js — minimal, dependency-free markdown renderer (D-024).
//
// Hand-rolled and escape-first: every input character is HTML-escaped
// before any markup pass runs, so only the tags this module emits can
// appear in the output. No dependencies, no eval — CSP-friendly.
//
// Applied to agent messages only; user messages stay plain text.
// Supported: fenced code blocks (```lang), inline code, headings
// (#..####), bold (**/__), italic (*/_), links (http/https only, opened
// in a new tab with rel=noopener noreferrer), unordered and ordered
// lists, and paragraph breaks (blank line) with <br> for single newlines.
//
// Deliberately NOT supported (kept small on purpose): images, tables,
// blockquotes, nested lists, horizontal rules, autolinks. Add only if a
// real provider output needs it.

export function esc(s) {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

export function renderMarkdown(src) {
  // 0. Strip NUL bytes: they are the placeholder sentinel below, and a
  //    literal one in the input must not be able to impersonate it.
  src = src.replace(/\u0000/g, "");
  // 1. Fenced code blocks → placeholders (contents escaped verbatim).
  const blocks = [];
  src = src.replace(/```[\w-]*\n([\s\S]*?)```/g, (_, code) => {
    blocks.push("<pre><code>" + esc(code) + "</code></pre>");
    return "\u0000B" + (blocks.length - 1) + "\u0000";
  });
  // 2. Escape everything else, then inline passes (code before emphasis).
  let out = esc(src);
  out = out.replace(/`([^`]+)`/g, "<code>$1</code>");
  out = out.replace(/\[([^\]]+)\]\((https?:\/\/[^)\s]+)\)/g,
    '<a href="$2" target="_blank" rel="noopener noreferrer">$1</a>');
  out = out.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
  out = out.replace(/__([^_]+)__/g, "<strong>$1</strong>");
  out = out.replace(/\*([^*\n]+)\*/g, "<em>$1</em>");
  out = out.replace(/_([^_\n]+)_/g, "<em>$1</em>");
  // 3. Block level.
  const html = [];
  let list = null;      // "ul" | "ol" | null
  let para = [];
  const flushPara = () => { if (para.length) { html.push("<p>" + para.join("<br>") + "</p>"); para = []; } };
  const closeList = () => { if (list) { html.push("</" + list + ">"); list = null; } };
  for (const line of out.split("\n")) {
    const block = line.match(/^\u0000B(\d+)\u0000$/);
    if (block) { flushPara(); closeList(); html.push(blocks[+block[1]]); continue; }
    const h = line.match(/^(#{1,4})\s+(.*)$/);
    if (h) { flushPara(); closeList(); const n = h[1].length; html.push(`<h${n}>${h[2]}</h${n}>`); continue; }
    const ul = line.match(/^\s*[-*]\s+(.*)$/);
    if (ul) { flushPara(); if (list !== "ul") { closeList(); html.push("<ul>"); list = "ul"; } html.push("<li>" + ul[1] + "</li>"); continue; }
    const ol = line.match(/^\s*\d+[.)]\s+(.*)$/);
    if (ol) { flushPara(); if (list !== "ol") { closeList(); html.push("<ol>"); list = "ol"; } html.push("<li>" + ol[1] + "</li>"); continue; }
    if (!line.trim()) { flushPara(); closeList(); continue; }
    para.push(line);
  }
  flushPara(); closeList();
  return html.join("");
}
