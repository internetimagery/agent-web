#!/bin/sh
# Generate a self-signed dev certificate for localhost (SAN: localhost,
# 127.0.0.1) into .docker-cache/certs/ — repo-local scratch, gitignored,
# never global. Idempotent: keeps an existing cert unless --force.
#
# The browser will show a warning until you accept the cert once by
# visiting https://localhost:<port>/ directly.
set -e

FORCE=0
[ "$1" = "--force" ] && FORCE=1

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIR="$ROOT/.docker-cache/certs"

if [ -f "$DIR/cert.pem" ] && [ "$FORCE" -eq 0 ]; then
    echo "cert already exists: $DIR/cert.pem (use --force to regenerate)"
    exit 0
fi

mkdir -p "$DIR"
openssl req -x509 -newkey rsa:2048 -nodes \
    -keyout "$DIR/key.pem" -out "$DIR/cert.pem" \
    -days 825 -subj "/CN=localhost" \
    -addext "subjectAltName=DNS:localhost,IP:127.0.0.1" 2>/dev/null
echo "self-signed dev cert written to $DIR (valid 825 days)"