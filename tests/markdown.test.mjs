// D-024 markdown renderer tests — plain `node --test`, no browser.
// The renderer is escape-first: these tests pin both the markup it
// produces and the guarantee that only its own tags can appear in the
// output (everything else is HTML-escaped).

import test from "node:test";
import assert from "node:assert/strict";

import { esc, renderMarkdown } from "../static/markdown.js";

test("esc escapes the four HTML-significant characters", () => {
  assert.equal(esc(`<a href="x">&</a>`), "&lt;a href=&quot;x&quot;&gt;&amp;&lt;/a&gt;");
});

test("raw HTML in input is escaped, never emitted as tags", () => {
  const out = renderMarkdown('<script>alert("xss")</script> <img src=x onerror=alert(1)>');
  assert.ok(!out.includes("<script"), "no script tag survives");
  assert.ok(!out.includes("<img"), "no img tag survives");
  assert.ok(out.includes("&lt;script&gt;"), "escaped form is present");
});

test("fenced code blocks escape contents and skip markup passes", () => {
  const out = renderMarkdown("```js\nconst a = **not bold** <b>raw</b>;\n```");
  assert.equal(out, "<pre><code>const a = **not bold** &lt;b&gt;raw&lt;/b&gt;;\n</code></pre>");
});

test("fenced block with a language tag", () => {
  const out = renderMarkdown("```python\nprint('hi')\n```");
  assert.equal(out, "<pre><code>print('hi')\n</code></pre>");
});

test("inline code is wrapped and its contents escaped", () => {
  const out = renderMarkdown("use `ls -la <path>` now");
  assert.equal(out, "<p>use <code>ls -la &lt;path&gt;</code> now</p>");
});

test("headings #..#### render at their level", () => {
  assert.equal(renderMarkdown("# Title"), "<h1>Title</h1>");
  assert.equal(renderMarkdown("### Sub"), "<h3>Sub</h3>");
  assert.equal(renderMarkdown("##### five hashes is not a heading"), "<p>##### five hashes is not a heading</p>");
});

test("bold (** and __) and italic (* and _)", () => {
  assert.equal(renderMarkdown("**bold** and __also bold__"), "<p><strong>bold</strong> and <strong>also bold</strong></p>");
  assert.equal(renderMarkdown("*italic* and _also italic_"), "<p><em>italic</em> and <em>also italic</em></p>");
});

test("links only for http(s), opened safely", () => {
  const out = renderMarkdown("[site](https://example.com/a) and [ftp](ftp://example.com)");
  assert.ok(out.includes('<a href="https://example.com/a" target="_blank" rel="noopener noreferrer">site</a>'));
  assert.ok(!out.includes('href="ftp:'), "ftp link is not turned into a tag");
  assert.ok(out.includes("[ftp](ftp://example.com)"), "ftp link stays literal text");
});

test("javascript: URLs are never linked", () => {
  const out = renderMarkdown("[click](javascript:alert(1))");
  assert.ok(!out.includes("<a "), "no anchor for a javascript: URL");
  assert.ok(out.includes("javascript:alert(1)"), "text remains, escaped as plain content");
});

test("unordered and ordered lists", () => {
  assert.equal(
    renderMarkdown("- one\n- two"),
    "<ul><li>one</li><li>two</li></ul>");
  assert.equal(
    renderMarkdown("1. first\n2. second"),
    "<ol><li>first</li><li>second</li></ol>");
});

test("switching list type closes the previous list", () => {
  assert.equal(
    renderMarkdown("- a\n1. b"),
    "<ul><li>a</li></ul><ol><li>b</li></ol>");
});

test("blank lines split paragraphs; single newlines become <br>", () => {
  assert.equal(
    renderMarkdown("first para\n\nsecond para"),
    "<p>first para</p><p>second para</p>");
  assert.equal(
    renderMarkdown("line one\nline two"),
    "<p>line one<br>line two</p>");
});

test("blocks and paragraphs interleave in order", () => {
  const out = renderMarkdown("# H\n\ntext\n\n```js\nx\n```\n\n- item");
  assert.equal(
    out,
    "<h1>H</h1><p>text</p><pre><code>x\n</code></pre><ul><li>item</li></ul>");
});

test("empty input renders nothing", () => {
  assert.equal(renderMarkdown(""), "");
});

test("placeholder sentinel cannot be forged by input", () => {
  // The renderer uses \u0000B<n>\u0000 internally; a literal one in the
  // input must not splice in a block from the blocks array.
  const out = renderMarkdown("\u0000B0\u0000");
  assert.ok(!out.includes("<pre>"), "forged sentinel produces no code block");
  assert.ok(!out.includes("undefined"), "forged sentinel leaks no undefined");
});
