---
id: ADR-0002
title: Strict ADR Frontmatter Schema and MADR Format
status: accepted
date: "2026-12-25"
updated: "2026-12-28"
summary: Enforce strict YAML frontmatter (deny_unknown_fields), YYYY-MM-DD dates, filename/ID alignment, and complete MADR core sections on accepted/superseded ADRs.
applies_to:
  - crates/adrust-core/src/model.rs
  - crates/adrust-core/src/parser.rs
  - crates/adrust-core/src/linter.rs
checks:
  - id: strict-frontmatter-serde
    kind: require_pattern
    pattern: "deny_unknown_fields"
    paths:
      - crates/adrust-core/src/model.rs
    message: "Frontmatter schema must enforce serde deny_unknown_fields (ADR-0002)"
deciders:
  - adrust-mcp maintainers
tags:
  - adr-format
  - frontmatter
  - linter
  - madr
relates_to:
  - ADR-0003
  - ADR-0010
  - ADR-0011
---

# Strict ADR Frontmatter Schema and MADR Format

## Context and Problem Statement

Unstructured or inconsistently formatted ADRs quickly drift in frontmatter keys, status labels, dates, and missing rationale sections, making automated indexing, graphing, and agent validation unreliable. `adrust-mcp` needs a strict, unambiguous ADR format that is ergonomic for both humans and coding agents to author while rejecting schema drift deterministically.

## Considered Options

- **Markdown with strict YAML frontmatter (`---`, `deny_unknown_fields`) and MADR-inspired body sections**
- Markdown with YAML frontmatter and minimal Nygard-style sections
- Markdown with TOML frontmatter (`+++`)
- Loose frontmatter validation (warn-only on unknown keys) with optional body structure

## Decision Outcome

Chosen option: **Markdown with strict YAML frontmatter (`---`) rejecting unknown keys, paired with MADR-inspired Markdown body validation.**

### Strict Frontmatter Schema

Frontmatter is delimited by `---` and deserialized with `#[serde(deny_unknown_fields)]`:

- **Required fields:**
  - `id`: String matching the configured prefix/padding pattern (default `^ADR-\d{4,}$`, e.g., `ADR-0001`).
  - `title`: Non-empty string.
  - `status`: Strict enum: `proposed | accepted | rejected | deprecated | superseded`.
  - `date`: Strict ISO-8601 date (`YYYY-MM-DD`).
- **Optional fields:**
  - `updated`: Strict ISO-8601 date (`YYYY-MM-DD`), must satisfy `updated >= date`.
  - `deciders`: Array of non-empty strings.
  - `tags`: Array of lowercase kebab-case strings.
  - `supersedes`, `superseded_by`, `relates_to`, `depends_on`: Arrays of ADR identifiers (validated per [ADR-0003](0003-relationship-graph-and-supersession-lifecycle.md)).
  - `custom`: Optional key-value map for explicitly namespaced project-specific extensions.
- **Unknown top-level keys:** Always rejected as a blocking lint error.

### Filename and Body Validation Rules

- **Filenames:** Default `0001-kebab-slug.md` (optionally `ADR-0001-kebab-slug.md` via `adrust.toml`). The numeric portion of the filename must match the numeric portion of frontmatter `id` (blocking error on mismatch).
- **H1 Title Check:** A missing `# <title>` heading or mismatch with frontmatter `title` emits a non-blocking warning.
- **MADR Core Sections:** ADRs in `accepted` or `superseded` status must contain non-empty `## Context and Problem Statement`, `## Decision Outcome`, and `## Consequences` sections with no unresolved `TODO`/`TBD` placeholders. ADRs in `proposed` status are permitted to contain incomplete sections or `TODO` markers while being drafted.

## Consequences

### Positive

- Eliminates typo-driven silent metadata loss (e.g., `supercedes` instead of `supersedes`) via `deny_unknown_fields`.
- Preserves controlled extensibility through the explicit `custom` map without compromising top-level strictness.
- Allows iterative drafting in `proposed` status while enforcing full decision rigor once an ADR is `accepted`.

### Negative

- Existing repositories migrating to `adrust-mcp` must normalize non-standard frontmatter keys or move custom metadata under `custom:`.
- Strict section heading checks require consistent MADR heading names on accepted ADRs.
