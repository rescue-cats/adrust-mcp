mod cli;
mod hooks;
mod mcp;

use std::process::ExitCode;

fn main() -> ExitCode {
    let matches = cli::build_cli().get_matches();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to initialize async runtime: {}", err);
            return ExitCode::from(1);
        }
    };

    let code = runtime.block_on(cli::execute(matches));
    ExitCode::from(code as u8)
}

#[cfg(test)]
mod tests {
    use crate::hooks::{
        AgentKind, CommandMode, HookEvent, SetupOptions, clear_adr_touched, clear_hook_state,
        install_hooks, install_mcp, run_hook, status_all, uninstall_hooks, uninstall_mcp,
    };
    use crate::mcp::AdrMcpServer;
    use adrust_core::config::{UserConfig, resolve_project};
    use std::fs;
    use std::net::SocketAddr;
    use std::process::Command;
    use tempfile::TempDir;

    #[test]
    fn setup_install_status_and_uninstall_preserve_existing_configs() {
        let dir = TempDir::new().expect("tempdir");
        // Pre-seed Claude settings with a user hook to ensure non-destructive merging.
        let claude_dir = dir.path().join(".claude");
        fs::create_dir_all(&claude_dir).expect("mkdir");
        fs::write(
            claude_dir.join("settings.json"),
            r#"{"theme":"dark","hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo user-hook"}]}]}}"#,
        )
        .expect("write seed");

        let opts = SetupOptions {
            agents: AgentKind::all(),
            global: false,
            command_mode: CommandMode::PathDefault,
            include_post_tool: true,
        };

        install_hooks(dir.path(), &opts).expect("install hooks");
        install_mcp(dir.path(), &opts).expect("install mcp");
        // Idempotent second install.
        install_hooks(dir.path(), &opts).expect("reinstall hooks");
        install_mcp(dir.path(), &opts).expect("reinstall mcp");

        let statuses = status_all(dir.path(), &AgentKind::all(), false).expect("status");
        assert!(statuses.iter().all(|s| s.hooks_installed && s.mcp_installed));

        let claude_raw = fs::read_to_string(claude_dir.join("settings.json")).expect("read claude");
        assert!(claude_raw.contains("echo user-hook"));
        assert_eq!(claude_raw.matches("adrust-mcp hook --agent claude --event stop").count(), 1);

        let codex_toml =
            fs::read_to_string(dir.path().join(".codex/config.toml")).expect("read codex");
        assert!(codex_toml.contains("adrust-mcp"));

        // Verify Antigravity workspace plugin & hooks.json layout (ADR-0008).
        assert!(dir.path().join(".agents/plugins/adrust-mcp/hooks.json").is_file());
        assert!(dir.path().join(".agents/plugins/adrust-mcp/plugin.json").is_file());
        let agy_mcp_raw = fs::read_to_string(dir.path().join(".agents/plugins/adrust-mcp/mcp_config.json"))
            .expect("read agy mcp_config");
        let agy_mcp: serde_json::Value = serde_json::from_str(&agy_mcp_raw).expect("agy mcp json");
        assert_eq!(agy_mcp["mcpServers"]["adrust-mcp"]["command"], "adrust-mcp");
        assert_eq!(
            agy_mcp["mcpServers"]["adrust-mcp"]["args"],
            serde_json::json!(["serve"])
        );

        uninstall_hooks(dir.path(), &AgentKind::all(), false).expect("uninstall hooks");
        uninstall_mcp(dir.path(), &AgentKind::all(), false).expect("uninstall mcp");

        let after_statuses = status_all(dir.path(), &AgentKind::all(), false).expect("status");
        assert!(
            after_statuses
                .iter()
                .all(|s| !s.hooks_installed && !s.mcp_installed)
        );
        let claude_after =
            fs::read_to_string(claude_dir.join("settings.json")).expect("read claude after");
        assert!(claude_after.contains("echo user-hook"));
    }

    #[test]
    fn stop_hook_blocks_with_exit_2_and_strict_json_and_catches_commit_before_stop() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();

        // Initialize a git repository with an initial clean ADR commit.
        let run_git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .expect("git cmd");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test User"]);

