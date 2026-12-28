---
id: ADR-0011
title: Declarative Architectural Fitness Checks and Hard CI Verification Gate
status: accepted
date: "2026-12-28"
summary: Add strict YAML `checks` (forbid_pattern, require_pattern, forbid_files, require_files), dead applies_to detection, `adrust-mcp verify` CI gate, `verify_adrs` MCP tool, and opt-in `verify_on_stop` hook enforcement.
applies_to:
  - crates/adrust-core/src/verify.rs
  - crates/adrust-core/src/model.rs
  - crates/adrust-core/src/linter.rs
  - crates/adrust-mcp/src/cli/mod.rs
  - crates/adrust-mcp/src/mcp/mod.rs
  - crates/adrust-mcp/src/hooks/mod.rs
checks:
  - id: no-shell-command-in-verify
    kind: forbid_pattern
    pattern: "std::process::Command"
    paths:
      - crates/adrust-core/src/verify.rs
    message: "Verification engine must remain purely declarative with zero arbitrary shell execution (ADR-0011)"
    allow_inline_ignore: false
  - id: linear-time-regex-engine
    kind: require_pattern
    pattern: "RegexBuilder"
    paths:
      - crates/adrust-core/src/verify.rs
    message: "Pattern fitness checks must compile through linear-time regex::RegexBuilder (ADR-0011)"
deciders:
  - adrust-mcp maintainers
tags:
  - anti-drift
  - fitness-checks
  - ci-gate
  - hooks
  - mcp
depends_on:
  - ADR-0002
  - ADR-0006
  - ADR-0007
  - ADR-0009
  - ADR-0010
relates_to:
  - ADR-0002
  - ADR-0006
  - ADR-0007
  - ADR-0009
  - ADR-0010
---

# Declarative Architectural Fitness Checks and Hard CI Verification Gate

## Context and Problem Statement

Proactive `SessionStart` briefs, JIT `PreToolUse` reminders, and advisory `check --diff` surfacing ([ADR-0010](0010-anti-drift-hooks-path-scoping-and-diff-checks.md)) keep active architectural decisions visible during coding, but they do not provide a hard, deterministic CI gate that catches either (a) concrete invariant violations in code or configuration, or (b) stale `applies_to` globs that silently stop matching any files after a refactor. Simultaneously, executing arbitrary shell commands from ADR files would introduce security risks and break fast offline hook guarantees ([ADR-0006](0006-agent-hooks-and-unified-setup.md)). We need a safe, purely declarative fitness-check schema, a hard CI verification subcommand, and opt-in agent hook enforcement.

## Considered Options

- **Add strict YAML frontmatter `checks:` (`forbid_pattern`, `require_pattern`, `forbid_files`, `require_files`), dead `applies_to` glob checks, dedicated `adrust-mcp verify` CLI gate (`--diff`, `--format human|json|sarif`), `verify_adrs` MCP tool, and opt-in `verify_on_stop` hook enforcement**
- Extend `adrust-mcp check` in place to exit non-zero on violations (breaking its advisory discovery contract)
- Allow arbitrary shell commands inside ADR frontmatter to run external scripts
- Rely on LLM-based semantic diff evaluation in CI and agent hooks

## Decision Outcome

Chosen option: **Introduce a strictly typed, zero-shell-execution `checks:` frontmatter catalog evaluated by a dedicated `adrust-mcp verify` CI gate, backed by `.gitignore`-aware workspace walking (`ignore`) and linear-time regexes (`regex`), paired with a token-bounded `verify_adrs` MCP tool and opt-in `verify_on_stop` hook gating.**

### Declarative Frontmatter Schema ([ADR-0002](0002-strict-adr-frontmatter-and-madr-format.md))

Each ADR may declare an optional `checks:` array of tagged rules (`#[serde(tag = "kind", deny_unknown_fields)]`):

- **`forbid_pattern`:** Linear-time multiline regex (`RegexBuilder::multi_line(true)`) forbidden across `paths` (defaulting to the ADR's `applies_to`) minus `exclude`. Supports optional kebab-case `id`, `message`, `severity` (`error` default | `warning`), `allow_empty` (default `false` — matching 0 files emits a warning to catch path typos), and `allow_inline_ignore` (default `true` — permits `adrust-allow: ADR-XXXX` or `adrust-allow: ADR-XXXX/<check-id>` on the matching or preceding line; set `false` to forbid inline suppression).
- **`require_pattern`:** Linear-time multiline regex required across `paths` (defaulting to `applies_to`), with `scope: any_file | all_files` (default `any_file`). Matching 0 files is always an error.
- **`forbid_files` / `require_files`:** Repo-relative file presence/absence invariants over explicit `paths` minus `exclude`. For `require_files`, every glob in `paths` must match at least one non-ignored file.

### Static Linting vs. Workspace Verification

- **`adrust-mcp lint`** remains strictly about ADR files and graph integrity, statically validating `checks:` syntax (valid regex, valid globs, unique kebab-case `id`, non-empty effective `paths`) on **all** ADRs including `proposed`.
- **`adrust-mcp verify`** scans the workspace respecting `.gitignore` (always skipping `.git/`, plus `[verify].exclude` in `adrust.toml`) and enforces checks on `accepted` ADRs (opt-in `--include-proposed`). It also checks that every `applies_to` glob on an `accepted` ADR matches at least one workspace file (`[verify].dead_applies_to = "error" | "warning" | "off"`, default `"error"`).
- **`verify --diff` / `--base <REF>`** performs **ADR-scoped full evaluation**: any `accepted` ADR whose own file, `applies_to` globs, or check `paths` intersect the git diff has all of its checks evaluated across its full `paths`.

### MCP Tool and Agent Hook Integration ([ADR-0006](0006-agent-hooks-and-unified-setup.md), [ADR-0009](0009-mcp-token-economy-and-progressive-disclosure.md))

- **`verify_adrs` (MCP):** Read-only tool supporting `diff_only`, `base_ref`, `ids`, `include_proposed`, `format`, and `max_matches_per_check` (default `10`, reporting `total_matches`) to bound token usage.
- **Hooks:** `PreToolUse` reminders include concise summaries of declarative `checks:` attached to matched ADRs. Setting `[hooks].verify_on_stop = true` in `adrust.toml` runs `verify --diff` on `Stop` / `AfterAgent` (blocking fail-closed on errors).

## Consequences

### Positive

- Provides a fast, deterministic, zero-LLM CI gate (`adrust-mcp verify --format sarif|json|human`) that catches concrete architectural violations and orphaned `applies_to` globs immediately.
- Zero arbitrary shell execution keeps ADR parsing and verification safe on untrusted repositories and fast enough for local agent hooks.
- Preserves clean separation between advisory discovery (`check --diff`), ADR file/graph validation (`lint`), and codebase fitness enforcement (`verify`).

### Negative

- Only invariants expressible via file presence and linear-time regexes are enforceable in v1; deeper AST or runtime invariants still belong in language-specific test suites.
- Adding `regex` and `ignore` slightly increases the compiled binary size while remaining 100% pure Rust and statically linkable.
