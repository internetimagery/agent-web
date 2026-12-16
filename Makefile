# agent_web — single entry point (D-008). Run `make setup` first.

PORT ?= 8787
PKG_DIR := $(CURDIR)/static/pkg
DOCKER_IMAGE ?= agent-web-wasm-build
CACHE_DIR := $(CURDIR)/.docker-cache
TEST_IMAGE ?= agent-web-browser-test

.PHONY: setup build build-native image serve dev test bookmarklet clean image-test test-browser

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

## Headless-browser tests (Playwright + chromium, D-017 pattern). The image
## holds the runtime only; npm packages and the browser binary download at
## run time into .docker-cache/ (npm cache + PLAYWRIGHT_BROWSERS_PATH), so
## nothing lands outside the repo's gitignored scratch areas. Runs as your
## uid, repo bind-mounted at /work.
test-browser: image-test
	docker run --rm \
		--user $$(id -u):$$(id -g) \
		-e HOME=/work/.docker-cache/home \
		-e TMPDIR=/work/.docker-cache/tmp \
		-e npm_config_cache=/work/.docker-cache/npm \
		-e PLAYWRIGHT_BROWSERS_PATH=/work/.docker-cache/playwright \
		-v $(CURDIR):/work -w /work \
		$(TEST_IMAGE) \
		sh -c 'mkdir -p .docker-cache/home .docker-cache/tmp && cd tests && npm install --no-audit --no-fund && (ls ../.docker-cache/playwright/chromium-*/INSTALLATION_COMPLETE >/dev/null 2>&1 || npx playwright install chromium) && cd .. && node tests/bridge.test.mjs'

## Build the image used by `make test-browser` (cached; rebuild only on
## scripts/Dockerfile.test changes).
image-test:
	docker build -q -t $(TEST_IMAGE) -f scripts/Dockerfile.test .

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