use adrust_core::author::{CreateAdrRequest, create_adr, link_adrs, update_adr_status};
use adrust_core::config::{UserConfig, resolve_project};
use adrust_core::fixer::fix_project;
use adrust_core::graph::{AdrGraph, EdgeKind};
use adrust_core::linter::{Severity, lint_project};
use adrust_core::model::{AdrStatus, CheckSeverity, FitnessCheck, PatternScope};
use adrust_core::parser::load_project_adrs;
use adrust_core::store::{ProjectStore, SearchFilter};
use adrust_core::verify::{VerifyOptions, verify_project};
use std::fs;
use tempfile::TempDir;

#[test]
fn linter_catches_all_negative_frontmatter_madr_link_and_cycle_cases() {
    let dir = TempDir::new().expect("tempdir");
    let adr_dir = dir.path().join("docs/adrs");
    fs::create_dir_all(&adr_dir).expect("mkdir");

    // 1. Unknown frontmatter field (ADR001).
    fs::write(
        adr_dir.join("0001-unknown-key.md"),
        "---\nid: ADR-0001\ntitle: Unknown\nstatus: proposed\ndate: \"2026-12-25\"\nnot_allowed: 123\n---\n\n# Unknown\n",
    )
    .expect("w1");

    // 2. Filename/ID mismatch (ADR007) + updated < date (ADR005) + broken inline link (ADR012) + TODO in accepted (ADR016).
    fs::write(
        adr_dir.join("0002-mismatch.md"),
        "---\nid: ADR-0099\ntitle: Mismatch\nstatus: accepted\ndate: \"2026-12-25\"\nupdated: \"2026-12-01\"\n---\n\n# Wrong Heading\n\n## Context and Problem Statement\n\nSee [Missing](9999-missing.md).\n\n## Decision Outcome\n\nTODO: finish decision.\n\n## Consequences\n\nNone.\n",
    )
    .expect("w2");

    // 3 & 4. Cycle in depends_on (ADR015).
    fs::write(
        adr_dir.join("0003-cycle-a.md"),
        "---\nid: ADR-0003\ntitle: Cycle A\nstatus: proposed\ndate: \"2026-12-25\"\ndepends_on:\n  - ADR-0004\n---\n\n# Cycle A\n",
    )
    .expect("w3");
    fs::write(
        adr_dir.join("0004-cycle-b.md"),
        "---\nid: ADR-0004\ntitle: Cycle B\nstatus: proposed\ndate: \"2026-12-25\"\ndepends_on:\n  - ADR-0003\n---\n\n# Cycle B\n",
    )
    .expect("w4");

    let user_cfg = UserConfig::default();
    let project = resolve_project(dir.path(), &user_cfg).expect("resolve");
    let report = lint_project(&project, &user_cfg).expect("lint");

    let codes: Vec<&str> = report.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(codes.contains(&"ADR001"), "expected ADR001 in {:?}", codes);
    assert!(codes.contains(&"ADR005"), "expected ADR005 in {:?}", codes);
    assert!(codes.contains(&"ADR007"), "expected ADR007 in {:?}", codes);
    assert!(codes.contains(&"ADR012"), "expected ADR012 in {:?}", codes);
    assert!(codes.contains(&"ADR015"), "expected ADR015 in {:?}", codes);
    assert!(codes.contains(&"ADR016"), "expected ADR016 in {:?}", codes);
    assert!(codes.contains(&"ADR102"), "expected H1 warning ADR102 in {:?}", codes);
}

