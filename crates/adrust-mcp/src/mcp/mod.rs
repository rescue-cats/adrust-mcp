use crate::hooks::record_adr_touched;
use adrust_core::author::{
    AuthorResult, CreateAdrRequest, SupersedeRequest, create_adr, link_adrs, render_madr_template,
    supersede_adr, update_adr_status,
};
use adrust_core::config::{ResolvedProject, UserConfig, resolve_named_project};
use adrust_core::constraints::{
    check_relevant_adrs_for_paths, collect_git_changed_paths, get_active_constraints,
};
use adrust_core::embeddings::EmbeddingClient;
use adrust_core::error::AdrError;
use adrust_core::fixer::fix_project;
use adrust_core::graph::{AdrGraph, EdgeKind, ExportFormat, GraphFilter};
use adrust_core::linter::{LintReport, Severity, lint_project};
use adrust_core::model::{AdrDocument, AdrStatus};
use adrust_core::parser::load_project_adrs;
use adrust_core::store::{ProjectStore, SearchFilter, SearchHit, watch_adr_dir};
use adrust_core::verify::{VerifyOptions, verify_project};
use axum::Router;
use axum::routing::any_service;
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData as McpError,
    GetPromptRequestParams, GetPromptResponse, GetPromptResult, Implementation, InitializeResult,
    JsonObject, ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult,
    ListToolsResult, PaginatedRequestParams, Prompt, PromptArgument, PromptMessage,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ResourceTemplate, Role, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer, ServiceExt};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const MAX_GET_ADR_BATCH: usize = 20;
const DEFAULT_LIST_LIMIT: usize = 20;
const DEFAULT_SEARCH_LIMIT: usize = 10;
const DEFAULT_SEARCH_WITH_SECTIONS_LIMIT: usize = 5;
const MAX_SEARCH_WITH_SECTIONS_LIMIT: usize = 10;

/// Concrete MCP server implementing `rmcp::ServerHandler` directly via explicit `match`
/// dispatch — zero `#[tool]` / `#[tool_router]` proc-macros (ADR-0005, ADR-0007, ADR-0009).
#[derive(Clone)]
pub struct AdrMcpServer {
    default_project: ResolvedProject,
    user_config: UserConfig,
    read_only: bool,
}

impl AdrMcpServer {
    pub fn new(
        default_project: ResolvedProject,
        user_config: UserConfig,
        read_only: bool,
    ) -> AdrMcpServer {
        AdrMcpServer {
            default_project,
            user_config,
            read_only,
        }
    }

    #[cfg(test)]
    pub async fn call_tool_for_test(
        &self,
        name: &str,
        args: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        self.dispatch_tool(name, &args).await
    }

    fn resolve_target_project(&self, project_arg: Option<&str>) -> Result<ResolvedProject, AdrError> {
        match project_arg {
            Some(name) if !name.trim().is_empty() => {
                resolve_named_project(name.trim(), &self.default_project, &self.user_config)
            }
            _ => Ok(self.default_project.clone()),
        }
    }

    fn sync_store_for(&self, project: &ResolvedProject) -> Result<ProjectStore, AdrError> {
        let loaded = load_project_adrs(project)?;
        let mut store = ProjectStore::open(&project.cache_db_path)?;
        store.sync_project(project, &loaded)?;
        Ok(store)
    }

