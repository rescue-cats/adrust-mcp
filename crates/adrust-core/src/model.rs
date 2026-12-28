use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Strict ISO-8601 calendar date (`YYYY-MM-DD`) without external date crates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NaiveDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl NaiveDate {
    pub fn parse(input: &str) -> Result<NaiveDate, String> {
        let bytes = input.as_bytes();
        if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
            return Err(format!(
                "invalid date '{}': expected strict YYYY-MM-DD format",
                input
            ));
        }

        let year: i32 = input[0..4]
            .parse()
            .map_err(|_| format!("invalid year in date '{}'", input))?;
        let month: u8 = input[5..7]
            .parse()
            .map_err(|_| format!("invalid month in date '{}'", input))?;
        let day: u8 = input[8..10]
            .parse()
            .map_err(|_| format!("invalid day in date '{}'", input))?;

        if !(1..=12).contains(&month) {
            return Err(format!("month out of range in date '{}'", input));
        }
        let max_day = days_in_month(year, month);
        if day < 1 || day > max_day {
            return Err(format!(
                "day {} out of range for {:04}-{:02} (max {})",
                day, year, month, max_day
            ));
        }

        Ok(NaiveDate { year, month, day })
    }

    pub fn today_utc() -> NaiveDate {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let days = secs.div_euclid(86_400);
        civil_from_days(days)
    }

    pub fn format_iso(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl fmt::Display for NaiveDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-from-days algorithm converting Unix days since 1970-01-01 to UTC date.
fn civil_from_days(days_since_epoch: i64) -> NaiveDate {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    NaiveDate {
        year: year as i32,
        month: m as u8,
        day: d as u8,
    }
}

/// Allowed ADR lifecycle statuses (ADR-0002).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdrStatus {
    Proposed,
    Accepted,
    Rejected,
    Deprecated,
    Superseded,
}

impl AdrStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AdrStatus::Proposed => "proposed",
            AdrStatus::Accepted => "accepted",
            AdrStatus::Rejected => "rejected",
            AdrStatus::Deprecated => "deprecated",
            AdrStatus::Superseded => "superseded",
        }
    }

    pub fn parse(value: &str) -> Option<AdrStatus> {
        match value.trim().to_ascii_lowercase().as_str() {
            "proposed" => Some(AdrStatus::Proposed),
            "accepted" => Some(AdrStatus::Accepted),
            "rejected" => Some(AdrStatus::Rejected),
            "deprecated" => Some(AdrStatus::Deprecated),
            "superseded" => Some(AdrStatus::Superseded),
            _ => None,
        }
    }

    pub fn all() -> [AdrStatus; 5] {
        [
            AdrStatus::Proposed,
            AdrStatus::Accepted,
            AdrStatus::Rejected,
            AdrStatus::Deprecated,
            AdrStatus::Superseded,
        ]
    }
}

impl fmt::Display for AdrStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parsed ADR identifier (e.g., `ADR-0001`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AdrId {
    pub prefix: String,
    pub number: u32,
    pub raw: String,
}

impl AdrId {
    pub fn parse(raw: &str, expected_prefix: &str, min_padding: usize) -> Result<AdrId, String> {
        let Some((prefix, num_part)) = raw.split_once('-') else {
            return Err(format!(
                "invalid ADR ID '{}': expected '{}-<number>'",
                raw, expected_prefix
            ));
        };
        if prefix != expected_prefix {
            return Err(format!(
                "invalid ADR ID '{}': prefix must be '{}'",
                raw, expected_prefix
            ));
        }
        if num_part.len() < min_padding || !num_part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!(
                "invalid ADR ID '{}': numeric suffix must have at least {} ASCII digits",
                raw, min_padding
            ));
        }
        let number: u32 = num_part
            .parse()
            .map_err(|_| format!("invalid numeric value in ADR ID '{}'", raw))?;
        if number == 0 {
            return Err(format!("invalid ADR ID '{}': number must be >= 1", raw));
        }
        Ok(AdrId {
            prefix: prefix.to_string(),
            number,
            raw: raw.to_string(),
        })
    }

    pub fn format_id(prefix: &str, number: u32, padding: usize) -> String {
        format!("{}-{:0width$}", prefix, number, width = padding)
    }
}

