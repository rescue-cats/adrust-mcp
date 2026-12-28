//! Core domain library for `adrust-mcp`.
//!
//! Follows ADR-0007: concrete types, closed enums, plain functions,
//! and no custom macros or unnecessary generic abstractions.

pub mod author;
pub mod config;
pub mod constraints;
pub mod embeddings;
pub mod error;
pub mod fixer;
pub mod graph;
pub mod linter;
pub mod model;
pub mod parser;
pub mod store;
pub mod verify;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use crate::author::{CreateAdrRequest, SupersedeRequest, create_adr, supersede_adr, update_adr_status};
    use crate::config::{UserConfig, resolve_project};
    use crate::fixer::fix_project;
    use crate::graph::{AdrGraph, ExportFormat};
    use crate::linter::lint_project;
    use crate::model::AdrStatus;
    use crate::parser::load_project_adrs;
    use crate::store::{ProjectStore, SearchFilter};
    use crate::verify::{VerifyOptions, verify_project};
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn dogfood_repo_adrs_pass_lint_with_zero_errors_and_warnings() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace root");
        let user_cfg = UserConfig::default();
        let project = resolve_project(repo_root, &user_cfg).expect("resolve dogfood project");

        let report = lint_project(&project, &user_cfg).expect("lint dogfood adrs");
        assert_eq!(
            report.error_count,
            0,
            "dogfood ADRs must have 0 errors:\n{}",
            report.format_human()
        );
        assert_eq!(
            report.warning_count,
            0,
            "dogfood ADRs must have 0 warnings:\n{}",
            report.format_human()
        );
        assert_eq!(report.adr_count, 11);

        let verify_report = verify_project(&project, &VerifyOptions::default()).expect("verify dogfood adrs");
        assert_eq!(
            verify_report.error_count,
            0,
            "dogfood ADRs must pass fitness verification with 0 errors:\n{}",
            verify_report.format_human()
        );
        assert_eq!(
            verify_report.warning_count,
            0,
            "dogfood ADRs must pass fitness verification with 0 warnings:\n{}",
            verify_report.format_human()
        );
        assert_eq!(verify_report.adrs_checked, 11);
        assert!(verify_report.checks_evaluated >= 25);

        let loaded = load_project_adrs(&project).expect("load adrs");
        let graph = AdrGraph::build(&project.name, &loaded.documents);
        assert!(graph.find_orphans().is_empty());
        assert!(graph.export(ExportFormat::Mermaid).contains("flowchart TD"));
        assert!(graph.export(ExportFormat::Dot).contains("digraph"));

        let mut store = ProjectStore::open_in_memory().expect("in-memory sqlite");
        let sync = store.sync_project(&project, &loaded).expect("sync");
        assert_eq!(sync.total_adrs, 11);

        let search = store
            .search_fts(
                &project.name,
                &SearchFilter {
                    query: Some("SQLite FTS5".to_string()),
                    limit: 5,
                    ..SearchFilter::default()
                },
            )
            .expect("fts search");
        assert!(!search.hits.is_empty());
        assert_eq!(search.hits[0].id, "ADR-0004");
    }

    #[test]
    fn planned_supersession_transitions_atomically_on_accept_and_leaves_target_if_rejected() {
        let dir = TempDir::new().expect("tempdir");
        let user_cfg = UserConfig::default();
        let project = resolve_project(dir.path(), &user_cfg).expect("resolve temp project");

        // 1. Create accepted ADR-0001.
        let r1 = create_adr(
            &project,
            &user_cfg,
            None,
            &CreateAdrRequest {
                title: "Use PostgreSQL".to_string(),
                status: Some(AdrStatus::Accepted),
                deciders: vec!["Platform Team".to_string()],
                tags: vec!["database".to_string()],
                context: Some("Need a relational database.".to_string()),
                considered_options: vec!["PostgreSQL".to_string(), "MySQL".to_string()],
                decision: Some("Choose PostgreSQL.".to_string()),
                consequences_positive: vec!["ACID compliance".to_string()],
                consequences_negative: vec!["Operational overhead".to_string()],
                ..CreateAdrRequest::default()
            },
        )
        .expect("create ADR-0001");
        assert_eq!(r1.adr_id, "ADR-0001");

        // 2. Propose ADR-0002 superseding ADR-0001 (planned supersession: ADR-0001 MUST stay accepted!).
        let r2 = supersede_adr(
            &project,
            &user_cfg,
            None,
            &SupersedeRequest {
                target_ids: vec!["ADR-0001".to_string()],
                existing_new_id: None,
                new_adr: Some(CreateAdrRequest {
                    title: "Use SQLite".to_string(),
                    status: Some(AdrStatus::Proposed),
                    deciders: vec!["Platform Team".to_string()],
                    tags: vec!["database".to_string()],
                    context: Some("Need embedded single-file storage.".to_string()),
                    considered_options: vec!["SQLite".to_string()],
                    decision: Some("Switch to SQLite.".to_string()),
                    consequences_positive: vec!["Zero external DB".to_string()],
                    consequences_negative: vec!["Single writer".to_string()],
                    ..CreateAdrRequest::default()
                }),
            },
        )
        .expect("propose superseding ADR-0002");
        assert_eq!(r2.adr_id, "ADR-0002");
        assert!(!r2.lint.has_errors());

        let loaded_mid = load_project_adrs(&project).expect("load mid");
        let adr1_mid = loaded_mid
            .documents
            .iter()
            .find(|d| d.frontmatter.id == "ADR-0001")
            .expect("adr1");
        assert_eq!(adr1_mid.frontmatter.status, AdrStatus::Accepted);
        assert!(adr1_mid.frontmatter.superseded_by.is_empty());

        // 3. Accept ADR-0002 => ADR-0001 flips atomically to superseded with superseded_by: [ADR-0002]!
        let r3 = update_adr_status(&project, &user_cfg, "ADR-0002", AdrStatus::Accepted)
            .expect("accept ADR-0002");
        assert!(!r3.lint.has_errors());

        let loaded_after = load_project_adrs(&project).expect("load after");
        let adr1_after = loaded_after
            .documents
            .iter()
            .find(|d| d.frontmatter.id == "ADR-0001")
            .expect("adr1");
        assert_eq!(adr1_after.frontmatter.status, AdrStatus::Superseded);
        assert_eq!(adr1_after.frontmatter.superseded_by, vec!["ADR-0002"]);

        let graph = AdrGraph::build(&project.name, &loaded_after.documents);
        let chain = graph.supersession_chain("ADR-0001").expect("chain");
        assert_eq!(chain.active_successors, vec!["ADR-0002"]);
    }

    #[test]
    fn fixer_repairs_missing_superseded_by_backlink() {
        let dir = TempDir::new().expect("tempdir");
        let adr_dir = dir.path().join("docs/adrs");
        std::fs::create_dir_all(&adr_dir).expect("mkdir");

        std::fs::write(
            adr_dir.join("0001-old.md"),
            "---\nid: ADR-0001\ntitle: Old\nstatus: accepted\ndate: \"2026-12-01\"\n---\n\n# Old\n\n## Context and Problem Statement\n\nCtx.\n\n## Decision Outcome\n\nDec.\n\n## Consequences\n\nCons.\n",
        )
        .expect("write 1");
        std::fs::write(
            adr_dir.join("0002-new.md"),
            "---\nid: ADR-0002\ntitle: New\nstatus: accepted\ndate: \"2026-12-25\"\nsupersedes:\n  - ADR-0001\n---\n\n# New\n\n## Context and Problem Statement\n\nCtx.\n\n## Decision Outcome\n\nDec.\n\n## Consequences\n\nCons.\n",
        )
        .expect("write 2");

        let user_cfg = UserConfig::default();
        let project = resolve_project(dir.path(), &user_cfg).expect("resolve");
        let before = lint_project(&project, &user_cfg).expect("lint before");
        assert!(before.has_errors());

        let summary = fix_project(&project).expect("fix");
        assert!(!summary.files_modified.is_empty());

        let after = lint_project(&project, &user_cfg).expect("lint after");
        assert_eq!(after.error_count, 0, "after fix:\n{}", after.format_human());
    }

    #[test]
    fn linter_validates_declarative_fitness_checks_on_proposed_and_accepted_adrs() {
        let dir = TempDir::new().expect("tempdir");
        let adr_dir = dir.path().join("docs/adrs");
        std::fs::create_dir_all(&adr_dir).expect("mkdir");

        // Proposed ADR with invalid regex, non-kebab id, duplicate id, and missing paths/applies_to.
        std::fs::write(
            adr_dir.join("0001-bad-checks.md"),
            "---\nid: ADR-0001\ntitle: Bad Checks\nstatus: proposed\ndate: \"2026-12-28\"\nchecks:\n  - id: BadId\n    kind: forbid_pattern\n    pattern: \"[unclosed\"\n  - id: dup-id\n    kind: require_files\n    paths: []\n  - id: dup-id\n    kind: forbid_files\n    paths:\n      - \"../escape.txt\"\n---\n\n# Bad Checks\n",
        )
        .expect("write");

        let user_cfg = UserConfig::default();
        let project = resolve_project(dir.path(), &user_cfg).expect("resolve");
        let report = lint_project(&project, &user_cfg).expect("lint");

        assert!(report.has_errors(), "expected lint errors for invalid checks");
        let adr019_count = report
            .diagnostics
            .iter()
            .filter(|d| d.code == "ADR019")
            .count();
        assert!(
            adr019_count >= 5,
            "expected >=5 ADR019 diagnostics, got {}:\n{}",
            adr019_count,
            report.format_human()
        );
    }
}