        let adr_dir = root.join("docs/adrs");
        fs::create_dir_all(&adr_dir).expect("mkdir adrs");
        fs::write(
            adr_dir.join("0001-valid.md"),
            "---\nid: ADR-0001\ntitle: Valid ADR\nstatus: accepted\ndate: \"2026-12-25\"\n---\n\n# Valid ADR\n\n## Context and Problem Statement\n\nContext.\n\n## Decision Outcome\n\nDecision.\n\n## Consequences\n\nConsequences.\n",
        )
        .expect("write valid");
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "initial valid adr"]);

        let user_cfg = UserConfig::default();
        let project = resolve_project(root, &user_cfg).expect("resolve");
        clear_adr_touched(&project);

        // 1. Clean working tree -> Stop hook skips with exit 0 and valid JSON stdout.
        let clean = run_hook(AgentKind::Gemini, HookEvent::Stop, &project, &user_cfg, false, "{}")
            .expect("clean stop");
        assert_eq!(clean.exit_code, 0);
        let _: serde_json::Value =
            serde_json::from_str(&clean.stdout_json).expect("valid stdout JSON");

        // 2. Write a broken ADR (unknown frontmatter field) and simulate PostToolUse + git commit before Stop!
        let broken_path = adr_dir.join("0002-broken.md");
        fs::write(
            &broken_path,
            "---\nid: ADR-0002\ntitle: Broken\nstatus: accepted\ndate: \"2026-12-25\"\nunknown_key: boom\n---\n\n# Broken\n",
        )
        .expect("write broken");

        let post_payload = serde_json::json!({
            "tool_input": { "file_path": broken_path.to_string_lossy() }
        })
        .to_string();
        let post_out = run_hook(
            AgentKind::Claude,
            HookEvent::PostTool,
            &project,
            &user_cfg,
            false,
            &post_payload,
        )
        .expect("post tool");
        assert_eq!(post_out.exit_code, 0);
        assert!(post_out.stdout_json.contains("ADR001"));

        // Agent commits the broken ADR before stopping (git working tree becomes clean!).
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "agent committed broken adr"]);

        // Stop hook STILL catches it via session-touched marker and blocks with exit code 2!
        let stop_claude = run_hook(
            AgentKind::Claude,
            HookEvent::Stop,
            &project,
            &user_cfg,
            false,
            r#"{"stop_hook_active": true}"#,
        )
        .expect("stop claude");
        assert_eq!(stop_claude.exit_code, 2);
        let parsed: serde_json::Value =
            serde_json::from_str(&stop_claude.stdout_json).expect("strict JSON stdout");
        assert_eq!(parsed["decision"], "block");

        // Gemini receives "deny" + exit 2 + strict JSON stdout.
        let stop_gemini = run_hook(
            AgentKind::Gemini,
            HookEvent::Stop,
            &project,
            &user_cfg,
            false,
            "{}",
        )
        .expect("stop gemini");
        assert_eq!(stop_gemini.exit_code, 2);
        let parsed_g: serde_json::Value =
            serde_json::from_str(&stop_gemini.stdout_json).expect("strict JSON stdout");
        assert_eq!(parsed_g["decision"], "deny");

        // Antigravity receives exit 0 + {"decision": "continue"} (ADR-0008: non-zero fails open).
        let stop_agy = run_hook(
            AgentKind::Antigravity,
            HookEvent::Stop,
            &project,
            &user_cfg,
            false,
            r#"{"continuationActive": true}"#,
        )
        .expect("stop antigravity");
        assert_eq!(stop_agy.exit_code, 0);
        let parsed_a: serde_json::Value =
            serde_json::from_str(&stop_agy.stdout_json).expect("strict protojson stdout");
        assert_eq!(parsed_a["decision"], "continue");

        // Antigravity PostToolUse parses toolCall.args.Path and emits strict `{}` (never overwrites result).
        let agy_post_payload = serde_json::json!({
            "toolCall": {
                "name": "write_file",
                "args": { "Path": broken_path.to_string_lossy() }
            }
        })
        .to_string();
        let agy_post = run_hook(
            AgentKind::Antigravity,
            HookEvent::PostTool,
            &project,
            &user_cfg,
            false,
            &agy_post_payload,
        )
        .expect("agy post tool");
        assert_eq!(agy_post.exit_code, 0);
        assert_eq!(agy_post.stdout_json, "{}");

        clear_adr_touched(&project);
    }

    #[test]
    fn http_server_rejects_non_loopback_bind_address() {
        let dir = TempDir::new().expect("tempdir");
        let user_cfg = UserConfig::default();
        let project = resolve_project(dir.path(), &user_cfg).expect("resolve");
        let server = AdrMcpServer::new(project, user_cfg, false);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let non_loopback: SocketAddr = "0.0.0.0:8080".parse().expect("addr");
        let res = rt.block_on(crate::mcp::serve_http(server, non_loopback));
        assert!(res.is_err());
    }

    fn extract_text(res: &rmcp::model::CallToolResult) -> String {
        res.content
            .first()
            .and_then(|c| c.as_text())
            .map(|t| t.text.clone())
            .unwrap_or_default()
    }

    fn json_args(v: serde_json::Value) -> rmcp::model::JsonObject {
        match v {
            serde_json::Value::Object(m) => m,
            _ => rmcp::model::JsonObject::new(),
        }
    }

    #[test]
    fn mcp_token_economy_progressive_disclosure_batch_pagination_and_subgraph() {
        let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace root");
        let user_cfg = UserConfig::default();
        let project = resolve_project(repo_root, &user_cfg).expect("resolve dogfood");
        let server = AdrMcpServer::new(project, user_cfg, false);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");

        // 1. Default get_adr: minified JSON, repo-relative path, frontmatter + decision_outcome + available_sections,
        //    NO raw_content, NO body, NO soft_mentions.
        let r_def = rt
            .block_on(server.call_tool_for_test("get_adr", json_args(serde_json::json!({"id": "ADR-0002"}))))
            .expect("get_adr default");
        let raw_def = extract_text(&r_def);
        assert!(!raw_def.contains('\n'), "MCP JSON must be minified");
        let v_def: serde_json::Value = serde_json::from_str(&raw_def).expect("json");
        assert_eq!(v_def["path"], "docs/adrs/0002-strict-adr-frontmatter-and-madr-format.md");
        assert!(v_def.get("frontmatter").is_some());
        assert!(v_def.get("decision_outcome").is_some());
        assert!(v_def.get("available_sections").is_some());
        assert!(v_def.get("raw_content").is_none());
        assert!(v_def.get("body").is_none());
        assert!(v_def.get("soft_mentions").is_none());

        // 2. Targeted sections on get_adr.
        let r_sec = rt
            .block_on(server.call_tool_for_test(
                "get_adr",
                json_args(serde_json::json!({"id": "ADR-0002", "sections": ["Consequences"]})),
            ))
            .expect("get_adr sections");
        let v_sec: serde_json::Value = serde_json::from_str(&extract_text(&r_sec)).expect("json");
        assert!(v_sec["sections"].get("Consequences").is_some());
        assert!(v_sec.get("decision_outcome").is_none());
        assert!(v_sec.get("body").is_none());

        // 3. full_text=true returns frontmatter + body (no raw_content or sections duplication).
        let r_full = rt
            .block_on(server.call_tool_for_test(
                "get_adr",
                json_args(serde_json::json!({"id": "ADR-0002", "full_text": true})),
            ))
            .expect("get_adr full");
        let v_full: serde_json::Value = serde_json::from_str(&extract_text(&r_full)).expect("json");
        assert!(v_full.get("body").is_some());
        assert!(v_full.get("raw_content").is_none());
        assert!(v_full.get("sections").is_none());

        // 4. Batch get_adr (ids array) + >20 cap rejection.
        let r_batch = rt
            .block_on(server.call_tool_for_test(
                "get_adr",
                json_args(serde_json::json!({"ids": ["ADR-0001", "ADR-0002"]})),
            ))
            .expect("get_adr batch");
        let v_batch: serde_json::Value = serde_json::from_str(&extract_text(&r_batch)).expect("json");
        assert_eq!(v_batch["adrs"].as_array().map(Vec::len), Some(2));
        assert!(v_batch.get("not_found").is_none());

        let too_many: Vec<String> = (1..=21).map(|i| format!("ADR-{:04}", i)).collect();
        let r_cap = rt
            .block_on(server.call_tool_for_test(
                "get_adr",
                json_args(serde_json::json!({"ids": too_many})),
            ))
            .expect("get_adr cap");
        assert_eq!(r_cap.is_error, Some(true));

        // 5. list_adrs pagination + omitted empty fields.
        let r_list = rt
            .block_on(server.call_tool_for_test(
                "list_adrs",
                json_args(serde_json::json!({"limit": 3, "offset": 2})),
            ))
            .expect("list_adrs page");
        let v_list: serde_json::Value = serde_json::from_str(&extract_text(&r_list)).expect("json");
        assert_eq!(v_list["total_count"], 10);
        assert_eq!(v_list["count"], 3);
        assert_eq!(v_list["has_more"], true);
        assert!(v_list["adrs"][0].get("updated").is_none());
        assert!(v_list["adrs"][0].get("supersedes").is_none());

        // 6. search_adrs with include_sections defaults to limit<=10 and attaches requested section.
        let r_search = rt
            .block_on(server.call_tool_for_test(
                "search_adrs",
                json_args(serde_json::json!({
                    "query": "SQLite FTS5",
                    "include_sections": ["Decision Outcome"],
                    "limit": 50
                })),
            ))
            .expect("search_adrs");
        let v_search: serde_json::Value =
            serde_json::from_str(&extract_text(&r_search)).expect("json");
        assert!(v_search.get("warnings").is_none());
        let hits = v_search["hits"].as_array().expect("hits");
        assert!(!hits.is_empty() && hits.len() <= 10);
        assert!(hits[0]["sections"].get("Decision Outcome").is_some());

        // 7. get_adr_graph subgraph filtering (root_id + depth + excludes mentions by default + compact nodes).
        let r_graph = rt
            .block_on(server.call_tool_for_test(
                "get_adr_graph",
                json_args(serde_json::json!({"root_id": "ADR-0002", "depth": 1, "edge_kinds": ["depends_on"]})),
            ))
            .expect("get_adr_graph");
        let v_graph: serde_json::Value =
            serde_json::from_str(&extract_text(&r_graph)).expect("json");
        assert!(v_graph.get("supersedes_cycles").is_none());
        assert!(v_graph["graph"]["nodes"][0].get("path").is_none());
        assert!(
            v_graph["graph"]["edges"]
                .as_array()
                .expect("edges")
                .iter()
                .all(|e| e["kind"] == "depends_on")
        );

        // 8. lint_adrs clean JSON omits empty diagnostics.
        let r_lint = rt
            .block_on(server.call_tool_for_test("lint_adrs", json_args(serde_json::json!({}))))
            .expect("lint_adrs");
        let v_lint: serde_json::Value = serde_json::from_str(&extract_text(&r_lint)).expect("json");
        assert_eq!(v_lint["ok"], true);
        assert_eq!(v_lint["adr_count"], 10);
        assert!(v_lint.get("diagnostics").is_none());

        // 9. get_active_constraints filtered by path matches applies_to globs (e.g. store.rs -> ADR-0004, ADR-0007, ADR-0010).
        let r_cons = rt
            .block_on(server.call_tool_for_test(
                "get_active_constraints",
                json_args(serde_json::json!({"paths": ["crates/adrust-core/src/store.rs"]})),
            ))
            .expect("get_active_constraints");
        let v_cons: serde_json::Value = serde_json::from_str(&extract_text(&r_cons)).expect("json");
        let cons_ids: Vec<&str> = v_cons["constraints"]
            .as_array()
            .expect("constraints")
            .iter()
            .filter_map(|c| c["id"].as_str())
            .collect();
        assert!(cons_ids.contains(&"ADR-0004"));
        assert!(cons_ids.contains(&"ADR-0007"));
        assert!(cons_ids.contains(&"ADR-0010"));

        // 10. get_relevant_adrs_for_diff with explicit paths matches applies_to + FTS5.
        let r_diff = rt
            .block_on(server.call_tool_for_test(
                "get_relevant_adrs_for_diff",
                json_args(serde_json::json!({"paths": ["Dockerfile"]})),
            ))
            .expect("get_relevant_adrs_for_diff");
        let v_diff: serde_json::Value = serde_json::from_str(&extract_text(&r_diff)).expect("json");
        let diff_ids: Vec<&str> = v_diff["relevant_adrs"]
            .as_array()
            .expect("relevant_adrs")
            .iter()
            .filter_map(|c| c["id"].as_str())
            .collect();
        assert!(diff_ids.contains(&"ADR-0001"));

        // 11. Path traversal in get_adr ID is rejected.
        let r_bad_id = rt
            .block_on(server.call_tool_for_test(
                "get_adr",
                json_args(serde_json::json!({"id": "../Cargo.toml"})),
            ))
            .expect("bad id");
        assert_eq!(r_bad_id.is_error, Some(true));
    }

    #[test]
    fn session_start_is_capped_and_pre_tool_debounces_and_rereminds() {
        let dir = TempDir::new().expect("tempdir");
        fs::write(
            dir.path().join("adrust.toml"),
            "[project]\nname = \"demo\"\nadr_dir = \"docs/adrs\"\n[hooks]\nsession_start_max_chars = 350\nreminder_interval_calls = 3\n",
        )
        .expect("toml");
        let adr_dir = dir.path().join("docs/adrs");
        fs::create_dir_all(&adr_dir).expect("mkdir");

        for i in 1..=6 {
            fs::write(
                adr_dir.join(format!("{:04}-rule-{}.md", i, i)),
                format!(
                    "---\nid: ADR-{:04}\ntitle: Rule {}\nstatus: accepted\ndate: \"2026-12-25\"\nsummary: Concrete architecture decision number {} for testing token cap and JIT reminders.\napplies_to:\n  - \"src/**/*.rs\"\n---\n\n# Rule {}\n\n## Context and Problem Statement\n\nCtx.\n\n## Decision Outcome\n\nDec.\n\n## Consequences\n\nCons.\n",
                    i, i, i, i
                ),
            )
            .expect("write adr");
        }

        let user_cfg = UserConfig::default();
        let project = resolve_project(dir.path(), &user_cfg).expect("resolve");
        clear_hook_state(&project);

        // SessionStart Antigravity brief must respect ~350 char budget and emit injectSteps.
        let ss = run_hook(
            AgentKind::Antigravity,
            HookEvent::SessionStart,
            &project,
            &user_cfg,
            false,
            "{}",
        )
        .expect("session start");
        assert_eq!(ss.exit_code, 0);
        let ss_json: serde_json::Value = serde_json::from_str(&ss.stdout_json).expect("json");
        let msg = ss_json["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .expect("systemMessage");
        assert!(msg.len() <= 380, "brief too long: {} chars\n{}", msg.len(), msg);
        assert!(msg.contains("get_active_constraints"));

        // PreToolUse on src/lib.rs: call 1 reminds, calls 2 & 3 debounced (`{}`), call 4 (1+3) re-reminds!
        let payload = serde_json::json!({
            "conversationId": "conv-123",
            "toolCall": {
                "name": "edit_file",
                "args": { "Path": dir.path().join("src/lib.rs").to_string_lossy() }
            }
        })
        .to_string();

        let c1 = run_hook(AgentKind::Antigravity, HookEvent::PreTool, &project, &user_cfg, false, &payload).expect("c1");
        assert_eq!(c1.exit_code, 0);
        let j1: serde_json::Value = serde_json::from_str(&c1.stdout_json).expect("j1");
        assert_eq!(j1["decision"], "allow");
        assert!(j1["reason"].as_str().expect("reason").contains("ADR-0001"));

        let c2 = run_hook(AgentKind::Antigravity, HookEvent::PreTool, &project, &user_cfg, false, &payload).expect("c2");
        assert_eq!(c2.stdout_json, "{}");

        let c3 = run_hook(AgentKind::Antigravity, HookEvent::PreTool, &project, &user_cfg, false, &payload).expect("c3");
        assert_eq!(c3.stdout_json, "{}");

        let c4 = run_hook(AgentKind::Antigravity, HookEvent::PreTool, &project, &user_cfg, false, &payload).expect("c4");
        let j4: serde_json::Value = serde_json::from_str(&c4.stdout_json).expect("j4");
        assert_eq!(j4["decision"], "allow");
        assert!(j4["reason"].as_str().expect("reason").contains("ADR-0001"));

        clear_hook_state(&project);
    }
}