    fn build_tool_list(&self) -> Vec<Tool> {
        let mut tools = vec![
            make_tool(
                "list_adrs",
                "List project ADRs (paginated metadata only).",
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "status": { "type": "string", "enum": ["proposed", "accepted", "rejected", "deprecated", "superseded"] },
                        "tag": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20 },
                        "offset": { "type": "integer", "minimum": 0, "default": 0 }
                    }
                }),
            ),
            make_tool(
                "get_adr",
                "Fetch ADR(s) by id or ids (max 20). Defaults to frontmatter + Decision Outcome + available_sections; pass sections or full_text=true for more.",
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "ids": { "type": "array", "items": { "type": "string" }, "maxItems": 20 },
                        "sections": { "type": "array", "items": { "type": "string" } },
                        "full_text": { "type": "boolean", "default": false },
                        "project": { "type": "string" }
                    }
                }),
            ),
            make_tool(
                "search_adrs",
                "Search ADRs via FTS5 + optional hybrid embeddings and metadata filters (snippets by default; opt-in include_sections).",
                json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "project": { "type": "string" },
                        "projects": { "type": "array", "items": { "type": "string" } },
                        "status": { "type": "string", "enum": ["proposed", "accepted", "rejected", "deprecated", "superseded"] },
                        "tags": { "type": "array", "items": { "type": "string" } },
                        "decider": { "type": "string" },
                        "date_from": { "type": "string" },
                        "date_to": { "type": "string" },
                        "supersedes": { "type": "string" },
                        "superseded_by": { "type": "string" },
                        "include_sections": { "type": "array", "items": { "type": "string" } },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 10 },
                        "offset": { "type": "integer", "minimum": 0, "default": 0 }
                    }
                }),
            ),
            make_tool(
                "get_adr_graph",
                "Export ADR relationship graph (json, mermaid, dot) with optional root_id, depth, and edge_kinds subgraph filtering.",
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "format": { "type": "string", "enum": ["json", "mermaid", "dot"], "default": "json" },
                        "root_id": { "type": "string" },
                        "depth": { "type": "integer", "minimum": 0 },
                        "edge_kinds": { "type": "array", "items": { "type": "string", "enum": ["supersedes", "superseded_by", "relates_to", "depends_on", "links_to", "mentions"] } },
                        "include_mentions": { "type": "boolean", "default": false }
                    }
                }),
            ),
            make_tool(
                "get_supersession_chain",
                "Trace direct/transitive supersedes, superseded_by, and active successor(s) for an ADR.",
                json!({
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" },
                        "project": { "type": "string" }
                    }
                }),
            ),
            make_tool(
                "get_impact_analysis",
                "List direct/transitive dependents, related ADRs, and inline references for an ADR.",
                json!({
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" },
                        "project": { "type": "string" }
                    }
                }),
            ),
            make_tool(
                "lint_adrs",
                "Validate strict YAML frontmatter, MADR sections, links, and supersession graph invariants.",
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "format": { "type": "string", "enum": ["json", "human", "sarif"], "default": "json" }
                    }
                }),
            ),
            make_tool(
                "list_projects",
                "List active workspace project and registered named projects.",
                json!({
                    "type": "object",
                    "properties": {}
                }),
            ),
            make_tool(
                "get_active_constraints",
                "List compact accepted ADR summaries, optionally filtered by code paths (applies_to globs) or tags.",
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "paths": { "type": "array", "items": { "type": "string" } },
                        "tags": { "type": "array", "items": { "type": "string" } },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 50 },
                        "offset": { "type": "integer", "minimum": 0, "default": 0 }
                    }
                }),
            ),
            make_tool(
                "get_relevant_adrs_for_diff",
                "Find accepted ADRs relevant to current git diff (or explicit base_ref / paths) via applies_to globs + FTS5.",
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "base_ref": { "type": "string" },
                        "paths": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            ),
            make_tool(
                "verify_adrs",
                "Enforce declarative architectural fitness checks and dead applies_to globs across the workspace or git diff.",
                json!({
                    "type": "object",
                    "properties": {
                        "project": { "type": "string" },
                        "diff_only": { "type": "boolean", "default": false },
                        "base_ref": { "type": "string" },
                        "ids": { "type": "array", "items": { "type": "string" } },
                        "include_proposed": { "type": "boolean", "default": false },
                        "max_matches_per_check": { "type": "integer", "minimum": 1, "maximum": 100, "default": 10 },
                        "format": { "type": "string", "enum": ["json", "human", "sarif"], "default": "json" }
                    }
                }),
            ),
        ];

        if !self.read_only {
            tools.extend([
                make_tool(
                    "create_adr",
                    "Allocate next ADR ID and atomically write a new MADR document with post-write linting.",
                    json!({
                        "type": "object",
                        "required": ["title"],
                        "properties": {
                            "project": { "type": "string" },
                            "title": { "type": "string" },
                            "status": { "type": "string", "enum": ["proposed", "accepted", "rejected", "deprecated", "superseded"] },
                            "summary": { "type": "string" },
                            "applies_to": { "type": "array", "items": { "type": "string" } },
                            "checks": {
                                "type": "array",
                                "description": "Declarative architectural fitness checks enforced by verify_adrs / CI (ADR-0011).",
                                "items": {
                                    "type": "object",
                                    "required": ["kind"],
                                    "properties": {
                                        "kind": { "type": "string", "enum": ["forbid_pattern", "require_pattern", "forbid_files", "require_files"] },
                                        "id": { "type": "string" },
                                        "pattern": { "type": "string", "description": "Regex for forbid_pattern / require_pattern" },
                                        "paths": { "type": "array", "items": { "type": "string" }, "description": "Repo-relative globs (defaults to applies_to)" },
                                        "exclude": { "type": "array", "items": { "type": "string" } },
                                        "scope": { "type": "string", "enum": ["any_file", "all_files"], "description": "For require_pattern (default any_file)" },
                                        "severity": { "type": "string", "enum": ["error", "warning"] },
                                        "message": { "type": "string" },
                                        "allow_empty": { "type": "boolean" },
                                        "allow_inline_ignore": { "type": "boolean", "description": "Allow `adrust-allow: ADR-XXXX[/check-id]` (default true)" }
                                    }
                                }
                            },
                            "deciders": { "type": "array", "items": { "type": "string" } },
                            "tags": { "type": "array", "items": { "type": "string" } },
                            "supersedes": { "type": "array", "items": { "type": "string" } },
                            "relates_to": { "type": "array", "items": { "type": "string" } },
                            "depends_on": { "type": "array", "items": { "type": "string" } },
                            "context": { "type": "string" },
                            "considered_options": { "type": "array", "items": { "type": "string" } },
                            "decision": { "type": "string" },
                            "consequences_positive": { "type": "array", "items": { "type": "string" } },
                            "consequences_negative": { "type": "array", "items": { "type": "string" } },
                            "custom": { "type": "object" }
                        }
                    }),
                ),
                make_tool(
                    "supersede_adr",
                    "Create or link a replacement ADR with planned-vs-active supersession syncing.",
                    json!({
                        "type": "object",
                        "required": ["target_ids"],
                        "properties": {
                            "project": { "type": "string" },
                            "target_ids": { "type": "array", "items": { "type": "string" } },
                            "existing_new_id": { "type": "string" },
                            "new_adr": {
                                "type": "object",
                                "description": "Same fields as create_adr (title, status, summary, applies_to, checks, deciders, tags, context, considered_options, decision, consequences_positive, consequences_negative)."
                            }
                        }
                    }),
                ),
                make_tool(
                    "update_adr_status",
                    "Transition ADR status; accepting an ADR atomically flips planned superseded targets.",
                    json!({
                        "type": "object",
                        "required": ["id", "status"],
                        "properties": {
                            "project": { "type": "string" },
                            "id": { "type": "string" },
                            "status": { "type": "string", "enum": ["proposed", "accepted", "rejected", "deprecated", "superseded"] }
                        }
                    }),
                ),
                make_tool(
                    "link_adrs",
                    "Add a typed edge (supersedes, relates_to, depends_on) with symmetry syncing.",
                    json!({
                        "type": "object",
                        "required": ["from_id", "to_id", "kind"],
                        "properties": {
                            "project": { "type": "string" },
                            "from_id": { "type": "string" },
                            "to_id": { "type": "string" },
                            "kind": { "type": "string", "enum": ["supersedes", "relates_to", "depends_on"] }
                        }
                    }),
                ),
                make_tool(
                    "fix_adrs",
                    "Apply safe deterministic structural fixes (back-links, frontmatter normalization, dedup).",
                    json!({
                        "type": "object",
                        "properties": {
                            "project": { "type": "string" }
                        }
                    }),
                ),
            ]);
        }

        tools
    }

    async fn dispatch_tool(
        &self,
        name: &str,
        args: &JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let project_arg = args.get("project").and_then(Value::as_str);

        match name {
            "list_projects" => {
                let mut payload = Map::new();
                payload.insert(
                    "active_project".to_string(),
                    json!({
                        "name": self.default_project.name,
                        "adr_dir": self.default_project.config.project.adr_dir,
                    }),
                );
                if !self.user_config.projects.is_empty() {
                    let mut registered: BTreeMap<String, String> = BTreeMap::new();
                    for (k, v) in &self.user_config.projects {
                        registered.insert(k.clone(), v.to_string_lossy().to_string());
                    }
                    payload.insert("registered_projects".to_string(), json!(registered));
                }
                Ok(tool_ok_json(&Value::Object(payload)))
            }

            "list_adrs" => self.handle_list_adrs(project_arg, args),
            "get_adr" => self.handle_get_adr(project_arg, args),
            "search_adrs" => self.handle_search_adrs(args).await,
            "get_adr_graph" => self.handle_get_adr_graph(project_arg, args),
            "get_active_constraints" => self.handle_get_active_constraints(project_arg, args),
            "get_relevant_adrs_for_diff" => {
                self.handle_get_relevant_adrs_for_diff(project_arg, args)
            }
            "verify_adrs" => self.handle_verify_adrs(project_arg, args),

            "get_supersession_chain" => {
                let Some(id) = args.get("id").and_then(Value::as_str) else {
                    return Ok(tool_err("missing required parameter 'id'"));
                };
                let project = match self.resolve_target_project(project_arg) {
                    Ok(p) => p,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                let loaded = match load_project_adrs(&project) {
                    Ok(l) => l,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                let graph = AdrGraph::build(&project.name, &loaded.documents);
                match graph.supersession_chain(id) {
                    Some(chain) => {
                        let mut obj = Map::new();
                        obj.insert("project".to_string(), Value::String(project.name));
                        obj.insert("target".to_string(), Value::String(chain.target));
                        if let Some(st) = chain.status {
                            obj.insert("status".to_string(), Value::String(st.as_str().to_string()));
                        }
                        insert_non_empty_strings(&mut obj, "direct_supersedes", &chain.direct_supersedes);
                        insert_non_empty_strings(&mut obj, "transitive_supersedes", &chain.transitive_supersedes);
                        insert_non_empty_strings(&mut obj, "direct_superseded_by", &chain.direct_superseded_by);
                        insert_non_empty_strings(&mut obj, "transitive_superseded_by", &chain.transitive_superseded_by);
                        insert_non_empty_strings(&mut obj, "active_successors", &chain.active_successors);
                        Ok(tool_ok_json(&Value::Object(obj)))
                    }
                    None => Ok(tool_err(&format!(
                        "ADR '{}' not found in project '{}'",
                        id, project.name
                    ))),
                }
            }

            "get_impact_analysis" => {
                let Some(id) = args.get("id").and_then(Value::as_str) else {
                    return Ok(tool_err("missing required parameter 'id'"));
                };
                let project = match self.resolve_target_project(project_arg) {
                    Ok(p) => p,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                let loaded = match load_project_adrs(&project) {
                    Ok(l) => l,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                let graph = AdrGraph::build(&project.name, &loaded.documents);
                match graph.impact_analysis(id) {
                    Some(impact) => {
                        let mut obj = Map::new();
                        obj.insert("project".to_string(), Value::String(project.name));
                        obj.insert("target".to_string(), Value::String(impact.target));
                        insert_non_empty_strings(&mut obj, "direct_dependents", &impact.direct_dependents);
                        insert_non_empty_strings(&mut obj, "transitive_dependents", &impact.transitive_dependents);
                        insert_non_empty_strings(&mut obj, "related_adrs", &impact.related_adrs);
                        insert_non_empty_strings(&mut obj, "inline_referencing_adrs", &impact.inline_referencing_adrs);
                        Ok(tool_ok_json(&Value::Object(obj)))
                    }
                    None => Ok(tool_err(&format!(
                        "ADR '{}' not found in project '{}'",
                        id, project.name
                    ))),
                }
            }

            "lint_adrs" => {
                let project = match self.resolve_target_project(project_arg) {
                    Ok(p) => p,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                let report = match lint_project(&project, &self.user_config) {
                    Ok(r) => r,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                let fmt = args
                    .get("format")
                    .and_then(Value::as_str)
                    .unwrap_or("json");
                match fmt {
                    "human" => Ok(tool_ok_text(report.format_human())),
                    "sarif" => Ok(tool_ok_text(report.format_sarif())),
                    _ => Ok(tool_ok_json(&compact_lint_json(&project, &report))),
                }
            }

            "create_adr" => {
                if self.read_only {
                    return Ok(tool_err("server is running in --read-only mode"));
                }
                let project = match self.resolve_target_project(project_arg) {
                    Ok(p) => p,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                let mut val = Value::Object(args.clone());
                if let Some(obj) = val.as_object_mut() {
                    obj.remove("project");
                }
                let req: CreateAdrRequest = match serde_json::from_value(val) {
                    Ok(r) => r,
                    Err(e) => return Ok(tool_err(&format!("invalid create_adr parameters: {}", e))),
                };
                let store_max = self
                    .sync_store_for(&project)
                    .ok()
                    .and_then(|s| s.max_adr_number().ok())
                    .flatten();
                match create_adr(&project, &self.user_config, store_max, &req) {
                    Ok(res) => {
                        record_adr_touched(&project);
                        let _ = self.sync_store_for(&project);
                        Ok(tool_ok_json(&compact_author_result(&project, &res)))
                    }
                    Err(e) => Ok(tool_err(&e.to_string())),
                }
            }

            "supersede_adr" => {
                if self.read_only {
                    return Ok(tool_err("server is running in --read-only mode"));
                }
                let project = match self.resolve_target_project(project_arg) {
                    Ok(p) => p,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                let mut val = Value::Object(args.clone());
                if let Some(obj) = val.as_object_mut() {
                    obj.remove("project");
                }
                let req: SupersedeRequest = match serde_json::from_value(val) {
                    Ok(r) => r,
                    Err(e) => {
                        return Ok(tool_err(&format!(
                            "invalid supersede_adr parameters: {}",
                            e
                        )));
                    }
                };
                let store_max = self
                    .sync_store_for(&project)
                    .ok()
                    .and_then(|s| s.max_adr_number().ok())
                    .flatten();
                match supersede_adr(&project, &self.user_config, store_max, &req) {
                    Ok(res) => {
                        record_adr_touched(&project);
                        let _ = self.sync_store_for(&project);
                        Ok(tool_ok_json(&compact_author_result(&project, &res)))
                    }
                    Err(e) => Ok(tool_err(&e.to_string())),
                }
            }

            "update_adr_status" => {
                if self.read_only {
                    return Ok(tool_err("server is running in --read-only mode"));
                }
                let Some(id) = args.get("id").and_then(Value::as_str) else {
                    return Ok(tool_err("missing required parameter 'id'"));
                };
                let Some(status_str) = args.get("status").and_then(Value::as_str) else {
                    return Ok(tool_err("missing required parameter 'status'"));
                };
                let Some(status) = AdrStatus::parse(status_str) else {
                    return Ok(tool_err(&format!("invalid status '{}'", status_str)));
                };
                let project = match self.resolve_target_project(project_arg) {
                    Ok(p) => p,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                match update_adr_status(&project, &self.user_config, id, status) {
                    Ok(res) => {
                        record_adr_touched(&project);
                        let _ = self.sync_store_for(&project);
                        Ok(tool_ok_json(&compact_author_result(&project, &res)))
                    }
                    Err(e) => Ok(tool_err(&e.to_string())),
                }
            }

            "link_adrs" => {
                if self.read_only {
                    return Ok(tool_err("server is running in --read-only mode"));
                }
                let Some(from_id) = args.get("from_id").and_then(Value::as_str) else {
                    return Ok(tool_err("missing required parameter 'from_id'"));
                };
                let Some(to_id) = args.get("to_id").and_then(Value::as_str) else {
                    return Ok(tool_err("missing required parameter 'to_id'"));
                };
                let Some(kind_str) = args.get("kind").and_then(Value::as_str) else {
                    return Ok(tool_err("missing required parameter 'kind'"));
                };
                let kind = match kind_str {
                    "supersedes" => EdgeKind::Supersedes,
                    "relates_to" => EdgeKind::RelatesTo,
                    "depends_on" => EdgeKind::DependsOn,
                    _ => return Ok(tool_err(&format!("invalid link kind '{}'", kind_str))),
                };
                let project = match self.resolve_target_project(project_arg) {
                    Ok(p) => p,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                match link_adrs(&project, &self.user_config, from_id, to_id, kind) {
                    Ok(res) => {
                        record_adr_touched(&project);
                        let _ = self.sync_store_for(&project);
                        Ok(tool_ok_json(&compact_author_result(&project, &res)))
                    }
                    Err(e) => Ok(tool_err(&e.to_string())),
                }
            }

            "fix_adrs" => {
                if self.read_only {
                    return Ok(tool_err("server is running in --read-only mode"));
                }
                let project = match self.resolve_target_project(project_arg) {
                    Ok(p) => p,
                    Err(e) => return Ok(tool_err(&e.to_string())),
                };
                match fix_project(&project) {
                    Ok(summary) => {
                        if !summary.files_modified.is_empty() {
                            record_adr_touched(&project);
                            let _ = self.sync_store_for(&project);
                        }
                        let mut obj = Map::new();
                        obj.insert("project".to_string(), Value::String(project.name.clone()));
                        let rel_files: Vec<String> = summary
                            .files_modified
                            .iter()
                            .map(|p| rel_path(&project, p))
                            .collect();
                        insert_non_empty_strings(&mut obj, "files_modified", &rel_files);
                        insert_non_empty_strings(&mut obj, "actions", &summary.actions);
                        if let Ok(lint) = lint_project(&project, &self.user_config) {
                            if !lint.has_errors() && lint.warning_count == 0 {
                                obj.insert("lint_ok".to_string(), Value::Bool(true));
                            } else {
                                obj.insert("lint".to_string(), compact_lint_json(&project, &lint));
                            }
                        }
                        Ok(tool_ok_json(&Value::Object(obj)))
                    }
                    Err(e) => Ok(tool_err(&e.to_string())),
                }
            }

            other => Err(McpError::invalid_params(
                format!("unknown tool '{}'", other),
                None,
            )),
        }
    }

    fn handle_list_adrs(
        &self,
        project_arg: Option<&str>,
        args: &JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let project = match self.resolve_target_project(project_arg) {
            Ok(p) => p,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };
        let loaded = match load_project_adrs(&project) {
            Ok(l) => l,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };
        let status_filter = args
            .get("status")
            .and_then(Value::as_str)
            .and_then(AdrStatus::parse);
        let tag_filter = args.get("tag").and_then(Value::as_str);
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|v| (v as usize).clamp(1, 100))
            .unwrap_or(DEFAULT_LIST_LIMIT);
        let offset = args
            .get("offset")
            .and_then(Value::as_u64)
            .map(|v| v as usize)
            .unwrap_or(0);

        let filtered: Vec<&AdrDocument> = loaded
            .documents
            .iter()
            .filter(|d| {
                status_filter
                    .map(|s| d.frontmatter.status == s)
                    .unwrap_or(true)
            })
            .filter(|d| {
                tag_filter
                    .map(|t| {
                        d.frontmatter
                            .tags
                            .iter()
                            .any(|dt| dt.eq_ignore_ascii_case(t))
                    })
                    .unwrap_or(true)
            })
            .collect();

        let total_count = filtered.len();
        let page: Vec<Value> = filtered
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|d| {
                let mut row = Map::new();
                row.insert("id".to_string(), Value::String(d.frontmatter.id.clone()));
                row.insert("title".to_string(), Value::String(d.frontmatter.title.clone()));
                row.insert(
                    "status".to_string(),
                    Value::String(d.frontmatter.status.as_str().to_string()),
                );
                row.insert("date".to_string(), Value::String(d.frontmatter.date.clone()));
                if let Some(upd) = &d.frontmatter.updated {
                    row.insert("updated".to_string(), Value::String(upd.clone()));
                }
                insert_non_empty_strings(&mut row, "tags", &d.frontmatter.tags);
                insert_non_empty_strings(&mut row, "supersedes", &d.frontmatter.supersedes);
                insert_non_empty_strings(&mut row, "superseded_by", &d.frontmatter.superseded_by);
                row.insert("path".to_string(), Value::String(rel_path(&project, &d.path)));
                Value::Object(row)
            })
            .collect();

        let has_more = offset.saturating_add(page.len()) < total_count;
        let mut resp = Map::new();
        resp.insert("project".to_string(), Value::String(project.name));
        resp.insert("total_count".to_string(), json!(total_count));
        resp.insert("count".to_string(), json!(page.len()));
        if offset > 0 {
            resp.insert("offset".to_string(), json!(offset));
        }
        if has_more {
            resp.insert("has_more".to_string(), Value::Bool(true));
        }
        resp.insert("adrs".to_string(), Value::Array(page));
        Ok(tool_ok_json(&Value::Object(resp)))
    }

    fn handle_get_adr(
        &self,
        project_arg: Option<&str>,
        args: &JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let project = match self.resolve_target_project(project_arg) {
            Ok(p) => p,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };

        let is_batch = args.get("ids").is_some();
        let mut requested_ids: Vec<String> = Vec::new();
        if let Some(arr) = args.get("ids").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() && !requested_ids.iter().any(|x| x == trimmed) {
                        requested_ids.push(trimmed.to_string());
                    }
                }
            }
        } else if let Some(single) = args.get("id").and_then(Value::as_str) {
            let trimmed = single.trim();
            if !trimmed.is_empty() {
                requested_ids.push(trimmed.to_string());
            }
        }

        if requested_ids.is_empty() {
            return Ok(tool_err("missing required parameter 'id' or 'ids'"));
        }
        if requested_ids.len() > MAX_GET_ADR_BATCH {
            return Ok(tool_err(&format!(
                "batch size {} exceeds maximum of {} IDs per get_adr call",
                requested_ids.len(),
                MAX_GET_ADR_BATCH
            )));
        }
        for id in &requested_ids {
            if !is_safe_adr_id_token(id) {
                return Ok(tool_err(&format!("invalid ADR ID '{}'", id)));
            }
        }

        let full_text = args
            .get("full_text")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let requested_sections: Vec<String> = args
            .get("sections")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let loaded = match load_project_adrs(&project) {
            Ok(l) => l,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };

        let mut docs_by_id: BTreeMap<&str, &AdrDocument> = BTreeMap::new();
        for doc in &loaded.documents {
            docs_by_id.insert(doc.frontmatter.id.as_str(), doc);
        }

        if !is_batch {
            let id = &requested_ids[0];
            let Some(doc) = docs_by_id.get(id.as_str()) else {
                return Ok(tool_err(&format!(
                    "ADR '{}' not found in project '{}'",
                    id, project.name
                )));
            };
            let mut obj = build_adr_view(&project, doc, full_text, &requested_sections);
            obj.insert("project".to_string(), Value::String(project.name));
            return Ok(tool_ok_json(&Value::Object(obj)));
        }

        let mut found: Vec<Value> = Vec::new();
        let mut not_found: Vec<String> = Vec::new();
        for id in &requested_ids {
            match docs_by_id.get(id.as_str()) {
                Some(doc) => {
                    let obj = build_adr_view(&project, doc, full_text, &requested_sections);
                    found.push(Value::Object(obj));
                }
                None => not_found.push(id.clone()),
            }
        }

        let mut resp = Map::new();
        resp.insert("project".to_string(), Value::String(project.name));
        resp.insert("adrs".to_string(), Value::Array(found));
        insert_non_empty_strings(&mut resp, "not_found", &not_found);
        Ok(tool_ok_json(&Value::Object(resp)))
    }

    fn handle_get_adr_graph(
        &self,
        project_arg: Option<&str>,
        args: &JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let project = match self.resolve_target_project(project_arg) {
            Ok(p) => p,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };
        let loaded = match load_project_adrs(&project) {
            Ok(l) => l,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };
        let format_str = args
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("json");
        let Some(fmt) = ExportFormat::parse(format_str) else {
            return Ok(tool_err(&format!("invalid format '{}'", format_str)));
        };

        let root_id = args
            .get("root_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let depth = args
            .get("depth")
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        let include_mentions = args
            .get("include_mentions")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let mut edge_kinds: Vec<EdgeKind> = Vec::new();
        if let Some(arr) = args.get("edge_kinds").and_then(Value::as_array) {
            for item in arr {
                if let Some(raw) = item.as_str() {
                    match EdgeKind::parse(raw) {
                        Some(kind) => edge_kinds.push(kind),
                        None => return Ok(tool_err(&format!("invalid edge_kind '{}'", raw))),
                    }
                }
            }
        }

        let full_graph = AdrGraph::build(&project.name, &loaded.documents);
        if let Some(ref root) = root_id
            && full_graph.node(root).is_none()
        {
            return Ok(tool_err(&format!(
                "root_id '{}' not found in project '{}'",
                root, project.name
            )));
        }

        let filter = GraphFilter {
            root_id,
            depth,
            edge_kinds,
            include_mentions,
        };
        let sub_graph = full_graph.filter_subgraph(&filter);

        if fmt == ExportFormat::Json {
            let mut obj = Map::new();
            obj.insert("project".to_string(), Value::String(project.name));
            let orphans = sub_graph.find_orphans();
            let sup_cycles = sub_graph.find_cycles(EdgeKind::Supersedes);
            let dep_cycles = sub_graph.find_cycles(EdgeKind::DependsOn);
            insert_non_empty_strings(&mut obj, "orphans", &orphans);
            if !sup_cycles.is_empty() {
                obj.insert("supersedes_cycles".to_string(), json!(sup_cycles));
            }
            if !dep_cycles.is_empty() {
                obj.insert("depends_on_cycles".to_string(), json!(dep_cycles));
            }
            obj.insert("graph".to_string(), sub_graph.export_compact_json());
            Ok(tool_ok_json(&Value::Object(obj)))
        } else {
            Ok(tool_ok_text(sub_graph.export(fmt)))
        }
    }

    async fn handle_search_adrs(&self, args: &JsonObject) -> Result<CallToolResult, McpError> {
        let mut target_projects: Vec<ResolvedProject> = Vec::new();
        if let Some(arr) = args.get("projects").and_then(Value::as_array) {
            for item in arr {
                if let Some(name) = item.as_str() {
                    match self.resolve_target_project(Some(name)) {
                        Ok(p) => target_projects.push(p),
                        Err(e) => return Ok(tool_err(&e.to_string())),
                    }
                }
            }
        }
        if target_projects.is_empty() {
            let project_arg = args.get("project").and_then(Value::as_str);
            match self.resolve_target_project(project_arg) {
                Ok(p) => target_projects.push(p),
                Err(e) => return Ok(tool_err(&e.to_string())),
            }
        }

        let include_sections: Vec<String> = args
            .get("include_sections")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let requested_limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        let limit = if !include_sections.is_empty() {
            requested_limit
                .unwrap_or(DEFAULT_SEARCH_WITH_SECTIONS_LIMIT)
                .clamp(1, MAX_SEARCH_WITH_SECTIONS_LIMIT)
        } else {
            requested_limit
                .unwrap_or(DEFAULT_SEARCH_LIMIT)
                .clamp(1, 100)
        };
        let offset = args
            .get("offset")
            .and_then(Value::as_u64)
            .map(|v| v as usize)
            .unwrap_or(0);

        let fetch_limit = offset.saturating_add(limit).max(100);
        let filter = SearchFilter {
            query: args
                .get("query")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            status: args
                .get("status")
                .and_then(Value::as_str)
                .and_then(AdrStatus::parse),
            tags: args
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            decider: args
                .get("decider")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            date_from: args
                .get("date_from")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            date_to: args
                .get("date_to")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            supersedes: args
                .get("supersedes")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            superseded_by: args
                .get("superseded_by")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            limit: fetch_limit,
        };

        let mut all_hits: Vec<(SearchHit, ResolvedProject)> = Vec::new();
        let mut all_warnings: Vec<String> = Vec::new();
        let mut modes: Vec<String> = Vec::new();

        for proj in &target_projects {
            let store = match self.sync_store_for(proj) {
                Ok(s) => s,
                Err(e) => return Ok(tool_err(&e.to_string())),
            };

            let mut query_vec: Option<Vec<f32>> = None;
            let mut warnings = Vec::new();
            if proj.config.embeddings.enabled
                && let Some(q) = filter.query.as_deref().filter(|s| !s.trim().is_empty())
            {
                match EmbeddingClient::from_config(&proj.config.embeddings) {
                    Ok(client) => match client.embed_texts(&[q.to_string()]).await {
                        Ok(mut vecs) if !vecs.is_empty() => {
                            query_vec = Some(vecs.remove(0));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            warnings.push(format!(
                                "semantic embeddings unavailable for '{}', fell back to FTS5: {}",
                                proj.name, e
                            ));
                        }
                    },
                    Err(e) => {
                        warnings.push(format!(
                            "embedding client config error for '{}', fell back to FTS5: {}",
                            proj.name, e
                        ));
                    }
                }
            }

            let resp = match store.search_hybrid(
                &proj.name,
                &filter,
                query_vec.as_deref(),
                &proj.config.embeddings.model,
                warnings,
            ) {
                Ok(r) => r,
                Err(e) => return Ok(tool_err(&e.to_string())),
            };
            if !modes.contains(&resp.mode) {
                modes.push(resp.mode);
            }
            all_warnings.extend(resp.warnings);
            for hit in resp.hits {
                all_hits.push((hit, proj.clone()));
            }
        }

        all_hits.sort_by(|a, b| {
            b.0.score
                .total_cmp(&a.0.score)
                .then_with(|| a.0.project.cmp(&b.0.project))
                .then_with(|| a.0.id.cmp(&b.0.id))
        });

        let total_count = all_hits.len();
        let paged: Vec<(SearchHit, ResolvedProject)> =
            all_hits.into_iter().skip(offset).take(limit).collect();
        let has_more = offset.saturating_add(paged.len()) < total_count;

        // Load ADR docs only when `include_sections` is explicitly requested.
        let mut loaded_docs_by_proj: BTreeMap<String, BTreeMap<String, AdrDocument>> =
            BTreeMap::new();
        if !include_sections.is_empty() {
            for proj in &target_projects {
                if let Ok(loaded) = load_project_adrs(proj) {
                    let mut by_id = BTreeMap::new();
                    for doc in loaded.documents {
                        by_id.insert(doc.frontmatter.id.clone(), doc);
                    }
                    loaded_docs_by_proj.insert(proj.name.clone(), by_id);
                }
            }
        }

        let multi_project = target_projects.len() > 1;
        let hit_values: Vec<Value> = paged
            .into_iter()
            .map(|(hit, proj)| {
                let mut obj = Map::new();
                if multi_project {
                    obj.insert("project".to_string(), Value::String(hit.project.clone()));
                }
                obj.insert("id".to_string(), Value::String(hit.id.clone()));
                obj.insert("title".to_string(), Value::String(hit.title));
                obj.insert(
                    "status".to_string(),
                    Value::String(hit.status.as_str().to_string()),
                );
                obj.insert("date".to_string(), Value::String(hit.date));
                insert_non_empty_strings(&mut obj, "tags", &hit.tags);
                obj.insert(
                    "path".to_string(),
                    Value::String(rel_path(&proj, &hit.path)),
                );
                obj.insert("score".to_string(), json!((hit.score * 1000.0).round() / 1000.0));
                if !hit.snippet.is_empty() {
                    obj.insert("snippet".to_string(), Value::String(hit.snippet));
                }
                if !include_sections.is_empty()
                    && let Some(doc) = loaded_docs_by_proj
                        .get(&hit.project)
                        .and_then(|m| m.get(&hit.id))
                {
                    let extracted = extract_requested_sections(doc, &include_sections);
                    if !extracted.is_empty() {
                        obj.insert("sections".to_string(), Value::Object(extracted));
                    }
                }
                Value::Object(obj)
            })
            .collect();

        let mut resp = Map::new();
        if multi_project {
            let names: Vec<String> = target_projects.iter().map(|p| p.name.clone()).collect();
            resp.insert("projects".to_string(), json!(names));
        } else if let Some(first) = target_projects.first() {
            resp.insert("project".to_string(), Value::String(first.name.clone()));
        }
        if modes.len() == 1 {
            resp.insert("mode".to_string(), Value::String(modes[0].clone()));
        } else if !modes.is_empty() {
            resp.insert("modes".to_string(), json!(modes));
        }
        insert_non_empty_strings(&mut resp, "warnings", &all_warnings);
        resp.insert("total_count".to_string(), json!(total_count));
        if offset > 0 {
            resp.insert("offset".to_string(), json!(offset));
        }
        if has_more {
            resp.insert("has_more".to_string(), Value::Bool(true));
        }
        resp.insert("hits".to_string(), Value::Array(hit_values));
        Ok(tool_ok_json(&Value::Object(resp)))
    }

    fn handle_get_active_constraints(
        &self,
        project_arg: Option<&str>,
        args: &JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let project = match self.resolve_target_project(project_arg) {
            Ok(p) => p,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };
        let loaded = match load_project_adrs(&project) {
            Ok(l) => l,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };
        let paths: Vec<String> = args
            .get("paths")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let tags: Vec<String> = args
            .get("tags")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|v| (v as usize).clamp(1, 100))
            .unwrap_or(50);
        let offset = args
            .get("offset")
            .and_then(Value::as_u64)
            .map(|v| v as usize)
            .unwrap_or(0);

        let all = get_active_constraints(&loaded.documents, &paths, &tags);
        let total_count = all.len();
        let page: Vec<Value> = all
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|c| serde_json::to_value(c).unwrap_or(Value::Null))
            .collect();
        let has_more = offset.saturating_add(page.len()) < total_count;

        let mut resp = Map::new();
        resp.insert("project".to_string(), Value::String(project.name));
        resp.insert("total_count".to_string(), json!(total_count));
        if offset > 0 {
            resp.insert("offset".to_string(), json!(offset));
        }
        if has_more {
            resp.insert("has_more".to_string(), Value::Bool(true));
        }
        resp.insert("constraints".to_string(), Value::Array(page));
        Ok(tool_ok_json(&Value::Object(resp)))
    }

    fn handle_get_relevant_adrs_for_diff(
        &self,
        project_arg: Option<&str>,
        args: &JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let project = match self.resolve_target_project(project_arg) {
            Ok(p) => p,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };
        let loaded = match load_project_adrs(&project) {
            Ok(l) => l,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };

        let explicit_paths: Vec<String> = args
            .get("paths")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().replace('\\', "/"))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let changed_paths = if !explicit_paths.is_empty() {
            explicit_paths
        } else {
            let base_ref = args.get("base_ref").and_then(Value::as_str);
            match collect_git_changed_paths(&project.root, base_ref) {
                Ok(p) => p,
                Err(e) => return Ok(tool_err(&e.to_string())),
            }
        };

        let store = self.sync_store_for(&project).ok();
        let matches = match check_relevant_adrs_for_paths(
            &project,
            &loaded.documents,
            store.as_ref(),
            &changed_paths,
        ) {
            Ok(m) => m,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };

        let mut resp = Map::new();
        resp.insert("project".to_string(), Value::String(project.name));
        insert_non_empty_strings(&mut resp, "changed_paths", &changed_paths);
        resp.insert("relevant_adrs".to_string(), json!(matches));
        Ok(tool_ok_json(&Value::Object(resp)))
    }

    fn handle_verify_adrs(
        &self,
        project_arg: Option<&str>,
        args: &JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let project = match self.resolve_target_project(project_arg) {
            Ok(p) => p,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };
        let base_ref = args
            .get("base_ref")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let diff_only = args
            .get("diff_only")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || base_ref.is_some();
        let adr_ids: Vec<String> = args
            .get("ids")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let include_proposed = args
            .get("include_proposed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let max_matches = args
            .get("max_matches_per_check")
            .and_then(Value::as_u64)
            .map(|v| (v as usize).clamp(1, 100))
            .unwrap_or(10);

        let opts = VerifyOptions {
            diff_only,
            base_ref,
            changed_paths: None,
            adr_ids,
            include_proposed,
            max_matches_per_check: Some(max_matches),
        };
        let report = match verify_project(&project, &opts) {
            Ok(r) => r,
            Err(e) => return Ok(tool_err(&e.to_string())),
        };

        let fmt = args
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("json");
        match fmt {
            "human" => Ok(tool_ok_text(report.format_human())),
            "sarif" => Ok(tool_ok_text(report.format_sarif())),
            _ => {
                let mut val = serde_json::to_value(&report).unwrap_or(Value::Null);
                if report.findings.is_empty()
                    && let Some(obj) = val.as_object_mut()
                {
                    obj.remove("changed_paths");
                }
                Ok(tool_ok_json(&val))
            }
        }
    }
}

impl ServerHandler for AdrMcpServer {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .enable_prompts()
            .build();
        let mut info = InitializeResult::new(capabilities)
            .with_instructions(
                "adrust-mcp indexes, searches, graphs, validates, verifies, and authors strict MADR ADRs scoped per project. Use get_adr (returns frontmatter + Decision Outcome by default; pass sections or full_text=true for more) and verify_adrs to enforce declarative fitness checks.",
            );
        info.server_info = Implementation::new("adrust-mcp", adrust_core::version());
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        Ok(ListToolsResult::with_all_items(self.build_tool_list()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.build_tool_list()
            .into_iter()
            .find(|t| t.name.as_ref() == name)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let args = request.arguments.unwrap_or_default();
        let result = self.dispatch_tool(request.name.as_ref(), &args).await?;
        Ok(CallToolResponse::Complete(result))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let proj = &self.default_project;
        let mut resources = vec![
            make_resource(
                format!("adr://{}/list", proj.name),
                "ADR List".to_string(),
                "JSON index of ADRs in the active project".to_string(),
                "application/json",
            ),
            make_resource(
                format!("adr://{}/graph", proj.name),
                "ADR Relationship Graph".to_string(),
                "JSON relationship graph of the active project".to_string(),
                "application/json",
            ),
            make_resource(
                format!("adr://{}/template", proj.name),
                "MADR Template".to_string(),
                "Canonical strict YAML + MADR ADR template".to_string(),
                "text/markdown",
            ),
        ];

        if let Ok(loaded) = load_project_adrs(proj) {
            for doc in loaded.documents {
                resources.push(make_resource(
                    format!("adr://{}/{}", proj.name, doc.frontmatter.id),
                    format!("{}: {}", doc.frontmatter.id, doc.frontmatter.title),
                    format!("Status: {}", doc.frontmatter.status),
                    "text/markdown",
                ));
            }
        }

        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        let mut tpl = ResourceTemplate::new("adr://{project}/{id}", "ADR Document");
        tpl.description = Some(
            "Read an ADR Markdown document or special endpoint (list, graph, template) from a project."
                .to_string(),
        );
        tpl.mime_type = Some("text/markdown".to_string());
        Ok(ListResourceTemplatesResult::with_all_items(vec![tpl]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let uri = request.uri;
        let Some(rest) = uri.strip_prefix("adr://") else {
            return Err(McpError::invalid_params(
                format!(
                    "unsupported resource URI '{}': expected adr://<project>/<target>",
                    uri
                ),
                None,
            ));
        };
        let Some((proj_name, target)) = rest.split_once('/') else {
            return Err(McpError::invalid_params(
                format!("malformed resource URI '{}'", uri),
                None,
            ));
        };

        let proj = self
            .resolve_target_project(Some(proj_name))
            .map_err(|e| McpError::invalid_params(e.to_string(), None))?;

        let (mime, text) = match target {
            "list" => {
                let loaded = load_project_adrs(&proj)
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?;
                let list: Vec<Value> = loaded
                    .documents
                    .iter()
                    .map(|d| {
                        json!({
                            "id": d.frontmatter.id,
                            "title": d.frontmatter.title,
                            "status": d.frontmatter.status,
                            "date": d.frontmatter.date,
                            "path": rel_path(&proj, &d.path)
                        })
                    })
                    .collect();
                (
                    "application/json",
                    serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string()),
                )
            }
            "graph" => {
                let loaded = load_project_adrs(&proj)
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?;
                let graph = AdrGraph::build(&proj.name, &loaded.documents);
                let filtered = graph.filter_subgraph(&GraphFilter::default());
                (
                    "application/json",
                    serde_json::to_string(&filtered.export_compact_json())
                        .unwrap_or_else(|_| "{}".to_string()),
                )
            }
            "template" => ("text/markdown", render_madr_template(&proj.config.naming)),
            adr_id => {
                if !is_safe_adr_id_token(adr_id) {
                    return Err(McpError::invalid_params(
                        format!("invalid ADR resource identifier '{}'", adr_id),
                        None,
                    ));
                }
                let loaded = load_project_adrs(&proj)
                    .map_err(|e| McpError::internal_error(e.to_string(), None))?;
                let Some(doc) = loaded.documents.iter().find(|d| d.frontmatter.id == adr_id) else {
                    return Err(McpError::resource_not_found(
                        format!("ADR '{}' not found in project '{}'", adr_id, proj.name),
                        None,
                    ));
                };
                ("text/markdown", doc.raw_content.clone())
            }
        };

        let content = ResourceContents::TextResourceContents {
            uri,
            mime_type: Some(mime.to_string()),
            text,
            meta: None,
        };
        Ok(ReadResourceResponse::Complete(ReadResourceResult::new(vec![
            content,
        ])))
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, McpError> {
        let prompts = vec![
            make_prompt(
                "draft-adr",
                "Search prior art and draft a strict MADR document.",
                vec![
                    PromptArgument::new("topic")
                        .with_description("Architectural decision topic")
                        .with_required(true),
                ],
            ),
            make_prompt(
                "supersede-adr",
                "Inspect target ADR + impact and draft a replacement ADR.",
                vec![
                    PromptArgument::new("adr_id")
                        .with_description("Target ADR ID to supersede (e.g. ADR-0001)")
                        .with_required(true),
                ],
            ),
            make_prompt(
                "review-adr",
                "Lint an ADR and audit consistency with accepted ADRs.",
                vec![
                    PromptArgument::new("adr_id")
                        .with_description("ADR ID to review")
                        .with_required(true),
                ],
            ),
        ];
        Ok(ListPromptsResult::with_all_items(prompts))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, McpError> {
        let args = request.arguments.unwrap_or_default();
        let prompt_text = match request.name.as_str() {
            "draft-adr" => {
                let topic = args
                    .get("topic")
                    .and_then(Value::as_str)
                    .unwrap_or("<unspecified topic>");
                format!(
                    "Draft a new Architecture Decision Record in project '{}' for topic: '{}'.\n\
                     1. Call `search_adrs` to check existing ADRs and prior art related to this topic.\n\
                     2. Call `list_adrs` with status `accepted` to verify compatibility with active constraints.\n\
                     3. Use `create_adr` with strict YAML frontmatter (`summary`, `applies_to` globs, and declarative `checks` using `forbid_pattern`/`require_pattern`/`forbid_files`/`require_files` for any invariant verifiable statically) and complete MADR sections (`Context and Problem Statement`, `Considered Options`, `Decision Outcome`, `Consequences`), wiring `depends_on` / `relates_to` links.\n\
                     4. Finish by running `lint_adrs` and `verify_adrs` (with `include_proposed: true` if still proposed) to confirm 0 errors and 0 warnings.",
                    self.default_project.name, topic
                )
            }
            "supersede-adr" => {
                let adr_id = args
                    .get("adr_id")
                    .and_then(Value::as_str)
                    .unwrap_or("ADR-0001");
                format!(
                    "Supersede {} in project '{}':\n\
                     1. Call `get_adr` for {} and `get_supersession_chain` to confirm it is not already superseded.\n\
                     2. Call `get_impact_analysis` for {} to inspect dependent and related ADRs.\n\
                     3. Call `supersede_adr` to create the replacement ADR, carrying forward or replacing `applies_to` and declarative `checks` as appropriate (use status `proposed` for review or `accepted` once finalized so {} atomically transitions to `superseded`).\n\
                     4. Run `lint_adrs` and `verify_adrs` to verify full-graph and fitness-check consistency.",
                    adr_id, self.default_project.name, adr_id, adr_id, adr_id
                )
            }
            "review-adr" => {
                let adr_id = args
                    .get("adr_id")
                    .and_then(Value::as_str)
                    .unwrap_or("ADR-0001");
                format!(
                    "Review {} in project '{}':\n\
                     1. Call `get_adr` with `full_text: true` for {} and `lint_adrs` across the project.\n\
                     2. Call `get_supersession_chain`, `get_impact_analysis`, and `verify_adrs` (`ids: [\"{}\"]`, `include_proposed: true`) to audit any declared fitness checks against the codebase.\n\
                     3. Verify the rationale, considered options, consequences, `applies_to` scope, and consistency with active accepted ADRs.",
                    adr_id, self.default_project.name, adr_id, adr_id
                )
            }
            other => {
                return Err(McpError::invalid_params(
                    format!("unknown prompt '{}'", other),
                    None,
                ));
            }
        };

        let result = GetPromptResult::new(vec![PromptMessage::new_text(Role::User, prompt_text)]);
        Ok(GetPromptResponse::Complete(result))
    }
}

/// Build progressive-disclosure payload for a single ADR (ADR-0009):
/// - Default: frontmatter + Decision Outcome + available_sections + non-empty inline_links (no body/raw_content/soft_mentions)
/// - `sections: [...]`: frontmatter + only matching `##` sections + available_sections + non-empty inline_links
/// - `full_text: true`: frontmatter + single Markdown `body` (no duplicated YAML or sections array) + non-empty inline_links & soft_mentions
fn build_adr_view(
    project: &ResolvedProject,
    doc: &AdrDocument,
    full_text: bool,
    requested_sections: &[String],
) -> Map<String, Value> {
    let mut obj = Map::new();
    obj.insert("path".to_string(), Value::String(rel_path(project, &doc.path)));
    obj.insert(
        "frontmatter".to_string(),
        serde_json::to_value(&doc.frontmatter).unwrap_or(Value::Null),
    );

    let headings: Vec<String> = doc.sections.iter().map(|s| s.heading.clone()).collect();
    if !headings.is_empty() {
        obj.insert("available_sections".to_string(), json!(headings));
    }

    if full_text {
        obj.insert(
            "body".to_string(),
            Value::String(doc.body.trim_start_matches(['\r', '\n']).to_string()),
        );
    } else if !requested_sections.is_empty() {
        let matched = extract_requested_sections(doc, requested_sections);
        obj.insert("sections".to_string(), Value::Object(matched));
    } else if let Some(decision) = doc
        .sections
        .iter()
        .find(|s| s.heading.eq_ignore_ascii_case("Decision Outcome"))
        .map(|s| s.content.trim())
        .filter(|s| !s.is_empty())
    {
        obj.insert(
            "decision_outcome".to_string(),
            Value::String(decision.to_string()),
        );
    }

    if !doc.inline_links.is_empty() {
        let links: Vec<Value> = doc
            .inline_links
            .iter()
            .map(|l| {
                let mut m = Map::new();
                m.insert("target".to_string(), Value::String(l.target.clone()));
                if let Some(id) = &l.resolved_id {
                    m.insert("resolved_id".to_string(), Value::String(id.clone()));
                }
                Value::Object(m)
            })
            .collect();
        obj.insert("inline_links".to_string(), Value::Array(links));
    }

    if full_text && !doc.soft_mentions.is_empty() {
        let mut mentions: Vec<String> = doc
            .soft_mentions
            .iter()
            .map(|m| m.adr_id.clone())
            .collect();
        mentions.sort();
        mentions.dedup();
        obj.insert("soft_mentions".to_string(), json!(mentions));
    }

    obj
}

fn extract_requested_sections(
    doc: &AdrDocument,
    requested_sections: &[String],
) -> Map<String, Value> {
    let mut out = Map::new();
    for sec in &doc.sections {
        if requested_sections
            .iter()
            .any(|req| sec.heading.eq_ignore_ascii_case(req))
        {
            out.insert(
                sec.heading.clone(),
                Value::String(sec.content.trim().to_string()),
            );
        }
    }
    out
}

fn compact_lint_json(project: &ResolvedProject, report: &LintReport) -> Value {
    let mut obj = Map::new();
    obj.insert("ok".to_string(), Value::Bool(!report.has_errors()));
    obj.insert("project".to_string(), Value::String(report.project.clone()));
    obj.insert("adr_count".to_string(), json!(report.adr_count));
    obj.insert("errors".to_string(), json!(report.error_count));
    obj.insert("warnings".to_string(), json!(report.warning_count));

    if !report.diagnostics.is_empty() {
        let diags: Vec<Value> = report
            .diagnostics
            .iter()
            .map(|d| {
                let mut item = Map::new();
                item.insert("code".to_string(), Value::String(d.code.clone()));
                item.insert(
                    "severity".to_string(),
                    Value::String(d.severity.as_str().to_string()),
                );
                if let Some(id) = &d.adr_id {
                    item.insert("adr_id".to_string(), Value::String(id.clone()));
                }
                item.insert("path".to_string(), Value::String(rel_path(project, &d.path)));
                if let Some(line) = d.line {
                    item.insert("line".to_string(), json!(line));
                }
                item.insert("message".to_string(), Value::String(d.message.clone()));
                Value::Object(item)
            })
            .collect();
        obj.insert("diagnostics".to_string(), Value::Array(diags));
    }

    Value::Object(obj)
}

fn compact_author_result(project: &ResolvedProject, res: &AuthorResult) -> Value {
    let mut obj = Map::new();
    obj.insert("adr_id".to_string(), Value::String(res.adr_id.clone()));
    obj.insert("path".to_string(), Value::String(rel_path(project, &res.path)));
    let mod_files: Vec<String> = res
        .modified_files
        .iter()
        .map(|p| rel_path(project, p))
        .collect();
    if mod_files.len() > 1 {
        obj.insert("modified_files".to_string(), json!(mod_files));
    }
    if !res.lint.has_errors() && res.lint.warning_count == 0 {
        obj.insert("lint_ok".to_string(), Value::Bool(true));
    } else {
        let warnings: Vec<Value> = res
            .lint
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .map(|d| {
                json!({
                    "code": d.code,
                    "path": rel_path(project, &d.path),
                    "message": d.message
                })
            })
            .collect();
        obj.insert("lint_ok".to_string(), Value::Bool(!res.lint.has_errors()));
        if !warnings.is_empty() {
            obj.insert("warnings".to_string(), Value::Array(warnings));
        }
    }
    Value::Object(obj)
}

fn rel_path(project: &ResolvedProject, path: &Path) -> String {
    if let Ok(stripped) = path.strip_prefix(&project.root) {
        return stripped.to_string_lossy().replace('\\', "/");
    }
    if let (Ok(canon_root), Ok(canon_path)) =
        (std::fs::canonicalize(&project.root), std::fs::canonicalize(path))
        && let Ok(stripped) = canon_path.strip_prefix(&canon_root)
    {
        return stripped.to_string_lossy().replace('\\', "/");
    }
    path.to_string_lossy().replace('\\', "/")
}

fn is_safe_adr_id_token(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains("..")
}

fn insert_non_empty_strings(obj: &mut Map<String, Value>, key: &str, items: &[String]) {
    if !items.is_empty() {
        obj.insert(key.to_string(), json!(items));
    }
}

fn make_tool(name: &'static str, description: &'static str, schema: Value) -> Tool {
    let schema_obj = match schema {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    };
    Tool::new(
        Cow::Borrowed(name),
        Cow::Borrowed(description),
        Arc::new(schema_obj),
    )
}

fn make_resource(uri: String, name: String, desc: String, mime: &str) -> Resource {
    let mut r = Resource::new(uri, name);
    r.description = Some(desc);
    r.mime_type = Some(mime.to_string());
    r
}

fn make_prompt(name: &str, desc: &str, arguments: Vec<PromptArgument>) -> Prompt {
    Prompt::new(name, Some(desc), Some(arguments))
}

/// Minified compact JSON for MCP tool responses (ADR-0009).
fn tool_ok_json(val: &Value) -> CallToolResult {
    let text = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_string());
    CallToolResult::success(vec![ContentBlock::text(text)])
}

fn tool_ok_text(text: String) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text)])
}

fn tool_err(message: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.to_string())])
}

