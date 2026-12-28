---
id: ADR-0007
title: Prefer Concrete Types and Plain Functions Over Macros and Generics
status: accepted
date: "2026-12-25"
updated: "2026-12-28"
summary: Prefer concrete types, closed enums, and plain functions over custom macros, unnecessary generics, thiserror, clap derive, tokio macros, and rmcp macros.
applies_to:
  - crates/**/*.rs
checks:
  - id: no-custom-macro-rules
    kind: forbid_pattern
    pattern: "\\bmacro_rules!"
    message: "Do not define custom macro_rules! macros in workspace crates (ADR-0007)"
    allow_inline_ignore: false
  - id: no-thiserror-dep
    kind: forbid_pattern
    pattern: "\\bthiserror\\b"
    paths:
      - Cargo.toml
      - crates/*/Cargo.toml
    message: "Write explicit concrete error enums instead of depending on thiserror (ADR-0007)"
    allow_inline_ignore: false
  - id: no-rmcp-tool-macros
    kind: forbid_pattern
    pattern: "^\\s*#\\[tool(_router)?\\b"
    message: "Dispatch rmcp ServerHandler explicitly with match instead of #[tool]/#[tool_router] macros (ADR-0007)"
    allow_inline_ignore: false
deciders:
  - adrust-mcp maintainers
tags:
  - rust
  - coding-standards
  - maintainability
  - compile-times
depends_on:
  - ADR-0001
relates_to:
  - ADR-0001
  - ADR-0005
  - ADR-0011
---

# Prefer Concrete Types and Plain Functions Over Macros and Generics

## Context and Problem Statement

Heavy use of custom Rust macros, proc-macro attributes, and over-abstracted generic type parameters makes code harder to trace, obscures control flow, degrades IDE navigation, and slows down compilation inside container builds. Because `adrust-mcp` is a focused domain tool with well-defined data types and bounded protocol variants, we need a clear style and architecture guideline favoring straightforward, concrete Rust across the workspace ([ADR-0001](0001-workspace-packaging-and-rust-toolchain.md)).

## Considered Options

- **Prefer concrete types, closed enums, and plain functions; avoid custom macros, unnecessary generics, and avoidable external proc-macros**
- Standard derive-heavy Rust (`thiserror`, `clap::Parser` derive, `rmcp` `#[tool]` macros) and generic trait abstractions (`impl AsRef<Path>`, generic repository traits)
- Forbid all macros unconditionally, including standard `format!`, `vec!`, and `serde` derives

## Decision Outcome

Chosen option: **Prefer concrete types, closed enums, and plain functions across `adrust-core` and `adrust-mcp`, avoiding custom macros, unnecessary generics, and avoidable third-party proc-macros whenever possible.**

### Concrete Guidelines

- **No custom macros:** Do not define `macro_rules!` or custom procedural macro crates in the workspace; extract shared logic into ordinary functions and methods instead.
- **Concrete function and struct signatures:** Accept concrete types (`&Path`, `&str`, `String`, `&[Adr]`, concrete config/store structs) rather than generic parameters (`impl AsRef<Path>`, `impl Into<String>`, `<T: Write>`, generic backend traits). Use standard library collections (`Vec`, `BTreeMap`, `Option`, `Result`) concretely without introducing generic type parameters onto workspace structs or functions.
- **Closed `enum` + `match` over generic traits:** Represent bounded variations (`ExportFormat`, `AgentKind`, `HookEvent`, `EdgeKind`, `Severity`, `TransportMode`) as plain enums dispatched via exhaustive `match`.
- **Avoid unnecessary external proc-macros:**
  - Write explicit concrete error enums with manual `Display`, `Error`, and `From` implementations instead of `thiserror`.
  - Use `clap`'s plain builder API (without the `derive` feature) for CLI subcommand definitions.
  - Implement `rmcp`'s `ServerHandler` directly with explicit `match` routing for MCP tools, resources, and prompts ([ADR-0005](0005-mcp-server-surface-and-atomic-authoring.md)) instead of `#[tool_router]` / `#[tool]` attribute macros.
- **Pragmatic boundary ("whenever possible"):** Standard library macros (`format!`, `write!`, `assert_eq!`, `eprintln!`) and minimal `#[derive(...)]` attributes for built-in traits (`Debug`, `Clone`, `Copy`, `PartialEq`, `Eq`, `Hash`) plus `serde` (`Serialize`, `Deserialize` with `#[serde(deny_unknown_fields)]`) remain permitted where eliminating them would add error-prone boilerplate or weaken strict frontmatter schema enforcement.

## Consequences

### Positive

- Faster compile times and smaller proc-macro dependency trees in Docker builds.
- Explicit, linear control flow in CLI parsing, error handling, and MCP request dispatch that is trivial to read, grep, and audit.
- Eliminates monomorphization bloat and cryptic generic trait-bound compiler diagnostics.

### Negative

- Manual `Display`/`From` error boilerplate, `clap` builder definitions, and explicit `rmcp` tool dispatch require slightly more lines of plain Rust than proc-macro equivalents.
- Callers occasionally pass `&path` or `value.as_str()` explicitly instead of relying on implicit `AsRef`/`Into` conversions.
