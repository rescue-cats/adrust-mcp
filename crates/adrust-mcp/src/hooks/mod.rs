use adrust_core::config::{
    ResolvedProject, UserConfig, cache_root_dir, project_hash_prefix,
};
use adrust_core::constraints::{
    adr_matches_path_or_checks, collect_git_changed_paths, format_session_start_brief,
};
use adrust_core::error::AdrError;
use adrust_core::linter::lint_project;
use adrust_core::model::AdrStatus;
use adrust_core::parser::load_project_adrs;
use adrust_core::verify::{VerifyOptions, verify_project};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml_edit::{Array, DocumentMut, Item, Table, value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Claude,
    Gemini,
    Codex,
    Antigravity,
}

impl AgentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Gemini => "gemini",
            AgentKind::Codex => "codex",
            AgentKind::Antigravity => "antigravity",
        }
    }

    pub fn parse(raw: &str) -> Option<AgentKind> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Some(AgentKind::Claude),
            "gemini" | "gemini-cli" => Some(AgentKind::Gemini),
            "codex" => Some(AgentKind::Codex),
            "antigravity" | "agy" | "antigravity-cli" => Some(AgentKind::Antigravity),
            _ => None,
        }
    }

    pub fn all() -> Vec<AgentKind> {
        vec![
            AgentKind::Claude,
            AgentKind::Gemini,
            AgentKind::Codex,
            AgentKind::Antigravity,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    Stop,
    PostTool,
    PreTool,
    SessionStart,
}

impl HookEvent {
    pub fn parse(raw: &str) -> Option<HookEvent> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stop" | "after-agent" | "afteragent" => Some(HookEvent::Stop),
            "post-tool" | "posttooluse" | "after-tool" | "aftertool" => Some(HookEvent::PostTool),
            "pre-tool" | "pretooluse" | "before-tool" | "beforetool" => Some(HookEvent::PreTool),
            "session-start" | "sessionstart" => Some(HookEvent::SessionStart),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HookSessionState {
    tool_count: usize,
    last_reminded: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ProjectHookStateFile {
    sessions: BTreeMap<String, HookSessionState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandMode {
    PathDefault,
    ExplicitBin(PathBuf),
    DockerImage(String),
}

impl CommandMode {
    pub fn hook_command_string(&self, agent: AgentKind, event: HookEvent, global: bool) -> String {
        let event_arg = match event {
            HookEvent::Stop => "stop",
            HookEvent::PostTool => "post-tool",
            HookEvent::PreTool => "pre-tool",
            HookEvent::SessionStart => "session-start",
        };
        if agent == AgentKind::Antigravity {
            // Antigravity executes hook commands with cwd = directory containing hooks.json
            // (`.agents/plugins/adrust-mcp/` or `~/.gemini/config/`), while passing workspace `cwd` in stdin JSON.
            let fallback_work = if global {
                "\"$PWD\""
            } else {
                "\"$(cd ../../.. && pwd)\""
            };
            return match self {
                CommandMode::PathDefault => format!(
                    "adrust-mcp hook --agent antigravity --event {}",
                    event_arg
                ),
                CommandMode::ExplicitBin(bin) => format!(
                    "{} hook --agent antigravity --event {}",
                    shell_quote(&bin.to_string_lossy()),
                    event_arg
                ),
                CommandMode::DockerImage(image) => format!(
                    "PAYLOAD=$(cat); WORK=$(printf '%s' \"$PAYLOAD\" | sed -n 's/.*\"cwd\"[[:space:]]*:[[:space:]]*\"\\([^\"]*\\)\".*/\\1/p' | head -n 1); WORK=${{WORK:-{}}}; mkdir -p \"$HOME/.cache/adrust\" && printf '%s' \"$PAYLOAD\" | docker run --rm -i -u \"$(id -u):$(id -g)\" -e XDG_CACHE_HOME=/cache -v \"$WORK:/workspace\" -v \"$HOME/.cache/adrust:/cache/adrust\" -w /workspace {} hook --agent antigravity --event {}",
                    fallback_work,
                    shell_quote(image),
                    event_arg
                ),
            };
        }
        match self {
            CommandMode::PathDefault => {
                format!(
                    "adrust-mcp hook --agent {} --event {}",
                    agent.as_str(),
                    event_arg
                )
            }
            CommandMode::ExplicitBin(bin) => {
                format!(
                    "{} hook --agent {} --event {}",
                    shell_quote(&bin.to_string_lossy()),
                    agent.as_str(),
                    event_arg
                )
            }
            CommandMode::DockerImage(image) => {
                format!(
                    "mkdir -p \"$HOME/.cache/adrust\" && docker run --rm -i -u \"$(id -u):$(id -g)\" -e XDG_CACHE_HOME=/cache -v \"$PWD:/workspace\" -v \"$HOME/.cache/adrust:/cache/adrust\" -w /workspace {} hook --agent {} --event {}",
                    shell_quote(image),
                    agent.as_str(),
                    event_arg
                )
            }
        }
    }

    pub fn mcp_command_and_args(&self, agent: AgentKind, global: bool) -> (String, Vec<String>) {
        // Native/explicit-bin modes auto-discover the workspace root upward from cwd
        // (including from `.agents/plugins/adrust-mcp/`), so no shell wrapper is needed.
        // Only Docker mode needs `sh -c` to resolve the host bind-mount path before container start.
        let is_agy_workspace_plugin = agent == AgentKind::Antigravity && !global;
        match self {
            CommandMode::PathDefault => ("adrust-mcp".to_string(), vec!["serve".to_string()]),
            CommandMode::ExplicitBin(bin) => (
                bin.to_string_lossy().to_string(),
                vec!["serve".to_string()],
            ),
            CommandMode::DockerImage(image) => {
                let mount_root = if is_agy_workspace_plugin {
                    "ROOT=$(cd ../../.. && pwd)"
                } else {
                    "ROOT=\"$PWD\""
                };
                (
                    "sh".to_string(),
                    vec![
                        "-c".to_string(),
                        format!(
                            "{} && mkdir -p \"$HOME/.cache/adrust\" && exec docker run --rm -i -u \"$(id -u):$(id -g)\" -e XDG_CACHE_HOME=/cache -v \"$ROOT:/workspace\" -v \"$HOME/.cache/adrust:/cache/adrust\" -w /workspace {} serve",
                            mount_root,
                            shell_quote(image)
                        ),
                    ],
                )
            }
        }
    }
}

fn shell_quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | ':'))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[derive(Debug, Clone)]
pub struct SetupOptions {
    pub agents: Vec<AgentKind>,
    pub global: bool,
    pub command_mode: CommandMode,
    pub include_post_tool: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookOutcome {
    pub exit_code: i32,
    pub stdout_json: String,
    pub stderr_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatus {
    pub agent: AgentKind,
    pub hooks_path: PathBuf,
    pub hooks_installed: bool,
    pub mcp_path: PathBuf,
    pub mcp_installed: bool,
}

const ADRUST_MARKER_TOKEN: &str = "adrust-mcp hook";

/// Path to the out-of-repo session-touched marker for a project (ADR-0006).
pub fn touched_marker_path(project: &ResolvedProject) -> PathBuf {
    cache_root_dir().join(format!("touched-{}.marker", project_hash_prefix(&project.root)))
}

pub fn record_adr_touched(project: &ResolvedProject) {
    let marker = touched_marker_path(project);
    if let Some(parent) = marker.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&marker, "touched\n");
}

pub fn clear_adr_touched(project: &ResolvedProject) {
    let marker = touched_marker_path(project);
    let _ = fs::remove_file(marker);
}

pub fn has_adr_touched_marker(project: &ResolvedProject) -> bool {
    touched_marker_path(project).is_file()
}

/// Determine whether the `Stop`/`AfterAgent` hook should run full-project graph linting (ADR-0006).
pub fn should_run_stop_lint(project: &ResolvedProject, force_all: bool) -> bool {
    if force_all || project.config.hooks.always_lint_all {
        return true;
    }
    if has_adr_touched_marker(project) {
        return true;
    }

    // Outside git: fall back to linting all ADRs in the project.
    if !is_inside_git_repo(&project.root) {
        return true;
    }

    let adr_rel = &project.config.project.adr_dir;
    if git_has_working_tree_adr_changes(&project.root, adr_rel) {
        return true;
    }
    if git_has_unpushed_adr_changes(&project.root, adr_rel) {
        return true;
    }

    false
}

fn is_inside_git_repo(root: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false)
}

fn git_has_working_tree_adr_changes(root: &Path, adr_rel: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "--", adr_rel])
        .output()
        .map(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false)
}

