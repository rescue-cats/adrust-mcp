# syntax=docker/dockerfile:1.7

FROM rust:1.100-alpine AS base
WORKDIR /app

RUN --mount=type=cache,target=/var/cache/apk \
    apk add --no-cache build-base cmake git musl-dev

# Dependency pre-build stage for maximal layer caching
FROM base AS deps
COPY Cargo.toml Cargo.lock ./
COPY crates/adrust-core/Cargo.toml crates/adrust-core/Cargo.toml
COPY crates/adrust-mcp/Cargo.toml crates/adrust-mcp/Cargo.toml

RUN mkdir -p crates/adrust-core/src crates/adrust-mcp/src \
    && echo "pub fn _stub() {}" > crates/adrust-core/src/lib.rs \
    && echo "fn main() {}" > crates/adrust-mcp/src/main.rs

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/app/target \
    TARGET=$(rustc -vV | awk '/^host:/ {print $2}') \
    && RUSTFLAGS="-C target-feature=+crt-static" \
       cargo build --workspace --release --locked --target "$TARGET"

# Builder stage: compiles a truly static musl release binary (runs on any Linux host)
FROM base AS builder
COPY Cargo.toml Cargo.lock adrust.toml ./
COPY crates/ crates/
COPY docs/ docs/

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/app/target \
    TARGET=$(rustc -vV | awk '/^host:/ {print $2}') \
    && RUSTFLAGS="-C target-feature=+crt-static" \
       cargo build --workspace --release --locked --target "$TARGET" --bin adrust-mcp \
    && mkdir -p /out \
    && cp "/app/target/$TARGET/release/adrust-mcp" /out/adrust-mcp \
    && strip /out/adrust-mcp

# Export stage: extract the static binary to host via
#   DOCKER_BUILDKIT=1 docker build --target export --output dist .
FROM scratch AS export
COPY --from=builder /out/adrust-mcp /adrust-mcp

# Test stage: runs clippy and the full test suite inside the container
FROM base AS test
RUN rustup component add clippy

COPY Cargo.toml Cargo.lock adrust.toml ./
COPY crates/ crates/
COPY docs/ docs/
COPY tests/ tests/

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/app/target \
    cargo clippy --workspace --all-targets --locked -- -D warnings \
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
