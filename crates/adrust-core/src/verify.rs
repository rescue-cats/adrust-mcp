use crate::config::{DeadAppliesToPolicy, ResolvedProject};
use crate::constraints::{collect_git_changed_paths, glob_matches, validate_glob_pattern};
use crate::error::AdrError;
use crate::model::{AdrDocument, AdrStatus, CheckSeverity, FitnessCheck, PatternScope};
use crate::parser::load_project_adrs;
use ignore::WalkBuilder;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// Options controlling `verify_project` execution (ADR-0011).
#[derive(Debug, Clone, Default)]
pub struct VerifyOptions {
    pub diff_only: bool,
    pub base_ref: Option<String>,
    pub changed_paths: Option<Vec<String>>,
    pub adr_ids: Vec<String>,
    pub include_proposed: bool,
    pub max_matches_per_check: Option<usize>,
}

/// Source location associated with a fitness check finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyLocation {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

/// Individual architectural fitness check violation or warning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyFinding {
    pub rule_id: String,
    pub adr_id: String,
    pub check_id: String,
    pub kind: String,
    pub severity: CheckSeverity,
    pub message: String,
    pub total_matches: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<VerifyLocation>,
}

/// Summary report returned by `verify_project`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    pub project: String,
    pub adrs_checked: usize,
    pub checks_evaluated: usize,
    pub error_count: usize,
    pub warning_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<VerifyFinding>,
}

impl VerifyReport {
    pub fn has_errors(&self) -> bool {
        self.error_count > 0
    }

    pub fn has_failures(&self, deny_warnings: bool) -> bool {
        self.error_count > 0 || (deny_warnings && self.warning_count > 0)
    }

    pub fn format_human(&self) -> String {
        if self.findings.is_empty() {
            return format!(
                "OK: {} ADR(s) ({} check(s)) in project '{}' passed verification with 0 errors and 0 warnings.",
                self.adrs_checked, self.checks_evaluated, self.project
            );
        }

        let mut out = String::new();
        for f in &self.findings {
            out.push_str(&format!(
                "{}[{}] ({}): {}\n",
                f.severity.as_str(),
                f.rule_id,
                f.kind,
                f.message
            ));
            for loc in &f.locations {
                let loc_str = match loc.line {
                    Some(line) => format!("{}:{}", loc.path, line),
                    None => loc.path.clone(),
                };
                match &loc.snippet {
                    Some(snip) if !snip.is_empty() => {
                        out.push_str(&format!("  -> {} | {}\n", loc_str, snip));
                    }
                    _ => {
                        out.push_str(&format!("  -> {}\n", loc_str));
                    }
                }
            }
            if f.total_matches > f.locations.len() {
                out.push_str(&format!(
                    "  ... (+{} more match(es))\n",
                    f.total_matches - f.locations.len()
                ));
            }
        }
        out.push_str(&format!(
            "\nSummary ({}): {} error(s), {} warning(s) across {} ADR(s) ({} check(s)).",
            self.project, self.error_count, self.warning_count, self.adrs_checked, self.checks_evaluated
        ));
        out
    }

