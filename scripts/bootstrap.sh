#!/usr/bin/env bash
# agent_web bootstrap — prerequisite CHECK only. This script installs
# nothing (D-008); it prints the exact commands for anything missing.
set -u
missing=0

echo "agent_web bootstrap — checking prerequisites"

if command -v rustc >/dev/null 2>&1 && command -v cargo >/dev/null 2>&1; then
    echo "ok:      rust ($(rustc --version | cut -d' ' -f2))"
else
    echo "MISSING: rust/cargo — install from https://rustup.rs"
    missing=1
fi

if command -v rustup >/dev/null 2>&1; then
    if rustup target list --installed 2>/dev/null | grep -q "^wasm32-unknown-unknown"; then
        echo "ok:      wasm32-unknown-unknown target"
    else
        echo "MISSING: wasm target — rustup target add wasm32-unknown-unknown"
        echo "         (rust-toolchain.toml also pulls it in on first cargo run)"
        missing=1
    fi
fi

if command -v wasm-pack >/dev/null 2>&1; then
    echo "ok:      wasm-pack ($(wasm-pack --version 2>/dev/null | head -1))"
else
    echo "MISSING: wasm-pack — cargo install wasm-pack --locked"
    missing=1
fi

if command -v clang >/dev/null 2>&1; then
    echo "ok:      clang"
else
    echo "MISSING: clang — needed for the transitive zstd-sys C dependency"
    echo "         (e.g. apt install clang / brew install llvm; also need llvm-ar)"
    missing=1
fi

if command -v llvm-ar >/dev/null 2>&1 || command -v llvm-ar-18 >/dev/null 2>&1; then
    echo "ok:      llvm-ar"
else
    echo "MISSING: llvm-ar — ship with clang/llvm toolchain"
    missing=1
fi

if command -v python3 >/dev/null 2>&1; then
    echo "ok:      python3 ($(python3 --version 2>&1))"
else
    echo "MISSING: python3 — needed by scripts/serve.py"
    missing=1
fi

echo
if [ "$missing" -ne 0 ]; then
    echo "Some prerequisites are missing (commands above). Nothing was installed."
    exit 1
fi
echo "All prerequisites present. Next: make build && make serve"