fn git_has_unpushed_adr_changes(root: &Path, adr_rel: &str) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["diff", "--name-only", "@{u}..HEAD", "--", adr_rel])
        .output()
        .map(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false)
}

/// Execute the offline Claude Code / Gemini CLI / Codex / Antigravity hook handler (ADR-0006, ADR-0008, ADR-0010).
/// Never invokes embedding endpoints; strictly blocks on lint errors on Stop.
pub fn run_hook(
    agent: AgentKind,
    event: HookEvent,
    project: &ResolvedProject,
    user_config: &UserConfig,
    force_all: bool,
    stdin_json: &str,
) -> Result<HookOutcome, AdrError> {
    match event {
        HookEvent::SessionStart => run_session_start_hook(agent, project),
        HookEvent::PreTool => run_pre_tool_hook(agent, project, stdin_json),
        HookEvent::PostTool => run_post_tool_hook(agent, project, user_config, stdin_json),
        HookEvent::Stop => run_stop_hook(agent, project, user_config, force_all),
    }
}

fn run_session_start_hook(
    agent: AgentKind,
    project: &ResolvedProject,
) -> Result<HookOutcome, AdrError> {
    let loaded = load_project_adrs(project)?;
    let brief = format_session_start_brief(
        &project.name,
        &loaded.documents,
        project.config.hooks.session_start_max_chars,
    );
    if brief.trim().is_empty() {
        return Ok(HookOutcome {
            exit_code: 0,
            stdout_json: "{}".to_string(),
            stderr_text: None,
        });
    }

    let payload = match agent {
        AgentKind::Antigravity => json!({
            "injectSteps": [
                {
                    "systemMessage": {
                        "systemMessage": brief
                    }
                }
            ]
        }),
        AgentKind::Claude | AgentKind::Gemini | AgentKind::Codex => json!({
            "systemMessage": brief
        }),
    };

    Ok(HookOutcome {
        exit_code: 0,
        stdout_json: serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()),
        stderr_text: None,
    })
}

