use crate::config::ResolvedProject;
use crate::error::AdrError;
use crate::model::{AdrDocument, AdrStatus};
use crate::store::{ProjectStore, SearchFilter};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveConstraint {
    pub id: String,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applies_to: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffMatch {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub matched_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_paths: Vec<String>,
}

/// Validate a repo-relative glob pattern for `applies_to` (ADR-0010).
/// Rejects empty patterns, absolute paths, `..` traversal segments, and unclosed brackets/braces.
pub fn validate_glob_pattern(pattern: &str) -> Result<(), String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err("applies_to glob pattern must not be empty".to_string());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(format!(
            "applies_to glob '{}' must be repo-relative (no leading '/')",
            pattern
        ));
    }
    let normalized = trimmed.replace('\\', "/");
    for seg in normalized.split('/') {
        if seg == ".." {
            return Err(format!(
                "applies_to glob '{}' must not contain '..' traversal segments",
                pattern
            ));
        }
    }

    // Check balanced `[...]` and `{...}` delimiters.
    let mut in_bracket = false;
    let mut brace_depth = 0usize;
    for ch in normalized.chars() {
        match ch {
            '[' if !in_bracket => in_bracket = true,
            ']' if in_bracket => in_bracket = false,
            '{' if !in_bracket => brace_depth += 1,
            '}' if !in_bracket => {
                if brace_depth == 0 {
                    return Err(format!(
                        "applies_to glob '{}' has unmatched '}}'",
                        pattern
                    ));
                }
                brace_depth -= 1;
            }
            _ => {}
        }
    }
    if in_bracket {
        return Err(format!("applies_to glob '{}' has unclosed '['", pattern));
    }
    if brace_depth != 0 {
        return Err(format!("applies_to glob '{}' has unclosed '{{'", pattern));
    }

    Ok(())
}

/// Pure-Rust, zero-dependency glob matcher supporting `*`, `**`, `?`, `[abc]`, and `{a,b}`.
pub fn glob_matches(pattern: &str, candidate_path: &str) -> bool {
    let norm_pat = pattern.trim().replace('\\', "/");
    let norm_path = candidate_path
        .trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string();

    for expanded in expand_braces(&norm_pat) {
        let pat_segs: Vec<&str> = expanded.split('/').filter(|s| !s.is_empty()).collect();
        let path_segs: Vec<&str> = norm_path.split('/').filter(|s| !s.is_empty()).collect();
        if match_segments(&pat_segs, &path_segs) {
            return true;
        }
    }
    false
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open_idx) = pattern.find('{') else {
        return vec![pattern.to_string()];
    };
    let rest = &pattern[open_idx + 1..];
    let Some(rel_close) = find_matching_brace(rest) else {
        return vec![pattern.to_string()];
    };
    let close_idx = open_idx + 1 + rel_close;
    let prefix = &pattern[..open_idx];
    let body = &pattern[open_idx + 1..close_idx];
    let suffix = &pattern[close_idx + 1..];

    let mut results = Vec::new();
    for option in split_top_level_commas(body) {
        let combined = format!("{}{}{}", prefix, option, suffix);
        for sub in expand_braces(&combined) {
            results.push(sub);
        }
    }
    results
}

