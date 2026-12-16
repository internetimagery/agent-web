#!/usr/bin/env python3
"""Fake OpenAI-compatible server for agent_web testing (D-022).

stdlib only. Speaks just enough of the OpenAI chat-completions wire
format for the agent to hold a conversation without an API key:

  POST /v1/chat/completions   (stream: true|false)
  GET  /v1/models

Behaviour is driven by keywords/commands in the last user message
(shell-ish, because typing them is faster than prose):

  list tools / help / ?   → list the tools from the request's `tools`
                            field (falls back to page_info, run_js)
  call NAME key=value ... → reply with a tool_calls for NAME; args are
                            shlex-parsed key=value pairs (quotes work)
  [tool] / [tool NAME]    → same as `call`, legacy bracket form
  [usage N]               → usage numbers use N as prompt_tokens
  [err]                   → reply with an error status (turn_error path)

Replies also suggest the next commands to try.

A follow-up request whose last message is a `tool` result gets a canned
summary of that result, which exercises the tool_result → next-inference
loop. Everything else gets a canned response.

CORS is `*` so the browser-side provider adapter (P2a) can call it
directly from any origin.
"""

import argparse
import json
import re
import shlex
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

DEFAULT_TOOLS = ["page_info", "run_js"]

# Canned replies are deliberately markdown-rich to exercise the panel's
# rendering (D-024): headings, bold, lists, inline code, fenced code.
CANNED = [
    "# Hello!\n\n"
    "I'm the **fake agent** — a canned model for testing.\n\n"
    "Try these:\n\n"
    "- `list tools` — see what's available\n"
    "- `call page_info mode=full` — run a tool\n"
    "- `[usage 123]` — force usage numbers\n",
    "## I read your message\n\n"
    "This reply is *canned*: no model, no keys, just commands.\n\n"
    "```sh\n"
    "list tools\n"
    "call run_js code=\"document.title\"\n"
    "```\n\n"
    "And `[err]` triggers a failure.",
    "### Testing, testing\n\n"
    "The panel, the bridge and the tool loop all work against me — "
    "that's the **point**.\n\n"
    "1. `list tools` or `help` for options\n"
    "2. `call NAME key=value` to run one\n"
    "3. watch the tool result come back\n",
    "**Nice turn!** Each request here is stateless; the conversation "
    "lives in the agent.\n\n"
    "Try `call run_js code=\"document.title\"` to exercise the bridge — "
    "or ask me to *continue from another page* (D-025).",
]

HELP = (
    "Commands:\n"
    "- `list tools` (or `help`) — show available tools\n"
    "- `call NAME key=value ...` — call a tool (quotes OK: `call run_js "
    "\"document.title\"`)\n"
    "- `[usage N]` — force usage numbers\n"
    "- `[err]` — make me fail\n"
    "Anything else gets a canned reply."
)

_state = {"turn": 0}