fn hook_state_path(project: &ResolvedProject) -> PathBuf {
    cache_root_dir().join(format!(
        "hook-state-{}.json",
        project_hash_prefix(&project.root)
    ))
}

fn load_hook_state(project: &ResolvedProject) -> ProjectHookStateFile {
    let path = hook_state_path(project);
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<ProjectHookStateFile>(&raw).ok())
        .unwrap_or_default()
}

fn save_hook_state(project: &ResolvedProject, state: &mut ProjectHookStateFile) {
    // Keep cache bounded by pruning oldest keys if >50 sessions accumulate.
    while state.sessions.len() > 50 {
        if let Some(first_key) = state.sessions.keys().next().cloned() {
            state.sessions.remove(&first_key);
        } else {
            break;
        }
    }
    let path = hook_state_path(project);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(rendered) = serde_json::to_string(state) {
        let _ = fs::write(&path, rendered);
    }
}

#[cfg(test)]
pub fn clear_hook_state(project: &ResolvedProject) {
    let _ = fs::remove_file(hook_state_path(project));
}

fn extract_session_key_from_payload(stdin_json: &str) -> String {
    let Ok(val) = serde_json::from_str::<Value>(stdin_json) else {
        return "default".to_string();
    };
    for key in ["conversationId", "session_id", "sessionId", "thread_id"] {
        if let Some(s) = val.get(key).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return s.to_string();
        }
    }
    "default".to_string()
}

fn to_repo_relative_path(raw_path: &str, project: &ResolvedProject) -> String {
    let candidate = Path::new(raw_path);
    if !candidate.is_absolute() {
        return raw_path
            .replace('\\', "/")
            .trim_start_matches("./")
            .to_string();
    }
    if let Ok(stripped) = candidate.strip_prefix(&project.root) {
        return stripped.to_string_lossy().replace('\\', "/");
    }
    if let (Ok(canon_root), Ok(canon_cand)) =
        (fs::canonicalize(&project.root), fs::canonicalize(candidate))
        && let Ok(stripped) = canon_cand.strip_prefix(&canon_root)
    {
        return stripped.to_string_lossy().replace('\\', "/");
    }
    raw_path.replace('\\', "/")
}

/// Non-blocking JIT `PreToolUse` / `BeforeTool` anti-drift reminder (ADR-0010).
/// Matches code edits against accepted ADRs' `applies_to` globs, debounced per session with
/// periodic re-reminder every `reminder_interval_calls` (default 15) to defeat context rot.
fn run_pre_tool_hook(
    agent: AgentKind,
    project: &ResolvedProject,
    stdin_json: &str,
) -> Result<HookOutcome, AdrError> {
    let Some(raw_path) = extract_edited_path_from_payload(stdin_json) else {
        return Ok(HookOutcome {
            exit_code: 0,
            stdout_json: "{}".to_string(),
            stderr_text: None,
        });
    };

    // ADR edits themselves are checked by PostToolUse + Stop hooks; skip code-constraint hints for them.
    if path_is_inside_adr_dir(&raw_path, project) {
        return Ok(HookOutcome {
            exit_code: 0,
            stdout_json: "{}".to_string(),
            stderr_text: None,
        });
    }

    let rel_path = to_repo_relative_path(&raw_path, project);
    let session_key = extract_session_key_from_payload(stdin_json);
    let interval = project.config.hooks.reminder_interval_calls.max(1);

    let mut state_file = load_hook_state(project);
    let session = state_file.sessions.entry(session_key).or_default();
    session.tool_count += 1;
    let current_call = session.tool_count;

    let loaded = load_project_adrs(project)?;
    let mut due_lines: Vec<String> = Vec::new();
    for doc in &loaded.documents {
        if doc.frontmatter.status != AdrStatus::Accepted {
            continue;
        }
        if !adr_matches_path_or_checks(doc, &rel_path) {
            continue;
        }
        let should_remind = match session.last_reminded.get(&doc.frontmatter.id) {
            None => true,
            Some(&last_call) => current_call.saturating_sub(last_call) >= interval,
        };
        if should_remind {
            session
                .last_reminded
                .insert(doc.frontmatter.id.clone(), current_call);
            due_lines.push(format!(
                "- {}: {}",
                doc.frontmatter.id,
                doc.effective_summary()
            ));
            if !doc.frontmatter.checks.is_empty() {
                let summaries: Vec<String> = doc
                    .frontmatter
                    .checks
                    .iter()
                    .enumerate()
                    .take(3)
                    .map(|(i, c)| c.summary_line(i))
                    .collect();
                let extra = if doc.frontmatter.checks.len() > 3 {
                    format!(" (+{} more)", doc.frontmatter.checks.len() - 3)
                } else {
                    String::new()
                };
                due_lines.push(format!("  checks: {}{}", summaries.join("; "), extra));
            }
        }
    }

    save_hook_state(project, &mut state_file);

    if due_lines.is_empty() {
        return Ok(HookOutcome {
            exit_code: 0,
            stdout_json: "{}".to_string(),
            stderr_text: None,
        });
    }

    let reminder = format!(
        "Active ADR constraint(s) for '{}':\n{}\nUse adrust-mcp get_adr for full details if needed.",
        rel_path,
        due_lines.join("\n")
    );
    let payload = match agent {
        AgentKind::Antigravity => json!({
            "decision": "allow",
            "reason": reminder
        }),
        AgentKind::Claude | AgentKind::Gemini | AgentKind::Codex => json!({
            "decision": "allow",
            "systemMessage": reminder
        }),
    };

    Ok(HookOutcome {
        exit_code: 0,
        stdout_json: serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()),
        stderr_text: None,
    })
}

