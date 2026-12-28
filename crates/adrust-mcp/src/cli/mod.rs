use crate::hooks::{
    AgentKind, CommandMode, HookEvent, SetupOptions, extract_cwd_from_payload, install_hooks,
    install_mcp, record_adr_touched, run_hook, status_all, uninstall_hooks, uninstall_mcp,
};
use crate::mcp::{AdrMcpServer, serve_http, serve_stdio};
use adrust_core::author::{CreateAdrRequest, create_adr};
use adrust_core::config::{
    ResolvedProject, UserConfig, load_user_config, resolve_named_project, resolve_project,
    save_user_config,
};
use adrust_core::constraints::{check_relevant_adrs_for_paths, collect_git_changed_paths};
use adrust_core::embeddings::EmbeddingClient;
use adrust_core::error::AdrError;
use adrust_core::fixer::fix_project;
use adrust_core::graph::{AdrGraph, ExportFormat};
use adrust_core::linter::lint_project;
use adrust_core::model::AdrStatus;
use adrust_core::parser::load_project_adrs;
use adrust_core::store::{ProjectStore, SearchFilter};
use adrust_core::verify::{VerifyOptions, verify_project};
use clap::{Arg, ArgAction, ArgMatches, Command};
use std::io::Read;
use std::net::SocketAddr;
use std::path::PathBuf;