#[test]
fn strict_project_isolation_and_registered_cross_project_link_validation() {
    let proj_a_dir = TempDir::new().expect("proj a");
    let proj_b_dir = TempDir::new().expect("proj b");

    fs::write(
        proj_a_dir.path().join("adrust.toml"),
        "[project]\nname = \"alpha\"\nadr_dir = \"docs/adrs\"\n",
    )
    .expect("toml a");
    fs::write(
        proj_b_dir.path().join("adrust.toml"),
        "[project]\nname = \"beta\"\nadr_dir = \"docs/adrs\"\n",
    )
    .expect("toml b");

    fs::create_dir_all(proj_a_dir.path().join("docs/adrs")).expect("mkdir a");
    fs::create_dir_all(proj_b_dir.path().join("docs/adrs")).expect("mkdir b");

    // Beta has ADR-0001.
    fs::write(
        proj_b_dir.path().join("docs/adrs/0001-beta-core.md"),
        "---\nid: ADR-0001\ntitle: Beta Core\nstatus: accepted\ndate: \"2026-12-25\"\n---\n\n# Beta Core\n\n## Context and Problem Statement\n\nBeta ctx.\n\n## Decision Outcome\n\nBeta dec.\n\n## Consequences\n\nBeta cons.\n",
    )
    .expect("beta adr");

    // Alpha references valid beta:ADR-0001, broken beta:ADR-9999, and unregistered gamma:ADR-0001.
    fs::write(
        proj_a_dir.path().join("docs/adrs/0001-alpha-ext.md"),
        "---\nid: ADR-0001\ntitle: Alpha Ext\nstatus: proposed\ndate: \"2026-12-25\"\ndepends_on:\n  - beta:ADR-0001\n  - beta:ADR-9999\nrelates_to:\n  - gamma:ADR-0001\n---\n\n# Alpha Ext\n",
    )
    .expect("alpha adr");

    let mut user_cfg = UserConfig::default();
    user_cfg
        .projects
        .insert("beta".to_string(), proj_b_dir.path().to_path_buf());

    let alpha = resolve_project(proj_a_dir.path(), &user_cfg).expect("resolve alpha");
    let report = lint_project(&alpha, &user_cfg).expect("lint alpha");

    // beta:ADR-9999 is a blocking Error; gamma:ADR-0001 is a Warning; beta:ADR-0001 is clean!
    assert_eq!(report.error_count, 1, "report:\n{}", report.format_human());
    assert_eq!(report.warning_count, 1, "report:\n{}", report.format_human());
    assert!(report.diagnostics.iter().any(|d| d.code == "ADR011"
        && d.severity == Severity::Error
        && d.message.contains("beta:ADR-9999")));
    assert!(report.diagnostics.iter().any(|d| d.code == "ADR011"
        && d.severity == Severity::Warning
        && d.message.contains("gamma:ADR-0001")));

    // Search in alpha NEVER returns beta ADRs.
    let loaded_a = load_project_adrs(&alpha).expect("load a");
    let mut store_a = ProjectStore::open_in_memory().expect("store a");
    store_a.sync_project(&alpha, &loaded_a).expect("sync a");
    let search = store_a
        .search_fts(
            &alpha.name,
            &SearchFilter {
                query: Some("Beta Core".to_string()),
                limit: 10,
                ..SearchFilter::default()
            },
        )
        .expect("search a");
    assert!(search.hits.is_empty());
}

#[test]
fn atomic_authoring_rolls_back_when_accepting_incomplete_adr() {
    let dir = TempDir::new().expect("tempdir");
    let user_cfg = UserConfig::default();
    let project = resolve_project(dir.path(), &user_cfg).expect("resolve");

    // Create proposed ADR-0001 with TODO placeholders (valid while proposed).
    let created = create_adr(
        &project,
        &user_cfg,
        None,
        &CreateAdrRequest {
            title: "Draft Architecture".to_string(),
            status: Some(AdrStatus::Proposed),
            ..CreateAdrRequest::default()
        },
    )
    .expect("create draft");
    assert_eq!(created.adr_id, "ADR-0001");

    // Attempting to transition ADR-0001 to Accepted MUST fail post-write lint and roll back!
    let accept_res = update_adr_status(&project, &user_cfg, "ADR-0001", AdrStatus::Accepted);
    assert!(accept_res.is_err());

    // Disk file must still have status: proposed after rollback.
    let loaded = load_project_adrs(&project).expect("load");
    assert_eq!(loaded.documents[0].frontmatter.status, AdrStatus::Proposed);
}