fn run_post_tool_hook(
    agent: AgentKind,
    project: &ResolvedProject,
    user_config: &UserConfig,
    stdin_json: &str,
) -> Result<HookOutcome, AdrError> {
    let edited_path = extract_edited_path_from_payload(stdin_json);
    let Some(path_str) = edited_path else {
        return Ok(HookOutcome {
            exit_code: 0,
            stdout_json: "{}".to_string(),
            stderr_text: None,
        });
    };

    if !path_is_inside_adr_dir(&path_str, project) {
        return Ok(HookOutcome {
            exit_code: 0,
            stdout_json: "{}".to_string(),
            stderr_text: None,
        });
    }

    // Record session-touched marker so even a subsequent git commit before Stop is caught!
    record_adr_touched(project);

    // Antigravity PostToolUse uses strict protojson accepting only `{}` or `overwriteResult`.
    // Return `{}` so we never clobber the tool output while keeping the session-touched marker active.
    if agent == AgentKind::Antigravity {
        return Ok(HookOutcome {
            exit_code: 0,
            stdout_json: "{}".to_string(),
            stderr_text: None,
        });
    }

    let report = lint_project(project, user_config)?;
    if !report.has_errors() && report.warning_count == 0 {
        return Ok(HookOutcome {
            exit_code: 0,
            stdout_json: "{}".to_string(),
            stderr_text: None,
        });
    }

    let summary = format!("adrust-mcp lint feedback:\n{}", report.format_human());
    let payload = match agent {
        AgentKind::Claude | AgentKind::Codex | AgentKind::Gemini | AgentKind::Antigravity => json!({
            "systemMessage": summary
        }),
    };

    Ok(HookOutcome {
        exit_code: 0,
        stdout_json: serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()),
        stderr_text: None,
    })
}

fn run_stop_hook(
    agent: AgentKind,
    project: &ResolvedProject,
    user_config: &UserConfig,
    force_all: bool,
) -> Result<HookOutcome, AdrError> {
    let mut block_reasons: Vec<String> = Vec::new();

    if should_run_stop_lint(project, force_all) {
        // Always validate the full project graph to catch broken reverse-links/supersessions.
        let report = lint_project(project, user_config)?;
        if report.has_errors() {
            block_reasons.push(format!(
                "ADR linter failed with {} error(s). Fix all ADR errors before completing the task:\n{}",
                report.error_count,
                report.format_human()
            ));
        }
    }

    // Opt-in declarative fitness check gate on Stop (ADR-0011).
    if project.config.hooks.verify_on_stop {
        let inside_git = is_inside_git_repo(&project.root);
        let changed = if inside_git && !force_all {
            collect_git_changed_paths(&project.root, None)?
        } else {
            Vec::new()
        };
        let adr_touched = has_adr_touched_marker(project);
        let should_verify = force_all || !inside_git || !changed.is_empty() || adr_touched;

        if should_verify {
            let use_diff = !force_all && inside_git && !changed.is_empty();
            let opts = VerifyOptions {
                diff_only: use_diff,
                changed_paths: if use_diff { Some(changed) } else { None },
                max_matches_per_check: Some(10),
                ..VerifyOptions::default()
            };
            let vreport = verify_project(project, &opts)?;
            if vreport.has_errors() {
                block_reasons.push(format!(
                    "ADR fitness verification failed with {} error(s). Resolve architectural drift before completing the task:\n{}",
                    vreport.error_count,
                    vreport.format_human()
                ));
            }
        }
    }

    if !block_reasons.is_empty() {
        let reason = block_reasons.join("\n\n");
        // Antigravity fails open on non-zero exit codes; it requires exit 0 + {"decision": "continue"} (ADR-0008).
        let (exit_code, decision_value) = match agent {
            AgentKind::Antigravity => (0, "continue"),
            AgentKind::Gemini => (2, "deny"),
            AgentKind::Claude | AgentKind::Codex => (2, "block"),
        };
        let payload = json!({
            "decision": decision_value,
            "reason": reason
        });
        return Ok(HookOutcome {
            exit_code,
            stdout_json: serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()),
            stderr_text: if exit_code != 0 { Some(reason) } else { None },
        });
    }

    clear_adr_touched(project);
    Ok(HookOutcome {
        exit_code: 0,
        stdout_json: "{}".to_string(),
        stderr_text: None,
    })
}

