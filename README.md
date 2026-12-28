# `adrust-mcp`

An MCP server, strict ADR linter, relationship graph engine, hybrid search indexer, and proactive anti-drift hook runner for **Antigravity CLI**, **Claude Code**, **Gemini CLI**, and **Codex**, written in Rust 1.100+ (edition 2024).

Architecture decisions for this repository are dogfooded in [docs/adrs/](docs/adrs/) (`ADR-0001`–`ADR-0011`) and configured via [adrust.toml](adrust.toml).

## Core Goals & Capabilities

1. **Prevent Architectural Drift**
   - **Strict YAML Frontmatter & MADR Linter:** Enforces `id`, `title`, `status`, `date`, optional `summary` (TL;DR), `applies_to` (repo-relative path globs), and declarative `checks` rules, rejects unknown keys (`deny_unknown_fields`), validates `YYYY-MM-DD` dates (`updated >= date`), filename/ID alignment, planned-vs-active bidirectional supersession symmetry, cycles, and complete MADR sections on `accepted`/`superseded` ADRs.
   - **Declarative Architectural Fitness Checks & Hard CI Gate (`adrust-mcp verify` / MCP `verify_adrs`):** Enforces zero-shell-execution `forbid_pattern`, `require_pattern` (`any_file` | `all_files`), `forbid_files`, and `require_files` invariants declared in ADR frontmatter alongside dead `applies_to` glob detection (respecting `.gitignore`, supporting inline `adrust-allow: ADR-XXXX[/check-id]` suppressions, ADR-scoped `--diff`, and `human|json|sarif` CI output).
   - **Proactive Anti-Drift Hooks:**
     - `SessionStart`: injects a strictly token-capped brief (`session_start_max_chars = 1500`) of active accepted ADRs for planning-time awareness.
     - `PreToolUse` / `BeforeTool`: non-blocking Just-in-Time reminders (including active declarative check summaries) when editing code matching an accepted ADR's `applies_to` glob or any declarative check's `paths` (minus `exclude`), debounced per session with automatic re-reminder every 15 tool calls to defeat long-session context rot.
     - `PostToolUse` / `AfterTool` + blocking `Stop` / `AfterAgent`: fail-closed ADR validation catching uncommitted edits, unpushed commits, session-touched ADRs, and opt-in `verify_on_stop = true` fitness verification with zero loop auto-allow.
   - **Diff-Aware Discovery:** `adrust-mcp check --diff` and MCP `get_relevant_adrs_for_diff` deterministically match changed git paths against accepted ADRs via `applies_to` globs + SQLite FTS5.
2. **Token Economy Without Losing Quality**
   - **Progressive Disclosure (`get_adr`):** Defaults to frontmatter + `Decision Outcome` + `available_sections` (no duplicated body/YAML); supports targeted `sections: [...]`, `full_text: true` (single Markdown body), and batch `ids: [...]` (up to 20).
   - **Bounded Queries & Compact Wire Format:** Paginated `list_adrs`/`search_adrs` (opt-in `include_sections`), depth/root/edge-filtered `get_adr_graph`, and minified MCP JSON omitting `null`/empty fields with repo-relative paths.
   - **Per-Project SQLite FTS5 + Opt-In Hybrid RRF Embeddings:** Strictly isolated per project (`~/.cache/adrust/<hash>.db`) with `PRAGMA busy_timeout = 5000`, pure-Rust cosine similarity + RRF fusion, and graceful offline FTS5 fallback.

### Verified 60-ADR Scale Benchmark (240 KB Corpus)

| Metric | Baseline (file tools, no MCP) | With `adrust-mcp` | Improvement |
| :--- | ---: | ---: | :--- |
| **Wall-clock time** | 1m 40.7s | **30.1s** | **3.35x faster** (-70.1%) |
| **Input tokens** | 68,684 | **21,631** | **-68.5%** |
| **Output tokens** | 9,824 | **2,191** | **-77.7%** |
| **Thinking tokens** | 4,381 | **816** | **-81.4%** |
| **Cache read tokens** | 216,746 | **27,871** | **-87.1%** |
| **Total tokens** | **78,508** | **23,822** | **-69.7%** |

### Verified 60-ADR / 510-File Drift Verification Benchmark (3-Trial Medians)

Auditing 60 ADRs (254 KB; 48 `accepted`, 6 `superseded`, 6 `proposed`; 136 declarative checks) across 510 source files with 7 seeded ground-truth violations (`forbid_pattern`, `require_pattern`, `forbid_files`, `require_files`, outside-`applies_to` boundary leak, dead `applies_to` glob, `.gitignore`, and `allow_inline_ignore: true/false`). All 9 runs (`n = 3` per arm, `agy`, Gemini Neon Medium) achieved **7/7 recall and 100% precision**.

