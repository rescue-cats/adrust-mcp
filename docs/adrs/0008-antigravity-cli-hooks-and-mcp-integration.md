---
id: ADR-0008
title: Antigravity CLI Native Hooks and MCP Integration
status: accepted
date: "2026-12-25"
updated: "2026-12-28"
summary: Support Antigravity CLI natively via .agents/plugins/adrust-mcp/ workspace plugins (plugin.json + mcp_config.json + hooks.json) and exit-0 decision=continue Stop protojson.
applies_to:
  - crates/adrust-mcp/src/hooks/**
checks:
  - id: antigravity-continue-contract
    kind: require_pattern
    pattern: "\"continue\""
    paths:
      - crates/adrust-mcp/src/hooks/mod.rs
    message: "Antigravity Stop hook must emit exit-0 decision=\"continue\" protojson to block reliably (ADR-0008)"
deciders:
  - adrust-mcp maintainers
tags:
  - hooks
  - mcp
  - antigravity
  - enforcement
depends_on:
  - ADR-0006
relates_to:
  - ADR-0006
  - ADR-0010
---

# Antigravity CLI Native Hooks and MCP Integration

## Context and Problem Statement

While standalone Gemini CLI reads `.gemini/settings.json` with exit-code-2 blocking (`AfterAgent` / `AfterTool`), Antigravity CLI (`agy`) uses its own customization system: project hooks live in `.agents/hooks.json` (global in `~/.gemini/config/hooks.json`), MCP servers live in workspace plugins (`.agents/plugins/<name>/mcp_config.json` + `plugin.json`) or `~/.gemini/config/mcp_config.json`, and hook stdout is parsed with strict protojson where non-zero exit codes fail open rather than blocking. Extending [ADR-0006](0006-agent-hooks-and-unified-setup.md) with a dedicated `antigravity` agent adapter ensures first-class enforcement and MCP discovery inside Antigravity CLI.

## Considered Options

- **Add first-class `AgentKind::Antigravity` (`--agent antigravity` / `agy`) supporting `.agents/hooks.json`, workspace plugin `.agents/plugins/adrust-mcp/`, `~/.gemini/config/` global configs, and Antigravity's exit-0 `{"decision": "continue"}` protojson contract**
- Reuse the standalone Gemini CLI `.gemini/settings.json` adapter and ask Antigravity users to configure `hooks.json` and `mcp_config.json` manually
- Overwrite `.gemini/settings.json` and `~/.gemini/config/mcp_config.json` unconditionally under `--agent gemini`

## Decision Outcome

Chosen option: **Add a first-class `antigravity` (alias `agy`) agent adapter to `adrust-mcp setup`, `hooks`, `mcp`, and `hook`.**

### Configuration Layout

- **Project-level (default — unified workspace plugin):**
  - Manifest: `.agents/plugins/adrust-mcp/plugin.json`.
  - Hooks: `.agents/plugins/adrust-mcp/hooks.json` under top-level named hook `"adrust-mcp"` with a flat `Stop` handler array and grouped `PostToolUse` matcher (`write_file|edit_file`), riding the same plugin discovery and trust path as `mcp_config.json`.
  - MCP Server: `.agents/plugins/adrust-mcp/mcp_config.json`, running `adrust-mcp serve` directly in native/`--bin` modes (relying on upward project-root discovery from `.agents/plugins/adrust-mcp/`) and using `cd ../../.. && pwd` only in `--docker` mode to compute the host bind-mount path, keeping the configuration portable and VCS-safe.
- **Global (`--global`):**
  - Hooks: `~/.gemini/config/hooks.json` (non-destructively merged under `"adrust-mcp"`).
  - MCP Server: `~/.gemini/config/mcp_config.json` (non-destructively merged under `mcpServers["adrust-mcp"]`).

### Antigravity Hook Protocol Compliance

- **Working Directory Resolution:** Because Antigravity executes hook commands with `cwd` set to the directory containing `hooks.json` (`.agents/plugins/adrust-mcp/` or `~/.gemini/config/`), `adrust-mcp hook --agent antigravity` extracts the workspace `cwd` from the stdin JSON payload (and Docker commands buffer stdin to mount that workspace directory into `/workspace`, falling back to `cd ../../.. && pwd`).
- **`Stop` Event:** When blocking ADR lint errors exist, exits with code **`0`** and outputs strict protojson `{"decision": "continue", "reason": "..."}` so Antigravity re-enters the agent loop rather than failing open. When clean, clears the session-touched marker and outputs `{}`.
- **`PostToolUse` Event:** Extracts edited paths from `toolCall.args.Path` (or `path` / `file_path`), records the session-touched marker when inside `adr_dir`, and emits `{}` so tool output is never overwritten.

## Consequences

### Positive

- Antigravity CLI users get zero-config MCP discovery and reliable fail-closed ADR Stop enforcement via `adrust-mcp setup --agent antigravity`.
- Project-level `.agents/` plugin and hook configs contain no hardcoded host paths and can be shared via version control.
- Keeps standalone Gemini CLI (`.gemini/settings.json`) and Antigravity CLI (`.agents/` + `~/.gemini/config/`) cleanly separated without protocol collisions.

### Negative

- Adds a fourth agent schema to maintain and test in `adrust-mcp`'s hook contract suite.