    pub fn format_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn format_sarif(&self) -> String {
        let mut results: Vec<serde_json::Value> = Vec::new();
        for f in &self.findings {
            let level = match f.severity {
                CheckSeverity::Error => "error",
                CheckSeverity::Warning => "warning",
            };
            if f.locations.is_empty() {
                results.push(serde_json::json!({
                    "ruleId": f.rule_id,
                    "level": level,
                    "message": { "text": f.message }
                }));
            } else {
                for loc in &f.locations {
                    let start_line = loc.line.unwrap_or(1);
                    results.push(serde_json::json!({
                        "ruleId": f.rule_id,
                        "level": level,
                        "message": { "text": f.message },
                        "locations": [{
                            "physicalLocation": {
                                "artifactLocation": { "uri": loc.path },
                                "region": { "startLine": start_line }
                            }
                        }]
                    }));
                }
            }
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

/// Evaluate declarative architectural fitness checks and dead `applies_to` globs for a project (ADR-0011).
pub fn verify_project(
    project: &ResolvedProject,
    options: &VerifyOptions,
) -> Result<VerifyReport, AdrError> {
    for glob in &project.config.verify.exclude {
        validate_glob_pattern(glob).map_err(|e| {
            AdrError::Config(format!("invalid [verify].exclude glob in adrust.toml: {}", e))
        })?;
    }

    let loaded = load_project_adrs(project)?;
    let mut docs_by_id: BTreeMap<String, &AdrDocument> = BTreeMap::new();
    for doc in &loaded.documents {
        docs_by_id.insert(doc.frontmatter.id.clone(), doc);
    }

    // Validate explicit ADR ID filters if requested.
    let id_filter: Option<BTreeSet<String>> = if options.adr_ids.is_empty() {
        None
    } else {
        let mut set = BTreeSet::new();
        for id in &options.adr_ids {
            if !docs_by_id.contains_key(id) {
                return Err(AdrError::NotFound(format!(
                    "ADR '{}' not found in project '{}'",
                    id, project.name
                )));
            }
            set.insert(id.clone());
        }
        Some(set)
    };

    // Determine eligible ADRs by status and optional ID filter.
    let mut target_docs: Vec<&AdrDocument> = loaded
        .documents
        .iter()
        .filter(|doc| {
            let status_ok = doc.frontmatter.status == AdrStatus::Accepted
                || (options.include_proposed && doc.frontmatter.status == AdrStatus::Proposed);
            let id_ok = match &id_filter {
                Some(set) => set.contains(&doc.frontmatter.id),
                None => true,
            };
            status_ok && id_ok
        })
        .collect();

    // If `--diff` is active, apply ADR-scoped full evaluation: keep every eligible ADR whose
    // own file, `applies_to` globs, or check `paths` intersect any changed path in the diff.
    let changed_paths: Vec<String> = if options.diff_only {
        let raw_changed = match &options.changed_paths {
            Some(paths) => paths.clone(),
            None => collect_git_changed_paths(&project.root, options.base_ref.as_deref())?,
        };
        let normalized: Vec<String> = raw_changed
            .into_iter()
            .map(|p| p.replace('\\', "/").trim_start_matches("./").to_string())
            .filter(|p| !p.is_empty())
            .collect();

        target_docs.retain(|doc| adr_is_touched_by_diff(project, doc, &normalized));
        normalized
    } else {
        Vec::new()
    };

    if target_docs.is_empty() {
        return Ok(VerifyReport {
            project: project.name.clone(),
            adrs_checked: 0,
            checks_evaluated: 0,
            error_count: 0,
            warning_count: 0,
            changed_paths,
            findings: Vec::new(),
        });
    }

    let workspace_files = discover_workspace_files(project)?;
    let mut content_cache: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut findings: Vec<VerifyFinding> = Vec::new();
    let mut checks_evaluated = 0usize;

    for doc in &target_docs {
        let fm = &doc.frontmatter;
        let adr_rel = repo_relative_path(project, &doc.path);

        // 1. Dead `applies_to` glob check (only on Accepted ADRs; Proposed ADRs may precede files).
        if fm.status == AdrStatus::Accepted
            && project.config.verify.dead_applies_to != DeadAppliesToPolicy::Off
        {
            let dead_severity = match project.config.verify.dead_applies_to {
                DeadAppliesToPolicy::Error => CheckSeverity::Error,
                DeadAppliesToPolicy::Warning => CheckSeverity::Warning,
                DeadAppliesToPolicy::Off => CheckSeverity::Warning,
            };
            for glob in &fm.applies_to {
                checks_evaluated += 1;
                let any_match = workspace_files.iter().any(|f| glob_matches(glob, f));
                if !any_match {
                    findings.push(VerifyFinding {
                        rule_id: format!("{}/dead-applies-to", fm.id),
                        adr_id: fm.id.clone(),
                        check_id: "dead-applies-to".to_string(),
                        kind: "dead_applies_to".to_string(),
                        severity: dead_severity,
                        message: format!(
                            "applies_to glob '{}' matched 0 files in workspace (code moved/deleted?)",
                            glob
                        ),
                        total_matches: 1,
                        locations: vec![VerifyLocation {
                            path: adr_rel.clone(),
                            line: Some(2),
                            snippet: Some(glob.clone()),
                        }],
                    });
                }
            }
        }

        // 2. Declarative fitness checks declared in frontmatter `checks:`.
        for (idx, check) in fm.checks.iter().enumerate() {
            checks_evaluated += 1;
            if let Some(finding) = evaluate_check(
                project,
                doc,
                &adr_rel,
                check,
                idx,
                &workspace_files,
                &mut content_cache,
                options.max_matches_per_check,
            ) {
                findings.push(finding);
            }
        }
    }

    findings.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.adr_id.cmp(&b.adr_id))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });

    let error_count = findings
        .iter()
        .filter(|f| f.severity == CheckSeverity::Error)
        .count();
    let warning_count = findings
        .iter()
        .filter(|f| f.severity == CheckSeverity::Warning)
        .count();

    Ok(VerifyReport {
        project: project.name.clone(),
        adrs_checked: target_docs.len(),
        checks_evaluated,
        error_count,
        warning_count,
        changed_paths,
        findings,
    })
}

/// Discover all workspace files respecting `.gitignore`, skipping `.git/` and `[verify].exclude`.
pub fn discover_workspace_files(project: &ResolvedProject) -> Result<Vec<String>, AdrError> {
    let mut files: Vec<String> = Vec::new();
    let walker = WalkBuilder::new(&project.root)
        .hidden(false)
        .require_git(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .ignore(false)
        .parents(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();

    for entry_res in walker {
        let Ok(entry) = entry_res else {
            continue;
        };
        let Some(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let rel = match entry.path().strip_prefix(&project.root) {
            Ok(p) => p.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        if rel.is_empty() {
            continue;
        }
        if project
            .config
            .verify
            .exclude
            .iter()
            .any(|ex| glob_matches(ex, &rel))
        {
            continue;
        }
        files.push(rel);
    }

    files.sort();
    Ok(files)
}

fn adr_is_touched_by_diff(
    project: &ResolvedProject,
    doc: &AdrDocument,
    changed_paths: &[String],
) -> bool {
    let adr_rel = repo_relative_path(project, &doc.path);
    for path in changed_paths {
        if path == &adr_rel {
            return true;
        }
        if doc
            .frontmatter
            .applies_to
            .iter()
            .any(|g| glob_matches(g, path))
        {
            return true;
        }
        for check in &doc.frontmatter.checks {
            let paths = check.effective_paths(&doc.frontmatter.applies_to);
            if paths.iter().any(|g| glob_matches(g, path))
                && !check.exclude().iter().any(|ex| glob_matches(ex, path))
            {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn evaluate_check(
    project: &ResolvedProject,
    doc: &AdrDocument,
    adr_rel: &str,
    check: &FitnessCheck,
    idx: usize,
    workspace_files: &[String],
    content_cache: &mut BTreeMap<String, Option<String>>,
    max_matches: Option<usize>,
) -> Option<VerifyFinding> {
    let fm = &doc.frontmatter;
    let check_id = check.effective_id(idx);
    let rule_id = format!("{}/{}", fm.id, check_id);
    let kind_str = check.kind().as_str().to_string();
    let severity = check.severity();
    let effective_paths = check.effective_paths(&fm.applies_to);
    let excludes = check.exclude();

    if effective_paths.is_empty() {
        return Some(VerifyFinding {
            rule_id,
            adr_id: fm.id.clone(),
            check_id,
            kind: kind_str,
            severity: CheckSeverity::Error,
            message: "check has no 'paths' and ADR has empty 'applies_to'".to_string(),
            total_matches: 1,
            locations: vec![VerifyLocation {
                path: adr_rel.to_string(),
                line: Some(2),
                snippet: None,
            }],
        });
    }

    match check {
        FitnessCheck::ForbidPattern {
            pattern,
            allow_empty,
            allow_inline_ignore,
            ..
        } => {
            let re = match RegexBuilder::new(pattern).multi_line(true).build() {
                Ok(r) => r,
                Err(err) => {
                    return Some(VerifyFinding {
                        rule_id,
                        adr_id: fm.id.clone(),
                        check_id,
                        kind: kind_str,
                        severity: CheckSeverity::Error,
                        message: format!("invalid regex '{}': {}", pattern, err),
                        total_matches: 1,
                        locations: vec![VerifyLocation {
                            path: adr_rel.to_string(),
                            line: Some(2),
                            snippet: None,
                        }],
                    });
                }
            };

            let matched_files = filter_matching_files(workspace_files, effective_paths, excludes);
            if matched_files.is_empty() {
                if *allow_empty {
                    return None;
                }
                return Some(VerifyFinding {
                    rule_id,
                    adr_id: fm.id.clone(),
                    check_id,
                    kind: kind_str,
                    severity: CheckSeverity::Warning,
                    message: format!(
                        "forbid_pattern '{}' matched 0 files (check paths/applies_to or set allow_empty: true)",
                        pattern
                    ),
                    total_matches: 0,
                    locations: vec![VerifyLocation {
                        path: adr_rel.to_string(),
                        line: Some(2),
                        snippet: None,
                    }],
                });
            }

            let mut violations: Vec<VerifyLocation> = Vec::new();
            for rel_path in matched_files {
                let Some(text) = read_utf8_cached(project, rel_path, content_cache) else {
                    continue;
                };
                let line_starts = compute_line_starts(text);
                for m in re.find_iter(text) {
                    let line_idx = byte_offset_to_line_index(&line_starts, m.start());
                    let cur_line = line_slice(text, &line_starts, line_idx);
                    let prev_line = if line_idx > 0 {
                        Some(line_slice(text, &line_starts, line_idx - 1))
                    } else {
                        None
                    };
                    if *allow_inline_ignore
                        && (line_has_allow(cur_line, &fm.id, check.id())
                            || prev_line
                                .is_some_and(|pl| line_has_allow(pl, &fm.id, check.id())))
                    {
                        continue;
                    }
                    violations.push(VerifyLocation {
                        path: rel_path.to_string(),
                        line: Some(line_idx + 1),
                        snippet: Some(truncate_snippet(cur_line.trim(), 160)),
                    });
                }
            }

            if violations.is_empty() {
                return None;
            }

            let total_matches = violations.len();
            if let Some(cap) = max_matches {
                violations.truncate(cap);
            }
            let message = check.message().map(ToString::to_string).unwrap_or_else(|| {
                format!(
                    "forbidden pattern '{}' matched {} time(s)",
                    pattern, total_matches
                )
            });

            Some(VerifyFinding {
                rule_id,
                adr_id: fm.id.clone(),
                check_id,
                kind: kind_str,
                severity,
                message,
                total_matches,
                locations: violations,
            })
        }

        FitnessCheck::RequirePattern { pattern, scope, .. } => {
            let re = match RegexBuilder::new(pattern).multi_line(true).build() {
                Ok(r) => r,
                Err(err) => {
                    return Some(VerifyFinding {
                        rule_id,
                        adr_id: fm.id.clone(),
                        check_id,
                        kind: kind_str,
                        severity: CheckSeverity::Error,
                        message: format!("invalid regex '{}': {}", pattern, err),
                        total_matches: 1,
                        locations: vec![VerifyLocation {
                            path: adr_rel.to_string(),
                            line: Some(2),
                            snippet: None,
                        }],
                    });
                }
            };

            let matched_files = filter_matching_files(workspace_files, effective_paths, excludes);
            if matched_files.is_empty() {
                let message = check.message().map(ToString::to_string).unwrap_or_else(|| {
                    format!(
                        "required pattern '{}' failed because 0 files matched paths",
                        pattern
                    )
                });
                return Some(VerifyFinding {
                    rule_id,
                    adr_id: fm.id.clone(),
                    check_id,
                    kind: kind_str,
                    severity,
                    message,
                    total_matches: 1,
                    locations: vec![VerifyLocation {
                        path: adr_rel.to_string(),
                        line: Some(2),
                        snippet: None,
                    }],
                });
            }

            match scope {
                PatternScope::AnyFile => {
                    for rel_path in &matched_files {
                        if let Some(text) = read_utf8_cached(project, rel_path, content_cache)
                            && re.is_match(text)
                        {
                            return None;
                        }
                    }
                    let total_matches = matched_files.len();
                    let mut locations: Vec<VerifyLocation> = matched_files
                        .into_iter()
                        .map(|p| VerifyLocation {
                            path: p.to_string(),
                            line: None,
                            snippet: None,
                        })
                        .collect();
                    if let Some(cap) = max_matches {
                        locations.truncate(cap);
                    }
                    let message = check.message().map(ToString::to_string).unwrap_or_else(|| {
                        format!(
                            "required pattern '{}' not found in any of {} matched file(s)",
                            pattern, total_matches
                        )
                    });
                    Some(VerifyFinding {
                        rule_id,
                        adr_id: fm.id.clone(),
                        check_id,
                        kind: kind_str,
                        severity,
                        message,
                        total_matches,
                        locations,
                    })
                }
                PatternScope::AllFiles => {
                    let mut missing: Vec<VerifyLocation> = Vec::new();
                    for rel_path in matched_files {
                        let matched = read_utf8_cached(project, rel_path, content_cache)
                            .is_some_and(|text| re.is_match(text));
                        if !matched {
                            missing.push(VerifyLocation {
                                path: rel_path.to_string(),
                                line: None,
                                snippet: None,
                            });
                        }
                    }
                    if missing.is_empty() {
                        return None;
                    }
                    let total_matches = missing.len();
                    if let Some(cap) = max_matches {
                        missing.truncate(cap);
                    }
                    let message = check.message().map(ToString::to_string).unwrap_or_else(|| {
                        format!(
                            "required pattern '{}' missing from {} file(s)",
                            pattern, total_matches
                        )
                    });
                    Some(VerifyFinding {
                        rule_id,
                        adr_id: fm.id.clone(),
                        check_id,
                        kind: kind_str,
                        severity,
                        message,
                        total_matches,
                        locations: missing,
                    })
                }
            }
        }

        FitnessCheck::ForbidFiles { .. } => {
            let matched_files = filter_matching_files(workspace_files, effective_paths, excludes);
            if matched_files.is_empty() {
                return None;
            }
            let total_matches = matched_files.len();
            let mut locations: Vec<VerifyLocation> = matched_files
                .into_iter()
                .map(|p| VerifyLocation {
                    path: p.to_string(),
                    line: None,
                    snippet: None,
                })
                .collect();
            if let Some(cap) = max_matches {
                locations.truncate(cap);
            }
            let message = check.message().map(ToString::to_string).unwrap_or_else(|| {
                format!("found {} forbidden file(s)", total_matches)
            });
            Some(VerifyFinding {
                rule_id,
                adr_id: fm.id.clone(),
                check_id,
                kind: kind_str,
                severity,
                message,
                total_matches,
                locations,
            })
        }

        FitnessCheck::RequireFiles { .. } => {
            let mut missing_globs: Vec<VerifyLocation> = Vec::new();
            for glob in effective_paths {
                let exists = workspace_files.iter().any(|f| {
                    glob_matches(glob, f) && !excludes.iter().any(|ex| glob_matches(ex, f))
                });
                if !exists {
                    missing_globs.push(VerifyLocation {
                        path: adr_rel.to_string(),
                        line: Some(2),
                        snippet: Some(format!("missing: {}", glob)),
                    });
                }
            }
            if missing_globs.is_empty() {
                return None;
            }
            let total_matches = missing_globs.len();
            if let Some(cap) = max_matches {
                missing_globs.truncate(cap);
            }
            let message = check.message().map(ToString::to_string).unwrap_or_else(|| {
                format!(
                    "{} required file pattern(s) matched 0 files",
                    total_matches
                )
            });
            Some(VerifyFinding {
                rule_id,
                adr_id: fm.id.clone(),
                check_id,
                kind: kind_str,
                severity,
                message,
                total_matches,
                locations: missing_globs,
            })
        }
    }
}

fn filter_matching_files<'a>(
    workspace_files: &'a [String],
    include_globs: &[String],
    exclude_globs: &[String],
) -> Vec<&'a str> {
    workspace_files
        .iter()
        .filter(|f| {
            include_globs.iter().any(|g| glob_matches(g, f))
                && !exclude_globs.iter().any(|ex| glob_matches(ex, f))
        })
        .map(String::as_str)
        .collect()
}

fn read_utf8_cached<'a>(
    project: &ResolvedProject,
    rel_path: &str,
    cache: &'a mut BTreeMap<String, Option<String>>,
) -> Option<&'a str> {
    if !cache.contains_key(rel_path) {
        let full = project.root.join(rel_path);
        let loaded = fs::read(&full).ok().and_then(|bytes| {
            if bytes.contains(&0) {
                None
            } else {
                String::from_utf8(bytes).ok()
            }
        });
        cache.insert(rel_path.to_string(), loaded);
    }
    cache.get(rel_path).and_then(|opt| opt.as_deref())
}

fn compute_line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' && idx + 1 < text.len() {
            starts.push(idx + 1);
        }
    }
    starts
}

fn byte_offset_to_line_index(line_starts: &[usize], offset: usize) -> usize {
    match line_starts.binary_search(&offset) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    }
}

