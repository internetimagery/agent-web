# agent_web — single entry point (D-008). Run `make setup` first.

PORT ?= 8787
HTTPS_PORT ?= 8443
FAKE_PORT ?= 8790
PKG_DIR := $(CURDIR)/static/pkg
DOCKER_IMAGE ?= agent-web-wasm-build
CACHE_DIR := $(CURDIR)/.docker-cache
CERT_DIR := $(CACHE_DIR)/certs

.PHONY: setup build build-native image serve serve-https fake-provider dev test test-rust test-js test-browser bookmarklet clean

setup:
	@scripts/bootstrap.sh

## Build the wasm artifact in Docker — no host toolchain needed (D-017).
## All build-time downloads (rustup toolchain, cargo registry) land in
## .docker-cache/ inside the repo; the output is static/pkg (committed,
## D-014). Runs as your uid so nothing in the repo ends up root-owned.
build: image
	docker run --rm \
		--user $$(id -u):$$(id -g) \
		-e HOME=/tmp \
		-e CARGO_HOME=/work/.docker-cache/cargo-home \
		-v $(CURDIR):/work -w /work \
		$(DOCKER_IMAGE) \
		wasm-pack build crates/agent-web-wasm --target web --release --out-dir /work/static/pkg


## Build the image used by `make build` (cached; rebuild only on
## scripts/Dockerfile changes). Restored — 82b5b34 dropped it by accident
## while removing image-test, breaking `make build` on fresh machines.
image:
	docker build -q -t $(DOCKER_IMAGE) -f scripts/Dockerfile .

## Same as `build`, but with the host toolchain (needs clang — D-016).
build-native:
	wasm-pack build crates/agent-web-wasm --target web --release --out-dir $(PKG_DIR)

## Serve static/ locally with CORS.
serve:
	python3 scripts/serve.py --port $(PORT)

## HTTPS variant (self-signed dev cert in .docker-cache/certs/, repo-local).
## Needed to test embedding from real https:// sites (mixed-content rules
## block http iframes there). Accept the cert warning once by visiting
## https://localhost:$(HTTPS_PORT)/ directly before testing.
serve-https:
	@scripts/make-cert.sh
	python3 scripts/serve.py --port $(HTTPS_PORT) --tls-cert $(CERT_DIR)/cert.pem --tls-key $(CERT_DIR)/key.pem

## Fake OpenAI-compatible provider (D-022): canned responses, shell-ish
## commands (`list tools`, `call NAME key=value`), [usage N], [err],
## SSE streaming, CORS *.
## Point the agent's config baseUrl at http://127.0.0.1:$(FAKE_PORT)/v1.
fake-provider:
	python3 scripts/fake_openai.py --port $(FAKE_PORT)

## Serve + reminder to rebuild in another shell after `make build`.
dev: serve

## Both test loops: wasm-side (cargo) and JS store (node, D-025).
test: test-rust test-js

## Native tests (no wasm toolchain needed).
test-rust:
	cargo test

## JS-layer tests (D-025 store: injected storage, pure policy — no browser).
test-js:
	node --test tests/*.test.mjs

## Browser smoke suite (D-019): real Chromium via system chromedriver,
## zero npm dependencies. Spawns its own headless browser + servers on
## ephemeral ports; needs /usr/bin/chromedriver (or $CHROMEDRIVER) and a
## matching chromium (or $CHROME_BIN).
test-browser:
	node tests/browser/smoke.mjs

## P5: minify static/bookmarklet.js into a javascript: URI.
bookmarklet:
	@echo "not implemented yet (P5)"; exit 1

clean:
	cargo clean
	rm -rf $(PKG_DIR) target/ .docker-cache/