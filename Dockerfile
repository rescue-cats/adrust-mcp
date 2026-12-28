# syntax=docker/dockerfile:1.7

FROM rust:1.100-alpine AS base
WORKDIR /app

RUN --mount=type=cache,target=/var/cache/apk \
    apk add --no-cache build-base cmake git musl-dev

# Release dependency pre-build stage:
# Compiles all third-party crates into the image layer (NOT hidden in a transient
# BuildKit cache mount) so both local Docker and GitHub Actions `type=gha,mode=max`
# reuse compiled dependencies across source edits.
FROM base AS deps-release
COPY Cargo.toml Cargo.lock ./
COPY crates/adrust-core/Cargo.toml crates/adrust-core/Cargo.toml
COPY crates/adrust-mcp/Cargo.toml crates/adrust-mcp/Cargo.toml

RUN mkdir -p crates/adrust-core/src crates/adrust-mcp/src \
    && echo "pub fn _stub() {}" > crates/adrust-core/src/lib.rs \
    && echo "fn main() {}" > crates/adrust-mcp/src/main.rs \
    && TARGET=$(rustc -vV | awk '/^host:/ {print $2}') \
    && RUSTFLAGS="-C target-feature=+crt-static" \
       cargo build --workspace --release --locked --target "$TARGET" \
    && cargo clean --release --target "$TARGET" -p adrust-core -p adrust-mcp \
    && rm -rf crates/adrust-core/src crates/adrust-mcp/src

# Builder stage: compiles only workspace crates into a truly static musl release binary
FROM deps-release AS builder
COPY adrust.toml ./
COPY crates/ crates/
COPY docs/ docs/

RUN TARGET=$(rustc -vV | awk '/^host:/ {print $2}') \
    && RUSTFLAGS="-C target-feature=+crt-static" \
       cargo build --workspace --release --locked --target "$TARGET" --bin adrust-mcp \
    && mkdir -p /out \
    && cp "/app/target/$TARGET/release/adrust-mcp" /out/adrust-mcp \
    && strip /out/adrust-mcp

# Export stage: extract the static binary to host via
#   DOCKER_BUILDKIT=1 docker build --target export --output dist .
FROM scratch AS export
COPY --from=builder /out/adrust-mcp /adrust-mcp

# Test dependency pre-build stage:
# Pre-compiles dev/test/clippy dependencies into the image layer for fast CI test runs.
FROM base AS deps-test
RUN rustup component add clippy

COPY Cargo.toml Cargo.lock ./
COPY crates/adrust-core/Cargo.toml crates/adrust-core/Cargo.toml
COPY crates/adrust-mcp/Cargo.toml crates/adrust-mcp/Cargo.toml

RUN mkdir -p crates/adrust-core/src crates/adrust-mcp/src \
    && echo "pub fn _stub() {}" > crates/adrust-core/src/lib.rs \
    && echo "fn main() {}" > crates/adrust-mcp/src/main.rs \
    && cargo clippy --workspace --all-targets --locked \
    && cargo test --workspace --no-run --locked \
    && cargo clean -p adrust-core -p adrust-mcp \
    && rm -rf crates/adrust-core/src crates/adrust-mcp/src

# Test stage: runs clippy and the full test suite inside the container
FROM deps-test AS test
COPY adrust.toml Dockerfile .dockerignore .gitignore ./
COPY crates/ crates/
COPY docs/ docs/
COPY tests/ tests/

RUN cargo clippy --workspace --all-targets --locked -- -D warnings \
    && cargo test --workspace --locked -- --nocapture

# Minimal non-root runtime stage (includes git for hooks and ca-certificates for optional HTTPS embeddings)
FROM alpine:3.21 AS runtime
RUN --mount=type=cache,target=/var/cache/apk \
    apk add --no-cache ca-certificates git \
    && addgroup -S adrust \
    && adduser -S -G adrust -h /home/adrust adrust

COPY --from=builder /out/adrust-mcp /usr/local/bin/adrust-mcp

USER adrust
WORKDIR /workspace
ENTRYPOINT ["/usr/local/bin/adrust-mcp"]
CMD ["serve"]
