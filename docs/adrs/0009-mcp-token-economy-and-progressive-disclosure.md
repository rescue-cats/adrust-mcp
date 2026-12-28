---
id: ADR-0009
title: MCP Token Economy and Progressive Disclosure
status: accepted
date: "2026-12-25"
updated: "2026-12-28"
summary: Use progressive disclosure on get_adr (frontmatter + Decision Outcome default, batch ids<=20, full_text=true single body), paginated lists, subgraph filters, and minified MCP JSON.
applies_to:
  - crates/adrust-core/src/graph.rs
  - crates/adrust-mcp/src/mcp/**
checks:
  - id: no-pretty-json-in-mcp
    kind: forbid_pattern
    pattern: "serde_json::to_string_pretty"
    paths:
      - crates/adrust-mcp/src/mcp/**
    message: "MCP responses must emit compact minified JSON rather than pretty-printed JSON (ADR-0009)"
deciders:
  - adrust-mcp maintainers
tags:
  - mcp
  - token-economy
  - performance
  - search
depends_on:
  - ADR-0005
relates_to:
  - ADR-0004
  - ADR-0005
  - ADR-0010
  - ADR-0011
---

# MCP Token Economy and Progressive Disclosure

## Context and Problem Statement

Early MCP tool implementations returned both parsed `sections` and verbatim `raw_content` on `get_adr` (roughly doubling body token volume), pretty-printed all JSON payloads with whitespace indentation, emitted `null` and empty fields, repeated full absolute host paths, left `list_adrs` and `get_adr_graph` unbounded as repositories grow, and used verbose tool descriptions injected into the system prompt on every turn. Because coding agents frequently need only an ADR's decision outcome, metadata, or a local neighborhood of the relationship graph, we need a principled progressive-disclosure and wire-compactness architecture for MCP responses ([ADR-0005](0005-mcp-server-surface-and-atomic-authoring.md)).

## Considered Options

- **Progressive disclosure on `get_adr` (frontmatter + `Decision Outcome` + `available_sections` by default, targeted `sections` filter, `full_text: true` without duplication, batch `ids` up to 20), bounded pagination & subgraph filtering, opt-in `search_adrs` `include_sections`, and minified MCP-only JSON**
- Return metadata-only on `get_adr` by default (forcing a second round-trip for every decision lookup)
- Keep pretty-printed full-body JSON across all tools and rely on agent truncation
- Switch MCP tool responses to custom non-JSON tabular text formats

## Decision Outcome

Chosen option: **Adopt progressive disclosure and minified compact JSON across all MCP tool responses while preserving pretty-printed human output on CLI commands.**

### `get_adr` Progressive & Batch Contract

- Accepts either single `id` or batch `ids` (capped at 20 IDs per call to avoid adding a separate batch tool to `tools/list` while preventing context flooding).
- **Default response:** Returns `frontmatter`, repo-relative `path`, `decision_outcome` (when a `## Decision Outcome` section exists), `available_sections` (list of `##` headings), and non-empty `inline_links`. Omits `raw_content`, `body`, and `soft_mentions`.
- **Targeted sections (`sections: [...]`):** Returns `frontmatter`, repo-relative `path`, `available_sections`, and only the requested `##` sections (case-insensitive match).
- **Full content (`full_text: true`):** Returns `frontmatter` plus the single Markdown `body` (no duplicated YAML block and no duplicated `sections` array), plus non-empty `inline_links` and `soft_mentions`, without mid-sentence truncation.

### Bounded Collections, Subgraphs, and Search Expansion

- **`list_adrs`:** Adds `limit` (default `20`) and `offset` (default `0`), returning `total_count`, `has_more`, and compact rows omitting `null`/empty fields.
- **`search_adrs`:** Defaults to snippet-only results (`limit: 10`) with `offset` pagination ([ADR-0004](0004-project-scoping-sqlite-cache-and-hybrid-search.md)); supports opt-in `include_sections: [...]` (default `limit: 5`, hard cap `10`) for one-turn search-and-read workflows.
- **`get_adr_graph`:** Supports optional `root_id`, `depth`, `edge_kinds`, and `include_mentions` (default `false`); compact JSON omits repeated `project` and `path` fields on nodes and empty cycle/orphan arrays.

### Wire Format and Compact Write/Lint Payloads

- **MCP-Only Minified JSON:** All MCP tool JSON responses use minified JSON (`serde_json::to_string`), omit `null` and empty fields, and use repo-relative paths (`docs/adrs/0001-...md`). CLI `--json` subcommands remain pretty-printed for terminal readability.
- **Compact Write & Lint Payloads:** Clean authoring calls return `lint_ok: true` instead of an empty `LintReport`; clean `lint_adrs` JSON omits empty `diagnostics` and uses repo-relative paths.
- **Tight Tool Schemas:** Keep `tools/list` descriptions concise to minimize fixed per-turn system prompt overhead.

## Consequences

### Positive

- Eliminates the ~2x body duplication in `get_adr` and reduces default ADR inspection payloads by returning only frontmatter and `Decision Outcome`.
- Prevents $O(N)$ context blow-up in large ADR repositories via pagination, batch caps, and depth-bounded subgraph queries.
- Saves ~15–30% tokens across every MCP call via minified JSON, null/empty omission, repo-relative paths, and concise tool schemas without sacrificing deterministic structure.

### Negative

- Agents that need `Considered Options` or `Consequences` must pass `sections` or `full_text: true`, adding one parameter or follow-up call when inspecting full rationale.
- Minified MCP JSON is slightly harder for humans to inspect in raw protocol logs compared to pretty-printed JSON.