pub fn extract_cwd_from_payload(stdin_json: &str) -> Option<PathBuf> {
    let val: Value = serde_json::from_str(stdin_json).ok()?;
    if let Some(cwd) = val.get("cwd").and_then(Value::as_str)
        && !cwd.trim().is_empty()
    {
        return Some(PathBuf::from(cwd));
    }
    if let Some(first_ws) = val
        .get("workspacePaths")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        && !first_ws.trim().is_empty()
    {
        return Some(PathBuf::from(first_ws));
    }
    None
}

fn extract_edited_path_from_payload(stdin_json: &str) -> Option<String> {
    let val: Value = serde_json::from_str(stdin_json).ok()?;
    let candidates = [
        val.pointer("/toolCall/args/Path"),
        val.pointer("/toolCall/args/path"),
        val.pointer("/toolCall/args/file_path"),
        val.pointer("/toolCall/args/TargetFile"),
        val.pointer("/tool_input/file_path"),
        val.pointer("/tool_input/path"),
        val.pointer("/tool_input/target_file"),
        val.pointer("/input/file_path"),
        val.pointer("/input/path"),
        val.pointer("/file_path"),
        val.pointer("/path"),
    ];
    for cand in candidates {
        if let Some(s) = cand.and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return Some(s.to_string());
        }
    }
    None
}

fn path_is_inside_adr_dir(raw_path: &str, project: &ResolvedProject) -> bool {
    let candidate = Path::new(raw_path);
    let abs_candidate = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        project.root.join(candidate)
    };
    let norm_adr = fs::canonicalize(&project.adr_dir).unwrap_or_else(|_| project.adr_dir.clone());
    let norm_cand = fs::canonicalize(&abs_candidate).unwrap_or(abs_candidate);
    if norm_cand.starts_with(&norm_adr) {
        return true;
    }
    // Also match normalized relative suffix when files are not yet canonicalizable.
    let adr_rel = project.config.project.adr_dir.trim_matches('/');
    raw_path.replace('\\', "/").contains(adr_rel)
}

// =============================================================================
// Non-destructive configuration management for Claude Code, Gemini CLI & Codex
// =============================================================================

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_string()))
}

pub fn hooks_config_path(agent: AgentKind, project_root: &Path, global: bool) -> PathBuf {
    let base = if global { home_dir() } else { project_root.to_path_buf() };
    match agent {
        AgentKind::Claude => base.join(".claude").join("settings.json"),
        AgentKind::Gemini => base.join(".gemini").join("settings.json"),
        AgentKind::Codex => base.join(".codex").join("hooks.json"),
        AgentKind::Antigravity => {
            if global {
                base.join(".gemini").join("config").join("hooks.json")
            } else {
                base.join(".agents")
                    .join("plugins")
                    .join("adrust-mcp")
                    .join("hooks.json")
            }
        }
    }
}

pub fn mcp_config_path(agent: AgentKind, project_root: &Path, global: bool) -> PathBuf {
    let base = if global { home_dir() } else { project_root.to_path_buf() };
    match agent {
        AgentKind::Claude => {
            if global {
                base.join(".claude.json")
            } else {
                base.join(".mcp.json")
            }
        }
        AgentKind::Gemini => base.join(".gemini").join("settings.json"),
        AgentKind::Codex => base.join(".codex").join("config.toml"),
        AgentKind::Antigravity => {
            if global {
                base.join(".gemini").join("config").join("mcp_config.json")
            } else {
                base.join(".agents")
                    .join("plugins")
                    .join("adrust-mcp")
                    .join("mcp_config.json")
            }
        }
    }
}

