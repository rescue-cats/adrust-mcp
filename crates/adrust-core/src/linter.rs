use crate::config::{ResolvedProject, UserConfig, resolve_project};
use crate::constraints::validate_glob_pattern;
use crate::error::AdrError;
use crate::graph::{AdrGraph, EdgeKind};
use crate::model::{
    AdrDocument, AdrId, AdrRef, AdrStatus, FitnessCheck, LoadedProjectAdrs, NaiveDate,
    is_kebab_case,
};
use crate::parser::load_project_adrs;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintDiagnostic {
    pub code: String,
    pub severity: Severity,
    pub adr_id: Option<String>,
    pub path: PathBuf,
    pub line: Option<usize>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintReport {
    pub project: String,
    pub adr_count: usize,
    pub error_count: usize,
    pub warning_count: usize,
    pub diagnostics: Vec<LintDiagnostic>,
}

impl LintReport {
    pub fn has_errors(&self) -> bool {
        self.error_count > 0
    }

    pub fn format_human(&self) -> String {
        if self.diagnostics.is_empty() {
            return format!(
                "OK: {} ADR(s) in project '{}' passed linting with 0 errors and 0 warnings.",
                self.adr_count, self.project
            );
        }
        let mut out = String::new();
        for d in &self.diagnostics {
            let loc = match d.line {
                Some(line) => format!("{}:{}", d.path.display(), line),
                None => d.path.display().to_string(),
            };
            let id_tag = match &d.adr_id {
                Some(id) => format!(" [{}]", id),
                None => String::new(),
            };
            out.push_str(&format!(
                "{}[{}]{} {}: {}\n",
                d.severity.as_str(),
                d.code,
                id_tag,
                loc,
                d.message
            ));
        }
        out.push_str(&format!(
            "\nSummary ({}): {} error(s), {} warning(s) across {} ADR(s).",
            self.project, self.error_count, self.warning_count, self.adr_count
        ));
        out
    }

    pub fn format_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn format_sarif(&self) -> String {
        let mut results: Vec<serde_json::Value> = Vec::new();
        for d in &self.diagnostics {
            let level = match d.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            };
            let region = match d.line {
                Some(line) => serde_json::json!({ "startLine": line }),
                None => serde_json::json!({ "startLine": 1 }),
            };
            results.push(serde_json::json!({
                "ruleId": d.code,
                "level": level,
                "message": { "text": d.message },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": d.path.to_string_lossy() },
                        "region": region
                    }
                }]
            }));
        }

        let sarif = serde_json::json!({
            "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
            "version": "2.1.0",
            "runs": [{
                "tool": {
                    "driver": {
                        "name": "adrust-mcp",
                        "version": crate::version(),
                        "informationUri": "https://github.com/rescue-cats/adrust-mcp"
                    }
                },
                "results": results
            }]
        });

        serde_json::to_string_pretty(&sarif).unwrap_or_else(|_| "{}".to_string())
    }
}

const REQUIRED_MADR_SECTIONS: [&str; 3] = [
    "Context and Problem Statement",
    "Decision Outcome",
    "Consequences",
];

pub fn lint_project(
    project: &ResolvedProject,
    user_config: &UserConfig,
) -> Result<LintReport, AdrError> {
    let loaded = load_project_adrs(project)?;
    Ok(lint_loaded_adrs(project, &loaded, user_config))
}