fn line_slice<'a>(text: &'a str, line_starts: &[usize], line_idx: usize) -> &'a str {
    let start = line_starts[line_idx];
    let end = if line_idx + 1 < line_starts.len() {
        line_starts[line_idx + 1]
    } else {
        text.len()
    };
    text[start..end].trim_end_matches(['\r', '\n'])
}

/// Check if a source line contains an inline `adrust-allow:` suppression matching
/// `ADR-XXXX` or `ADR-XXXX/<check-id>` (ADR-0011).
pub fn line_has_allow(line: &str, adr_id: &str, check_id: Option<&str>) -> bool {
    let Some(pos) = line.find("adrust-allow:") else {
        return false;
    };
    let rest = &line[pos + "adrust-allow:".len()..];
    let targeted = check_id.map(|cid| format!("{}/{}", adr_id, cid));
    for raw_tok in rest.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '*' | '/'));
        if tok.is_empty() {
            continue;
        }
        if tok == adr_id {
            return true;
        }
        if let Some(ref target) = targeted
            && tok == target
        {
            return true;
        }
    }
    false
}

fn repo_relative_path(project: &ResolvedProject, abs: &Path) -> String {
    abs.strip_prefix(&project.root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| abs.to_string_lossy().replace('\\', "/"))
}

fn truncate_snippet(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{}...", prefix.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{UserConfig, resolve_project};
    use tempfile::TempDir;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, content).expect("write");
    }

    #[test]
    fn verifies_all_four_check_kinds_dead_globs_and_inline_suppressions() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();

        write_file(
            root,
            "Dockerfile",
            "FROM rust:1.100-alpine AS builder\nFROM alpine:3.21\nUSER app\n",
        );
        write_file(root, ".dockerignore", ".git\ntarget\n");
        write_file(
            root,
            "src/good.rs",
            "pub fn ok() -> i32 { 1 }\n// adrust-allow: ADR-0001/no-unwrap\npub fn allowed() { Some(1).unwrap(); }\n",
        );
        write_file(
            root,
            "src/bad.rs",
            "pub fn bad() { Some(1).unwrap(); }\n",
        );
        write_file(root, "secret.env", "TOKEN=123\n");

        write_file(
            root,
            "docs/adrs/0001-strict-rules.md",
            r#"---
id: ADR-0001
title: Strict Rules
status: accepted
date: "2026-12-28"
summary: Enforce container hygiene and no unwrap in src.
applies_to:
  - src/**/*.rs
  - nonexistent/**/*.rs
checks:
  - id: no-unwrap
    kind: forbid_pattern
    pattern: '\.unwrap\('
    message: "Do not call unwrap() in production code"
  - id: require-non-root
    kind: require_pattern
    pattern: '^USER\s+'
    paths:
      - Dockerfile
    scope: all_files
  - id: require-docker-files
    kind: require_files
    paths:
      - Dockerfile
      - .dockerignore
  - id: forbid-env
    kind: forbid_files
    paths:
      - "*.env"
    message: "Never commit .env files"
deciders:
  - Maintainers
tags:
  - architecture
---

# Strict Rules

## Context and Problem Statement

Context.

## Decision Outcome

Decision.

## Consequences

Consequences.
"#,
        );

        let user_cfg = UserConfig::default();
        let project = resolve_project(root, &user_cfg).expect("resolve");
        let report = verify_project(&project, &VerifyOptions::default()).expect("verify");

        // Expect 3 errors: dead applies_to (`nonexistent/**/*.rs`), `no-unwrap` in src/bad.rs (only 1 match, src/good.rs was inline-allowed), and `forbid-env` (`secret.env`).
        assert_eq!(report.error_count, 3, "report:\n{}", report.format_human());
        assert_eq!(report.warning_count, 0);

        let rule_ids: Vec<&str> = report.findings.iter().map(|f| f.rule_id.as_str()).collect();
        assert!(rule_ids.contains(&"ADR-0001/dead-applies-to"));
        assert!(rule_ids.contains(&"ADR-0001/no-unwrap"));
        assert!(rule_ids.contains(&"ADR-0001/forbid-env"));

        let unwrap_finding = report
            .findings
            .iter()
            .find(|f| f.rule_id == "ADR-0001/no-unwrap")
            .expect("unwrap finding");
        assert_eq!(unwrap_finding.total_matches, 1);
        assert_eq!(unwrap_finding.locations[0].path, "src/bad.rs");
        assert_eq!(unwrap_finding.locations[0].line, Some(1));
    }

    #[test]
    fn allow_inline_ignore_false_blocks_suppression_and_empty_forbid_warns() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();

        write_file(
            root,
            "src/a.rs",
            "// adrust-allow: ADR-0001\nunsafe { }\n",
        );
        write_file(
            root,
            "docs/adrs/0001-no-unsafe.md",
            r#"---
id: ADR-0001
title: No Unsafe
status: accepted
date: "2026-12-28"
summary: Forbid unsafe blocks strictly.
applies_to:
  - src/**/*.rs
checks:
  - id: strict-no-unsafe
    kind: forbid_pattern
    pattern: '\bunsafe\b'
    allow_inline_ignore: false
  - id: typo-glob
    kind: forbid_pattern
    pattern: 'todo!'
    paths:
      - does-not-exist/**/*.rs
---

# No Unsafe

## Context and Problem Statement

Context.

## Decision Outcome

Decision.

## Consequences

Consequences.
"#,
        );

        let user_cfg = UserConfig::default();
        let project = resolve_project(root, &user_cfg).expect("resolve");
        let report = verify_project(&project, &VerifyOptions::default()).expect("verify");

        assert_eq!(report.error_count, 1, "report:\n{}", report.format_human());
        assert_eq!(report.warning_count, 1, "report:\n{}", report.format_human());
        assert_eq!(report.findings[0].rule_id, "ADR-0001/strict-no-unsafe");
        assert_eq!(report.findings[1].rule_id, "ADR-0001/typo-glob");
    }

    #[test]
    fn diff_mode_performs_adr_scoped_full_evaluation() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();

        write_file(root, "pkg_a/one.rs", "pub fn a() {}\n");
        write_file(root, "pkg_a/two.rs", "pub fn b() { todo!(); }\n");
        write_file(root, "pkg_b/one.rs", "pub fn c() { todo!(); }\n");

        write_file(
            root,
            "docs/adrs/0001-pkg-a.md",
            "---\nid: ADR-0001\ntitle: Pkg A\nstatus: accepted\ndate: \"2026-12-28\"\nsummary: No todo in pkg_a.\napplies_to:\n  - pkg_a/**/*.rs\nchecks:\n  - id: no-todo\n    kind: forbid_pattern\n    pattern: 'todo!'\n---\n\n# Pkg A\n\n## Context and Problem Statement\n\nCtx.\n\n## Decision Outcome\n\nDec.\n\n## Consequences\n\nCons.\n",
        );
        write_file(
            root,
            "docs/adrs/0002-pkg-b.md",
            "---\nid: ADR-0002\ntitle: Pkg B\nstatus: accepted\ndate: \"2026-12-28\"\nsummary: No todo in pkg_b.\napplies_to:\n  - pkg_b/**/*.rs\nchecks:\n  - id: no-todo\n    kind: forbid_pattern\n    pattern: 'todo!'\n---\n\n# Pkg B\n\n## Context and Problem Statement\n\nCtx.\n\n## Decision Outcome\n\nDec.\n\n## Consequences\n\nCons.\n",
        );

        let user_cfg = UserConfig::default();
        let project = resolve_project(root, &user_cfg).expect("resolve");

        // Touching pkg_a/one.rs triggers full evaluation of ADR-0001 (catching pkg_a/two.rs),
        // while leaving untouched ADR-0002 out of scope.
        let report = verify_project(
            &project,
            &VerifyOptions {
                diff_only: true,
                changed_paths: Some(vec!["pkg_a/one.rs".to_string()]),
                ..VerifyOptions::default()
            },
        )
        .expect("verify diff");

        assert_eq!(report.adrs_checked, 1);
        assert_eq!(report.error_count, 1);
        assert_eq!(report.findings[0].adr_id, "ADR-0001");
        assert_eq!(report.findings[0].locations[0].path, "pkg_a/two.rs");
    }

    #[test]
    fn respects_gitignore_verify_exclude_and_skips_binary_files() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();

        write_file(root, ".gitignore", "ignored_dir/\n*.ignored\n");
        write_file(
            root,
            "adrust.toml",
            "[project]\nname = \"demo\"\n[verify]\nexclude = [\"generated/**\"]\n",
        );

        // Forbidden patterns in gitignored, globally excluded, and binary files must all be skipped.
        write_file(root, "ignored_dir/leak.rs", "todo!();\n");
        write_file(root, "secret.ignored", "todo!();\n");
        write_file(root, "generated/auto.rs", "todo!();\n");
        fs::create_dir_all(root.join("src")).expect("mkdir src");
        fs::write(root.join("src/blob.rs"), b"todo!()\0\xff\xfe").expect("write binary");
        write_file(root, "src/clean.rs", "pub fn clean() -> i32 { 1 }\n");

        write_file(
            root,
            "docs/adrs/0001-clean.md",
            "---\nid: ADR-0001\ntitle: Clean Code\nstatus: accepted\ndate: \"2026-12-28\"\nsummary: No todo macros in tracked non-generated code.\napplies_to:\n  - \"**/*.rs\"\nchecks:\n  - id: no-todo\n    kind: forbid_pattern\n    pattern: 'todo!'\n---\n\n# Clean Code\n\n## Context and Problem Statement\n\nCtx.\n\n## Decision Outcome\n\nDec.\n\n## Consequences\n\nCons.\n",
        );

        let user_cfg = UserConfig::default();
        let project = resolve_project(root, &user_cfg).expect("resolve");
        let report = verify_project(&project, &VerifyOptions::default()).expect("verify");

        assert_eq!(report.error_count, 0, "report:\n{}", report.format_human());
        assert_eq!(report.warning_count, 0, "report:\n{}", report.format_human());
    }

    #[test]
    fn dead_applies_to_policy_warning_and_off_override_default_error() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();

        write_file(
            root,
            "docs/adrs/0001-dead.md",
            "---\nid: ADR-0001\ntitle: Dead Glob\nstatus: accepted\ndate: \"2026-12-28\"\nsummary: Points to moved folder.\napplies_to:\n  - moved_dir/**/*.rs\n---\n\n# Dead Glob\n\n## Context and Problem Statement\n\nCtx.\n\n## Decision Outcome\n\nDec.\n\n## Consequences\n\nCons.\n",
        );

        let user_cfg = UserConfig::default();

        // Warning policy: 0 errors, 1 warning.
        write_file(root, "adrust.toml", "[verify]\ndead_applies_to = \"warning\"\n");
        let proj_warn = resolve_project(root, &user_cfg).expect("resolve warn");
        let rep_warn = verify_project(&proj_warn, &VerifyOptions::default()).expect("verify warn");
        assert_eq!(rep_warn.error_count, 0);
        assert_eq!(rep_warn.warning_count, 1);
        assert!(!rep_warn.has_failures(false));
        assert!(rep_warn.has_failures(true));

        // Off policy: 0 errors, 0 warnings.
        write_file(root, "adrust.toml", "[verify]\ndead_applies_to = \"off\"\n");
        let proj_off = resolve_project(root, &user_cfg).expect("resolve off");
        let rep_off = verify_project(&proj_off, &VerifyOptions::default()).expect("verify off");
        assert_eq!(rep_off.error_count, 0);
        assert_eq!(rep_off.warning_count, 0);
    }

    #[test]
    fn require_pattern_scopes_multiline_regex_and_same_line_allow() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();

        write_file(
            root,
            "src/a.rs",
            "// LICENSE\n#[derive(Debug)]\npub struct Alpha;\nlet x = Some(1).unwrap(); // adrust-allow: ADR-0001/no-unwrap\n",
        );
        write_file(
            root,
            "src/b.rs",
            "pub struct Beta;\n",
        );

        write_file(
            root,
            "docs/adrs/0001-patterns.md",
            r#"---
id: ADR-0001
title: Pattern Semantics
status: accepted
date: "2026-12-28"
summary: Verify any_file vs all_files, multiline regex, and same-line allow.
applies_to:
  - src/**/*.rs
checks:
  - id: any-file-multiline
    kind: require_pattern
    pattern: '#\[derive\(Debug\)\]\npub struct Alpha;'
    scope: any_file
  - id: all-files-license
    kind: require_pattern
    pattern: '^// LICENSE'
    scope: all_files
  - id: zero-files-required
    kind: require_pattern
    pattern: 'anything'
    paths:
      - missing/**/*.rs
  - id: no-unwrap
    kind: forbid_pattern
    pattern: '\.unwrap\('
---

# Pattern Semantics

## Context and Problem Statement

Ctx.

## Decision Outcome

Dec.

## Consequences

Cons.
"#,
        );

        let user_cfg = UserConfig::default();
        let project = resolve_project(root, &user_cfg).expect("resolve");
        let report = verify_project(&project, &VerifyOptions::default()).expect("verify");

        // `any-file-multiline` passes (multiline match in src/a.rs),
        // `no-unwrap` passes (same-line adrust-allow in src/a.rs),
        // `all-files-license` fails on src/b.rs only,
        // `zero-files-required` fails because 0 files matched.
        assert_eq!(report.error_count, 2, "report:\n{}", report.format_human());
        let ids: Vec<&str> = report.findings.iter().map(|f| f.rule_id.as_str()).collect();
        assert!(ids.contains(&"ADR-0001/all-files-license"));
        assert!(ids.contains(&"ADR-0001/zero-files-required"));

        let lic = report
            .findings
            .iter()
            .find(|f| f.rule_id == "ADR-0001/all-files-license")
            .expect("lic");
        assert_eq!(lic.total_matches, 1);
        assert_eq!(lic.locations[0].path, "src/b.rs");
    }
}
