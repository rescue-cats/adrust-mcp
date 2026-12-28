---
id: ADR-0003
title: Relationship Graph and Supersession Lifecycle
status: accepted
date: "2026-12-25"
updated: "2026-12-28"
summary: Model typed frontmatter + inline Markdown links in petgraph with planned-vs-active supersession symmetry, cycle checks, deterministic --fix, and JSON/Mermaid/DOT export.
applies_to:
  - crates/adrust-core/src/graph.rs
  - crates/adrust-core/src/linter.rs
  - crates/adrust-core/src/fixer.rs
checks:
  - id: petgraph-engine
    kind: require_pattern
    pattern: "petgraph"
    paths:
      - crates/adrust-core/src/graph.rs
    message: "Relationship graph must be backed by petgraph (ADR-0003)"
deciders:
  - adrust-mcp maintainers
tags:
  - graph
  - supersession
  - linter
  - petgraph
depends_on:
  - ADR-0002
relates_to:
  - ADR-0002
  - ADR-0004
  - ADR-0005
  - ADR-0006
---

# Relationship Graph and Supersession Lifecycle

## Context and Problem Statement

Teams frequently lose track of which architectural decisions are still active, which ones have been superseded, and what downstream ADRs depend on a decision being replaced. Recording supersession in only one file causes drift, while enforcing immediate supersession on still-proposed ADRs breaks when a proposal is rejected. We need a well-defined graph model, link extraction strategy, supersession state machine, and deterministic auto-fixer.

## Considered Options

- **Typed frontmatter links + inline Markdown link extraction, planned supersession while `proposed`, strict bidirectional supersession on `accepted`, and `petgraph` analysis with JSON/Mermaid/DOT export**
- Frontmatter-only links with immediate supersession flip regardless of status
- Unidirectional `supersedes` only with dynamically derived `superseded_by` (never stored in files)
- Disallowing cross-project references entirely

## Decision Outcome

Chosen option: **Typed frontmatter links (`supersedes`, `superseded_by`, `relates_to`, `depends_on`) plus inline Markdown link extraction, backed by a `petgraph` relationship engine, planned-vs-active supersession semantics, and deterministic `--fix` support.**

### Link Extraction and Cross-Project Syntax

- **Frontmatter Edges:** Extracted from `supersedes`, `superseded_by`, `relates_to`, and `depends_on` as defined in [ADR-0002](0002-strict-adr-frontmatter-and-madr-format.md). Self-references and duplicate entries are blocking errors.
- **Inline Markdown Links:** Explicit Markdown links pointing to ADR files or IDs (e.g., `[ADR-0002](0002-strict-adr-frontmatter-and-madr-format.md)`) are extracted as validated `links_to` edges (blocking error if the target does not exist). Bare `ADR-XXXX` mentions outside fenced code blocks are indexed as non-blocking soft `mentions` edges.
- **Cross-Project Links:** Explicit `project:ADR-0001` references are permitted. When `project` is registered in user config ([ADR-0004](0004-project-scoping-sqlite-cache-and-hybrid-search.md)), the target ADR's existence is validated read-only (blocking error if missing); if `project` is unregistered, a warning is emitted. Authoring tools never silently mutate files in another project.

### Planned vs. Active Supersession Invariants

- **While `proposed`:** An ADR `A` may list `supersedes: [B]` as a planned supersession while `B` remains `accepted` without listing `A` in `superseded_by`.
- **When `accepted` (or later `superseded`/`deprecated`):** If `A` lists `supersedes: [B]`, then `B` **must** exist, **must** have `status: superseded`, and **must** list `A` in `superseded_by` (blocking error otherwise).
- **Reverse invariant:** Any ADR `B` with `status: superseded` **must** have a non-empty `superseded_by` list, and every listed `A` **must** exist and include `B` in `supersedes`.
- **If `rejected`:** `A` does not trigger supersession on `B`; `B` remains untouched.
- **Cycle detection:** Cycles in `supersedes` or `depends_on` are blocking errors. One-sided `relates_to` links emit a non-blocking warning.

### Graph Queries, Exports, and Auto-Fix

- **Queries:** Direct and transitive `supersedes` / `superseded_by` lineage, current active successor resolution (following chains `A -> B -> C` to the active leaf), reverse impact analysis (`depends_on` and `relates_to` dependents), and cycle/orphan detection.
- **Exports:** Structured **JSON**, **Mermaid** (`flowchart`), and **Graphviz DOT** via CLI and MCP ([ADR-0005](0005-mcp-server-surface-and-atomic-authoring.md)).
- **Deterministic Auto-Fix (`lint --fix`):** Safely repairs missing `superseded_by` / `status: superseded` back-links for accepted supersessions, normalizes YAML frontmatter key order, and deduplicates relation arrays.

## Consequences

### Positive

- Both human readers and static file viewers immediately see bidirectional supersession links inside each Markdown file without needing a query tool.
- Planned supersession prevents premature status flips when proposals are still under review or later rejected.
- Full-graph validation powers reliable task-completion blocking in agent hooks ([ADR-0006](0006-agent-hooks-and-unified-setup.md)).

### Negative

- Bidirectional metadata requires keeping two files in sync, which is mitigated by atomic authoring tools ([ADR-0005](0005-mcp-server-surface-and-atomic-authoring.md)) and `lint --fix`.
- Cross-project validation depends on whether the referenced project is registered locally.
