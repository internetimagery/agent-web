// D-030 origin-verification tests — plain `node --test`, no browser, no
// wasm. D-034 removed the grant machinery; what remains is the one pure
// predicate the handshake and the confirm dialog rely on.

import test from "node:test";
import assert from "node:assert/strict";

import { isHttpOrigin } from "../static/permissions.js";

test("isHttpOrigin accepts exact http(s) origins only", () => {
  assert.equal(isHttpOrigin("https://example.com"), true);
  assert.equal(isHttpOrigin("http://localhost:8787"), true);
  assert.equal(isHttpOrigin("https://sub.example.com:8443"), true);
  // Non-exact / unsafe spellings are rejected rather than normalized.
  assert.equal(isHttpOrigin("https://example.com/"), false);
  assert.equal(isHttpOrigin("https://example.com/path"), false);
  assert.equal(isHttpOrigin("https://EXAMPLE.com"), false);
  assert.equal(isHttpOrigin("https://example.com:443"), false);
  assert.equal(isHttpOrigin("https://user@example.com"), false);
  assert.equal(isHttpOrigin("http://"), false);
  assert.equal(isHttpOrigin("null"), false);
  assert.equal(isHttpOrigin("standalone"), false);
  assert.equal(isHttpOrigin("file:///tmp/x"), false);
  assert.equal(isHttpOrigin("chrome-extension://abc"), false);
  assert.equal(isHttpOrigin("javascript:alert(1)"), false);
  assert.equal(isHttpOrigin(""), false);
  assert.equal(isHttpOrigin(null), false);
  assert.equal(isHttpOrigin(undefined), false);
});