/// Intra-project (`ADR-0001`) or explicit cross-project (`project:ADR-0001`) reference.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AdrRef {
    pub project: Option<String>,
    pub id: String,
}

impl AdrRef {
    pub fn parse(raw: &str, default_prefix: &str, min_padding: usize) -> Result<AdrRef, String> {
        if let Some((project, id_part)) = raw.split_once(':') {
            if !is_valid_project_slug(project) {
                return Err(format!(
                    "invalid project name '{}' in cross-project reference '{}'",
                    project, raw
                ));
            }
            // Cross-project targets may use their own prefix; validate basic <PREFIX>-<DIGITS> syntax.
            if !is_plausible_adr_id(id_part) {
                return Err(format!(
                    "invalid ADR ID '{}' in cross-project reference '{}'",
                    id_part, raw
                ));
            }
            Ok(AdrRef {
                project: Some(project.to_string()),
                id: id_part.to_string(),
            })
        } else {
            let parsed = AdrId::parse(raw, default_prefix, min_padding)?;
            Ok(AdrRef {
                project: None,
                id: parsed.raw,
            })
        }
    }

    pub fn to_canonical(&self) -> String {
        match &self.project {
            Some(project) => format!("{}:{}", project, self.id),
            None => self.id.clone(),
        }
    }
}

pub fn is_valid_project_slug(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

pub fn is_kebab_case(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    let mut prev_dash = false;
    for &b in bytes {
        let valid = b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if !valid {
            return false;
        }
        if b == b'-' && prev_dash {
            return false;
        }
        prev_dash = b == b'-';
    }
    true
}

pub fn is_plausible_adr_id(value: &str) -> bool {
    let Some((prefix, digits)) = value.split_once('-') else {
        return false;
    };
    !prefix.is_empty()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
}

pub fn slugify(title: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "untitled".to_string()
    } else {
        out
    }
}

/// Severity level for a declarative architectural fitness check (ADR-0011).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckSeverity {
    #[default]
    Error,
    Warning,
}

impl CheckSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            CheckSeverity::Error => "error",
            CheckSeverity::Warning => "warning",
        }
    }
}

/// Scope for `require_pattern` checks across multiple matched files (ADR-0011).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternScope {
    #[default]
    AnyFile,
    AllFiles,
}

impl PatternScope {
    pub fn as_str(self) -> &'static str {
        match self {
            PatternScope::AnyFile => "any_file",
            PatternScope::AllFiles => "all_files",
        }
    }
}

/// Discriminator for declarative architectural fitness checks (ADR-0011).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    ForbidPattern,
    RequirePattern,
    ForbidFiles,
    RequireFiles,
}

impl CheckKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CheckKind::ForbidPattern => "forbid_pattern",
            CheckKind::RequirePattern => "require_pattern",
            CheckKind::ForbidFiles => "forbid_files",
            CheckKind::RequireFiles => "require_files",
        }
    }
}

fn default_allow_inline_ignore() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_default_severity(s: &CheckSeverity) -> bool {
    *s == CheckSeverity::Error
}

fn is_default_scope(s: &PatternScope) -> bool {
    *s == PatternScope::AnyFile
}

/// Declarative, offline architectural fitness check declared in ADR frontmatter (ADR-0011).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FitnessCheck {
    ForbidPattern {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        pattern: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        exclude: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_severity")]
        severity: CheckSeverity,
        #[serde(default, skip_serializing_if = "is_false")]
        allow_empty: bool,
        #[serde(default = "default_allow_inline_ignore", skip_serializing_if = "is_true")]
        allow_inline_ignore: bool,
    },
    RequirePattern {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        pattern: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        exclude: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_severity")]
        severity: CheckSeverity,
        #[serde(default, skip_serializing_if = "is_default_scope")]
        scope: PatternScope,
    },
    ForbidFiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        exclude: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_severity")]
        severity: CheckSeverity,
    },
    RequireFiles {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        exclude: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "is_default_severity")]
        severity: CheckSeverity,
    },
}