#[test]
fn link_adrs_keeps_relates_to_symmetric_and_computes_impact() {
    let dir = TempDir::new().expect("tempdir");
    let user_cfg = UserConfig::default();
    let project = resolve_project(dir.path(), &user_cfg).expect("resolve");

    create_adr(
        &project,
        &user_cfg,
        None,
        &CreateAdrRequest {
            title: "Core Event Bus".to_string(),
            ..CreateAdrRequest::default()
        },
    )
    .expect("create 1");
    create_adr(
        &project,
        &user_cfg,
        None,
        &CreateAdrRequest {
            title: "Notification Worker".to_string(),
            ..CreateAdrRequest::default()
        },
    )
    .expect("create 2");

    link_adrs(&project, &user_cfg, "ADR-0002", "ADR-0001", EdgeKind::DependsOn).expect("depends_on");
    link_adrs(&project, &user_cfg, "ADR-0002", "ADR-0001", EdgeKind::RelatesTo).expect("relates_to");

    let report = lint_project(&project, &user_cfg).expect("lint");
    assert_eq!(report.error_count, 0);
    assert_eq!(report.warning_count, 0);

    let loaded = load_project_adrs(&project).expect("load");
    let graph = AdrGraph::build(&project.name, &loaded.documents);
    let impact = graph.impact_analysis("ADR-0001").expect("impact");
    assert_eq!(impact.direct_dependents, vec!["ADR-0002"]);
    assert_eq!(impact.related_adrs, vec!["ADR-0002"]);
}

#[test]
fn linter_validates_summary_and_applies_to_and_rejects_traversal() {
    let dir = TempDir::new().expect("tempdir");
    let adr_dir = dir.path().join("docs/adrs");
    fs::create_dir_all(&adr_dir).expect("mkdir");

    // Empty summary (ADR017) + traversal applies_to (ADR018).
    fs::write(
        adr_dir.join("0001-bad-antidrift.md"),
        "---\nid: ADR-0001\ntitle: Bad Anti Drift\nstatus: accepted\ndate: \"2026-12-25\"\nsummary: \"   \"\napplies_to:\n  - \"../escape/*.rs\"\n  - \"/abs/path.rs\"\n  - \"crates/[unclosed\"\n---\n\n# Bad Anti Drift\n\n## Context and Problem Statement\n\nCtx.\n\n## Decision Outcome\n\nDec.\n\n## Consequences\n\nCons.\n",
    )
    .expect("write");

    let user_cfg = UserConfig::default();
    let project = resolve_project(dir.path(), &user_cfg).expect("resolve");
    let report = lint_project(&project, &user_cfg).expect("lint");
    let codes: Vec<&str> = report.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(codes.contains(&"ADR017"), "expected ADR017 in {:?}", codes);
    assert_eq!(
        codes.iter().filter(|&&c| c == "ADR018").count(),
        3,
        "expected 3 ADR018 errors in {:?}",
        codes
    );
}

#[test]
fn rejects_adr_dir_escape_and_symlink_escape() {
    let dir = TempDir::new().expect("tempdir");
    fs::write(
        dir.path().join("adrust.toml"),
        "[project]\nname = \"escape\"\nadr_dir = \"../outside\"\n",
    )
    .expect("toml");
    let user_cfg = UserConfig::default();
    assert!(resolve_project(dir.path(), &user_cfg).is_err());

    // Symlink containment check inside author::ensure_within_adr_dir.
    let safe_dir = TempDir::new().expect("safe");
    let project = resolve_project(safe_dir.path(), &user_cfg).expect("resolve safe");
    let outside_file = dir.path().join("outside.md");
    fs::write(&outside_file, "secret").expect("outside");
    fs::create_dir_all(&project.adr_dir).expect("mkdir");

    #[cfg(unix)]
    {
        let link_path = project.adr_dir.join("0001-evil.md");
        std::os::unix::fs::symlink(&outside_file, &link_path).expect("symlink");
        assert!(adrust_core::author::ensure_within_adr_dir(&project, &link_path).is_err());
    }
    assert!(
        adrust_core::author::ensure_within_adr_dir(
            &project,
            &project.adr_dir.join("../escape.md")
        )
        .is_err()
    );
}