/// Plain `clap` builder CLI (no `derive` proc-macro feature per ADR-0007).
pub fn build_cli() -> Command {
    Command::new("adrust-mcp")
        .version(adrust_core::version())
        .about("MCP server, strict linter, graph engine, and agent hook runner for ADRs")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(
            Arg::new("root")
                .long("root")
                .global(true)
                .value_name("PATH")
                .help("Project root directory (defaults to auto-discovered root from cwd)"),
        )
        .subcommand(
            Command::new("serve")
                .about("Run the MCP server over stdio (default) or loopback-only Streamable HTTP")
                .arg(
                    Arg::new("http")
                        .long("http")
                        .value_name("127.0.0.1:PORT")
                        .help("Serve Streamable HTTP strictly on a loopback address"),
                )
                .arg(
                    Arg::new("read-only")
                        .long("read-only")
                        .action(ArgAction::SetTrue)
                        .help("Disable all write/authoring MCP tools"),
                ),
        )
        .subcommand(
            Command::new("lint")
                .about("Validate all ADRs in a project against strict frontmatter, MADR, and graph rules")
                .arg(Arg::new("project").long("project").value_name("NAME"))
                .arg(
                    Arg::new("fix")
                        .long("fix")
                        .action(ArgAction::SetTrue)
                        .help("Apply safe deterministic structural auto-fixes before linting"),
                )
                .arg(
                    Arg::new("format")
                        .long("format")
                        .default_value("human")
                        .value_name("human|json|sarif"),
                ),
        )
        .subcommand(
            Command::new("graph")
                .about("Inspect and export the ADR relationship graph")
                .arg(Arg::new("project").long("project").value_name("NAME"))
                .arg(
                    Arg::new("format")
                        .long("format")
                        .default_value("mermaid")
                        .value_name("json|mermaid|dot"),
                )
                .arg(
                    Arg::new("lineage")
                        .long("lineage")
                        .value_name("ADR-ID")
                        .help("Show supersession chain and active successor(s) for an ADR"),
                )
                .arg(
                    Arg::new("impact")
                        .long("impact")
                        .value_name("ADR-ID")
                        .help("Show downstream impact analysis for an ADR"),
                )
                .arg(
                    Arg::new("orphans")
                        .long("orphans")
                        .action(ArgAction::SetTrue)
                        .help("List orphan ADRs with no structural relationships"),
                ),
        )
        .subcommand(
            Command::new("search")
                .about("Search project ADRs via SQLite FTS5 + opt-in hybrid RRF embeddings")
                .arg(Arg::new("query").value_name("QUERY"))
                .arg(Arg::new("project").long("project").value_name("NAME"))
                .arg(
                    Arg::new("projects")
                        .long("projects")
                        .value_name("A,B")
                        .help("Explicit comma-separated projects for cross-project search"),
                )
                .arg(Arg::new("status").long("status").value_name("STATUS"))
                .arg(
                    Arg::new("tag")
                        .long("tag")
                        .action(ArgAction::Append)
                        .value_name("TAG"),
                )
                .arg(Arg::new("decider").long("decider").value_name("NAME"))
                .arg(Arg::new("limit").long("limit").default_value("20"))
                .arg(
                    Arg::new("json")
                        .long("json")
                        .action(ArgAction::SetTrue),
                ),
        )
        .subcommand(
            Command::new("new")
                .about("Allocate the next ADR ID and create a new strict MADR document")
                .arg(Arg::new("title").required(true).value_name("TITLE"))
                .arg(Arg::new("project").long("project").value_name("NAME"))
                .arg(Arg::new("status").long("status").default_value("proposed"))
                .arg(Arg::new("summary").long("summary").value_name("TEXT"))
                .arg(Arg::new("applies-to").long("applies-to").action(ArgAction::Append).value_name("GLOB"))
                .arg(Arg::new("decider").long("decider").action(ArgAction::Append))
                .arg(Arg::new("tag").long("tag").action(ArgAction::Append))
                .arg(Arg::new("supersedes").long("supersedes").action(ArgAction::Append))
                .arg(Arg::new("relates-to").long("relates-to").action(ArgAction::Append))
                .arg(Arg::new("depends-on").long("depends-on").action(ArgAction::Append)),
        )
        .subcommand(
            Command::new("check")
                .about("Surface accepted ADRs relevant to changed git paths (applies_to globs + FTS5)")
                .arg(Arg::new("project").long("project").value_name("NAME"))
                .arg(
                    Arg::new("diff")
                        .long("diff")
                        .action(ArgAction::SetTrue)
                        .help("Check working tree + unpushed git changes"),
                )
                .arg(
                    Arg::new("base")
                        .long("base")
                        .value_name("GIT_REF")
                        .help("Compare against an explicit git base ref (e.g. origin/main)"),
                )
                .arg(
                    Arg::new("path")
                        .long("path")
                        .action(ArgAction::Append)
                        .value_name("PATH")
                        .help("Check explicit repo-relative path(s) instead of git diff"),
                )
                .arg(
                    Arg::new("json")
                        .long("json")
                        .action(ArgAction::SetTrue),
                ),
        )
        .subcommand(
            Command::new("verify")
                .about("Enforce declarative architectural fitness checks and dead applies_to globs (CI gate)")
                .arg(Arg::new("project").long("project").value_name("NAME"))
                .arg(
                    Arg::new("diff")
                        .long("diff")
                        .action(ArgAction::SetTrue)
                        .help("ADR-scoped full evaluation for ADRs touched by git working tree + unpushed commits"),
                )
                .arg(
                    Arg::new("base")
                        .long("base")
                        .value_name("GIT_REF")
                        .help("Compare git diff against an explicit base ref (e.g. origin/main); implies --diff"),
                )
                .arg(
                    Arg::new("id")
                        .long("id")
                        .action(ArgAction::Append)
                        .value_name("ADR-ID")
                        .help("Verify only the specified ADR ID(s)"),
                )
                .arg(
                    Arg::new("include-proposed")
                        .long("include-proposed")
                        .action(ArgAction::SetTrue)
                        .help("Also evaluate checks on proposed ADRs"),
                )
                .arg(
                    Arg::new("deny-warnings")
                        .long("deny-warnings")
                        .action(ArgAction::SetTrue)
                        .help("Exit non-zero if any warnings are reported"),
                )
                .arg(
                    Arg::new("format")
                        .long("format")
                        .default_value("human")
                        .value_name("human|json|sarif"),
                ),
        )
        .subcommand(
            Command::new("index")
                .about("Synchronize or rebuild the per-project SQLite cache and optional embeddings")
                .arg(Arg::new("project").long("project").value_name("NAME"))
                .arg(
                    Arg::new("rebuild")
                        .long("rebuild")
                        .action(ArgAction::SetTrue)
                        .help("Delete and rebuild the SQLite cache from scratch"),
                )
                .arg(
                    Arg::new("embed")
                        .long("embed")
                        .action(ArgAction::SetTrue)
                        .help("Sync embeddings via configured OpenAI-compatible/Ollama endpoint"),
                ),
        )
        .subcommand(
            Command::new("projects")
                .about("Manage registered named projects in ~/.config/adrust/config.toml")
                .subcommand_required(true)
                .subcommand(Command::new("list").about("List active and registered projects"))
                .subcommand(
                    Command::new("register")
                        .about("Register a named project path")
                        .arg(Arg::new("name").required(true))
                        .arg(Arg::new("path").required(true)),
                )
                .subcommand(
                    Command::new("unregister")
                        .about("Remove a named project from the user registry")
                        .arg(Arg::new("name").required(true)),
                ),
        )
        .subcommand(build_setup_command("setup", "Install both hooks and MCP server registration for Claude Code, Gemini CLI, Codex, and Antigravity CLI"))
        .subcommand(
            Command::new("hooks")
                .about("Install, uninstall, or inspect agent hooks")
                .subcommand_required(true)
                .subcommand(build_setup_command("install", "Install agent hooks"))
                .subcommand(build_agent_scope_command("uninstall", "Uninstall adrust-mcp hooks"))
                .subcommand(build_agent_scope_command("status", "Show hook and MCP registration status")),
        )
        .subcommand(
            Command::new("mcp")
                .about("Install, uninstall, or inspect MCP server configuration")
                .subcommand_required(true)
                .subcommand(build_setup_command("install", "Register adrust-mcp as an MCP server"))
                .subcommand(build_agent_scope_command("uninstall", "Remove adrust-mcp MCP server registration"))
                .subcommand(build_agent_scope_command("status", "Show MCP and hook registration status")),
        )
        .subcommand(
            Command::new("hook")
                .about("Execute an offline Claude Code / Gemini CLI / Codex / Antigravity hook handler")
                .arg(
                    Arg::new("agent")
                        .long("agent")
                        .required(true)
                        .value_name("claude|gemini|codex|antigravity"),
                )
                .arg(
                    Arg::new("event")
                        .long("event")
                        .required(true)
                        .value_name("stop|post-tool|pre-tool|session-start"),
                )
                .arg(
                    Arg::new("all")
                        .long("all")
                        .action(ArgAction::SetTrue)
                        .help("Always lint all ADRs regardless of git dirty state"),
                ),
        )
}

