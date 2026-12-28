use crate::config::{NamingConfig, ResolvedProject, UserConfig};
use crate::error::AdrError;
use crate::graph::EdgeKind;
use crate::linter::{LintReport, lint_project};
use crate::model::{
    AdrDocument, AdrId, AdrStatus, CheckSeverity, FitnessCheck, Frontmatter, NaiveDate,
    PatternScope, slugify,
};
use crate::parser::load_project_adrs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use tempfile::NamedTempFile;

#[derive(Debug, Clone)]
pub struct FileWrite {
    pub path: PathBuf,
    pub content: String,
}

#[derive(Debug, Clone)]
struct FileBackup {
    path: PathBuf,
    previous_bytes: Option<Vec<u8>>,
}

/// Verify `target` resolves strictly inside `project.adr_dir` (rejecting traversal or escaping symlinks).
pub fn ensure_within_adr_dir(project: &ResolvedProject, target: &std::path::Path) -> Result<(), AdrError> {
    if target
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(AdrError::Author(format!(
            "refusing path '{}': parent traversal ('..') is not allowed",
            target.display()
        )));
    }
    fs::create_dir_all(&project.adr_dir)
        .map_err(|e| AdrError::io_with_path(project.adr_dir.clone(), e))?;
    let canon_adr_dir = fs::canonicalize(&project.adr_dir)
        .map_err(|e| AdrError::io_with_path(project.adr_dir.clone(), e))?;
    let parent = target.parent().ok_or_else(|| {
        AdrError::Author(format!("target path '{}' has no parent", target.display()))
    })?;
    let canon_parent =
        fs::canonicalize(parent).map_err(|e| AdrError::io_with_path(parent.to_path_buf(), e))?;
    if !canon_parent.starts_with(&canon_adr_dir) {
        return Err(AdrError::Author(format!(
            "refusing path '{}': escapes project ADR directory '{}'",
            target.display(),
            project.adr_dir.display()
        )));
    }
    if target.exists() {
        let meta = fs::symlink_metadata(target)
            .map_err(|e| AdrError::io_with_path(target.to_path_buf(), e))?;
        if meta.file_type().is_symlink() {
            let canon_target = fs::canonicalize(target)
                .map_err(|e| AdrError::io_with_path(target.to_path_buf(), e))?;
            if !canon_target.starts_with(&canon_adr_dir) {
                return Err(AdrError::Author(format!(
                    "refusing symlink '{}': target escapes project ADR directory",
                    target.display()
                )));
            }
        }
    }
    Ok(())
}

/// Atomically persist multiple files using same-directory temp files + rename,
/// rolling back all previously applied files if any write or persist fails.
pub fn write_files_atomically(writes: &[FileWrite]) -> Result<(), AdrError> {
    let mut backups: Vec<FileBackup> = Vec::with_capacity(writes.len());
    for w in writes {
        let prev = if w.path.exists() {
            Some(fs::read(&w.path).map_err(|e| AdrError::io_with_path(w.path.clone(), e))?)
        } else {
            None
        };
        backups.push(FileBackup {
            path: w.path.clone(),
            previous_bytes: prev,
        });
    }

    for (applied_count, w) in writes.iter().enumerate() {
        let write_result = persist_single_file(w);
        if let Err(err) = write_result {
            rollback_backups(&backups[..applied_count]);
            return Err(err);
        }
    }

    Ok(())
}

fn persist_single_file(write: &FileWrite) -> Result<(), AdrError> {
    let parent = write
        .path
        .parent()
        .ok_or_else(|| AdrError::Author(format!("path '{}' has no parent", write.path.display())))?;
    fs::create_dir_all(parent).map_err(|e| AdrError::io_with_path(parent.to_path_buf(), e))?;

    let mut temp =
        NamedTempFile::new_in(parent).map_err(|e| AdrError::io_with_path(write.path.clone(), e))?;
    temp.write_all(write.content.as_bytes())
        .map_err(|e| AdrError::io_with_path(write.path.clone(), e))?;
    temp.as_file()
        .sync_all()
        .map_err(|e| AdrError::io_with_path(write.path.clone(), e))?;

    temp.persist(&write.path).map_err(|e| {
        AdrError::Author(format!(
            "failed to atomically rename temp file to '{}': {}",
            write.path.display(),
            e.error
        ))
    })?;
    Ok(())
}