#[test]
fn create_adr_and_fixer_roundtrip_declarative_checks_and_verify_sarif() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    fs::write(root.join("src/main.rs"), "fn main() { println!(\"hi\"); }\n").expect("write src");

    let user_cfg = UserConfig::default();
    let project = resolve_project(root, &user_cfg).expect("resolve");

    let created = create_adr(
        &project,
        &user_cfg,
        None,
        &CreateAdrRequest {
            title: "No Panics In Main".to_string(),
            status: Some(AdrStatus::Accepted),
            summary: Some("Forbid panic! calls in src/main.rs.".to_string()),
            applies_to: vec!["src/**/*.rs".to_string()],
            checks: vec![
                FitnessCheck::ForbidPattern {
                    id: Some("no-panic".to_string()),
                    pattern: r"\bpanic!\(".to_string(),
                    paths: Vec::new(),
                    exclude: Vec::new(),
                    message: Some("Do not panic in production code".to_string()),
                    severity: CheckSeverity::Error,
                    allow_empty: false,
                    allow_inline_ignore: false,
                },
                FitnessCheck::RequirePattern {
                    id: Some("has-main".to_string()),
                    pattern: r"^fn\s+main\(".to_string(),
                    paths: vec!["src/main.rs".to_string()],
                    exclude: Vec::new(),
                    message: Some("Must define fn main()".to_string()),
                    severity: CheckSeverity::Error,
                    scope: PatternScope::AllFiles,
                },
            ],
            deciders: vec!["Maintainers".to_string()],
            tags: vec!["reliability".to_string()],
            context: Some("Panics crash the server.".to_string()),
            considered_options: vec!["Return Result".to_string(), "Panic".to_string()],
            decision: Some("Forbid panic! in src.".to_string()),
            consequences_positive: vec!["Graceful errors".to_string()],
            consequences_negative: vec!["Explicit error handling".to_string()],
            ..CreateAdrRequest::default()
        },
    )
    .expect("create adr with checks");
    assert_eq!(created.adr_id, "ADR-0001");

    // Round-trip through fixer and verify checks are preserved intact.
    fix_project(&project).expect("fix");
    let loaded = load_project_adrs(&project).expect("load");
    assert_eq!(loaded.documents[0].frontmatter.checks.len(), 2);

    // Passes cleanly on clean main.rs.
    let ok_report = verify_project(&project, &VerifyOptions::default()).expect("verify ok");
    assert_eq!(ok_report.error_count, 0, "ok:\n{}", ok_report.format_human());
    assert_eq!(ok_report.warning_count, 0);

    // Introduce panic! -> verify catches it and emits valid SARIF with ruleId ADR-0001/no-panic.
    fs::write(root.join("src/main.rs"), "fn main() { panic!(\"boom\"); }\n").expect("write panic");
    let fail_report = verify_project(&project, &VerifyOptions::default()).expect("verify fail");
    assert_eq!(fail_report.error_count, 1);
    let sarif: serde_json::Value =
        serde_json::from_str(&fail_report.format_sarif()).expect("valid sarif");
    assert_eq!(sarif["version"], "2.1.0");
    assert_eq!(sarif["runs"][0]["results"][0]["ruleId"], "ADR-0001/no-panic");
}

