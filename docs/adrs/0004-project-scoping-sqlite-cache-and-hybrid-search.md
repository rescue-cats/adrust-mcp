---
id: ADR-0004
title: Project Scoping, SQLite Cache, and Hybrid Search
status: accepted
date: "2026-12-25"
updated: "2026-12-28"
summary: Enforce strict per-project isolation with rebuildable SQLite FTS5 caches (~/.cache/adrust/) and opt-in OpenAI-compatible/Ollama embeddings fused via pure-Rust cosine + RRF.
applies_to:
  - crates/adrust-core/src/config.rs
  - crates/adrust-core/src/store.rs
  - crates/adrust-core/src/embeddings.rs
checks:
  - id: sqlite-busy-timeout
    kind: require_pattern
    pattern: "busy_timeout"
    paths:
      - crates/adrust-core/src/store.rs
    message: "SQLite connections must configure PRAGMA busy_timeout for concurrent serve + hook access (ADR-0004, ADR-0010)"
  - id: no-embeddings-in-hooks-or-linter
    kind: forbid_pattern
    pattern: "EmbeddingClient"
    paths:
      - crates/adrust-core/src/linter.rs
      - crates/adrust-mcp/src/hooks/**
    message: "Linter and hooks must remain 100% offline and never invoke embedding endpoints (ADR-0004)"
    allow_inline_ignore: false
deciders:
  - adrust-mcp maintainers
tags:
  - storage
  - sqlite
  - search
  - embeddings
  - isolation
depends_on:
  - ADR-0002
  - ADR-0003
relates_to:
  - ADR-0003
  - ADR-0005
  - ADR-0006
  - ADR-0009
---

# Project Scoping, SQLite Cache, and Hybrid Search

## Context and Problem Statement

Developers and coding agents often work across multiple repositories, each with its own architecture decisions. Mixing ADRs across projects risks applying one system's architectural constraints to another. Simultaneously, we need sub-50ms offline indexing for CLI linting and hooks, structured metadata filtering, fast full-text keyword search, and opt-in semantic search without shipping heavy C++/ONNX runtimes in static containers.

## Considered Options

- **Strict per-project isolation + persisted per-project SQLite cache (`~/.cache/adrust/<hash>.db`) with FTS5, graph tables, and opt-in OpenAI-compatible/Ollama embeddings fused via RRF**
- Stateless in-memory BM25 + graph only (no persisted cache or semantic search)
- Persisted SQLite with bundled local ONNX embeddings (`fastembed`)
- Central shared SQLite database mixing all projects in one table

## Decision Outcome

Chosen option: **Strict per-project isolation with per-project SQLite caches (`~/.cache/adrust/<project-hash>.db`), FTS5 BM25 search, and opt-in semantic embeddings over HTTP (OpenAI-compatible / Ollama) fused with Reciprocal Rank Fusion (RRF).**

### Project Isolation and Configuration

- **Project Config (`adrust.toml`):** Resides at each project root, declaring the project name, `adr_dir` (default `docs/adrs`), naming pattern, lint/hook preferences, and optional embedding model settings.
- **User Registry (`~/.config/adrust/config.toml`):** Stores optional named project registrations and default embedding configuration.
- **Strict Boundary Invariant:** All CLI commands and MCP calls default to the active workspace project (`--root`, current working directory, or MCP workspace `roots`). ADRs from different projects are **never** mixed unless the caller explicitly specifies a `projects` list or an explicit `project:ADR-0001` reference ([ADR-0003](0003-relationship-graph-and-supersession-lifecycle.md)).

### Persisted SQLite Cache and Hybrid Search

- **Source of Truth:** Markdown files in `adr_dir` remain the sole source of truth ([ADR-0002](0002-strict-adr-frontmatter-and-madr-format.md)); the SQLite database under `$XDG_CACHE_HOME/adrust/` (default `~/.cache/adrust/<project-hash>.db`) is an incrementally synced, rebuildable cache keyed by file content hashes.
- **Live Sync:** CLI runs perform fast content-hash incremental sync; `serve` ([ADR-0005](0005-mcp-server-surface-and-atomic-authoring.md)) additionally runs a `notify` file watcher.
- **Full-Text & Structured Search:** SQLite FTS5 BM25 combined with structured filters (`status`, `tags`, `deciders`, date bounds, relationship filters).
- **Opt-In Semantic Embeddings:**
  - Chunks each ADR by whole-document summary plus major MADR sections, storing `f32` embedding blobs in SQLite alongside model/dimension metadata.
  - Pure-Rust cosine similarity scores are combined with FTS5 ranks via **Reciprocal Rank Fusion (RRF)**, requiring zero native SQLite vector extensions.
  - API keys are never stored in `adrust.toml`; configs specify only `api_key_env` (optional for local Ollama).
  - Embeddings sync asynchronously in `serve` and on demand via `adrust-mcp index --embed`. If the embedding endpoint is unreachable, search gracefully falls back to FTS5 with a warning.
  - **`lint` and `hook` invariant:** Linting and hook commands ([ADR-0006](0006-agent-hooks-and-unified-setup.md)) **never** call embedding endpoints, guaranteeing 100% offline, sub-50ms execution.

## Consequences

### Positive

- Zero risk of cross-project ADR bleed by default, while still supporting explicit cross-project queries and links.
- Keeps the Rust binary and Docker runtime image small and free of native ONNX/C++ runtime dependencies.
- Fast warm starts and incremental re-embedding via content-hash invalidation without cluttering git repositories with cache files.

### Negative

- Semantic search requires an external local (Ollama/vLLM) or remote OpenAI-compatible embedding endpoint when enabled.
- Cache directory lifecycle (stale project caches) must be cleanly rebuildable via `adrust-mcp index --rebuild`.