fn rollback_backups(backups: &[FileBackup]) {
    for backup in backups.iter().rev() {
        match &backup.previous_bytes {
            Some(bytes) => {
                let _ = fs::write(&backup.path, bytes);
            }
            None => {
                let _ = fs::remove_file(&backup.path);
            }
        }
    }
}

/// Deterministic canonical YAML frontmatter renderer (guarantees key order & quoted ISO dates).
pub fn render_frontmatter_yaml(fm: &Frontmatter) -> String {
    let mut out = String::new();
    out.push_str(&format!("id: {}\n", fm.id));
    out.push_str(&format!("title: {}\n", yaml_scalar(&fm.title)));
    out.push_str(&format!("status: {}\n", fm.status.as_str()));
    out.push_str(&format!("date: \"{}\"\n", fm.date));

    if let Some(updated) = &fm.updated {
        out.push_str(&format!("updated: \"{}\"\n", updated));
    }
    if let Some(summary) = &fm.summary {
        out.push_str(&format!("summary: {}\n", yaml_scalar(summary)));
    }
    write_yaml_list(&mut out, "applies_to", &fm.applies_to);
    write_yaml_checks(&mut out, &fm.checks);
    write_yaml_list(&mut out, "deciders", &fm.deciders);
    write_yaml_list(&mut out, "tags", &fm.tags);
    write_yaml_list(&mut out, "supersedes", &fm.supersedes);
    write_yaml_list(&mut out, "superseded_by", &fm.superseded_by);
    write_yaml_list(&mut out, "relates_to", &fm.relates_to);
    write_yaml_list(&mut out, "depends_on", &fm.depends_on);

    if !fm.custom.is_empty()
        && let Ok(custom_yaml) = yaml_serde::to_string(&fm.custom)
    {
        out.push_str("custom:\n");
        for line in custom_yaml.lines() {
            if line.trim() == "---" || line.is_empty() {
                continue;
            }
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
    }

    out
}

fn write_yaml_list(out: &mut String, key: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    out.push_str(key);
    out.push_str(":\n");
    for item in items {
        out.push_str("  - ");
        out.push_str(&yaml_scalar(item));
        out.push('\n');
    }
}

fn write_yaml_indented_list(out: &mut String, key: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    out.push_str("    ");
    out.push_str(key);
    out.push_str(":\n");
    for item in items {
        out.push_str("      - ");
        out.push_str(&yaml_scalar(item));
        out.push('\n');
    }
}

fn push_yaml_check_field(out: &mut String, first: &mut bool, key: &str, val: &str) {
    if *first {
        out.push_str("  - ");
        *first = false;
    } else {
        out.push_str("    ");
    }
    out.push_str(key);
    out.push_str(": ");
    out.push_str(val);
    out.push('\n');
}

fn write_yaml_checks(out: &mut String, checks: &[FitnessCheck]) {
    if checks.is_empty() {
        return;
    }
    out.push_str("checks:\n");
    for check in checks {
        let mut first = true;

        if let Some(id) = check.id() {
            push_yaml_check_field(out, &mut first, "id", &yaml_scalar(id));
        }
        push_yaml_check_field(out, &mut first, "kind", check.kind().as_str());

        match check {
            FitnessCheck::ForbidPattern {
                pattern,
                paths,
                exclude,
                message,
                severity,
                allow_empty,
                allow_inline_ignore,
                ..
            } => {
                push_yaml_check_field(out, &mut first, "pattern", &yaml_scalar(pattern));
                write_yaml_indented_list(out, "paths", paths);
                write_yaml_indented_list(out, "exclude", exclude);
                if let Some(msg) = message {
                    push_yaml_check_field(out, &mut first, "message", &yaml_scalar(msg));
                }
                if *severity != CheckSeverity::Error {
                    push_yaml_check_field(out, &mut first, "severity", severity.as_str());
                }
                if *allow_empty {
                    push_yaml_check_field(out, &mut first, "allow_empty", "true");
                }
                if !*allow_inline_ignore {
                    push_yaml_check_field(out, &mut first, "allow_inline_ignore", "false");
                }
            }
            FitnessCheck::RequirePattern {
                pattern,
                paths,
                exclude,
                message,
                severity,
                scope,
                ..
            } => {
                push_yaml_check_field(out, &mut first, "pattern", &yaml_scalar(pattern));
                write_yaml_indented_list(out, "paths", paths);
                write_yaml_indented_list(out, "exclude", exclude);
                if let Some(msg) = message {
                    push_yaml_check_field(out, &mut first, "message", &yaml_scalar(msg));
                }
                if *severity != CheckSeverity::Error {
                    push_yaml_check_field(out, &mut first, "severity", severity.as_str());
                }
                if *scope != PatternScope::AnyFile {
                    push_yaml_check_field(out, &mut first, "scope", scope.as_str());
                }
            }
            FitnessCheck::ForbidFiles {
                paths,
                exclude,
                message,
                severity,
                ..
            }
            | FitnessCheck::RequireFiles {
                paths,
                exclude,
                message,
                severity,
                ..
            } => {
                write_yaml_indented_list(out, "paths", paths);
                write_yaml_indented_list(out, "exclude", exclude);
                if let Some(msg) = message {
                    push_yaml_check_field(out, &mut first, "message", &yaml_scalar(msg));
                }
                if *severity != CheckSeverity::Error {
                    push_yaml_check_field(out, &mut first, "severity", severity.as_str());
                }
            }
        }
    }
}

fn yaml_scalar(value: &str) -> String {
    let needs_quote = value.is_empty()
        || value.starts_with([' ', '-', '?', ':', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`', '[', '{'])
        || value.ends_with(' ')
        || value.contains(": ")
        || value.contains(" #")
        || value.contains('\n')
        || value.contains('\\')
        || value.contains('"')
        || matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~"
        );
    if needs_quote {
        serde_json::to_string(value).unwrap_or_else(|_| format!("\"{}\"", value))
    } else {
        value.to_string()
    }
}

pub fn render_adr_document(fm: &Frontmatter, body: &str) -> String {
    let yaml = render_frontmatter_yaml(fm);
    let trimmed_body = body.trim_start_matches(['\r', '\n']);
    let mut out = format!("---\n{}---\n\n{}", yaml, trimmed_body);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

pub fn render_madr_template(naming: &NamingConfig) -> String {
    let sample_id = AdrId::format_id(&naming.id_prefix, 1, naming.id_padding);
    let today = NaiveDate::today_utc().format_iso();
    format!(
        "---\nid: {id}\ntitle: Short Descriptive Title\nstatus: proposed\ndate: \"{today}\"\nsummary: One-line summary of the decision and invariant.\napplies_to:\n  - src/**\n# checks:\n#   - id: example-rule\n#     kind: forbid_pattern # forbid_pattern | require_pattern | forbid_files | require_files\n#     pattern: \"FORBIDDEN_API\"\n#     paths:\n#       - src/**\n#     exclude:\n#       - src/legacy/**\n#     message: Explain the architectural invariant.\ndeciders:\n  - Team Name\ntags:\n  - architecture\n---\n\n# Short Descriptive Title\n\n## Context and Problem Statement\n\nTODO: Describe the context and problem statement.\n\n## Considered Options\n\n- Option 1\n- Option 2\n\n## Decision Outcome\n\nTODO: Chosen option and justification.\n\n## Consequences\n\n### Positive\n\n- TODO\n\n### Negative\n\n- TODO\n",
        id = sample_id,
        today = today
    )
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateAdrRequest {
    pub title: String,
    #[serde(default)]
    pub status: Option<AdrStatus>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub applies_to: Vec<String>,
    #[serde(default)]
    pub checks: Vec<FitnessCheck>,
    #[serde(default)]
    pub deciders: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub supersedes: Vec<String>,
    #[serde(default)]
    pub relates_to: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub considered_options: Vec<String>,
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub consequences_positive: Vec<String>,
    #[serde(default)]
    pub consequences_negative: Vec<String>,
    #[serde(default)]
    pub custom: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupersedeRequest {
    pub target_ids: Vec<String>,
    #[serde(default)]
    pub existing_new_id: Option<String>,
    #[serde(default)]
    pub new_adr: Option<CreateAdrRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthorResult {
    pub adr_id: String,
    pub path: PathBuf,
    pub modified_files: Vec<PathBuf>,
    pub lint: LintReport,
}

pub fn allocate_next_id(
    project: &ResolvedProject,
    store_max_number: Option<u32>,
) -> Result<(u32, String), AdrError> {
    let loaded = load_project_adrs(project)?;
    let mut max_num = store_max_number.unwrap_or(0);

    for doc in &loaded.documents {
        if let Ok(parsed) = AdrId::parse(
            &doc.frontmatter.id,
            &project.config.naming.id_prefix,
            project.config.naming.id_padding,
        ) && parsed.number > max_num
        {
            max_num = parsed.number;
        }
        if let Some(file_num) = project.config.naming.extract_filename_number(&doc.filename)
            && file_num > max_num
        {
            max_num = file_num;
        }
    }

    for fail in &loaded.parse_failures {
        if let Some(file_num) = project.config.naming.extract_filename_number(&fail.filename)
            && file_num > max_num
        {
            max_num = file_num;
        }
    }

    let next_num = max_num + 1;
    let id = AdrId::format_id(
        &project.config.naming.id_prefix,
        next_num,
        project.config.naming.id_padding,
    );
    Ok((next_num, id))
}

pub fn create_adr(
    project: &ResolvedProject,
    user_config: &UserConfig,
    store_max_number: Option<u32>,
    req: &CreateAdrRequest,
) -> Result<AuthorResult, AdrError> {
    if req.title.trim().is_empty() {
        return Err(AdrError::Author("ADR title must not be empty".to_string()));
    }

    let loaded = load_project_adrs(project)?;
    let mut docs_by_id: BTreeMap<String, AdrDocument> = BTreeMap::new();
    for doc in loaded.documents {
        docs_by_id.insert(doc.frontmatter.id.clone(), doc);
    }

    let (next_num, new_id) = allocate_next_id(project, store_max_number)?;
    let slug = slugify(&req.title);
    let filename = project.config.naming.format_filename(next_num, &slug);
    let new_path = project.adr_dir.join(&filename);
    let today = NaiveDate::today_utc().format_iso();
    let status = req.status.unwrap_or(AdrStatus::Proposed);

    let fm = Frontmatter {
        id: new_id.clone(),
        title: req.title.trim().to_string(),
        status,
        date: today.clone(),
        updated: None,
        summary: req.summary.clone(),
        applies_to: req.applies_to.clone(),
        checks: req.checks.clone(),
        deciders: req.deciders.clone(),
        tags: req.tags.clone(),
        supersedes: req.supersedes.clone(),
        superseded_by: Vec::new(),
        relates_to: req.relates_to.clone(),
        depends_on: req.depends_on.clone(),
        custom: req.custom.clone(),
    };

    let body = build_madr_body(req);
    let new_content = render_adr_document(&fm, &body);

    let mut writes: Vec<FileWrite> = vec![FileWrite {
        path: new_path.clone(),
        content: new_content,
    }];

    // Track additional file updates (supersedes targets if active, plus symmetric relates_to).
    let mut touched_docs: BTreeMap<String, Frontmatter> = BTreeMap::new();

    if matches!(
        status,
        AdrStatus::Accepted | AdrStatus::Superseded | AdrStatus::Deprecated
    ) {
        for target_id in &req.supersedes {
            if target_id.contains(':') {
                continue;
            }
            let target_doc = docs_by_id.get(target_id).ok_or_else(|| {
                AdrError::Author(format!(
                    "cannot supersede '{}': ADR does not exist in project '{}'",
                    target_id, project.name
                ))
            })?;
            let entry = touched_docs
                .entry(target_id.clone())
                .or_insert_with(|| target_doc.frontmatter.clone());
            entry.status = AdrStatus::Superseded;
            if !entry.superseded_by.contains(&new_id) {
                entry.superseded_by.push(new_id.clone());
            }
            entry.updated = Some(today.clone());
        }
    }

    for rel_id in &req.relates_to {
        if rel_id.contains(':') {
            continue;
        }
        if let Some(rel_doc) = docs_by_id.get(rel_id) {
            let entry = touched_docs
                .entry(rel_id.clone())
                .or_insert_with(|| rel_doc.frontmatter.clone());
            if !entry.relates_to.contains(&new_id) {
                entry.relates_to.push(new_id.clone());
                entry.updated = Some(today.clone());
            }
        }
    }

    for (id, updated_fm) in touched_docs {
        let orig = &docs_by_id[&id];
        writes.push(FileWrite {
            path: orig.path.clone(),
            content: render_adr_document(&updated_fm, &orig.body),
        });
    }

    apply_and_verify(project, user_config, &new_id, new_path, &writes)
}

pub fn supersede_adr(
    project: &ResolvedProject,
    user_config: &UserConfig,
    store_max_number: Option<u32>,
    req: &SupersedeRequest,
) -> Result<AuthorResult, AdrError> {
    if req.target_ids.is_empty() {
        return Err(AdrError::Author(
            "supersede_adr requires at least one target ADR ID".to_string(),
        ));
    }

    if let Some(new_req) = &req.new_adr {
        let mut combined = new_req.clone();
        for target in &req.target_ids {
            if !combined.supersedes.contains(target) {
                combined.supersedes.push(target.clone());
            }
        }
        return create_adr(project, user_config, store_max_number, &combined);
    }

    let existing_new_id = req.existing_new_id.as_deref().ok_or_else(|| {
        AdrError::Author(
            "supersede_adr requires either 'existing_new_id' or 'new_adr'".to_string(),
        )
    })?;

    let loaded = load_project_adrs(project)?;
    let mut docs_by_id: BTreeMap<String, AdrDocument> = BTreeMap::new();
    for doc in loaded.documents {
        docs_by_id.insert(doc.frontmatter.id.clone(), doc);
    }

    let new_doc = docs_by_id
        .get(existing_new_id)
        .ok_or_else(|| AdrError::NotFound(format!("ADR '{}' not found", existing_new_id)))?;
    let today = NaiveDate::today_utc().format_iso();

    let mut new_fm = new_doc.frontmatter.clone();
    for target in &req.target_ids {
        if !new_fm.supersedes.contains(target) {
            new_fm.supersedes.push(target.clone());
        }
    }
    new_fm.updated = Some(today.clone());

    let mut writes: Vec<FileWrite> = vec![FileWrite {
        path: new_doc.path.clone(),
        content: render_adr_document(&new_fm, &new_doc.body),
    }];

    // Only flip targets immediately if the superseding ADR is already active (not Proposed/Rejected).
    if matches!(
        new_fm.status,
        AdrStatus::Accepted | AdrStatus::Superseded | AdrStatus::Deprecated
    ) {
        for target_id in &req.target_ids {
            if target_id.contains(':') {
                continue;
            }
            let target_doc = docs_by_id.get(target_id).ok_or_else(|| {
                AdrError::NotFound(format!("target ADR '{}' not found", target_id))
            })?;
            let mut target_fm = target_doc.frontmatter.clone();
            target_fm.status = AdrStatus::Superseded;
            if !target_fm.superseded_by.contains(&new_fm.id) {
                target_fm.superseded_by.push(new_fm.id.clone());
            }
            target_fm.updated = Some(today.clone());
            writes.push(FileWrite {
                path: target_doc.path.clone(),
                content: render_adr_document(&target_fm, &target_doc.body),
            });
        }
    }

    apply_and_verify(
        project,
        user_config,
        existing_new_id,
        new_doc.path.clone(),
        &writes,
    )
}

pub fn update_adr_status(
    project: &ResolvedProject,
    user_config: &UserConfig,
    adr_id: &str,
    new_status: AdrStatus,
) -> Result<AuthorResult, AdrError> {
    let loaded = load_project_adrs(project)?;
    let mut docs_by_id: BTreeMap<String, AdrDocument> = BTreeMap::new();
    for doc in loaded.documents {
        docs_by_id.insert(doc.frontmatter.id.clone(), doc);
    }

    let doc = docs_by_id
        .get(adr_id)
        .ok_or_else(|| AdrError::NotFound(format!("ADR '{}' not found", adr_id)))?;
    let today = NaiveDate::today_utc().format_iso();

    let mut fm = doc.frontmatter.clone();
    fm.status = new_status;
    fm.updated = Some(today.clone());

    let mut writes: Vec<FileWrite> = vec![FileWrite {
        path: doc.path.clone(),
        content: render_adr_document(&fm, &doc.body),
    }];

    // Transitioning to Accepted activates any planned supersessions atomically (ADR-0003).
    if new_status == AdrStatus::Accepted {
        for target_id in &fm.supersedes {
            if target_id.contains(':') {
                continue;
            }
            let target_doc = docs_by_id.get(target_id).ok_or_else(|| {
                AdrError::Author(format!(
                    "cannot accept {}: superseded target '{}' does not exist",
                    adr_id, target_id
                ))
            })?;
            let mut target_fm = target_doc.frontmatter.clone();
            target_fm.status = AdrStatus::Superseded;
            if !target_fm.superseded_by.contains(&fm.id) {
                target_fm.superseded_by.push(fm.id.clone());
            }
            target_fm.updated = Some(today.clone());
            writes.push(FileWrite {
                path: target_doc.path.clone(),
                content: render_adr_document(&target_fm, &target_doc.body),
            });
        }
    }

    apply_and_verify(project, user_config, adr_id, doc.path.clone(), &writes)
}

pub fn link_adrs(
    project: &ResolvedProject,
    user_config: &UserConfig,
    from_id: &str,
    to_id: &str,
    kind: EdgeKind,
) -> Result<AuthorResult, AdrError> {
    if kind == EdgeKind::Supersedes {
        return supersede_adr(
            project,
            user_config,
            None,
            &SupersedeRequest {
                target_ids: vec![to_id.to_string()],
                existing_new_id: Some(from_id.to_string()),
                new_adr: None,
            },
        );
    }

    let loaded = load_project_adrs(project)?;
    let mut docs_by_id: BTreeMap<String, AdrDocument> = BTreeMap::new();
    for doc in loaded.documents {
        docs_by_id.insert(doc.frontmatter.id.clone(), doc);
    }

    let from_doc = docs_by_id
        .get(from_id)
        .ok_or_else(|| AdrError::NotFound(format!("ADR '{}' not found", from_id)))?;
    let today = NaiveDate::today_utc().format_iso();

    let mut from_fm = from_doc.frontmatter.clone();
    match kind {
        EdgeKind::RelatesTo => {
            if !from_fm.relates_to.contains(&to_id.to_string()) {
                from_fm.relates_to.push(to_id.to_string());
            }
        }
        EdgeKind::DependsOn => {
            if !from_fm.depends_on.contains(&to_id.to_string()) {
                from_fm.depends_on.push(to_id.to_string());
            }
        }
        _ => {
            return Err(AdrError::Author(format!(
                "link_adrs supports supersedes, relates_to, and depends_on (got '{}')",
                kind.label()
            )));
        }
    }
    from_fm.updated = Some(today.clone());

    let mut writes = vec![FileWrite {
        path: from_doc.path.clone(),
        content: render_adr_document(&from_fm, &from_doc.body),
    }];

    // Keep intra-project relates_to symmetric automatically.
    if kind == EdgeKind::RelatesTo
        && !to_id.contains(':')
        && let Some(to_doc) = docs_by_id.get(to_id)
    {
        let mut to_fm = to_doc.frontmatter.clone();
        if !to_fm.relates_to.contains(&from_id.to_string()) {
            to_fm.relates_to.push(from_id.to_string());
            to_fm.updated = Some(today);
            writes.push(FileWrite {
                path: to_doc.path.clone(),
                content: render_adr_document(&to_fm, &to_doc.body),
            });
        }
    }

    apply_and_verify(project, user_config, from_id, from_doc.path.clone(), &writes)
}

fn apply_and_verify(
    project: &ResolvedProject,
    user_config: &UserConfig,
    adr_id: &str,
    primary_path: PathBuf,
    writes: &[FileWrite],
) -> Result<AuthorResult, AdrError> {
    for w in writes {
        ensure_within_adr_dir(project, &w.path)?;
    }
    // Capture snapshots so we can also roll back if post-write linting fails!
    let mut snapshots: Vec<FileBackup> = Vec::with_capacity(writes.len());
    for w in writes {
        let prev = if w.path.exists() {
            Some(fs::read(&w.path).map_err(|e| AdrError::io_with_path(w.path.clone(), e))?)
        } else {
            None
        };
        snapshots.push(FileBackup {
            path: w.path.clone(),
            previous_bytes: prev,
        });
    }

    write_files_atomically(writes)?;

    let report = match lint_project(project, user_config) {
        Ok(r) => r,
        Err(err) => {
            rollback_backups(&snapshots);
            return Err(err);
        }
    };

    if report.has_errors() {
        rollback_backups(&snapshots);
        return Err(AdrError::Author(format!(
            "authoring operation rolled back because post-write lint failed:\n{}",
            report.format_human()
        )));
    }

    let modified_files = writes.iter().map(|w| w.path.clone()).collect();
    Ok(AuthorResult {
        adr_id: adr_id.to_string(),
        path: primary_path,
        modified_files,
        lint: report,
    })
}

fn build_madr_body(req: &CreateAdrRequest) -> String {
    let mut out = format!("# {}\n\n", req.title.trim());

    out.push_str("## Context and Problem Statement\n\n");
    match &req.context {
        Some(ctx) if !ctx.trim().is_empty() => {
            out.push_str(ctx.trim());
            out.push_str("\n\n");
        }
        _ => {
            out.push_str("TODO: Describe the architectural context and problem statement.\n\n");
        }
    }

    out.push_str("## Considered Options\n\n");
    if req.considered_options.is_empty() {
        out.push_str("- TODO: Option 1\n- TODO: Option 2\n\n");
    } else {
        for opt in &req.considered_options {
            out.push_str(&format!("- {}\n", opt.trim()));
        }
        out.push('\n');
    }

    out.push_str("## Decision Outcome\n\n");
    match &req.decision {
        Some(dec) if !dec.trim().is_empty() => {
            out.push_str(dec.trim());
            out.push_str("\n\n");
        }
        _ => {
            out.push_str("TODO: Describe the chosen option and justification.\n\n");
        }
    }

    out.push_str("## Consequences\n\n");
    if req.consequences_positive.is_empty() && req.consequences_negative.is_empty() {
        out.push_str("### Positive\n\n- TODO\n\n### Negative\n\n- TODO\n");
    } else {
        if !req.consequences_positive.is_empty() {
            out.push_str("### Positive\n\n");
            for item in &req.consequences_positive {
                out.push_str(&format!("- {}\n", item.trim()));
            }
            out.push('\n');
        }
        if !req.consequences_negative.is_empty() {
            out.push_str("### Negative\n\n");
            for item in &req.consequences_negative {
                out.push_str(&format!("- {}\n", item.trim()));
            }
            out.push('\n');
        }
    }

    out
}
