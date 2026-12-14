# Build environment for the agent-web wasm artifact (D-017).
#
# One source of truth for the toolchain, reused by CI in P5. The image
# itself holds only the toolchain; at runtime the Makefile points
# CARGO_HOME at a bind-mounted scratch folder inside the repo, so every
# download the build makes (rustup toolchain per rust-toolchain.toml,
# cargo registry, crate sources) lands in .docker-cache/ here rather
# than in the user's global cargo home.
#
# clang + llvm: zstd-sys (transitive via oi-kit-provider-types) requires
# clang to compile its bundled C for wasm32-unknown-unknown (D-016).

FROM rust:bookworm

RUN apt-get update \
 && apt-get install -y --no-install-recommends clang llvm ca-certificates \
 && rm -rf /var/lib/apt/lists/*

# Pinned to the version bootstrap.sh checks for.
RUN cargo install wasm-pack --locked --version 0.15.1

WORKDIR /work