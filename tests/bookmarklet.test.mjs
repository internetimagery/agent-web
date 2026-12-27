// Bookmarklet generation tests — plain `node --test`, no browser.
//
// Regression cover for the two bookmarklet breakages seen in the wild:
//   1. "redeclaration of const HOST" — top-level consts persisted in the
//      page's global lexical scope, so a second click threw. Fixed by
//      wrapping the whole bookmarklet in one IIFE.
//   2. "missing } after try block" — the payload arrived on a single line
//      (bookmark storage mangles newlines) and a trailing `//` comment
//      swallowed the rest of the code. Fixed by keeping every comment on
//      its own line (so the generator's line-strip removes ALL comment
//      tokens) and collapsing the payload to one line.
//
// These tests replicate index.html's generation pipeline and assert the
// invariants that make the result safe.

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

const here = path.dirname(fileURLToPath(import.meta.url));
const SRC = readFileSync(path.join(here, "..", "static", "bookmarklet.js"), "utf8");

// --- helpers ---------------------------------------------------------------

// Scan for real comment tokens (// or /* outside strings/templates).
// Deliberately simple: the bookmarklet's syntax is known and limited.
function commentTokens(src) {
  const found = [];
  let i = 0;
  let inStr = null; // quote char when inside '...', "...", or `...`
  let tmplDepth = 0; // ${} nesting inside a template literal
  let line = 1;
  while (i < src.length) {
    const c = src[i];
    const n = src[i + 1];
    if (c === "\n") {
      line++;
      i++;
      continue;
    }
    if (inStr) {
      if (c === "\\") {
        i += 2;
        continue;
      }
      if (inStr === "`" && c === "$" && n === "{") {
        tmplDepth++;
        inStr = null;
        i += 2;
        continue;
      }
      if (inStr === "`" && c === "}" && tmplDepth === 0) {
        inStr = null;
        i++;
        continue;
      }
      if (inStr !== "`" && c === inStr) inStr = null;
      i++;
      continue;
    }
    if (c === '"' || c === "'" || c === "`") {
      inStr = c;
      i++;
      continue;
    }
    if (c === "/" && n === "/") {
      found.push({ kind: "line", line });
      while (i < src.length && src[i] !== "\n") i++;
      continue;
    }
    if (c === "/" && n === "*") {
      found.push({ kind: "block", line });
      i = src.indexOf("*/", i + 2);
      if (i < 0) break;
      i += 2;
      continue;
    }
    i++;
  }
  return found;
}

// Replicate index.html's generation pipeline.
function generate(src, origin) {
  const hostRe = /const HOST = "[^"]*";/;
  assert.ok(hostRe.test(src), "HOST constant must be findable for rewriting");
  let patched = src.replace(hostRe, `const HOST = ${JSON.stringify(origin)};`);
  patched = patched
    .split("\n")
    .filter((l) => !/^\s*\/\//.test(l))
    .join("\n");
  const collapsed = patched.split("\n").join(" ");
  const compiles = (body) => {
    try {
      new Function(body);
      return true;
    } catch {
      return false;
    }
  };
  const body = compiles(collapsed) ? collapsed : patched;
  return { body, collapsed };
}

// --- tests -----------------------------------------------------------------

test("bookmarklet.js has no trailing or block comment tokens", () => {
  // Every `//` must be on its own line (whole-line comment), so the
  // generator's line-strip removes ALL comment tokens. A trailing comment
  // would survive stripping and — on a one-line payload — swallow the rest
  // of the code ("missing } after try block").
  const offenders = commentTokens(SRC).filter((tok) => {
    if (tok.kind === "block") return true;
    const lines = SRC.split("\n");
    return lines[tok.line - 1].trimStart().startsWith("//") === false;
  });
  assert.deepEqual(offenders, [], "comments must be whole-line only");
});

test("the whole bookmarklet lives inside one IIFE", () => {
  // Top-level `const` in a javascript: URL persists in the page's global
  // lexical scope; a second click would throw "redeclaration of const
  // HOST". The source must open with an IIFE wrapper.
  const codeLines = SRC.split("\n").filter((l) => !/^\s*\/\//.test(l) && l.trim() !== "");
  assert.match(codeLines[0], /^\(\(\) => \{/, "first code line must open the IIFE");
});

test("generated payload compiles and is single-line", () => {
  const { body } = generate(SRC, "https://example.test");
  assert.ok(!body.includes("\n"), "payload must be one line (immune to newline mangling)");
  new Function(body); // throws if broken
});

test("generated payload has no comment tokens after stripping", () => {
  const { body } = generate(SRC, "https://example.test");
  // The only `//` left may be inside the HOST string; nothing else.
  const withoutUrls = body.replace(/"https?:\/\/[^"]*"/g, "");
  assert.ok(!withoutUrls.includes("//"), "no comment tokens may survive generation");
});

test("generated payload contains no '#' characters", () => {
  // A `#` in a javascript: URL starts the fragment identifier: browsers
  // split there and percent-encode fragment-illegal chars (space, ", >, =)
  // when the bookmark is saved, corrupting the tail of the payload into
  // unparseable garbage. Hex colors (#fff etc.) are the usual culprit —
  // use rgb()/named colors instead.
  const { body } = generate(SRC, "https://example.test");
  assert.ok(!body.includes("#"), "no '#' may appear in the payload (fragment corruption)");
});

test("payload survives total whitespace loss", () => {
  // Worst case: a bookmark store strips every space and newline. The
  // payload must still parse (no ASI-dependent statements).
  const { body } = generate(SRC, "https://example.test");
  const stripped = body.split("").filter((ch) => !/\s/.test(ch)).join("");
  new Function(stripped); // throws if broken
});

test("HOST rewrite lands in the payload", () => {
  const { body } = generate(SRC, "https://example.test");
  assert.ok(body.includes(`const HOST = "https://example.test";`));
});