def _usage(prompt_text: str, completion_text: str, forced: int | None):
    p = forced if forced is not None else max(1, len(prompt_text) // 4)
    c = max(1, len(completion_text) // 4)
    return {"prompt_tokens": p, "completion_tokens": c, "total_tokens": p + c}


def _last_text(messages):
    for m in reversed(messages):
        if m.get("role") == "user":
            c = m.get("content")
            if isinstance(c, list):  # content parts
                c = " ".join(p.get("text", "") for p in c if isinstance(p, dict))
            return c or ""
    return ""


def _tool_names(tools):
    """Tool names from the request's OpenAI `tools` field, or a default."""
    names = []
    for t in tools if isinstance(tools, list) else []:
        fn = t.get("function") if isinstance(t, dict) else None
        if isinstance(fn, dict) and fn.get("name"):
            names.append(fn["name"])
    return names or DEFAULT_TOOLS


def _tool_call(name, args):
    return {
        "id": f"call_fake_{uuid.uuid4().hex[:8]}",
        "type": "function",
        "function": {"name": name, "arguments": json.dumps(args)},
    }


def _parse_call_args(rest):
    """shlex-parse `key=value ...` into a dict; bare tokens are ignored
    with a note (tools here are schema-driven, positionals don't map)."""
    args, bare = {}, []
    try:
        tokens = shlex.split(rest)
    except ValueError:
        return None, "unbalanced quotes in call arguments"
    for tok in tokens:
        if "=" in tok:
            k, v = tok.split("=", 1)
            args[k] = v
        else:
            bare.append(tok)
    return args, (" (ignored bare tokens: " + " ".join(bare) + ")") if bare else ""


def _decide(req):
    """Return (message_dict, finish_reason, usage_override)."""
    msgs = req.get("messages") if isinstance(req.get("messages"), list) else []
    last = msgs[-1] if msgs else {}

    # Tool-result follow-up: summarise what the page sent back.
    if last.get("role") == "tool":
        raw = last.get("content")
        if not isinstance(raw, str):
            raw = json.dumps(raw)
        short = raw if len(raw) <= 240 else raw[:237] + "..."
        text = f"Got the tool result: {short}"
        return (
            {"role": "assistant", "content": text},
            "stop",
            None,
        )

    text = _last_text(msgs)
    low = text.lower().strip()
    names = _tool_names(req.get("tools"))

    if "[err]" in low:
        raise RuntimeError("fake provider: [err] keyword — pretending to fail")

    # list tools / help / ?
    if low in ("list tools", "list", "tools", "help", "?"):
        lines = [f"Tools ({'from request' if req.get('tools') else 'defaults'}):"]
        lines += [f"- {n}" for n in names]
        lines.append(HELP)
        return ({"role": "assistant", "content": "\n".join(lines)}, "stop", None)

    # call NAME key=value ...  (shell-ish)
    m = re.match(r"(?:call|run)\s+([A-Za-z0-9_-]+)\s*(.*)$", text, re.IGNORECASE)
    if m:
        name, rest = m.group(1), m.group(2)
        if names and name not in names:
            return (
                {
                    "role": "assistant",
                    "content": f"No tool named `{name}`. Available: "
                    + ", ".join(f"`{n}`" for n in names)
                    + ".\nTry `list tools`.",
                },
                "stop",
                None,
            )
        args, note = _parse_call_args(rest)
        if args is None:
            return (
                {"role": "assistant", "content": f"Bad arguments: {note}"},
                "stop",
                None,
            )
        return (
            {"role": "assistant", "content": None, "tool_calls": [_tool_call(name, args)]},
            "tool_calls",
            None,
        )

    # Legacy bracket form: [tool] / [tool NAME]
    m = re.search(r"\[tool(?:\s+([A-Za-z0-9_-]+))?\]", text)
    if m:
        name = m.group(1) or "page_info"
        return (
            {"role": "assistant", "content": None, "tool_calls": [_tool_call(name, {})]},
            "tool_calls",
            None,
        )

    usage_forced = None
    m = re.search(r"\[usage\s+(\d+)\]", text)
    if m:
        usage_forced = int(m.group(1))

    cleaned = re.sub(r"\[(?:tool(?:\s+[A-Za-z0-9_-]+)?|usage\s+\d+|err)\]", "", text).strip()
    _state["turn"] += 1
    line = CANNED[(_state["turn"] - 1) % len(CANNED)]
    if cleaned:
        line += f" (You said: “{cleaned[:120]}”)"
    return ({"role": "assistant", "content": line}, "stop", usage_forced)


class Handler(BaseHTTPRequestHandler):
    server_version = "FakeOpenAI/0.1"

    def _cors(self):
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        self.send_header("Access-Control-Allow-Headers", "*")

    def _json(self, code, obj):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self._cors()
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_OPTIONS(self):  # CORS preflight
        self.send_response(204)
        self._cors()
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_GET(self):
        if self.path.rstrip("/") in ("/v1/models", "/models"):
            self._json(
                200,
                {
                    "object": "list",
                    "data": [{"id": "fake-model", "object": "model", "owned_by": "agent-web"}],
                },
            )
        else:
            self._json(404, {"error": {"message": f"no route {self.path}", "type": "invalid_request_error"}})

    def do_POST(self):
        if self.path.rstrip("/") not in ("/v1/chat/completions", "/chat/completions"):
            self._json(404, {"error": {"message": f"no route {self.path}", "type": "invalid_request_error"}})
            return
        try:
            n = int(self.headers.get("Content-Length", 0))
            req = json.loads(self.rfile.read(n) or b"{}")
        except Exception as e:
            self._json(400, {"error": {"message": f"bad json: {e}", "type": "invalid_request_error"}})
            return

        model = req.get("model", "fake-model")
        stream = bool(req.get("stream"))
        cid = f"chatcmpl-fake-{uuid.uuid4().hex[:12]}"
        created = int(time.time())

        try:
            message, finish_reason, usage_forced = _decide(req)
        except Exception as e:
            self._json(500, {"error": {"message": str(e), "type": "server_error"}})
            return

        content = message.get("content") or ""
        usage = _usage(_last_text(req.get("messages", [])), content, usage_forced)

        if not stream:
            self._json(
                200,
                {
                    "id": cid,
                    "object": "chat.completion",
                    "created": created,
                    "model": model,
                    "choices": [
                        {"index": 0, "message": message, "finish_reason": finish_reason}
                    ],
                    "usage": usage,
                },
            )
            return

        # SSE streaming: send the message as one delta (or a few word chunks),
        # then finish_reason, then [DONE]. One chunk per ~3 words keeps the
        # delta path exercised without a timer.
        self.send_response(200)
        self._cors()
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-store")
        self.end_headers()

        def chunk(delta, finish=None):
            data = {
                "id": cid,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }
            self.wfile.write(b"data: " + json.dumps(data).encode() + b"\n\n")
            self.wfile.flush()

        words = content.split(" ")
        for i in range(0, len(words), 3):
            piece = " ".join(words[i : i + 3]) + (" " if i + 3 < len(words) else "")
            chunk({"role": "assistant", "content": piece} if i == 0 else {"content": piece})
        if message.get("tool_calls"):
            chunk({"tool_calls": message["tool_calls"]})
        chunk({}, finish_reason)
        if finish_reason == "stop":
            self.wfile.write(
                b"data: "
                + json.dumps(
                    {
                        "id": cid,
                        "object": "chat.completion.chunk",
                        "created": created,
                        "model": model,
                        "choices": [],
                        "usage": usage,
                    }
                ).encode()
                + b"\n\n"
            )
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()

    def log_message(self, fmt, *args):
        print(f"[fake-openai] {self.address_string()} {fmt % args}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=8790)
    args = ap.parse_args()
    srv = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"[fake-openai] listening on http://127.0.0.1:{args.port}/v1 (model: fake-model)")
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()