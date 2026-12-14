# agent_web — single entry point (D-008). Run `make setup` first.

PORT ?= 8787
PKG_DIR := $(CURDIR)/static/pkg
DOCKER_IMAGE ?= agent-web-wasm-build
CACHE_DIR := $(CURDIR)/.docker-cache

.PHONY: setup build build-native image serve dev test bookmarklet clean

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
## scripts/Dockerfile changes).
image:
	docker build -q -t $(DOCKER_IMAGE) -f scripts/Dockerfile .

## Same as `build`, but with the host toolchain (needs clang — D-016).
build-native:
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
	rm -rf $(PKG_DIR) target/ .docker-cache/