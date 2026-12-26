use crate::author::{FileWrite, render_adr_document, write_files_atomically};
use crate::config::ResolvedProject;
use crate::error::AdrError;
use crate::model::{AdrDocument, AdrStatus, Frontmatter, NaiveDate};
use crate::parser::load_project_adrs;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixSummary {
    pub files_modified: Vec<PathBuf>,
    pub actions: Vec<String>,
}

/// Apply safe, deterministic structural auto-fixes across a project's ADRs:
/// - Deduplicate relation arrays (`supersedes`, `superseded_by`, `relates_to`, `depends_on`)
/// - Sync missing `superseded_by` / `status: superseded` back-links for accepted supersessions
/// - Sync missing `supersedes` forward-links when a superseded ADR points to an accepted replacer
/// - Normalize canonical YAML frontmatter key order
pub fn fix_project(project: &ResolvedProject) -> Result<FixSummary, AdrError> {
    let loaded = load_project_adrs(project)?;
    let today = NaiveDate::today_utc().format_iso();

    let mut docs_by_id: BTreeMap<String, AdrDocument> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for doc in loaded.documents {
        let id = doc.frontmatter.id.clone();
        if let std::collections::btree_map::Entry::Vacant(slot) = docs_by_id.entry(id.clone()) {
            order.push(id);
            slot.insert(doc);
        }
    }

    let mut updated_fms: BTreeMap<String, Frontmatter> = BTreeMap::new();
    for (id, doc) in &docs_by_id {
        updated_fms.insert(id.clone(), doc.frontmatter.clone());
    }

    let mut actions: Vec<String> = Vec::new();

    // 1. Deduplicate relation lists deterministically.
    for id in &order {
        if let Some(fm) = updated_fms.get_mut(id) {
            if dedup_preserving_order(&mut fm.supersedes) {
                actions.push(format!("{}: deduplicated 'supersedes'", id));
            }
            if dedup_preserving_order(&mut fm.superseded_by) {
                actions.push(format!("{}: deduplicated 'superseded_by'", id));
            }
            if dedup_preserving_order(&mut fm.relates_to) {
                actions.push(format!("{}: deduplicated 'relates_to'", id));
            }
            if dedup_preserving_order(&mut fm.depends_on) {
                actions.push(format!("{}: deduplicated 'depends_on'", id));
            }
        }
    }

    // 2. Sync forward active supersessions: A (Accepted/Superseded/Deprecated) supersedes B
    //    => B must be `superseded` and list A in `superseded_by`.
    let forward_pairs: Vec<(String, String)> = order
        .iter()
        .filter_map(|id| updated_fms.get(id).map(|fm| (id.clone(), fm.clone())))
        .filter(|(_, fm)| {
            matches!(
                fm.status,
                AdrStatus::Accepted | AdrStatus::Superseded | AdrStatus::Deprecated
            )
        })
        .flat_map(|(src, fm)| {
            fm.supersedes
                .into_iter()
                .filter(|target| !target.contains(':'))
                .map(move |target| (src.clone(), target))
        })
        .collect();

    for (src_id, target_id) in forward_pairs {
        if let Some(target_fm) = updated_fms.get_mut(&target_id) {
            let mut changed = false;
            if target_fm.status != AdrStatus::Superseded {
                target_fm.status = AdrStatus::Superseded;
                changed = true;
                actions.push(format!(
                    "{}: set status to 'superseded' (superseded by {})",
                    target_id, src_id
                ));
            }
            if !target_fm.superseded_by.contains(&src_id) {
                target_fm.superseded_by.push(src_id.clone());
                changed = true;
                actions.push(format!(
                    "{}: added {} to 'superseded_by'",
                    target_id, src_id
                ));
            }
            if changed {
                target_fm.updated = Some(today.clone());
            }
        }
    }

    // 3. Sync reverse supersessions: B (Superseded) lists A in `superseded_by`
    //    where A is Accepted/Superseded/Deprecated => ensure A lists B in `supersedes`.
    let reverse_pairs: Vec<(String, String)> = order
        .iter()
        .filter_map(|id| updated_fms.get(id).map(|fm| (id.clone(), fm.clone())))
        .filter(|(_, fm)| fm.status == AdrStatus::Superseded)
        .flat_map(|(old_id, fm)| {
            fm.superseded_by
                .into_iter()
                .filter(|replacer| !replacer.contains(':'))
                .map(move |replacer| (old_id.clone(), replacer))
        })
        .collect();

    for (old_id, replacer_id) in reverse_pairs {
        if let Some(replacer_fm) = updated_fms.get_mut(&replacer_id)
            && matches!(
                replacer_fm.status,
                AdrStatus::Accepted | AdrStatus::Superseded | AdrStatus::Deprecated
            )
            && !replacer_fm.supersedes.contains(&old_id)
        {
            replacer_fm.supersedes.push(old_id.clone());
            replacer_fm.updated = Some(today.clone());
            actions.push(format!(
                "{}: added {} to 'supersedes' (referenced by {}'s superseded_by)",
                replacer_id, old_id, old_id
            ));
        }
    }

    // 4. Render updated files and check which actually changed.
    let mut writes: Vec<FileWrite> = Vec::new();
    let mut files_modified: Vec<PathBuf> = Vec::new();

    for id in &order {
        let orig_doc = &docs_by_id[id];
        let new_fm = &updated_fms[id];
        let rendered = render_adr_document(new_fm, &orig_doc.body);
        if rendered != orig_doc.raw_content {
            if orig_doc.frontmatter == *new_fm {
                actions.push(format!("{}: normalized YAML frontmatter formatting", id));
            }
            files_modified.push(orig_doc.path.clone());
            writes.push(FileWrite {
                path: orig_doc.path.clone(),
                content: rendered,
            });
        }
    }

    if !writes.is_empty() {
        write_files_atomically(&writes)?;
    }

    Ok(FixSummary {
        files_modified,
        actions,
    })
}

fn dedup_preserving_order(list: &mut Vec<String>) -> bool {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let orig_len = list.len();
    list.retain(|item| seen.insert(item.clone()));
    list.len() != orig_len
}
