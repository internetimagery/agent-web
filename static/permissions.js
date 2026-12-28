// permissions.js — D-010: site-origin verification for the page handshake.
//
// D-034 peeled the grant machinery ("allow always", fingerprints, stored
// per-site permissions) back to basics: approvals are per-call allow/deny
// and nothing is remembered. What remains is the one piece of the D-030
// trust model that still matters — deciding whether a postMessage origin is
// a real, verifiable http(s) site, so the confirm dialog can name the site
// a tool call would run on.

/// Exact http(s) origin only: no paths, credentials, opaque "null", file:,
/// chrome-extension:, data:, etc. event.origin is already canonical, so a
/// value that URL() would rewrite (trailing slash / default port / case) is
/// deliberately rejected rather than silently normalized.
export function isHttpOrigin(origin) {
  if (typeof origin !== "string" || origin.length === 0) return false;
  let url;
  try {
    url = new URL(origin);
  } catch {
    return false;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return false;
  return url.origin === origin;
}