fn find_matching_brace(s: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

fn match_segments(pat: &[&str], path: &[&str]) -> bool {
    if pat.is_empty() {
        return path.is_empty();
    }
    if pat[0] == "**" {
        // `**` matches 0 segments or 1+ segments.
        if match_segments(&pat[1..], path) {
            return true;
        }
        if !path.is_empty() {
            return match_segments(pat, &path[1..]);
        }
        return false;
    }
    if path.is_empty() {
        return false;
    }
    if match_single_segment(pat[0], path[0]) {
        match_segments(&pat[1..], &path[1..])
    } else {
        false
    }
}

fn match_single_segment(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    match_chars(&p, &t)
}

fn match_chars(p: &[char], t: &[char]) -> bool {
    if p.is_empty() {
        return t.is_empty();
    }
    match p[0] {
        '*' => {
            if match_chars(&p[1..], t) {
                return true;
            }
            if !t.is_empty() {
                return match_chars(p, &t[1..]);
            }
            false
        }
        '?' => !t.is_empty() && match_chars(&p[1..], &t[1..]),
        '[' => {
            if t.is_empty() {
                return false;
            }
            let Some(close) = p[1..].iter().position(|&c| c == ']') else {
                return p[0] == t[0] && match_chars(&p[1..], &t[1..]);
            };
            let class = &p[1..1 + close];
            let next_p = &p[2 + close..];
            let (negated, items) = if class.first() == Some(&'!') || class.first() == Some(&'^') {
                (true, &class[1..])
            } else {
                (false, class)
            };
            let ch = t[0];
            let mut matched = false;
            let mut i = 0usize;
            while i < items.len() {
                if i + 2 < items.len() && items[i + 1] == '-' {
                    if ch >= items[i] && ch <= items[i + 2] {
                        matched = true;
                    }
                    i += 3;
                } else {
                    if ch == items[i] {
                        matched = true;
                    }
                    i += 1;
                }
            }
            let ok = if negated { !matched } else { matched };
            ok && match_chars(next_p, &t[1..])
        }
        literal => !t.is_empty() && literal == t[0] && match_chars(&p[1..], &t[1..]),
    }
}

pub fn adr_matches_path(doc: &AdrDocument, repo_rel_path: &str) -> bool {
    doc.frontmatter
        .applies_to
        .iter()
        .any(|glob| glob_matches(glob, repo_rel_path))
}

/// Return true if `repo_rel_path` matches any declarative fitness check's `paths`
/// (defaulting to `applies_to`) and is not excluded by that check's `exclude` globs (ADR-0011).
pub fn adr_check_matches_path(doc: &AdrDocument, repo_rel_path: &str) -> bool {
    doc.frontmatter.checks.iter().any(|check| {
        let paths = check.effective_paths(&doc.frontmatter.applies_to);
        paths.iter().any(|g| glob_matches(g, repo_rel_path))
            && !check.exclude().iter().any(|ex| glob_matches(ex, repo_rel_path))
    })
}

/// Return true if `repo_rel_path` matches either the ADR's `applies_to` globs or any of its
/// declarative check `paths` (minus `exclude`) (ADR-0010, ADR-0011).
pub fn adr_matches_path_or_checks(doc: &AdrDocument, repo_rel_path: &str) -> bool {
    adr_matches_path(doc, repo_rel_path) || adr_check_matches_path(doc, repo_rel_path)
}

/// Return ultra-compact active (`accepted`) ADR constraints, optionally filtered by `paths` and/or `tags`.
pub fn get_active_constraints(
    docs: &[AdrDocument],
    paths: &[String],
    tags: &[String],
) -> Vec<ActiveConstraint> {
    let mut out = Vec::new();
    for doc in docs {
        if doc.frontmatter.status != AdrStatus::Accepted {
            continue;
        }
        if !tags.is_empty() {
            let all_tags = tags.iter().all(|req| {
                doc.frontmatter
                    .tags
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(req))
            });
            if !all_tags {
                continue;
            }
        }
        if !paths.is_empty() {
            let any_path = paths.iter().any(|p| adr_matches_path(doc, p));
            if !any_path {
                continue;
            }
        }
        out.push(ActiveConstraint {
            id: doc.frontmatter.id.clone(),
            title: doc.frontmatter.title.clone(),
            summary: doc.effective_summary(),
            applies_to: doc.frontmatter.applies_to.clone(),
            tags: doc.frontmatter.tags.clone(),
        });
    }
    out
}

/// Build a strictly token-capped `SessionStart` brief listing accepted ADRs (ADR-0010).
pub fn format_session_start_brief(
    project_name: &str,
    docs: &[AdrDocument],
    max_chars: usize,
) -> String {
    let mut accepted: Vec<&AdrDocument> = docs
        .iter()
        .filter(|d| d.frontmatter.status == AdrStatus::Accepted)
        .collect();
    if accepted.is_empty() {
        return String::new();
    }

    // Prioritize ADRs that declare explicit `applies_to` globs, then by ID.
    accepted.sort_by(|a, b| {
        b.frontmatter
            .applies_to
            .is_empty()
            .cmp(&a.frontmatter.applies_to.is_empty())
            .reverse()
            .then_with(|| a.frontmatter.id.cmp(&b.frontmatter.id))
    });

    let header = format!(
        "Active ADRs in '{}' (consult adrust-mcp before drifting from these decisions):\n",
        project_name
    );
    let budget = max_chars.max(300);
    let mut out = header;
    let mut shown = 0usize;

    for doc in &accepted {
        let scope = if doc.frontmatter.applies_to.is_empty() {
            String::new()
        } else {
            format!(" [applies_to: {}]", doc.frontmatter.applies_to.join(", "))
        };
        let line = format!(
            "- {}: {}{}\n",
            doc.frontmatter.id,
            doc.effective_summary(),
            scope
        );
        // Reserve ~70 chars for overflow footer if more ADRs remain.
        let remaining = accepted.len().saturating_sub(shown + 1);
        let reserve = if remaining > 0 { 70 } else { 0 };
        if out.len() + line.len() + reserve > budget {
            break;
        }
        out.push_str(&line);
        shown += 1;
    }

    if shown < accepted.len() {
        let omitted = accepted.len() - shown;
        out.push_str(&format!(
            "... (+{} more accepted ADRs; call get_active_constraints)\n",
            omitted
        ));
    }

    out
}

/// Collect changed repo-relative file paths from git working tree (and optional `base_ref..HEAD`).
pub fn collect_git_changed_paths(
    root: &Path,
    base_ref: Option<&str>,
) -> Result<Vec<String>, AdrError> {
    let mut paths: BTreeSet<String> = BTreeSet::new();

    // 1. Working tree staged + unstaged + untracked (`git status --porcelain`).
    let status_out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain"])
        .output();
    if let Ok(out) = status_out
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if line.len() > 3 {
                let raw = line[3..].trim();
                let path = raw.split(" -> ").last().unwrap_or(raw).trim_matches('"');
                if !path.is_empty() {
                    paths.insert(path.replace('\\', "/"));
                }
            }
        }
    }

    // 2. Commit diff against explicit base_ref (or upstream `@{u}` when available).
    let diff_spec = match base_ref {
        Some(b) if !b.trim().is_empty() => format!("{}..HEAD", b.trim()),
        _ => "@{u}..HEAD".to_string(),
    };
    let diff_out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["diff", "--name-only", &diff_spec])
        .output();
    if let Ok(out) = diff_out
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                paths.insert(trimmed.replace('\\', "/"));
            }
        }
    }

    Ok(paths.into_iter().collect())
}