| Metric | Baseline (file/grep, no scripts) | Baseline (shell + Python, no MCP) | With `adrust-mcp` (`verify_adrs`) | vs file/grep | vs shell+Python |
| :--- | ---: | ---: | ---: | :--- | :--- |
| **Wall-clock time** | 74.8s | 71.9s | **24.9s** | **3.00x faster** (-66.6%) | **2.88x faster** (-65.3%) |
| **LLM round-trips** | 9 | 8 | **3** | **-66.7%** | **-62.5%** |
| **Input tokens** | 73,177 | 37,186 | **20,279** | **-72.3%** | **-45.5%** |
| **Output tokens** | 7,620 | 7,015 | **2,620** | **-65.6%** | **-62.7%** |
| **Thinking tokens** | 4,167 | 1,903 | **1,180** | **-71.7%** | **-38.0%** |
| **Cache read tokens** | 283,182 | 148,724 | **26,371** | **-90.7%** | **-82.3%** |
| **Total tokens (`in + out`)** | **80,797** | **44,201** | **23,016** | **-71.5%** | **-47.9%** |
| **Total context (`in + cache`)** | 359,394 | 185,910 | **46,638** | **-87.0%** | **-74.9%** |

---

## Declarative Architectural Fitness Checks (`checks:`)

Attach zero-shell-execution invariants directly to any ADR's YAML frontmatter (`forbid_pattern`, `require_pattern`, `forbid_files`, `require_files`). Each check defaults to the ADR's `applies_to` globs, or can enforce repo-wide boundaries via its own `paths` + `exclude`:

```yaml
---
id: ADR-0004
title: Isolate Database Access Behind Repository Layer
status: accepted
date: "2026-12-28"
summary: All SQL access must stay inside crates/db; other crates call repository traits.
applies_to:
  - crates/db/**
checks:
  - id: no-raw-sql-outside-db
    kind: forbid_pattern
    pattern: "sqlx::query|rusqlite::Connection"
    paths:
      - crates/**/*.rs
    exclude:
      - crates/db/**
    allow_inline_ignore: false
    message: Use repository traits instead of direct SQL outside crates/db.
---
```

Enable fail-closed agent enforcement in [adrust.toml](adrust.toml):

```toml
[hooks]
verify_on_stop = true

[verify]
dead_applies_to = "error"
```

---

## Containerized Build, Static Binary Export & Usage

All compilation and testing run inside Docker containers with BuildKit enabled (no host Rust toolchain required).

### 1. Run Clippy and the Full Test Suite

```bash
DOCKER_BUILDKIT=1 docker build --target test -t adrust-mcp:test .
```

### 2. Build & Install a Static Native Linux Binary (Recommended for Fast Hooks)

```bash
DOCKER_BUILDKIT=1 docker build --target export --output dist .
install -Dm755 dist/adrust-mcp "$HOME/.local/bin/adrust-mcp"

# Ensure ~/.local/bin is on your PATH (pick ~/.bashrc or ~/.zshrc for your shell)
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc
source ~/.bashrc

# Verify installation and configure hooks + MCP server natively
adrust-mcp --version
adrust-mcp setup --agent antigravity
adrust-mcp lint
adrust-mcp verify --deny-warnings
adrust-mcp check --diff
adrust-mcp graph --format mermaid
```

> **Note:** If you use Zsh, replace `~/.bashrc` with `~/.zshrc` (or restart your terminal/editor session so your agent CLI inherits the updated `PATH`). Alternatively, pass `--bin "$HOME/.local/bin/adrust-mcp"` to `adrust-mcp setup` to record an explicit binary path.

### 3. Build & Run as a Minimal Non-Root Container Image

```bash
DOCKER_BUILDKIT=1 docker build --target runtime -t adrust-mcp:latest .

# Lint ADRs & enforce declarative fitness checks
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD:/workspace" -w /workspace adrust-mcp:latest lint
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD:/workspace" -w /workspace adrust-mcp:latest verify --deny-warnings

# Check active ADRs relevant to changed paths
mkdir -p "$HOME/.cache/adrust"
docker run --rm -u "$(id -u):$(id -g)" -e XDG_CACHE_HOME=/cache \
  -v "$PWD:/workspace" -v "$HOME/.cache/adrust:/cache/adrust" \
  -w /workspace adrust-mcp:latest check --diff

# Run MCP server over stdio (or loopback-only HTTP via `serve --http 127.0.0.1:8765`)
docker run --rm -i -u "$(id -u):$(id -g)" -e XDG_CACHE_HOME=/cache \
  -v "$PWD:/workspace" -v "$HOME/.cache/adrust:/cache/adrust" \
  -w /workspace adrust-mcp:latest serve

# Configure agents to run via Docker
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD:/workspace" -w /workspace \
  adrust-mcp:latest setup --agent antigravity --docker adrust-mcp:latest
```

## Agent Support Status (`v1.1.0`)

- **Antigravity CLI (`--agent antigravity` / `agy`):** Live-verified end-to-end (workspace plugin `.agents/plugins/adrust-mcp/`, MCP tools/resources/prompts, `SessionStart`, `PreToolUse`, `PostToolUse`, blocking `Stop`).
- **Claude Code (`--agent claude`), Gemini CLI (`--agent gemini`), Codex (`--agent codex`):** Verified via synthetic hook/config contract test suites.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
