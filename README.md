# `adrust-mcp`

An MCP server, strict ADR linter, relationship graph engine, hybrid search indexer, and proactive anti-drift hook runner for **Antigravity CLI**, **Claude Code**, **Gemini CLI**, and **Codex**, written in Rust 1.100+ (edition 2024).

Architecture decisions for this repository are dogfooded in [docs/adrs/](docs/adrs/) (`ADR-0001`–`ADR-0010`) and configured via [adrust.toml](adrust.toml).

## Core Goals & Capabilities

1. **Prevent Architectural Drift**
   - **Strict YAML Frontmatter & MADR Linter:** Enforces `id`, `title`, `status`, `date`, optional `summary` (TL;DR) and `applies_to` (repo-relative path globs), rejects unknown keys (`deny_unknown_fields`), validates `YYYY-MM-DD` dates (`updated >= date`), filename/ID alignment, planned-vs-active bidirectional supersession symmetry, cycles, and complete MADR sections on `accepted`/`superseded` ADRs.
   - **Proactive Anti-Drift Hooks:**
     - `SessionStart`: injects a strictly token-capped brief (`session_start_max_chars = 1500`) of active accepted ADRs for planning-time awareness.
     - `PreToolUse` / `BeforeTool`: non-blocking Just-in-Time reminders when editing code matching an accepted ADR's `applies_to` glob, debounced per session with automatic re-reminder every 15 tool calls to defeat long-session context rot.
     - `PostToolUse` / `AfterTool` + blocking `Stop` / `AfterAgent`: fail-closed ADR validation catching uncommitted edits, unpushed commits, and session-touched ADRs with zero loop auto-allow.
   - **Diff-Aware Compliance:** `adrust-mcp check --diff` and MCP `get_relevant_adrs_for_diff` deterministically match changed git paths against accepted ADRs via `applies_to` globs + SQLite FTS5.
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
adrust-mcp check --diff
adrust-mcp graph --format mermaid
```

> **Note:** If you use Zsh, replace `~/.bashrc` with `~/.zshrc` (or restart your terminal/editor session so your agent CLI inherits the updated `PATH`). Alternatively, pass `--bin "$HOME/.local/bin/adrust-mcp"` to `adrust-mcp setup` to record an explicit binary path.

### 3. Build & Run as a Minimal Non-Root Container Image

```bash
DOCKER_BUILDKIT=1 docker build --target runtime -t adrust-mcp:latest .

# Lint ADRs
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD:/workspace" -w /workspace adrust-mcp:latest lint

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

## Agent Support Status (`v1.0.0`)

- **Antigravity CLI (`--agent antigravity` / `agy`):** Live-verified end-to-end (workspace plugin `.agents/plugins/adrust-mcp/`, MCP tools/resources/prompts, `SessionStart`, `PreToolUse`, `PostToolUse`, blocking `Stop`).
- **Claude Code (`--agent claude`), Gemini CLI (`--agent gemini`), Codex (`--agent codex`):** Verified via synthetic hook/config contract test suites.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