pub fn lint_loaded_adrs(
    project: &ResolvedProject,
    loaded: &LoadedProjectAdrs,
    user_config: &UserConfig,
) -> LintReport {
    let mut diagnostics: Vec<LintDiagnostic> = Vec::new();

    // 1. Report parse failures (missing/invalid YAML frontmatter, unknown keys via deny_unknown_fields).
    for fail in &loaded.parse_failures {
        diagnostics.push(LintDiagnostic {
            code: "ADR001".to_string(),
            severity: Severity::Error,
            adr_id: None,
            path: fail.path.clone(),
            line: Some(1),
            message: fail.message.clone(),
        });
    }

    let docs = &loaded.documents;
    let mut docs_by_id: BTreeMap<String, &AdrDocument> = BTreeMap::new();
    let mut duplicate_ids: BTreeSet<String> = BTreeSet::new();

    for doc in docs {
        let id = &doc.frontmatter.id;
        if docs_by_id.contains_key(id) {
            duplicate_ids.insert(id.clone());
        } else {
            docs_by_id.insert(id.clone(), doc);
        }
    }

    // Cache loaded IDs for any registered external projects referenced in cross-project links.
    let mut external_project_ids: BTreeMap<String, Option<BTreeSet<String>>> = BTreeMap::new();

    // 2. Per-document structural, frontmatter, filename, and MADR body checks.
    for doc in docs {
        let fm = &doc.frontmatter;
        let id_opt = Some(fm.id.clone());

        if duplicate_ids.contains(&fm.id) {
            diagnostics.push(LintDiagnostic {
                code: "ADR006".to_string(),
                severity: Severity::Error,
                adr_id: id_opt.clone(),
                path: doc.path.clone(),
                line: Some(2),
                message: format!("duplicate ADR ID '{}' found in project", fm.id),
            });
        }

        // Validate ID format and filename match.
        match AdrId::parse(
            &fm.id,
            &project.config.naming.id_prefix,
            project.config.naming.id_padding,
        ) {
            Ok(parsed_id) => {
                match project.config.naming.extract_filename_number(&doc.filename) {
                    Some(file_num) if file_num == parsed_id.number => {}
                    Some(file_num) => {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR007".to_string(),
                            severity: Severity::Error,
                            adr_id: id_opt.clone(),
                            path: doc.path.clone(),
                            line: Some(1),
                            message: format!(
                                "filename '{}' has number {} which does not match frontmatter id '{}'",
                                doc.filename, file_num, fm.id
                            ),
                        });
                    }
                    None => {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR007".to_string(),
                            severity: Severity::Error,
                            adr_id: id_opt.clone(),
                            path: doc.path.clone(),
                            line: Some(1),
                            message: format!(
                                "filename '{}' does not match configured pattern '{}'",
                                doc.filename, project.config.naming.filename_pattern
                            ),
                        });
                    }
                }
            }
            Err(err) => {
                diagnostics.push(LintDiagnostic {
                    code: "ADR002".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: err,
                });
            }
        }

        // Title non-empty.
        if fm.title.trim().is_empty() {
            diagnostics.push(LintDiagnostic {
                code: "ADR003".to_string(),
                severity: Severity::Error,
                adr_id: id_opt.clone(),
                path: doc.path.clone(),
                line: Some(2),
                message: "frontmatter 'title' must not be empty".to_string(),
            });
        }

        // Date and updated date checks.
        let parsed_date = match NaiveDate::parse(&fm.date) {
            Ok(d) => Some(d),
            Err(err) => {
                diagnostics.push(LintDiagnostic {
                    code: "ADR004".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: err,
                });
                None
            }
        };

        if let Some(updated_str) = &fm.updated {
            match NaiveDate::parse(updated_str) {
                Ok(upd) => {
                    if let Some(d) = parsed_date
                        && upd < d
                    {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR005".to_string(),
                            severity: Severity::Error,
                            adr_id: id_opt.clone(),
                            path: doc.path.clone(),
                            line: Some(2),
                            message: format!(
                                "frontmatter 'updated' ({}) must be >= 'date' ({})",
                                updated_str, fm.date
                            ),
                        });
                    }
                }
                Err(err) => {
                    diagnostics.push(LintDiagnostic {
                        code: "ADR005".to_string(),
                        severity: Severity::Error,
                        adr_id: id_opt.clone(),
                        path: doc.path.clone(),
                        line: Some(2),
                        message: format!("invalid 'updated' date: {}", err),
                    });
                }
            }
        }

        // Summary validation (ADR-0010): error if empty, warn if >240 chars or missing on accepted ADRs.
        match &fm.summary {
            Some(summary) if summary.trim().is_empty() => {
                diagnostics.push(LintDiagnostic {
                    code: "ADR017".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: "frontmatter 'summary' must not be empty when specified".to_string(),
                });
            }
            Some(summary) if summary.trim().chars().count() > 240 => {
                diagnostics.push(LintDiagnostic {
                    code: "ADR105".to_string(),
                    severity: Severity::Warning,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: format!(
                        "frontmatter 'summary' is {} chars (recommended <= 240 chars for token economy)",
                        summary.trim().chars().count()
                    ),
                });
            }
            None if fm.status == AdrStatus::Accepted => {
                diagnostics.push(LintDiagnostic {
                    code: "ADR105".to_string(),
                    severity: Severity::Warning,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: "accepted ADR is missing optional 'summary' TL;DR (recommended for compact constraint briefs)".to_string(),
                });
            }
            _ => {}
        }

        // applies_to glob validation (ADR-0010): blocking error on invalid glob syntax or traversal.
        for glob in &fm.applies_to {
            if let Err(err) = validate_glob_pattern(glob) {
                diagnostics.push(LintDiagnostic {
                    code: "ADR018".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: err,
                });
            }
        }

        // Declarative fitness checks static validation across all ADRs (ADR-0011).
        validate_fitness_checks(doc, &mut diagnostics);

        // Deciders non-empty entries.
        for decider in &fm.deciders {
            if decider.trim().is_empty() {
                diagnostics.push(LintDiagnostic {
                    code: "ADR008".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: "frontmatter 'deciders' contains an empty entry".to_string(),
                });
            }
        }

        // Tags style check (lowercase kebab-case warning).
        for tag in &fm.tags {
            if !is_kebab_case(tag) {
                diagnostics.push(LintDiagnostic {
                    code: "ADR103".to_string(),
                    severity: Severity::Warning,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: format!("tag '{}' should be lowercase kebab-case", tag),
                });
            }
        }

        // Relation arrays validation (format, self-ref, duplicates, target existence).
        validate_relation_list(
            doc,
            "supersedes",
            &fm.supersedes,
            project,
            &docs_by_id,
            user_config,
            &mut external_project_ids,
            &mut diagnostics,
        );
        validate_relation_list(
            doc,
            "superseded_by",
            &fm.superseded_by,
            project,
            &docs_by_id,
            user_config,
            &mut external_project_ids,
            &mut diagnostics,
        );
        validate_relation_list(
            doc,
            "relates_to",
            &fm.relates_to,
            project,
            &docs_by_id,
            user_config,
            &mut external_project_ids,
            &mut diagnostics,
        );
        validate_relation_list(
            doc,
            "depends_on",
            &fm.depends_on,
            project,
            &docs_by_id,
            user_config,
            &mut external_project_ids,
            &mut diagnostics,
        );

        // Inline Markdown ADR link validation.
        for link in &doc.inline_links {
            let target_path_part = link.target.split('#').next().unwrap_or(&link.target);
            let exists = if target_path_part.ends_with(".md") {
                let resolved_path = doc
                    .path
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(target_path_part);
                resolved_path.is_file()
            } else if let Some(ref id) = link.resolved_id {
                docs_by_id.contains_key(id)
            } else {
                false
            };

            if !exists {
                diagnostics.push(LintDiagnostic {
                    code: "ADR012".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(link.line),
                    message: format!(
                        "broken inline Markdown ADR link '[{}]({})'",
                        link.label, link.target
                    ),
                });
            }
        }

        // H1 title warning.
        match &doc.h1_title {
            None => {
                diagnostics.push(LintDiagnostic {
                    code: "ADR102".to_string(),
                    severity: Severity::Warning,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: None,
                    message: format!(
                        "missing '# {}' H1 heading matching frontmatter title",
                        fm.title
                    ),
                });
            }
            Some(h1) if h1.trim() != fm.title.trim() => {
                diagnostics.push(LintDiagnostic {
                    code: "ADR102".to_string(),
                    severity: Severity::Warning,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: None,
                    message: format!(
                        "Markdown H1 '{}' does not match frontmatter title '{}'",
                        h1, fm.title
                    ),
                });
            }
            _ => {}
        }

        // MADR core section validation for required statuses (default: Accepted, Superseded).
        if project
            .config
            .lint
            .require_madr_sections_for
            .contains(&fm.status)
        {
            for required in REQUIRED_MADR_SECTIONS {
                let found = doc
                    .sections
                    .iter()
                    .find(|s| s.heading.eq_ignore_ascii_case(required));
                match found {
                    None => {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR016".to_string(),
                            severity: Severity::Error,
                            adr_id: id_opt.clone(),
                            path: doc.path.clone(),
                            line: None,
                            message: format!(
                                "status '{}' requires MADR section '## {}'",
                                fm.status, required
                            ),
                        });
                    }
                    Some(sec) if sec.content.trim().is_empty() => {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR016".to_string(),
                            severity: Severity::Error,
                            adr_id: id_opt.clone(),
                            path: doc.path.clone(),
                            line: Some(sec.line),
                            message: format!(
                                "required MADR section '## {}' must not be empty for status '{}'",
                                required, fm.status
                            ),
                        });
                    }
                    Some(sec) if doc.todo_sections.iter().any(|h| h.eq_ignore_ascii_case(required)) => {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR016".to_string(),
                            severity: Severity::Error,
                            adr_id: id_opt.clone(),
                            path: doc.path.clone(),
                            line: Some(sec.line),
                            message: format!(
                                "required MADR section '## {}' contains unresolved TODO/TBD marker for status '{}'",
                                required, fm.status
                            ),
                        });
                    }
                    _ => {}
                }
            }
        }

        // Trailing whitespace style warning (report once per file on first offending line).
        for (idx, line) in doc.raw_content.lines().enumerate() {
            if line.ends_with(' ') || line.ends_with('\t') {
                diagnostics.push(LintDiagnostic {
                    code: "ADR104".to_string(),
                    severity: Severity::Warning,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(idx + 1),
                    message: "line has trailing whitespace".to_string(),
                });
                break;
            }
        }
    }

    // 3. Cross-ADR bidirectional supersession invariants (ADR-0003) and relates_to symmetry warnings.
    for doc in docs {
        let fm = &doc.frontmatter;
        let id_opt = Some(fm.id.clone());

        // Forward invariant: active supersession only when status is NOT Proposed and NOT Rejected.
        let is_active_superseder = matches!(
            fm.status,
            AdrStatus::Accepted | AdrStatus::Superseded | AdrStatus::Deprecated
        );
        if is_active_superseder {
            for target_raw in &fm.supersedes {
                if target_raw.contains(':') {
                    continue; // Cross-project supersession is validated read-only for existence only.
                }
                if let Some(target_doc) = docs_by_id.get(target_raw) {
                    if target_doc.frontmatter.status != AdrStatus::Superseded {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR013".to_string(),
                            severity: Severity::Error,
                            adr_id: id_opt.clone(),
                            path: doc.path.clone(),
                            line: Some(2),
                            message: format!(
                                "{} (status: {}) supersedes {}, but {} has status '{}' instead of 'superseded'",
                                fm.id,
                                fm.status,
                                target_raw,
                                target_raw,
                                target_doc.frontmatter.status
                            ),
                        });
                    }
                    if !target_doc.frontmatter.superseded_by.contains(&fm.id) {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR013".to_string(),
                            severity: Severity::Error,
                            adr_id: id_opt.clone(),
                            path: doc.path.clone(),
                            line: Some(2),
                            message: format!(
                                "{} supersedes {}, but {} does not list {} in 'superseded_by'",
                                fm.id, target_raw, target_raw, fm.id
                            ),
                        });
                    }
                }
            }
        }

        // Reverse invariant: superseded status requires valid non-empty superseded_by.
        if fm.status == AdrStatus::Superseded {
            if fm.superseded_by.is_empty() {
                diagnostics.push(LintDiagnostic {
                    code: "ADR014".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: format!(
                        "{} has status 'superseded' but 'superseded_by' is empty",
                        fm.id
                    ),
                });
            }
            for replacer_raw in &fm.superseded_by {
                if replacer_raw.contains(':') {
                    continue;
                }
                if let Some(replacer_doc) = docs_by_id.get(replacer_raw) {
                    if !replacer_doc.frontmatter.supersedes.contains(&fm.id) {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR014".to_string(),
                            severity: Severity::Error,
                            adr_id: id_opt.clone(),
                            path: doc.path.clone(),
                            line: Some(2),
                            message: format!(
                                "{} lists {} in 'superseded_by', but {} does not list {} in 'supersedes'",
                                fm.id, replacer_raw, replacer_raw, fm.id
                            ),
                        });
                    }
                    if matches!(
                        replacer_doc.frontmatter.status,
                        AdrStatus::Proposed | AdrStatus::Rejected
                    ) {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR014".to_string(),
                            severity: Severity::Error,
                            adr_id: id_opt.clone(),
                            path: doc.path.clone(),
                            line: Some(2),
                            message: format!(
                                "{} lists {} in 'superseded_by', but {} has status '{}' (not accepted)",
                                fm.id, replacer_raw, replacer_raw, replacer_doc.frontmatter.status
                            ),
                        });
                    }
                }
            }
        } else if !fm.superseded_by.is_empty() {
            diagnostics.push(LintDiagnostic {
                code: "ADR014".to_string(),
                severity: Severity::Error,
                adr_id: id_opt.clone(),
                path: doc.path.clone(),
                line: Some(2),
                message: format!(
                    "{} lists 'superseded_by' but status is '{}' instead of 'superseded'",
                    fm.id, fm.status
                ),
            });
        }

        // One-sided relates_to warning.
        for rel_raw in &fm.relates_to {
            if rel_raw.contains(':') {
                continue;
            }
            if let Some(rel_doc) = docs_by_id.get(rel_raw)
                && !rel_doc.frontmatter.relates_to.contains(&fm.id)
            {
                diagnostics.push(LintDiagnostic {
                    code: "ADR101".to_string(),
                    severity: Severity::Warning,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: format!(
                        "one-sided 'relates_to': {} relates to {}, but {} does not list {}",
                        fm.id, rel_raw, rel_raw, fm.id
                    ),
                });
            }
        }
    }

    // 4. Graph cycle detection on `supersedes` and `depends_on`.
    let graph = AdrGraph::build(&project.name, docs);
    for (edge_kind, label) in [
        (EdgeKind::Supersedes, "supersedes"),
        (EdgeKind::DependsOn, "depends_on"),
    ] {
        for cycle in graph.find_cycles(edge_kind) {
            let first_id = cycle.first().cloned();
            let path = first_id
                .as_deref()
                .and_then(|id| docs_by_id.get(id))
                .map(|d| d.path.clone())
                .unwrap_or_else(|| project.adr_dir.clone());
            diagnostics.push(LintDiagnostic {
                code: "ADR015".to_string(),
                severity: Severity::Error,
                adr_id: first_id,
                path,
                line: None,
                message: format!("cycle detected in '{}' graph: {}", label, cycle.join(" -> ")),
            });
        }
    }

    diagnostics.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.code.cmp(&b.code))
    });

    let error_count = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let warning_count = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .count();

    LintReport {
        project: project.name.clone(),
        adr_count: docs.len() + loaded.parse_failures.len(),
        error_count,
        warning_count,
        diagnostics,
    }
}

