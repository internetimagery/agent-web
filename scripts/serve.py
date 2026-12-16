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
import ssl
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
    parser.add_argument(
        "--tls-cert",
        help="PEM certificate; with --tls-key serves HTTPS (self-signed dev certs: scripts/make-cert.sh)",
    )
    parser.add_argument("--tls-key", help="PEM private key (used with --tls-cert)")
    args = parser.parse_args()

    if bool(args.tls_cert) != bool(args.tls_key):
        parser.error("--tls-cert and --tls-key must be given together")

    root = os.path.abspath(args.dir)
    os.chdir(root)
    handler = CORSHandler
    with http.server.ThreadingHTTPServer(("", args.port), handler) as httpd:
        scheme = "http"
        if args.tls_cert:
            ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ctx.load_cert_chain(args.tls_cert, args.tls_key)
            httpd.socket = ctx.wrap_socket(httpd.socket, server_side=True)
            scheme = "https"
        print(f"serving {root} at {scheme}://localhost:{args.port} (CORS: *)")
        try:
            httpd.serve_forever()
        except KeyboardInterrupt:
            pass


if __name__ == "__main__":
    main()