fn build_setup_command(name: &'static str, about: &'static str) -> Command {
    Command::new(name)
        .about(about)
        .arg(
            Arg::new("agent")
                .long("agent")
                .default_value("all")
                .value_name("claude|gemini|codex|antigravity|all"),
        )
        .arg(
            Arg::new("global")
                .long("global")
                .action(ArgAction::SetTrue)
                .help("Write to user-global agent config directories instead of project-level"),
        )
        .arg(
            Arg::new("bin")
                .long("bin")
                .value_name("PATH")
                .help("Explicit adrust-mcp binary path instead of PATH lookup"),
        )
        .arg(
            Arg::new("docker")
                .long("docker")
                .value_name("IMAGE")
                .help("Invoke adrust-mcp via `docker run --rm -i ... <IMAGE>`"),
        )
        .arg(
            Arg::new("no-post-tool")
                .long("no-post-tool")
                .action(ArgAction::SetTrue)
                .help("Skip installing the non-blocking PostToolUse/AfterTool hook"),
        )
}

fn build_agent_scope_command(name: &'static str, about: &'static str) -> Command {
    Command::new(name)
        .about(about)
        .arg(
            Arg::new("agent")
                .long("agent")
                .default_value("all")
                .value_name("claude|gemini|codex|antigravity|all"),
        )
        .arg(
            Arg::new("global")
                .long("global")
                .action(ArgAction::SetTrue),
        )
}

pub async fn execute(matches: ArgMatches) -> i32 {
    match execute_inner(matches).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {}", err);
            1
        }
    }
}