fn validate_fitness_checks(doc: &AdrDocument, diagnostics: &mut Vec<LintDiagnostic>) {
    let fm = &doc.frontmatter;
    let id_opt = Some(fm.id.clone());
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();

    for (idx, check) in fm.checks.iter().enumerate() {
        let label = check.effective_id(idx);

        if let Some(raw_id) = check.id() {
            if !is_kebab_case(raw_id) {
                diagnostics.push(LintDiagnostic {
                    code: "ADR019".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: format!(
                        "check id '{}' must be non-empty lowercase kebab-case",
                        raw_id
                    ),
                });
            } else if !seen_ids.insert(raw_id.to_string()) {
                diagnostics.push(LintDiagnostic {
                    code: "ADR019".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: format!("duplicate check id '{}' in ADR {}", raw_id, fm.id),
                });
            }
        }

        if let Some(msg) = check.message()
            && msg.trim().is_empty()
        {
            diagnostics.push(LintDiagnostic {
                code: "ADR019".to_string(),
                severity: Severity::Error,
                adr_id: id_opt.clone(),
                path: doc.path.clone(),
                line: Some(2),
                message: format!("check '{}' message must not be empty when specified", label),
            });
        }

        for glob in check.paths() {
            if let Err(err) = validate_glob_pattern(glob) {
                diagnostics.push(LintDiagnostic {
                    code: "ADR019".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: format!("check '{}': invalid path glob: {}", label, err),
                });
            }
        }

        for glob in check.exclude() {
            if let Err(err) = validate_glob_pattern(glob) {
                diagnostics.push(LintDiagnostic {
                    code: "ADR019".to_string(),
                    severity: Severity::Error,
                    adr_id: id_opt.clone(),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: format!("check '{}': invalid exclude glob: {}", label, err),
                });
            }
        }

        match check {
            FitnessCheck::ForbidPattern { pattern, .. }
            | FitnessCheck::RequirePattern { pattern, .. } => {
                if pattern.trim().is_empty() {
                    diagnostics.push(LintDiagnostic {
                        code: "ADR019".to_string(),
                        severity: Severity::Error,
                        adr_id: id_opt.clone(),
                        path: doc.path.clone(),
                        line: Some(2),
                        message: format!("check '{}' pattern must not be empty", label),
                    });
                } else if let Err(err) = RegexBuilder::new(pattern).multi_line(true).build() {
                    diagnostics.push(LintDiagnostic {
                        code: "ADR019".to_string(),
                        severity: Severity::Error,
                        adr_id: id_opt.clone(),
                        path: doc.path.clone(),
                        line: Some(2),
                        message: format!("check '{}' has invalid regex '{}': {}", label, pattern, err),
                    });
                }

                if check.effective_paths(&fm.applies_to).is_empty() {
                    diagnostics.push(LintDiagnostic {
                        code: "ADR019".to_string(),
                        severity: Severity::Error,
                        adr_id: id_opt.clone(),
                        path: doc.path.clone(),
                        line: Some(2),
                        message: format!(
                            "check '{}' has no 'paths' and ADR '{}' has empty 'applies_to'",
                            label, fm.id
                        ),
                    });
                }
            }
            FitnessCheck::ForbidFiles { paths, .. } | FitnessCheck::RequireFiles { paths, .. } => {
                if paths.is_empty() {
                    diagnostics.push(LintDiagnostic {
                        code: "ADR019".to_string(),
                        severity: Severity::Error,
                        adr_id: id_opt.clone(),
                        path: doc.path.clone(),
                        line: Some(2),
                        message: format!(
                            "check '{}' ({}) requires at least one glob in 'paths'",
                            label,
                            check.kind().as_str()
                        ),
                    });
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_relation_list(
    doc: &AdrDocument,
    field_name: &str,
    items: &[String],
    project: &ResolvedProject,
    docs_by_id: &BTreeMap<String, &AdrDocument>,
    user_config: &UserConfig,
    external_cache: &mut BTreeMap<String, Option<BTreeSet<String>>>,
    diagnostics: &mut Vec<LintDiagnostic>,
) {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for raw in items {
        if !seen.insert(raw.as_str()) {
            diagnostics.push(LintDiagnostic {
                code: "ADR009".to_string(),
                severity: Severity::Error,
                adr_id: Some(doc.frontmatter.id.clone()),
                path: doc.path.clone(),
                line: Some(2),
                message: format!("duplicate reference '{}' in '{}'", raw, field_name),
            });
            continue;
        }

        let parsed = match AdrRef::parse(
            raw,
            &project.config.naming.id_prefix,
            project.config.naming.id_padding,
        ) {
            Ok(r) => r,
            Err(err) => {
                diagnostics.push(LintDiagnostic {
                    code: "ADR009".to_string(),
                    severity: Severity::Error,
                    adr_id: Some(doc.frontmatter.id.clone()),
                    path: doc.path.clone(),
                    line: Some(2),
                    message: format!("invalid reference in '{}': {}", field_name, err),
                });
                continue;
            }
        };

        match &parsed.project {
            None => {
                if parsed.id == doc.frontmatter.id {
                    diagnostics.push(LintDiagnostic {
                        code: "ADR009".to_string(),
                        severity: Severity::Error,
                        adr_id: Some(doc.frontmatter.id.clone()),
                        path: doc.path.clone(),
                        line: Some(2),
                        message: format!(
                            "self-reference '{}' is not allowed in '{}'",
                            raw, field_name
                        ),
                    });
                } else if !docs_by_id.contains_key(&parsed.id) {
                    diagnostics.push(LintDiagnostic {
                        code: "ADR010".to_string(),
                        severity: Severity::Error,
                        adr_id: Some(doc.frontmatter.id.clone()),
                        path: doc.path.clone(),
                        line: Some(2),
                        message: format!(
                            "broken link in '{}': target '{}' does not exist in project '{}'",
                            field_name, parsed.id, project.name
                        ),
                    });
                }
            }
            Some(ext_project) => {
                let ext_ids = lookup_external_project_ids(ext_project, user_config, external_cache);
                match ext_ids {
                    Some(ids) => {
                        if !ids.contains(&parsed.id) {
                            diagnostics.push(LintDiagnostic {
                                code: "ADR011".to_string(),
                                severity: Severity::Error,
                                adr_id: Some(doc.frontmatter.id.clone()),
                                path: doc.path.clone(),
                                line: Some(2),
                                message: format!(
                                    "broken cross-project link '{}' in '{}': '{}' not found in registered project '{}'",
                                    raw, field_name, parsed.id, ext_project
                                ),
                            });
                        }
                    }
                    None => {
                        diagnostics.push(LintDiagnostic {
                            code: "ADR011".to_string(),
                            severity: Severity::Warning,
                            adr_id: Some(doc.frontmatter.id.clone()),
                            path: doc.path.clone(),
                            line: Some(2),
                            message: format!(
                                "cross-project link '{}' in '{}' references unregistered project '{}'",
                                raw, field_name, ext_project
                            ),
                        });
                    }
                }
            }
        }
    }
}

fn lookup_external_project_ids<'a>(
    project_name: &str,
    user_config: &UserConfig,
    cache: &'a mut BTreeMap<String, Option<BTreeSet<String>>>,
) -> Option<&'a BTreeSet<String>> {
    if !cache.contains_key(project_name) {
        let entry = match user_config.projects.get(project_name) {
            Some(path) => match resolve_project(path, user_config)
                .and_then(|proj| load_project_adrs(&proj))
            {
                Ok(loaded) => {
                    let set: BTreeSet<String> = loaded
                        .documents
                        .into_iter()
                        .map(|d| d.frontmatter.id)
                        .collect();
                    Some(set)
                }
                Err(_) => Some(BTreeSet::new()),
            },
            None => None,
        };
        cache.insert(project_name.to_string(), entry);
    }
    cache.get(project_name).and_then(|opt| opt.as_ref())
}