/// Match changed file paths against accepted ADRs using `applies_to` globs plus FTS5 keyword lookup
/// on changed filenames/module stems (ADR-0010).
pub fn check_relevant_adrs_for_paths(
    project: &ResolvedProject,
    docs: &[AdrDocument],
    store: Option<&ProjectStore>,
    changed_paths: &[String],
) -> Result<Vec<DiffMatch>, AdrError> {
    let mut docs_by_id: BTreeMap<&str, &AdrDocument> = BTreeMap::new();
    for doc in docs {
        if doc.frontmatter.status == AdrStatus::Accepted {
            docs_by_id.insert(doc.frontmatter.id.as_str(), doc);
        }
    }

    let mut matches: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();

    // 1. Exact `applies_to` and declarative `checks` path glob matches.
    for doc in docs_by_id.values() {
        for path in changed_paths {
            let hit_applies = adr_matches_path(doc, path);
            let hit_checks = adr_check_matches_path(doc, path);
            if hit_applies || hit_checks {
                let entry = matches
                    .entry(doc.frontmatter.id.clone())
                    .or_insert_with(|| (BTreeSet::new(), BTreeSet::new()));
                if hit_applies {
                    entry.0.insert("applies_to".to_string());
                }
                if hit_checks {
                    entry.0.insert("checks".to_string());
                }
                entry.1.insert(path.clone());
            }
        }
    }

    // 2. Deterministic FTS5 match on significant filename/module tokens from changed paths.
    if let Some(st) = store {
        let mut tokens: BTreeSet<String> = BTreeSet::new();
        for path in changed_paths {
            let p = Path::new(path);
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                for part in stem.split(['_', '-', '.']) {
                    let lower = part.to_ascii_lowercase();
                    if is_significant_path_token(&lower) {
                        tokens.insert(lower);
                    }
                }
            }
        }

        for token in tokens {
            let filter = SearchFilter {
                query: Some(token.clone()),
                status: Some(AdrStatus::Accepted),
                limit: 5,
                ..SearchFilter::default()
            };
            if let Ok(resp) = st.search_fts(&project.name, &filter) {
                for hit in resp.hits {
                    if docs_by_id.contains_key(hit.id.as_str()) {
                        let entry = matches
                            .entry(hit.id)
                            .or_insert_with(|| (BTreeSet::new(), BTreeSet::new()));
                        entry.0.insert(format!("fts:{}", token));
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    for (id, (reasons, matched_paths)) in matches {
        if let Some(doc) = docs_by_id.get(id.as_str()) {
            out.push(DiffMatch {
                id,
                title: doc.frontmatter.title.clone(),
                summary: doc.effective_summary(),
                matched_by: reasons.into_iter().collect(),
                matched_paths: matched_paths.into_iter().collect(),
            });
        }
    }

    // Sort `applies_to` matches before pure FTS matches, then by ID.
    out.sort_by(|a, b| {
        let a_glob = a.matched_by.iter().any(|r| r == "applies_to");
        let b_glob = b.matched_by.iter().any(|r| r == "applies_to");
        b_glob.cmp(&a_glob).then_with(|| a.id.cmp(&b.id))
    });

    Ok(out)
}

fn is_significant_path_token(token: &str) -> bool {
    if token.len() < 4 {
        return false;
    }
    !matches!(
        token,
        "main" | "index" | "test" | "tests" | "spec" | "util" | "utils" | "common" | "types" | "readme"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_matches_globs() {
        assert!(validate_glob_pattern("crates/**/*.rs").is_ok());
        assert!(validate_glob_pattern("Dockerfile").is_ok());
        assert!(validate_glob_pattern("crates/{adrust-core,adrust-mcp}/src/*.rs").is_ok());

        assert!(validate_glob_pattern("").is_err());
        assert!(validate_glob_pattern("/etc/passwd").is_err());
        assert!(validate_glob_pattern("../secret/*.rs").is_err());
        assert!(validate_glob_pattern("crates/[unclosed").is_err());
        assert!(validate_glob_pattern("crates/{unclosed").is_err());

        assert!(glob_matches("crates/**/*.rs", "crates/adrust-core/src/store.rs"));
        assert!(glob_matches("crates/**/*.rs", "crates/main.rs"));
        assert!(!glob_matches("crates/**/*.rs", "docs/adrs/0001.md"));
        assert!(glob_matches("Dockerfile", "Dockerfile"));
        assert!(glob_matches(
            "crates/{adrust-core,adrust-mcp}/Cargo.toml",
            "crates/adrust-mcp/Cargo.toml"
        ));
    }
}