async fn execute_inner(matches: ArgMatches) -> Result<i32, AdrError> {
    let root_hint = match matches.get_one::<String>("root") {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir()?,
    };
    let mut user_config = load_user_config()?;
    let default_project = resolve_project(&root_hint, &user_config)?;

    let Some((sub_name, sub_matches)) = matches.subcommand() else {
        return Ok(1);
    };

    match sub_name {
        "serve" => {
            let read_only = sub_matches.get_flag("read-only");
            let server = AdrMcpServer::new(default_project, user_config, read_only);
            if let Some(http_addr_str) = sub_matches.get_one::<String>("http") {
                let addr: SocketAddr = http_addr_str.parse().map_err(|e| {
                    AdrError::Config(format!("invalid --http address '{}': {}", http_addr_str, e))
                })?;
                serve_http(server, addr).await?;
            } else {
                serve_stdio(server).await?;
            }
            Ok(0)
        }

        "lint" => {
            let proj = pick_project(sub_matches, &default_project, &user_config)?;
            if sub_matches.get_flag("fix") {
                let summary = fix_project(&proj)?;
                if !summary.actions.is_empty() {
                    record_adr_touched(&proj);
                    for action in &summary.actions {
                        eprintln!("fixed: {}", action);
                    }
                }
            }
            let report = lint_project(&proj, &user_config)?;
            let fmt = sub_matches
                .get_one::<String>("format")
                .map(String::as_str)
                .unwrap_or("human");
            let output = match fmt {
                "json" => report.format_json(),
                "sarif" => report.format_sarif(),
                _ => report.format_human(),
            };
            println!("{}", output);
            if report.has_errors() { Ok(1) } else { Ok(0) }
        }

        "graph" => {
            let proj = pick_project(sub_matches, &default_project, &user_config)?;
            let loaded = load_project_adrs(&proj)?;
            let graph = AdrGraph::build(&proj.name, &loaded.documents);

            if let Some(id) = sub_matches.get_one::<String>("lineage") {
                let chain = graph
                    .supersession_chain(id)
                    .ok_or_else(|| AdrError::NotFound(format!("ADR '{}' not found", id)))?;
                println!("{}", serde_json::to_string_pretty(&chain)?);
                return Ok(0);
            }
            if let Some(id) = sub_matches.get_one::<String>("impact") {
                let impact = graph
                    .impact_analysis(id)
                    .ok_or_else(|| AdrError::NotFound(format!("ADR '{}' not found", id)))?;
                println!("{}", serde_json::to_string_pretty(&impact)?);
                return Ok(0);
            }
            if sub_matches.get_flag("orphans") {
                println!("{}", serde_json::to_string_pretty(&graph.find_orphans())?);
                return Ok(0);
            }

            let fmt_str = sub_matches
                .get_one::<String>("format")
                .map(String::as_str)
                .unwrap_or("mermaid");
            let fmt = ExportFormat::parse(fmt_str)
                .ok_or_else(|| AdrError::Config(format!("invalid graph format '{}'", fmt_str)))?;
            print!("{}", graph.export(fmt));
            Ok(0)
        }

        "search" => {
            let mut target_projects: Vec<ResolvedProject> = Vec::new();
            if let Some(list_str) = sub_matches.get_one::<String>("projects") {
                for name in list_str.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    target_projects.push(resolve_named_project(
                        name,
                        &default_project,
                        &user_config,
                    )?);
                }
            }
            if target_projects.is_empty() {
                target_projects.push(pick_project(sub_matches, &default_project, &user_config)?);
            }

            let status = match sub_matches.get_one::<String>("status") {
                Some(s) => Some(
                    AdrStatus::parse(s)
                        .ok_or_else(|| AdrError::Config(format!("invalid status '{}'", s)))?,
                ),
                None => None,
            };
            let tags: Vec<String> = sub_matches
                .get_many::<String>("tag")
                .map(|vals| vals.cloned().collect())
                .unwrap_or_default();
            let limit: usize = sub_matches
                .get_one::<String>("limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(20);

            let filter = SearchFilter {
                query: sub_matches.get_one::<String>("query").cloned(),
                status,
                tags,
                decider: sub_matches.get_one::<String>("decider").cloned(),
                limit,
                ..SearchFilter::default()
            };

            let mut all_hits = Vec::new();
            let mut all_warnings = Vec::new();
            for proj in &target_projects {
                let loaded = load_project_adrs(proj)?;
                let mut store = ProjectStore::open(&proj.cache_db_path)?;
                store.sync_project(proj, &loaded)?;

                let mut query_vec = None;
                let mut warnings = Vec::new();
                if proj.config.embeddings.enabled
                    && let Some(q) = filter.query.as_deref().filter(|s| !s.trim().is_empty())
                    && let Ok(client) = EmbeddingClient::from_config(&proj.config.embeddings)
                {
                    match client.embed_texts(&[q.to_string()]).await {
                        Ok(mut vecs) if !vecs.is_empty() => query_vec = Some(vecs.remove(0)),
                        Ok(_) => {}
                        Err(e) => warnings.push(format!("fallback to FTS5: {}", e)),
                    }
                }

                let resp = store.search_hybrid(
                    &proj.name,
                    &filter,
                    query_vec.as_deref(),
                    &proj.config.embeddings.model,
                    warnings,
                )?;
                all_warnings.extend(resp.warnings);
                all_hits.extend(resp.hits);
            }

            all_hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
            all_hits.truncate(limit);

            if sub_matches.get_flag("json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "warnings": all_warnings,
                        "hits": all_hits
                    }))?
                );
            } else {
                for w in &all_warnings {
                    eprintln!("warning: {}", w);
                }
                if all_hits.is_empty() {
                    println!("No matching ADRs found.");
                } else {
                    for hit in &all_hits {
                        println!(
                            "[{}] {} ({}) — {} [{}]",
                            hit.project,
                            hit.id,
                            hit.status,
                            hit.title,
                            hit.path.display()
                        );
                    }
                }
            }
            Ok(0)
        }

        "new" => {
            let proj = pick_project(sub_matches, &default_project, &user_config)?;
            let title = sub_matches
                .get_one::<String>("title")
                .cloned()
                .unwrap_or_default();
            let status_str = sub_matches
                .get_one::<String>("status")
                .map(String::as_str)
                .unwrap_or("proposed");
            let status = AdrStatus::parse(status_str)
                .ok_or_else(|| AdrError::Config(format!("invalid status '{}'", status_str)))?;

            let req = CreateAdrRequest {
                title,
                status: Some(status),
                summary: sub_matches.get_one::<String>("summary").cloned(),
                applies_to: collect_many(sub_matches, "applies-to"),
                deciders: collect_many(sub_matches, "decider"),
                tags: collect_many(sub_matches, "tag"),
                supersedes: collect_many(sub_matches, "supersedes"),
                relates_to: collect_many(sub_matches, "relates-to"),
                depends_on: collect_many(sub_matches, "depends-on"),
                ..CreateAdrRequest::default()
            };

            let loaded = load_project_adrs(&proj)?;
            let mut store = ProjectStore::open(&proj.cache_db_path)?;
            store.sync_project(&proj, &loaded)?;
            let max_num = store.max_adr_number()?;

            let result = create_adr(&proj, &user_config, max_num, &req)?;
            record_adr_touched(&proj);
            println!("Created {} at {}", result.adr_id, result.path.display());
            Ok(0)
        }

        "check" => {
            let proj = pick_project(sub_matches, &default_project, &user_config)?;
            let loaded = load_project_adrs(&proj)?;
            let explicit_paths = collect_many(sub_matches, "path");
            let changed_paths = if !explicit_paths.is_empty() {
                explicit_paths
            } else {
                let base_ref = sub_matches.get_one::<String>("base").map(String::as_str);
                collect_git_changed_paths(&proj.root, base_ref)?
            };

            let mut store = ProjectStore::open(&proj.cache_db_path)?;
            store.sync_project(&proj, &loaded)?;
            let matches = check_relevant_adrs_for_paths(
                &proj,
                &loaded.documents,
                Some(&store),
                &changed_paths,
            )?;

            if sub_matches.get_flag("json") {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "project": proj.name,
                        "changed_paths": changed_paths,
                        "relevant_adrs": matches
                    }))?
                );
            } else if matches.is_empty() {
                println!(
                    "No active ADRs matched {} changed path(s) in project '{}'.",
                    changed_paths.len(),
                    proj.name
                );
            } else {
                println!(
                    "Relevant accepted ADRs for {} changed path(s) in '{}':",
                    changed_paths.len(),
                    proj.name
                );
                for m in &matches {
                    println!(
                        "- {} ({}) [via {}]: {}",
                        m.id,
                        m.title,
                        m.matched_by.join(", "),
                        m.summary
                    );
                }
            }
            Ok(0)
        }

        "verify" => {
            let proj = pick_project(sub_matches, &default_project, &user_config)?;
            let base_ref = sub_matches.get_one::<String>("base").cloned();
            let diff_only = sub_matches.get_flag("diff") || base_ref.is_some();
            let deny_warnings = sub_matches.get_flag("deny-warnings");
            let opts = VerifyOptions {
                diff_only,
                base_ref,
                changed_paths: None,
                adr_ids: collect_many(sub_matches, "id"),
                include_proposed: sub_matches.get_flag("include-proposed"),
                max_matches_per_check: None,
            };
            let report = verify_project(&proj, &opts)?;
            let fmt = sub_matches
                .get_one::<String>("format")
                .map(String::as_str)
                .unwrap_or("human");
            let output = match fmt {
                "json" => report.format_json(),
                "sarif" => report.format_sarif(),
                _ => report.format_human(),
            };
            println!("{}", output);
            Ok(if report.has_failures(deny_warnings) {
                1
            } else {
                0
            })
        }

        "index" => {
            let proj = pick_project(sub_matches, &default_project, &user_config)?;
            let loaded = load_project_adrs(&proj)?;
            let stats = if sub_matches.get_flag("rebuild") {
                ProjectStore::rebuild(&proj, &loaded)?
            } else {
                let mut store = ProjectStore::open(&proj.cache_db_path)?;
                store.sync_project(&proj, &loaded)?
            };
            println!(
                "Indexed project '{}' ({} total, {} updated, {} removed) at {}",
                proj.name,
                stats.total_adrs,
                stats.updated_adrs,
                stats.removed_adrs,
                proj.cache_db_path.display()
            );

            if sub_matches.get_flag("embed") {
                let mut store = ProjectStore::open(&proj.cache_db_path)?;
                let emb = store.sync_embeddings(&proj, &loaded.documents).await?;
                println!(
                    "Synced embeddings (model='{}'): {} embedded, {} cached",
                    emb.model, emb.chunks_embedded, emb.chunks_cached
                );
            }
            Ok(0)
        }

        "projects" => {
            let Some((p_sub, p_matches)) = sub_matches.subcommand() else {
                return Ok(1);
            };
            match p_sub {
                "list" => {
                    println!(
                        "Active: {} ({})",
                        default_project.name,
                        default_project.root.display()
                    );
                    for (name, path) in &user_config.projects {
                        println!("Registered: {} -> {}", name, path.display());
                    }
                    Ok(0)
                }
                "register" => {
                    let name = p_matches.get_one::<String>("name").expect("name").clone();
                    let path = PathBuf::from(p_matches.get_one::<String>("path").expect("path"));
                    let canonical = std::fs::canonicalize(&path).unwrap_or(path);
                    user_config.projects.insert(name.clone(), canonical.clone());
                    save_user_config(&user_config)?;
                    println!("Registered project '{}' -> {}", name, canonical.display());
                    Ok(0)
                }
                "unregister" => {
                    let name = p_matches.get_one::<String>("name").expect("name");
                    if user_config.projects.remove(name).is_some() {
                        save_user_config(&user_config)?;
                        println!("Unregistered project '{}'", name);
                    } else {
                        println!("Project '{}' was not registered.", name);
                    }
                    Ok(0)
                }
                _ => Ok(1),
            }
        }

        "setup" => {
            let opts = parse_setup_options(sub_matches)?;
            let hook_files = install_hooks(&default_project.root, &opts)?;
            let mcp_files = install_mcp(&default_project.root, &opts)?;
            println!("Installed hooks in:");
            for f in hook_files {
                println!("  - {}", f.display());
            }
            println!("Installed MCP server config in:");
            for f in mcp_files {
                println!("  - {}", f.display());
            }
            Ok(0)
        }

        "hooks" => {
            let Some((h_sub, h_matches)) = sub_matches.subcommand() else {
                return Ok(1);
            };
            match h_sub {
                "install" => {
                    let opts = parse_setup_options(h_matches)?;
                    let files = install_hooks(&default_project.root, &opts)?;
                    for f in files {
                        println!("Updated {}", f.display());
                    }
                    Ok(0)
                }
                "uninstall" => {
                    let agents = parse_agents_arg(h_matches)?;
                    let global = h_matches.get_flag("global");
                    let files = uninstall_hooks(&default_project.root, &agents, global)?;
                    for f in files {
                        println!("Cleaned {}", f.display());
                    }
                    Ok(0)
                }
                "status" => print_agent_status(&default_project, h_matches),
                _ => Ok(1),
            }
        }

        "mcp" => {
            let Some((m_sub, m_matches)) = sub_matches.subcommand() else {
                return Ok(1);
            };
            match m_sub {
                "install" => {
                    let opts = parse_setup_options(m_matches)?;
                    let files = install_mcp(&default_project.root, &opts)?;
                    for f in files {
                        println!("Updated {}", f.display());
                    }
                    Ok(0)
                }
                "uninstall" => {
                    let agents = parse_agents_arg(m_matches)?;
                    let global = m_matches.get_flag("global");
                    let files = uninstall_mcp(&default_project.root, &agents, global)?;
                    for f in files {
                        println!("Cleaned {}", f.display());
                    }
                    Ok(0)
                }
                "status" => print_agent_status(&default_project, m_matches),
                _ => Ok(1),
            }
        }

        "hook" => {
            let agent_str = sub_matches.get_one::<String>("agent").expect("agent");
            let event_str = sub_matches.get_one::<String>("event").expect("event");
            let agent = AgentKind::parse(agent_str)
                .ok_or_else(|| AdrError::Hook(format!("unknown agent '{}'", agent_str)))?;
            let event = HookEvent::parse(event_str)
                .ok_or_else(|| AdrError::Hook(format!("unknown hook event '{}'", event_str)))?;
            let force_all = sub_matches.get_flag("all");

            let mut stdin_buf = String::new();
            let _ = std::io::stdin().read_to_string(&mut stdin_buf);

            // For Antigravity hooks (run with cwd = `.agents/` or `~/.gemini/config/`), prefer
            // the workspace `cwd` from stdin JSON when `--root` was not explicitly provided.
            let hook_project = if agent == AgentKind::Antigravity
                && matches.get_one::<String>("root").is_none()
            {
                match extract_cwd_from_payload(&stdin_buf) {
                    Some(cwd_path) if cwd_path.exists() => {
                        resolve_project(&cwd_path, &user_config)?
                    }
                    _ => default_project.clone(),
                }
            } else {
                default_project.clone()
            };

            let outcome = run_hook(
                agent,
                event,
                &hook_project,
                &user_config,
                force_all,
                &stdin_buf,
            )?;
            // Strict stdout JSON-only contract (ADR-0006): never pollute stdout with non-JSON!
            println!("{}", outcome.stdout_json);
            if let Some(stderr_msg) = outcome.stderr_text {
                eprintln!("{}", stderr_msg);
            }
            Ok(outcome.exit_code)
        }

        _ => Ok(1),
    }
}