impl FitnessCheck {
    pub fn kind(&self) -> CheckKind {
        match self {
            FitnessCheck::ForbidPattern { .. } => CheckKind::ForbidPattern,
            FitnessCheck::RequirePattern { .. } => CheckKind::RequirePattern,
            FitnessCheck::ForbidFiles { .. } => CheckKind::ForbidFiles,
            FitnessCheck::RequireFiles { .. } => CheckKind::RequireFiles,
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            FitnessCheck::ForbidPattern { id, .. }
            | FitnessCheck::RequirePattern { id, .. }
            | FitnessCheck::ForbidFiles { id, .. }
            | FitnessCheck::RequireFiles { id, .. } => id.as_deref(),
        }
    }

    pub fn effective_id(&self, index: usize) -> String {
        match self.id() {
            Some(id) if !id.trim().is_empty() => id.trim().to_string(),
            _ => format!("check-{}", index + 1),
        }
    }

    pub fn paths(&self) -> &[String] {
        match self {
            FitnessCheck::ForbidPattern { paths, .. }
            | FitnessCheck::RequirePattern { paths, .. }
            | FitnessCheck::ForbidFiles { paths, .. }
            | FitnessCheck::RequireFiles { paths, .. } => paths,
        }
    }

    pub fn effective_paths<'a>(&'a self, adr_applies_to: &'a [String]) -> &'a [String] {
        match self {
            FitnessCheck::ForbidPattern { paths, .. }
            | FitnessCheck::RequirePattern { paths, .. } => {
                if paths.is_empty() {
                    adr_applies_to
                } else {
                    paths
                }
            }
            FitnessCheck::ForbidFiles { paths, .. }
            | FitnessCheck::RequireFiles { paths, .. } => paths,
        }
    }

    pub fn exclude(&self) -> &[String] {
        match self {
            FitnessCheck::ForbidPattern { exclude, .. }
            | FitnessCheck::RequirePattern { exclude, .. }
            | FitnessCheck::ForbidFiles { exclude, .. }
            | FitnessCheck::RequireFiles { exclude, .. } => exclude,
        }
    }

    pub fn message(&self) -> Option<&str> {
        match self {
            FitnessCheck::ForbidPattern { message, .. }
            | FitnessCheck::RequirePattern { message, .. }
            | FitnessCheck::ForbidFiles { message, .. }
            | FitnessCheck::RequireFiles { message, .. } => message.as_deref(),
        }
    }

    pub fn severity(&self) -> CheckSeverity {
        match self {
            FitnessCheck::ForbidPattern { severity, .. }
            | FitnessCheck::RequirePattern { severity, .. }
            | FitnessCheck::ForbidFiles { severity, .. }
            | FitnessCheck::RequireFiles { severity, .. } => *severity,
        }
    }

    pub fn summary_line(&self, index: usize) -> String {
        let cid = self.effective_id(index);
        if let Some(msg) = self.message() {
            format!("{} ({}): {}", cid, self.kind().as_str(), msg.trim())
        } else {
            format!("{} ({})", cid, self.kind().as_str())
        }
    }
}