pub fn install_hooks(project_root: &Path, opts: &SetupOptions) -> Result<Vec<PathBuf>, AdrError> {
    let mut updated = Vec::new();
    for &agent in &opts.agents {
        let path = hooks_config_path(agent, project_root, opts.global);
        let mut root_val = read_json_or_empty_object(&path)?;
        ensure_json_object(&mut root_val, &path)?;

        if agent == AgentKind::Antigravity {
            // Workspace-level Antigravity plugins require a sibling `plugin.json` manifest (ADR-0008).
            if !opts.global
                && let Some(plugin_dir) = path.parent()
            {
                let manifest_path = plugin_dir.join("plugin.json");
                if !manifest_path.exists() {
                    write_json_pretty(
                        &manifest_path,
                        &json!({
                            "name": "adrust-mcp"
                        }),
                    )?;
                }
            }
            let session_cmd = opts.command_mode.hook_command_string(
                agent,
                HookEvent::SessionStart,
                opts.global,
            );
            let pre_cmd = opts.command_mode.hook_command_string(
                agent,
                HookEvent::PreTool,
                opts.global,
            );
            let stop_cmd = opts
                .command_mode
                .hook_command_string(agent, HookEvent::Stop, opts.global);
            let mut hook_spec = Map::new();
            hook_spec.insert(
                "SessionStart".to_string(),
                json!([
                    {
                        "type": "command",
                        "command": session_cmd
                    }
                ]),
            );
            hook_spec.insert(
                "PreToolUse".to_string(),
                json!([
                    {
                        "matcher": "write_file|edit_file",
                        "hooks": [
                            {
                                "type": "command",
                                "command": pre_cmd
                            }
                        ]
                    }
                ]),
            );
            hook_spec.insert(
                "Stop".to_string(),
                json!([
                    {
                        "type": "command",
                        "command": stop_cmd
                    }
                ]),
            );
            if opts.include_post_tool {
                let post_cmd = opts.command_mode.hook_command_string(
                    agent,
                    HookEvent::PostTool,
                    opts.global,
                );
                hook_spec.insert(
                    "PostToolUse".to_string(),
                    json!([
                        {
                            "matcher": "write_file|edit_file",
                            "hooks": [
                                {
                                    "type": "command",
                                    "command": post_cmd
                                }
                            ]
                        }
                    ]),
                );
            }
            root_val
                .as_object_mut()
                .expect("object")
                .insert("adrust-mcp".to_string(), Value::Object(hook_spec));
            write_json_pretty(&path, &root_val)?;
            updated.push(path);
            continue;
        }

        let hooks_obj = root_val
            .as_object_mut()
            .expect("object")
            .entry("hooks")
            .or_insert_with(|| Value::Object(Map::new()));
        if !hooks_obj.is_object() {
            *hooks_obj = Value::Object(Map::new());
        }
        let hooks_map = hooks_obj.as_object_mut().expect("hooks object");

        let (pre_key, post_key, stop_key) = match agent {
            AgentKind::Claude | AgentKind::Codex => ("PreToolUse", "PostToolUse", "Stop"),
            AgentKind::Gemini => ("BeforeTool", "AfterTool", "AfterAgent"),
            AgentKind::Antigravity => unreachable!(),
        };

        let edit_matcher = match agent {
            AgentKind::Claude | AgentKind::Codex => Some("Write|Edit|MultiEdit"),
            AgentKind::Gemini => Some("write_file|replace|edit_file"),
            AgentKind::Antigravity => None,
        };

        if matches!(agent, AgentKind::Claude | AgentKind::Gemini) {
            let session_cmd = opts.command_mode.hook_command_string(
                agent,
                HookEvent::SessionStart,
                opts.global,
            );
            upsert_hook_entry(hooks_map, "SessionStart", None, &session_cmd);
        }

        let pre_cmd = opts
            .command_mode
            .hook_command_string(agent, HookEvent::PreTool, opts.global);
        upsert_hook_entry(hooks_map, pre_key, edit_matcher, &pre_cmd);

        let stop_cmd = opts
            .command_mode
            .hook_command_string(agent, HookEvent::Stop, opts.global);
        upsert_hook_entry(hooks_map, stop_key, None, &stop_cmd);

        if opts.include_post_tool {
            let post_cmd = opts
                .command_mode
                .hook_command_string(agent, HookEvent::PostTool, opts.global);
            upsert_hook_entry(hooks_map, post_key, edit_matcher, &post_cmd);
        }

        write_json_pretty(&path, &root_val)?;
        updated.push(path);
    }
    Ok(updated)
}

