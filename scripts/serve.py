#!/usr/bin/env python3
"""Dev static server for agent_web/static with permissive CORS.

The bookmarklet and the iframe both fetch from this server, so every
response carries Access-Control-Allow-Origin: *. Also answers OPTIONS
preflights. Usage:

    python3 scripts/serve.py [--port 8787] [--dir static]
"""

import argparse
import http.server
import os
import sys


class CORSHandler(http.server.SimpleHTTPRequestHandler):
    def end_headers(self):
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Methods", "GET, OPTIONS")
        self.send_header("Access-Control-Allow-Headers", "*")
        self.send_header("Cache-Control", "no-store")
        super().end_headers()

    def do_OPTIONS(self):
        self.send_response(204)
        self.end_headers()

    def log_message(self, fmt, *args):
        sys.stderr.write("%s - %s\n" % (self.address_string(), fmt % args))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument("--dir", default=os.path.join(os.path.dirname(__file__), "..", "static"))
    args = parser.parse_args()

    root = os.path.abspath(args.dir)
    os.chdir(root)
    handler = CORSHandler
    with http.server.ThreadingHTTPServer(("", args.port), handler) as httpd:
        print(f"serving {root} at http://localhost:{args.port} (CORS: *)")
        try:
            httpd.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()