#[test]
fn scale_benchmark_60_adrs_1000_files_full_and_diff_verify() {
    use std::time::Instant;

    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    // Seed 1,000 source files across 20 services (50 files each) plus .gitignore + ignored artifacts.
    fs::write(root.join(".gitignore"), "build_cache/\n").expect("gitignore");
    fs::create_dir_all(root.join("build_cache")).expect("cache dir");
    fs::write(root.join("build_cache/junk.rs"), "forbidden_token!();\n").expect("junk");

    for svc in 0..20usize {
        let svc_dir = root.join(format!("services/svc-{:02}/src", svc));
        fs::create_dir_all(&svc_dir).expect("mkdir svc");
        fs::write(
            root.join(format!("services/svc-{:02}/Cargo.toml", svc)),
            format!("[package]\nname = \"svc-{:02}\"\nedition = \"2024\"\n", svc),
        )
        .expect("cargo");
        for f in 0..50usize {
            let body = format!(
                "// Copyright 2026\npub fn handler_{}_{}() -> usize {{ {} + {} }}\n",
                svc, f, svc, f
            );
            fs::write(svc_dir.join(format!("mod_{:02}.rs", f)), body).expect("write mod");
        }
    }

    // Seed 60 accepted ADRs (3 per service) with applies_to + forbid_pattern + require_pattern + require_files.
    let adr_dir = root.join("docs/adrs");
    fs::create_dir_all(&adr_dir).expect("mkdir adrs");
    for i in 1..=60usize {
        let svc = (i - 1) % 20;
        let content = format!(
            "---\nid: ADR-{i:04}\ntitle: Service {svc:02} Rule {i}\nstatus: accepted\ndate: \"2026-12-28\"\nsummary: Enforce coding invariants for svc-{svc:02}.\napplies_to:\n  - services/svc-{svc:02}/src/**/*.rs\nchecks:\n  - id: no-forbidden-token\n    kind: forbid_pattern\n    pattern: \"forbidden_token!\"\n  - id: require-copyright\n    kind: require_pattern\n    pattern: \"^// Copyright 2026\"\n    scope: all_files\n  - id: require-manifest\n    kind: require_files\n    paths:\n      - services/svc-{svc:02}/Cargo.toml\ndeciders:\n  - Architecture Board\ntags:\n  - scale-test\n---\n\n# Service {svc:02} Rule {i}\n\n## Context and Problem Statement\n\nScale context for svc-{svc:02}.\n\n## Decision Outcome\n\nEnforce invariants across svc-{svc:02}.\n\n## Consequences\n\nDeterministic verification.\n"
        );
        fs::write(adr_dir.join(format!("{:04}-svc-{:02}-rule-{}.md", i, svc, i)), content)
            .expect("write adr");
    }

    let user_cfg = UserConfig::default();
    let project = resolve_project(root, &user_cfg).expect("resolve");

    // 1. Full-repo verify: 60 ADRs, 240 checks (60 dead_applies_to + 180 declarative checks) over 1,020+ files.
    let t_full = Instant::now();
    let full = verify_project(&project, &VerifyOptions::default()).expect("full verify");
    let full_ms = t_full.elapsed().as_millis();

    assert_eq!(full.error_count, 0, "full:\n{}", full.format_human());
    assert_eq!(full.warning_count, 0);
    assert_eq!(full.adrs_checked, 60);
    assert_eq!(full.checks_evaluated, 240);

    // 2. Diff-scoped verify touching 1 file in svc-03 -> evaluates only the 3 ADRs governing svc-03.
    let t_diff = Instant::now();
    let diff = verify_project(
        &project,
        &VerifyOptions {
            diff_only: true,
            changed_paths: Some(vec!["services/svc-03/src/mod_12.rs".to_string()]),
            ..VerifyOptions::default()
        },
    )
    .expect("diff verify");
    let diff_ms = t_diff.elapsed().as_millis();

    assert_eq!(diff.error_count, 0);
    assert_eq!(diff.adrs_checked, 3);
    assert_eq!(diff.checks_evaluated, 12);

    eprintln!(
        "[bench] 60 ADRs x 1000 files: full_verify={}ms (240 checks), diff_verify={}ms (12 checks)",
        full_ms, diff_ms
    );
    // Generous debug-build guardrails to catch accidental O(N^2) regressions.
    assert!(full_ms < 10_000, "full verify regressed: {}ms", full_ms);
    assert!(diff_ms < 5_000, "diff verify regressed: {}ms", diff_ms);
}
