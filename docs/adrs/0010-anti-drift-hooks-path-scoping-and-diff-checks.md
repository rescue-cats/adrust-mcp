---
id: ADR-0010
title: Anti-Drift Path Scoping, SessionStart Briefs, JIT PreToolUse Hooks, and Diff Checks
status: accepted
date: "2026-12-25"
updated: "2026-12-28"
summary: Add summary and applies_to globs to frontmatter, token-capped SessionStart briefs, debounced JIT PreToolUse reminders (re-reminding every 15 calls), diff-aware ADR matching, and SQLite/path hardening.
applies_to:
  - crates/adrust-core/src/constraints.rs
  - crates/adrust-core/src/store.rs
  - crates/adrust-core/src/author.rs
  - crates/adrust-mcp/src/hooks/**
  - crates/adrust-mcp/src/mcp/**
checks:
  - id: path-containment-check
    kind: require_pattern
    pattern: "ensure_within_adr_dir"
    paths:
      - crates/adrust-core/src/author.rs
    message: "ADR authoring must enforce strict path/symlink containment via ensure_within_adr_dir (ADR-0010)"
deciders:
  - adrust-mcp maintainers
tags:
  - anti-drift
  - hooks
  - token-economy
  - security
depends_on:
  - ADR-0002
  - ADR-0006
  - ADR-0008
  - ADR-0009
relates_to:
  - ADR-0002
  - ADR-0006
  - ADR-0008
  - ADR-0009
  - ADR-0011
---

# Anti-Drift Path Scoping, SessionStart Briefs, JIT PreToolUse Hooks, and Diff Checks

## Context and Problem Statement

Enforcing ADR syntax and supersession symmetry prevents broken ADR files, but coding agents can still drift away from accepted architectural decisions when editing application code—especially in long sessions where turn-0 `AGENTS.md` or `CLAUDE.md` rules suffer from context rot. Simultaneously, injecting full ADRs on every edit would waste tokens. We need lightweight, deterministic anti-drift mechanisms grounded in code paths and git diffs alongside v1.0 GA concurrency and path-containment hardening.

## Considered Options

- **Add `summary` + `applies_to` globs in frontmatter, token-capped `SessionStart` hook + debounced JIT `PreToolUse` reminders (re-reminding every 15 calls), two lean MCP tools (`get_active_constraints`, `get_relevant_adrs_for_diff`), CLI `check --diff`, and SQLite/path hardening**
- Rely strictly on static `AGENTS.md` / `CLAUDE.md` rules telling agents to query `adrust-mcp`
- Block every code edit touching a governed path with an interactive `PreToolUse` approval gate
- Inject all accepted ADRs verbatim into every `SessionStart` event without a character budget

## Decision Outcome

Chosen option: **Combine optional `summary` + `applies_to` frontmatter fields with a token-capped `SessionStart` hook, debounced Just-in-Time `PreToolUse` advisory reminders, deterministic diff-aware MCP/CLI queries, and SQLite/path-containment hardening.**

### Frontmatter Extensions ([ADR-0002](0002-strict-adr-frontmatter-and-madr-format.md))

- **`summary` (optional string):** Concise 1–2 sentence TL;DR (error if present and empty, warning if $>240$ chars or missing on `accepted` ADRs). Falls back to the first paragraph of `## Decision Outcome` when omitted.
- **`applies_to` (optional string array):** Repo-relative path globs (`*`, `**`, `?`, `[abc]`, `{a,b}`) declaring code paths governed by an ADR. Invalid glob syntax, leading `/`, or `..` traversal are blocking lint errors.

### Proactive & Just-in-Time Anti-Drift Hooks ([ADR-0006](0006-agent-hooks-and-unified-setup.md), [ADR-0008](0008-antigravity-cli-hooks-and-mcp-integration.md))

- **`SessionStart` (`--event session-start`):** Injects a strictly bounded brief (default `session_start_max_chars = 1500`) listing accepted ADRs (`ID: summary [applies_to]`) for planning-time awareness before the first edit.
- **JIT `PreToolUse` / `BeforeTool` (`--event pre-tool`):** When editing code outside `adr_dir` whose path matches an accepted ADR's `applies_to` glob, emits a non-blocking advisory reminder (`decision: "allow"`) right at the bottom of the context window. Debounced per `(session, ADR ID)` in `~/.cache/adrust/hook-state-<hash>.json`, re-reminding every `reminder_interval_calls = 15` tool calls to defeat long-session context rot.

### Lean Anti-Drift MCP Tools and Hardening ([ADR-0009](0009-mcp-token-economy-and-progressive-disclosure.md))

- **`get_active_constraints` (MCP):** Compact list of accepted ADR summaries optionally filtered by `paths` or `tags` with pagination.
- **`get_relevant_adrs_for_diff` (MCP) & `adrust-mcp check --diff` (CLI):** Deterministic offline check combining `applies_to` glob matching and FTS5 lookup across changed git paths.
- **Reliability Hardening:** Set `PRAGMA busy_timeout = 5000` in SQLite for concurrent `serve` + `hook` access, and enforce strict path/symlink containment on `adr_dir`, authoring writes, and ADR ID lookups.

## Consequences

### Positive

- Delivers governing architectural constraints at peak recency attention right before code edits without blocking normal development flow.
- Keeps token overhead bounded via 1–2 sentence summaries, a strict `SessionStart` character cap, and per-ADR debouncing.
- Eliminates SQLite lock contention across concurrent `serve` and `hook` containers and hardens file operations against path traversal.

### Negative

- Maintaining accurate `applies_to` globs requires occasional updates when large directories are renamed.
- Periodic re-reminding adds a small (~50–100 token) advisory message every 15 edits in very long sessions touching governed files.
