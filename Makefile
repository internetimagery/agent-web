# agent_web — single entry point (D-008). Run `make setup` first.

PORT ?= 8787
PKG_DIR := $(CURDIR)/static/pkg

.PHONY: setup build serve dev test bookmarklet clean

setup:
	@scripts/bootstrap.sh

## Build the wasm crate into static/pkg (commit the artifact — D-014).
build:
	wasm-pack build crates/agent-web-wasm --target web --release --out-dir $(PKG_DIR)

## Serve static/ locally with CORS.
serve:
	python3 scripts/serve.py --port $(PORT)

## Serve + reminder to rebuild in another shell after `make build`.
dev: serve

## Native tests (no wasm toolchain needed).
test:
	cargo test

## P5: minify static/bookmarklet.js into a javascript: URI.
bookmarklet:
	@echo "not implemented yet (P5)"; exit 1

clean:
	cargo clean
	rm -rf $(PKG_DIR)