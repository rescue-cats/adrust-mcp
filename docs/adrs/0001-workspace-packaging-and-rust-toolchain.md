---
id: ADR-0001
title: Workspace Packaging and Rust 1.100+ Toolchain
status: accepted
date: "2026-12-25"
updated: "2026-12-28"
summary: Single adrust-mcp binary in a two-crate Rust 1.100+ workspace (adrust-core + adrust-mcp), built and tested strictly in multi-stage Docker containers.
applies_to:
  - Cargo.toml
  - Dockerfile
  - crates/*/Cargo.toml
checks:
  - id: require-docker-files
    kind: require_files
    paths:
      - Dockerfile
      - .dockerignore
    message: "Repository must provide Dockerfile and .dockerignore for containerized builds (ADR-0001)"
  - id: non-root-docker-user
    kind: require_pattern
    pattern: "^USER\\s+"
    paths:
      - Dockerfile
    message: "Final Docker runtime stage must drop privileges with a non-root USER (ADR-0001)"
  - id: rust-edition-2024
    kind: require_pattern
    pattern: "edition\\s*=\\s*\"2024\""
    paths:
      - Cargo.toml
    message: "Workspace must target Rust edition 2024 (ADR-0001)"
deciders:
  - adrust-mcp maintainers
tags:
  - architecture
  - packaging
  - rust
  - docker
relates_to:
  - ADR-0005
  - ADR-0006
  - ADR-0007
---

# Workspace Packaging and Rust 1.100+ Toolchain

## Context and Problem Statement

`adrust-mcp` must act as an MCP server, a standalone ADR linter and graph analyzer, an active authoring tool, and an ultra-fast hook runner for Claude Code, Gemini CLI, and Codex. We need a Cargo layout, binary packaging strategy, Rust toolchain floor, and containerized build/test workflow that keeps library logic cleanly separated from CLI/MCP transport concerns while minimizing operational complexity for end users.

## Considered Options

- **Single binary (`adrust-mcp`) in a multi-crate Cargo workspace (`adrust-core` + `adrust-mcp`)**
- Single binary in a single Cargo crate with internal modules
- Cargo workspace producing multiple separate binaries (`adrust-mcp` server + `adrust-lint` CLI)
- MCP server binary only, relying on external shell scripts for agent hooks

## Decision Outcome

Chosen option: **Single binary (`adrust-mcp`) in a multi-crate Cargo workspace (`adrust-core` + `adrust-mcp`)**, targeting **Rust 1.100+** (`edition = "2024"`, `rust-version = "1.100"`), built and tested strictly inside multi-stage Docker containers.

### Architectural Breakdown

- **`crates/adrust-core`**: Pure library crate owning configuration, strict frontmatter and MADR parsing, the `petgraph` relationship graph, linter and auto-fixer, per-project SQLite FTS5 + embedding cache, and atomic file authoring.
- **`crates/adrust-mcp`**: Binary crate (`adrust-mcp`) exposing all subcommands (`serve`, `lint`, `hook`, `setup`, `hooks`, `mcp`, `graph`, `search`, `new`, `index`, `projects`) and wiring the MCP server surface ([ADR-0005](0005-mcp-server-surface-and-atomic-authoring.md)) and agent hook handlers ([ADR-0006](0006-agent-hooks-and-unified-setup.md)).
- **Container-First Build & Runtime**: Multi-stage `Dockerfile` using `cargo-chef` and BuildKit cache mounts (`--target builder`, `--target test`, `--target runtime`), producing a minimal non-root runtime image with a small `.dockerignore` context.
- **Dogfooding**: The repository records its own architecture decisions in `docs/adrs/` using `adrust.toml` and tests against them throughout development.

## Consequences

### Positive

- Users install and configure a single `adrust-mcp` executable for MCP serving, CLI linting, graph exports, and agent hooks.
- Splitting `adrust-core` from `adrust-mcp` enforces strict separation between domain logic and transport/CLI I/O, enabling fast unit/integration tests and potential reuse as a Rust library.
- Multi-stage Docker builds with `cargo-chef` and BuildKit caches keep incremental containerized builds and test runs fast and reproducible without requiring host toolchains.

### Negative

- Slightly more Cargo manifest boilerplate than a single crate.
- Requiring Rust `1.100+` limits compilation on older toolchains, which is mitigated by pinning the toolchain image inside the `Dockerfile`.
