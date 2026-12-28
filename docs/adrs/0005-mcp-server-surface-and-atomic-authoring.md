---
id: ADR-0005
title: MCP Server Surface and Atomic Authoring Tools
status: accepted
date: "2026-12-25"
updated: "2026-12-28"
summary: Expose MCP Tools, Resources, and Prompts on rmcp 3.17+ over stdio and loopback-only --http with --read-only mode and atomic temp+rename multi-file authoring.
applies_to:
  - crates/adrust-core/src/author.rs
  - crates/adrust-mcp/src/mcp/**
checks:
  - id: atomic-temp-file-writes
    kind: require_pattern
    pattern: "NamedTempFile"
    paths:
      - crates/adrust-core/src/author.rs
    message: "ADR authoring must persist changes atomically via same-directory NamedTempFile + rename (ADR-0005)"
deciders:
  - adrust-mcp maintainers
tags:
  - mcp
  - authoring
  - rmcp
  - security
depends_on:
  - ADR-0001
  - ADR-0003
  - ADR-0004
relates_to:
  - ADR-0001
  - ADR-0003
  - ADR-0004
  - ADR-0006
  - ADR-0007
  - ADR-0009
---

# MCP Server Surface and Atomic Authoring Tools

## Context and Problem Statement

Coding agents need both structured read access (searching prior art, tracing supersession chains, running impact analysis) and safe write capabilities (allocating the next ADR ID, scaffolding valid MADR documents, atomically syncing bidirectional supersession links across files). Exposing file mutations over MCP also introduces failure-atomicity and network-exposure risks that must be strictly controlled.

## Considered Options

- **`rmcp` 3.17+ (MCP `2026-07-28`), `stdio` + loopback-only Streamable HTTP, Tools + Resources + Prompts, active atomic multi-file authoring, and `--read-only` mode**
- Read-only MCP server returning templates and lint diagnostics only
- Tools-only MCP server over `stdio` with single-file writes
- Streamable HTTP bound to `0.0.0.0` with bearer authentication

## Decision Outcome

Chosen option: **Build on the official Rust MCP SDK (`rmcp` 3.17+, MCP `2026-07-28`) inside the `adrust-mcp` binary ([ADR-0001](0001-workspace-packaging-and-rust-toolchain.md)), exposing Tools, Resources, and Prompts over `stdio` (default) and loopback-only Streamable HTTP (`--http`), with atomic multi-file authoring and `--read-only` mode.**

### Transport and Security

- **Default Transport:** `stdio` for local integration with Claude Code, Gemini CLI, and Codex ([ADR-0006](0006-agent-hooks-and-unified-setup.md)).
- **Optional Streamable HTTP (`--http`):** Strictly restricted to `127.0.0.1` loopback; binding to `0.0.0.0` or non-loopback interfaces is explicitly disallowed to prevent remote access to local write tools.
- **Read-Only Mode (`serve --read-only`):** Disables all write/mutation tools for audit, review, or untrusted sessions.

### MCP Primitives

- **Query, Graph, and Lint Tools:** `list_adrs`, `get_adr`, `search_adrs` ([ADR-0004](0004-project-scoping-sqlite-cache-and-hybrid-search.md)), `get_adr_graph`, `get_supersession_chain`, `get_impact_analysis` ([ADR-0003](0003-relationship-graph-and-supersession-lifecycle.md)), `lint_adrs`, `list_projects`.
- **Active Authoring Tools:**
  - `create_adr`: Allocates `max(existing IDs) + 1` by scanning disk and cache; accepts either minimal inputs (scaffolding a `proposed` MADR template) or full MADR section content in a single call.
  - `supersede_adr`: Creates a replacement ADR (or links an existing one) and respects planned-vs-active supersession rules ([ADR-0003](0003-relationship-graph-and-supersession-lifecycle.md)).
  - `update_adr_status`: Validates lifecycle transitions, sets `updated`, and atomically flips superseded targets when transitioning a superseding ADR to `accepted`.
  - `link_adrs`: Adds typed relationship edges with symmetry maintenance.
  - `fix_adrs`: Runs deterministic structural auto-fixes.
- **Atomicity and Safety:** Every multi-file mutation stages new contents via temp-file + atomic rename with rollback of original file snapshots on any I/O failure, updates the SQLite cache, and re-runs the project linter before returning success.
- **MCP Resources:** `adr://<project>/list`, `adr://<project>/<id>`, `adr://<project>/graph`, `adr://<project>/template`.
- **MCP Prompts:** `draft-adr`, `supersede-adr`, `review-adr`.

## Consequences

### Positive

- Agents can author valid, linked, lint-clean ADRs without hand-calculating IDs or forgetting reverse `superseded_by` updates.
- Atomic staging with rollback eliminates half-applied supersession states on disk.
- Restricting `--http` to `127.0.0.1` and offering `--read-only` provides strong defense-in-depth by default.

### Negative

- Implementing atomic multi-file rollback and full MCP Resources/Prompts increases initial surface area compared to a minimal tools-only server.
- Loopback-only HTTP prevents hosting `adrust-mcp` directly as a remote network service without an explicit reverse proxy or future ADR superseding this restriction.