pub fn uninstall_hooks(
    project_root: &Path,
    agents: &[AgentKind],
    global: bool,
) -> Result<Vec<PathBuf>, AdrError> {
    let mut updated = Vec::new();
    for &agent in agents {
        let path = hooks_config_path(agent, project_root, global);
        if !path.exists() {
            continue;
        }
        let mut root_val = read_json_or_empty_object(&path)?;
        if agent == AgentKind::Antigravity {
            if let Some(map) = root_val.as_object_mut()
                && map.remove("adrust-mcp").is_some()
            {
                write_json_pretty(&path, &root_val)?;
                updated.push(path);
            }
            continue;
        }
        if let Some(hooks_map) = root_val.get_mut("hooks").and_then(Value::as_object_mut) {
            for event_key in [
                "SessionStart",
                "PreToolUse",
                "BeforeTool",
                "PostToolUse",
                "AfterTool",
                "Stop",
                "AfterAgent",
            ] {
                if let Some(arr) = hooks_map.get_mut(event_key).and_then(Value::as_array_mut) {
                    arr.retain(|entry| !entry_is_adrust_hook(entry));
                }
            }
            write_json_pretty(&path, &root_val)?;
            updated.push(path);
        }
    }
    Ok(updated)
}

pub fn install_mcp(project_root: &Path, opts: &SetupOptions) -> Result<Vec<PathBuf>, AdrError> {
    let mut updated = Vec::new();

    for &agent in &opts.agents {
        let (cmd, args) = opts.command_mode.mcp_command_and_args(agent, opts.global);
        let path = mcp_config_path(agent, project_root, opts.global);
        match agent {
            AgentKind::Claude | AgentKind::Gemini | AgentKind::Antigravity => {
                // Workspace-level Antigravity plugins require a sibling `plugin.json` manifest (ADR-0008).
                if agent == AgentKind::Antigravity
                    && !opts.global
                    && let Some(plugin_dir) = path.parent()
                {
                    let manifest_path = plugin_dir.join("plugin.json");
                    if !manifest_path.exists() {
                        write_json_pretty(
                            &manifest_path,
                            &json!({
                                "name": "adrust-mcp"
                            }),
                        )?;
                    }
                }
                let mut root_val = read_json_or_empty_object(&path)?;
                ensure_json_object(&mut root_val, &path)?;
                let servers = root_val
                    .as_object_mut()
                    .expect("object")
                    .entry("mcpServers")
                    .or_insert_with(|| Value::Object(Map::new()));
                if !servers.is_object() {
                    *servers = Value::Object(Map::new());
                }
                servers.as_object_mut().expect("mcpServers").insert(
                    "adrust-mcp".to_string(),
                    json!({
                        "command": cmd,
                        "args": args,
                    }),
                );
                write_json_pretty(&path, &root_val)?;
                updated.push(path);
            }
            AgentKind::Codex => {
                install_codex_mcp_toml(&path, &cmd, &args)?;
                updated.push(path);
            }
        }
    }
    Ok(updated)
}

pub fn uninstall_mcp(
    project_root: &Path,
    agents: &[AgentKind],
    global: bool,
) -> Result<Vec<PathBuf>, AdrError> {
    let mut updated = Vec::new();
    for &agent in agents {
        let path = mcp_config_path(agent, project_root, global);
        if !path.exists() {
            continue;
        }
        match agent {
            AgentKind::Claude | AgentKind::Gemini | AgentKind::Antigravity => {
                let mut root_val = read_json_or_empty_object(&path)?;
                if let Some(servers) = root_val.get_mut("mcpServers").and_then(Value::as_object_mut)
                    && servers.remove("adrust-mcp").is_some()
                {
                    write_json_pretty(&path, &root_val)?;
                    updated.push(path);
                }
            }
            AgentKind::Codex => {
                if uninstall_codex_mcp_toml(&path)? {
                    updated.push(path);
                }
            }
        }
    }
    Ok(updated)
}

pub fn status_all(
    project_root: &Path,
    agents: &[AgentKind],
    global: bool,
) -> Result<Vec<AgentStatus>, AdrError> {
    let mut out = Vec::new();
    for &agent in agents {
        let h_path = hooks_config_path(agent, project_root, global);
        let hooks_installed = if h_path.exists() {
            let val = read_json_or_empty_object(&h_path)?;
            if agent == AgentKind::Antigravity {
                val.get("adrust-mcp").is_some()
            } else {
                val.get("hooks")
                    .and_then(Value::as_object)
                    .map(|m| {
                        m.values().any(|v| {
                            v.as_array()
                                .map(|arr| arr.iter().any(entry_is_adrust_hook))
                                .unwrap_or(false)
                        })
                    })
                    .unwrap_or(false)
            }
        } else {
            false
        };

        let m_path = mcp_config_path(agent, project_root, global);
        let mcp_installed = if m_path.exists() {
            match agent {
                AgentKind::Claude | AgentKind::Gemini | AgentKind::Antigravity => {
                    let val = read_json_or_empty_object(&m_path)?;
                    val.pointer("/mcpServers/adrust-mcp").is_some()
                }
                AgentKind::Codex => {
                    let raw = fs::read_to_string(&m_path)
                        .map_err(|e| AdrError::io_with_path(m_path.clone(), e))?;
                    raw.parse::<DocumentMut>()
                        .map(|doc| {
                            doc.get("mcp_servers")
                                .and_then(Item::as_table)
                                .and_then(|t| t.get("adrust-mcp"))
                                .is_some()
                        })
                        .unwrap_or(false)
                }
            }
        } else {
            false
        };

        out.push(AgentStatus {
            agent,
            hooks_path: h_path,
            hooks_installed,
            mcp_path: m_path,
            mcp_installed,
        });
    }
    Ok(out)
}

