#!/usr/bin/env python3
"""Fake OpenAI-compatible server for agent_web testing (D-022).

stdlib only. Speaks just enough of the OpenAI chat-completions wire
format for the agent to hold a conversation without an API key:

  POST /v1/chat/completions   (stream: true|false)
  GET  /v1/models

Behaviour is driven by keywords in the last user message:

  [tool]        → reply with a tool_calls for `page_info`
  [tool NAME]   → same, but calls the named tool
  [usage N]     → usage numbers use N as prompt_tokens
  [err]         → reply with an error status (test turn_error path)

A follow-up request whose last message is a `tool` result gets a canned
summary of that result, which exercises the tool_result → next-inference
loop. Everything else gets a canned response.

CORS is `*` so the browser-side provider adapter (P2a) can call it
directly from any origin.
"""

import argparse
import json
import re
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

CANNED = [
    "Hello! I'm the fake agent — a canned model for testing. Try typing "
    "`[tool]` to make me call a page tool, or `[usage 123]` to see usage numbers.",
    "I read your message. This reply is canned: no model, no keys, just "
    "keywords. `[tool]` triggers a tool call, `[err]` triggers a failure.",
    "Testing, testing. The panel, the bridge and the tool loop all work "
    "against me — that's the point. Ask again for another canned line.",
    "Nice turn! Each request here is stateless; the conversation lives in "
    "the agent. Use `[tool]` to exercise the page-side tool path.",
]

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


def _decide(messages):
    """Return (message_dict, finish_reason, usage_override)."""
    msgs = messages if isinstance(messages, list) else []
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
    low = text.lower()

    if "[err]" in low:
        raise RuntimeError("fake provider: [err] keyword — pretending to fail")

    m = re.search(r"\[tool(?:\s+([A-Za-z0-9_-]+))?\]", text)
    if m:
        name = m.group(1) or "page_info"
        call = {
            "id": f"call_fake_{uuid.uuid4().hex[:8]}",
            "type": "function",
            "function": {"name": name, "arguments": "{}"},
        }
        return (
            {"role": "assistant", "content": None, "tool_calls": [call]},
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
            message, finish_reason, usage_forced = _decide(req.get("messages", []))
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