/// Spawn background SQLite sync, filesystem watcher, and optional async embedding worker (ADR-0004).
fn spawn_background_sync_worker(project: ResolvedProject) {
    tokio::spawn(async move {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(8);
        let _watcher = watch_adr_dir(&project.adr_dir, tx.clone()).ok();

        // Trigger initial sync immediately on startup.
        let _ = tx.send(()).await;

        while rx.recv().await.is_some() {
            // Debounce bursty filesystem writes.
            tokio::time::sleep(Duration::from_millis(200)).await;
            while rx.try_recv().is_ok() {}

            if let Ok(loaded) = load_project_adrs(&project)
                && let Ok(mut store) = ProjectStore::open(&project.cache_db_path)
            {
                let _ = store.sync_project(&project, &loaded);
                if project.config.embeddings.enabled {
                    let _ = store.sync_embeddings(&project, &loaded.documents).await;
                }
            }
        }
    });
}

pub async fn serve_stdio(server: AdrMcpServer) -> Result<(), AdrError> {
    spawn_background_sync_worker(server.default_project.clone());
    let running = server
        .serve(rmcp::transport::io::stdio())
        .await
        .map_err(|e| AdrError::Hook(format!("MCP stdio server error: {}", e)))?;
    let _ = running.waiting().await;
    Ok(())
}

/// Run Streamable HTTP MCP server strictly bound to loopback (`127.0.0.1` / `::1`) per ADR-0005.
pub async fn serve_http(server: AdrMcpServer, bind_addr: SocketAddr) -> Result<(), AdrError> {
    if !bind_addr.ip().is_loopback() {
        return Err(AdrError::Config(format!(
            "refusing to bind --http to non-loopback address '{}': ADR-0005 restricts HTTP transport strictly to 127.0.0.1 / ::1",
            bind_addr
        )));
    }

    spawn_background_sync_worker(server.default_project.clone());

    let factory_server = server.clone();
    let mcp_service = StreamableHttpService::new(
        move || Ok(factory_server.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );

    let router = Router::new().route_service("/mcp", any_service(mcp_service));
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    eprintln!(
        "adrust-mcp Streamable HTTP server listening on http://{}/mcp (read_only={})",
        bind_addr, server.read_only
    );
    axum::serve(listener, router).await?;
    Ok(())
}