fn upsert_hook_entry(
    hooks_map: &mut Map<String, Value>,
    event_key: &str,
    matcher: Option<&str>,
    command: &str,
) {
    let arr_val = hooks_map
        .entry(event_key.to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    if !arr_val.is_array() {
        *arr_val = Value::Array(Vec::new());
    }
    let arr = arr_val.as_array_mut().expect("array");
    // Remove any previous adrust-mcp hook entry in this event list for idempotency.
    arr.retain(|entry| !entry_is_adrust_hook(entry));

    let mut entry = Map::new();
    if let Some(m) = matcher {
        entry.insert("matcher".to_string(), Value::String(m.to_string()));
    }
    entry.insert(
        "hooks".to_string(),
        json!([
            {
                "type": "command",
                "command": command
            }
        ]),
    );
    arr.push(Value::Object(entry));
}

fn entry_is_adrust_hook(entry: &Value) -> bool {
    if let Some(cmd) = entry.get("command").and_then(Value::as_str)
        && cmd.contains(ADRUST_MARKER_TOKEN)
    {
        return true;
    }
    if let Some(sub_hooks) = entry.get("hooks").and_then(Value::as_array) {
        for h in sub_hooks {
            if let Some(cmd) = h.get("command").and_then(Value::as_str)
                && cmd.contains(ADRUST_MARKER_TOKEN)
            {
                return true;
            }
        }
    }
    false
}

fn read_json_or_empty_object(path: &Path) -> Result<Value, AdrError> {
    if !path.exists() {
        return Ok(Value::Object(Map::new()));
    }
    let raw = fs::read_to_string(path).map_err(|e| AdrError::io_with_path(path.to_path_buf(), e))?;
    if raw.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_str(&raw).map_err(|e| {
        AdrError::Hook(format!(
            "failed to parse JSON config '{}': {}",
            path.display(),
            e
        ))
    })
}

fn ensure_json_object(val: &mut Value, path: &Path) -> Result<(), AdrError> {
    if !val.is_object() {
        return Err(AdrError::Hook(format!(
            "expected top-level JSON object in '{}'",
            path.display()
        )));
    }
    Ok(())
}

fn write_json_pretty(path: &Path, val: &Value) -> Result<(), AdrError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AdrError::io_with_path(parent.to_path_buf(), e))?;
    }
    let mut rendered = serde_json::to_string_pretty(val)?;
    rendered.push('\n');
    fs::write(path, rendered).map_err(|e| AdrError::io_with_path(path.to_path_buf(), e))
}

fn install_codex_mcp_toml(path: &Path, cmd: &str, args: &[String]) -> Result<(), AdrError> {
    let mut doc = if path.exists() {
        let raw =
            fs::read_to_string(path).map_err(|e| AdrError::io_with_path(path.to_path_buf(), e))?;
        raw.parse::<DocumentMut>().map_err(|e| {
            AdrError::Hook(format!(
                "failed to parse TOML config '{}': {}",
                path.display(),
                e
            ))
        })?
    } else {
        DocumentMut::new()
    };

    if !doc.contains_key("mcp_servers") {
        let mut t = Table::new();
        t.set_implicit(true);
        doc["mcp_servers"] = Item::Table(t);
    }

    let mut server_table = Table::new();
    server_table["command"] = value(cmd);
    let mut arr = Array::new();
    for arg in args {
        arr.push(arg.as_str());
    }
    server_table["args"] = value(arr);

    if let Some(servers) = doc["mcp_servers"].as_table_mut() {
        servers["adrust-mcp"] = Item::Table(server_table);
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AdrError::io_with_path(parent.to_path_buf(), e))?;
    }
    fs::write(path, doc.to_string()).map_err(|e| AdrError::io_with_path(path.to_path_buf(), e))
}

fn uninstall_codex_mcp_toml(path: &Path) -> Result<bool, AdrError> {
    let raw = fs::read_to_string(path).map_err(|e| AdrError::io_with_path(path.to_path_buf(), e))?;
    let mut doc = raw.parse::<DocumentMut>().map_err(|e| {
        AdrError::Hook(format!(
            "failed to parse TOML config '{}': {}",
            path.display(),
            e
        ))
    })?;
    let removed = doc
        .get_mut("mcp_servers")
        .and_then(Item::as_table_mut)
        .and_then(|t| t.remove("adrust-mcp"))
        .is_some();
    if removed {
        fs::write(path, doc.to_string())
            .map_err(|e| AdrError::io_with_path(path.to_path_buf(), e))?;
    }
    Ok(removed)
}