fn pick_project(
    matches: &ArgMatches,
    default_project: &ResolvedProject,
    user_config: &UserConfig,
) -> Result<ResolvedProject, AdrError> {
    match matches.get_one::<String>("project") {
        Some(name) => resolve_named_project(name, default_project, user_config),
        None => Ok(default_project.clone()),
    }
}

fn collect_many(matches: &ArgMatches, key: &str) -> Vec<String> {
    matches
        .get_many::<String>(key)
        .map(|vals| vals.cloned().collect())
        .unwrap_or_default()
}

fn parse_agents_arg(matches: &ArgMatches) -> Result<Vec<AgentKind>, AdrError> {
    let raw = matches
        .get_one::<String>("agent")
        .map(String::as_str)
        .unwrap_or("all");
    if raw.eq_ignore_ascii_case("all") {
        return Ok(AgentKind::all());
    }
    let mut out = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let kind = AgentKind::parse(item)
            .ok_or_else(|| AdrError::Hook(format!("unknown agent '{}'", item)))?;
        if !out.contains(&kind) {
            out.push(kind);
        }
    }
    Ok(out)
}

fn parse_setup_options(matches: &ArgMatches) -> Result<SetupOptions, AdrError> {
    let agents = parse_agents_arg(matches)?;
    let global = matches.get_flag("global");
    let include_post_tool = !matches.get_flag("no-post-tool");

    let command_mode = if let Some(image) = matches.get_one::<String>("docker") {
        CommandMode::DockerImage(image.clone())
    } else if let Some(bin) = matches.get_one::<String>("bin") {
        CommandMode::ExplicitBin(PathBuf::from(bin))
    } else {
        CommandMode::PathDefault
    };

    Ok(SetupOptions {
        agents,
        global,
        command_mode,
        include_post_tool,
    })
}

fn print_agent_status(project: &ResolvedProject, matches: &ArgMatches) -> Result<i32, AdrError> {
    let agents = parse_agents_arg(matches)?;
    let global = matches.get_flag("global");
    let statuses = status_all(&project.root, &agents, global)?;
    for st in statuses {
        println!(
            "{}: hooks={} ({}), mcp={} ({})",
            st.agent.as_str(),
            if st.hooks_installed { "installed" } else { "not installed" },
            st.hooks_path.display(),
            if st.mcp_installed { "installed" } else { "not installed" },
            st.mcp_path.display(),
        );
    }
    Ok(0)
}
