---
id: ADR-0006
title: Agent Hooks and Unified Setup for Claude Code, Gemini CLI, and Codex
status: accepted
date: "2026-12-25"
updated: "2026-12-28"
summary: Provide unified non-destructive setup and offline hooks (blocking Stop exit 2 + optional PostToolUse) across Claude Code, Gemini CLI, and Codex with zero loop bypass.
applies_to:
  - crates/adrust-mcp/src/hooks/**
  - crates/adrust-mcp/src/cli/**
deciders:
  - adrust-mcp maintainers
tags:
  - hooks
  - claude-code
  - gemini-cli
  - codex
  - enforcement
depends_on:
  - ADR-0001
  - ADR-0003
  - ADR-0004
relates_to:
  - ADR-0001
  - ADR-0003
  - ADR-0004
  - ADR-0005
  - ADR-0008
  - ADR-0010
  - ADR-0011
---

# Agent Hooks and Unified Setup for Claude Code, Gemini CLI, and Codex

## Context and Problem Statement

Even when an MCP server provides authoring and validation tools, coding agents frequently edit Markdown files directly and may finish a task leaving behind invalid YAML frontmatter, broken supersession links, or incomplete accepted ADRs. Furthermore, an agent could inadvertently bypass a naive working-tree Stop hook by committing a broken ADR before ending its turn. We need deterministic, cross-agent hook enforcement and frictionless setup across Claude Code, Gemini CLI, and Codex.

## Considered Options

- **Unified `setup` (plus granular `hooks`/`mcp` subcommands), blocking `Stop`/`AfterAgent` hook (working tree + unpushed commits + session-touched tracking, full-graph lint, exit `2`, strict no-loop-bypass), and optional non-blocking `PostToolUse`/`AfterTool` feedback**
- Blocking `Stop` hook checking git working tree only, with automatic loop-breaker after N retries
- Manual hook configuration snippets printed to stdout without managing agent config files
- Always blocking on every turn in every repository regardless of whether ADRs were touched

## Decision Outcome

Chosen option: **Provide unified `adrust-mcp setup` (and granular `hooks` / `mcp` install, uninstall, and status subcommands) configuring both blocking `Stop`/`AfterAgent` hooks and optional non-blocking `PostToolUse`/`AfterTool` feedback for Claude Code, Gemini CLI, and Codex.**

### Configuration Management

- **Target Files (project-level default, `--global` optional):**
  - **Claude Code:** `.claude/settings.json` (hooks) and `.mcp.json` (MCP server).
  - **Gemini CLI:** `.gemini/settings.json` (hooks and MCP server).
  - **Codex:** `.codex/hooks.json` (hooks) and `.codex/config.toml` (MCP server).
- **Non-Destructive Merging:** Setup parses existing JSON/TOML configs, merges only `adrust-mcp`-owned entries idempotently, and cleanly removes only owned entries on `uninstall`.
- **Executable Resolution:** Registers `adrust-mcp` from `PATH` by default ([ADR-0001](0001-workspace-packaging-and-rust-toolchain.md)), supporting explicit `--bin <path>` and `--docker <image>` overrides.

### Hook Execution Contract (`adrust-mcp hook --agent <claude|gemini|codex> --event <stop|post-tool>`)

- **Trigger Coverage on `Stop` / `AfterAgent` (Blocking):**
  - Runs a **full-project graph lint** ([ADR-0003](0003-relationship-graph-and-supersession-lifecycle.md)) whenever any ADR file under `adr_dir` is:
    1. Modified, staged, or untracked in the git working tree (`git status --porcelain`), **or**
    2. Touched in unpushed commits (`git diff @{u}..HEAD` when an upstream branch is configured), **or**
    3. Recorded in the session-touched marker updated by `PostToolUse` hooks or MCP write tools ([ADR-0005](0005-mcp-server-surface-and-atomic-authoring.md)).
  - Outside a git repository—or when `always_lint_all = true` in `adrust.toml` / `--all` is passed—it always lints all ADRs in the project.
- **Strict Enforcement & Protocol Compliance:**
  - Strictly blocks task completion on any blocking lint error (exit code `2`, plus agent-specific valid JSON decision on `stdout` with human-readable diagnostics on `stderr`/reason).
  - **Never auto-allows on retry loops:** Every failing stop attempt continues to block until all blocking ADR lint errors are resolved.
  - Respects Gemini CLI's strict stdout-JSON-only rule across all agents.
- **Instant Feedback on `PostToolUse` / `AfterTool` (Optional, Non-Blocking):**
  - Inspects the hook stdin JSON payload; when the edited path falls under `adr_dir`, records the session-touched marker and returns structured lint diagnostics immediately so the agent can self-correct before reaching `Stop`.
- **Performance Guarantee:** Hook execution is strictly offline and never invokes embedding APIs ([ADR-0004](0004-project-scoping-sqlite-cache-and-hybrid-search.md)).

## Consequences

### Positive

- Closes the commit-before-stop loophole while avoiding false blocks on unrelated non-ADR coding tasks in repositories with pre-existing legacy ADRs.
- Gives agents immediate per-edit diagnostics via `PostToolUse`/`AfterTool` and a hard quality gate via `Stop`/`AfterAgent`.
- Single `adrust-mcp setup` command eliminates error-prone manual editing of three different agent config schemas.

### Negative

- Because the Stop hook never auto-allows on repeated failures, an agent encountering an unresolvable external issue requires user intervention (intentional fail-closed behavior).
- Agent hook schemas across Claude Code, Gemini CLI, and Codex evolve independently and require schema contract tests in CI.