/// Strict ADR YAML frontmatter schema (ADR-0002, ADR-0010, ADR-0011).
/// Unknown top-level keys are strictly rejected via `deny_unknown_fields`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frontmatter {
    pub id: String,
    pub title: String,
    pub status: AdrStatus,
    pub date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applies_to: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<FitnessCheck>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deciders: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supersedes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub superseded_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relates_to: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub custom: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkdownSection {
    pub heading: String,
    pub level: u8,
    pub content: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineLink {
    pub label: String,
    pub target: String,
    pub resolved_id: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoftMention {
    pub adr_id: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdrDocument {
    pub path: PathBuf,
    pub filename: String,
    pub content_hash: String,
    pub raw_content: String,
    pub frontmatter: Frontmatter,
    pub body: String,
    pub h1_title: Option<String>,
    pub sections: Vec<MarkdownSection>,
    pub inline_links: Vec<InlineLink>,
    pub soft_mentions: Vec<SoftMention>,
    pub todo_sections: Vec<String>,
}

impl AdrDocument {
    /// Return a crisp 1-2 sentence TL;DR: frontmatter `summary` if present,
    /// falling back to the first paragraph of `Decision Outcome`, or the title (ADR-0010).
    pub fn effective_summary(&self) -> String {
        if let Some(s) = &self.frontmatter.summary {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Some(sec) = self
            .sections
            .iter()
            .find(|s| s.heading.eq_ignore_ascii_case("Decision Outcome"))
        {
            let first_para = sec
                .content
                .trim()
                .split("\n\n")
                .next()
                .unwrap_or("")
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<&str>>()
                .join(" ");
            if !first_para.is_empty() {
                return truncate_summary(&first_para, 240);
            }
        }
        self.frontmatter.title.clone()
    }
}

fn truncate_summary(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let truncated: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{}...", truncated.trim_end())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseFailure {
    pub path: PathBuf,
    pub filename: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoadedProjectAdrs {
    pub documents: Vec<AdrDocument>,
    pub parse_failures: Vec<ParseFailure>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_dates() {
        let d = NaiveDate::parse("2024-02-29").expect("leap year valid");
        assert_eq!(d.format_iso(), "2024-02-29");
        assert!(NaiveDate::parse("2025-02-29").is_err());
        assert!(NaiveDate::parse("2026-13-01").is_err());
        assert!(NaiveDate::parse("2026-1-01").is_err());
    }

    #[test]
    fn parses_intra_and_cross_project_refs() {
        let local = AdrRef::parse("ADR-0001", "ADR", 4).expect("local ref");
        assert_eq!(local.project, None);
        assert_eq!(local.id, "ADR-0001");

        let cross = AdrRef::parse("platform:ADR-0042", "ADR", 4).expect("cross ref");
        assert_eq!(cross.project.as_deref(), Some("platform"));
        assert_eq!(cross.id, "ADR-0042");

        assert!(AdrRef::parse("BAD PROJECT:ADR-0001", "ADR", 4).is_err());
    }

    #[test]
    fn rejects_unknown_frontmatter_fields() {
        let yaml = r#"
id: ADR-0001
title: Test
status: accepted
date: "2026-12-25"
supercedes:
  - ADR-0000
"#;
        let parsed: Result<Frontmatter, _> = yaml_serde::from_str(yaml);
        assert!(parsed.is_err());
    }

    #[test]
    fn rejects_unknown_fields_inside_fitness_check_variants() {
        // `scope` is only valid on `require_pattern`, never on `forbid_pattern`.
        let bad_yaml = r#"
id: ADR-0001
title: Bad Check Field
status: proposed
date: "2026-12-28"
checks:
  - kind: forbid_pattern
    pattern: "todo!"
    scope: all_files
"#;
        let parsed: Result<Frontmatter, _> = yaml_serde::from_str(bad_yaml);
        assert!(parsed.is_err(), "scope must be rejected on forbid_pattern");

        // `pattern` is not valid on `require_files`.
        let bad_files_yaml = r#"
id: ADR-0001
title: Bad Files Check Field
status: proposed
date: "2026-12-28"
checks:
  - kind: require_files
    paths: ["Dockerfile"]
    pattern: "FROM"
"#;
        let parsed_files: Result<Frontmatter, _> = yaml_serde::from_str(bad_files_yaml);
        assert!(parsed_files.is_err(), "pattern must be rejected on require_files");
    }
}
