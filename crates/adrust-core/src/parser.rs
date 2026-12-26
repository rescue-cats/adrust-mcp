use crate::config::{NamingConfig, ResolvedProject, encode_hex};
use crate::error::AdrError;
use crate::model::{
    AdrDocument, AdrId, Frontmatter, InlineLink, LoadedProjectAdrs, MarkdownSection, ParseFailure,
    SoftMention,
};
use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

pub fn sha256_hex(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    encode_hex(&digest)
}

/// Split YAML frontmatter delimited by `---` lines from the Markdown body.
pub fn split_frontmatter(raw: &str) -> Result<(&str, &str), String> {
    let normalized = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let rest = if let Some(r) = normalized.strip_prefix("---\r\n") {
        r
    } else if let Some(r) = normalized.strip_prefix("---\n") {
        r
    } else {
        return Err("missing opening YAML frontmatter delimiter '---' on line 1".to_string());
    };

    let mut offset = 0usize;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" {
            let yaml_part = &rest[..offset];
            let body_part = &rest[offset + line.len()..];
            return Ok((yaml_part, body_part));
        }
        offset += line.len();
    }

    // Handle closing `---` at EOF without trailing newline.
    let tail = &rest[offset..];
    if tail == "---" {
        return Ok((&rest[..offset], ""));
    }

    Err("missing closing YAML frontmatter delimiter '---'".to_string())
}

pub fn parse_adr_file(path: &Path, naming: &NamingConfig) -> Result<AdrDocument, AdrError> {
    let raw = fs::read_to_string(path).map_err(|e| AdrError::io_with_path(path.to_path_buf(), e))?;
    parse_adr_str(path, &raw, naming)
}

pub fn parse_adr_str(
    path: &Path,
    raw: &str,
    naming: &NamingConfig,
) -> Result<AdrDocument, AdrError> {
    let (yaml_str, body_str) = split_frontmatter(raw).map_err(|msg| AdrError::Parse {
        path: path.to_path_buf(),
        message: msg,
    })?;

    let frontmatter: Frontmatter = yaml_serde::from_str(yaml_str).map_err(|err| AdrError::Parse {
        path: path.to_path_buf(),
        message: format!("invalid YAML frontmatter: {}", err),
    })?;

    let frontmatter_line_count = raw[..raw.len() - body_str.len()]
        .bytes()
        .filter(|&b| b == b'\n')
        .count();

    let parsed_body = parse_markdown_body(body_str, frontmatter_line_count, naming);

    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    Ok(AdrDocument {
        path: path.to_path_buf(),
        filename,
        content_hash: sha256_hex(raw),
        raw_content: raw.to_string(),
        frontmatter,
        body: body_str.to_string(),
        h1_title: parsed_body.h1_title,
        sections: parsed_body.sections,
        inline_links: parsed_body.inline_links,
        soft_mentions: parsed_body.soft_mentions,
        todo_sections: parsed_body.todo_sections,
    })
}

struct ParsedBody {
    h1_title: Option<String>,
    sections: Vec<MarkdownSection>,
    inline_links: Vec<InlineLink>,
    soft_mentions: Vec<SoftMention>,
    todo_sections: Vec<String>,
}

fn heading_level_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn line_number_at(body: &str, byte_offset: usize, base_lines: usize) -> usize {
    let clamped = byte_offset.min(body.len());
    base_lines + body[..clamped].bytes().filter(|&b| b == b'\n').count() + 1
}

fn parse_markdown_body(body: &str, base_lines: usize, naming: &NamingConfig) -> ParsedBody {
    let mut h1_title: Option<String> = None;
    let mut sections: Vec<MarkdownSection> = Vec::new();
    let mut inline_links: Vec<InlineLink> = Vec::new();
    let mut soft_mentions: Vec<SoftMention> = Vec::new();

    let mut current_heading_level: Option<u8> = None;
    let mut current_heading_line: usize = 0;
    let mut current_heading_buf = String::new();

    let mut active_section: Option<MarkdownSection> = None;
    let mut active_section_has_todo = false;
    let mut todo_sections: Vec<String> = Vec::new();
    let mut in_code_block = false;

    let mut active_link_dest: Option<String> = None;
    let mut active_link_line: usize = 0;
    let mut active_link_label = String::new();

    for (event, range) in Parser::new(body).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_)) => {
                in_code_block = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
            }
            Event::Start(Tag::Heading { level, .. }) => {
                let lvl = heading_level_u8(level);
                if lvl == 2
                    && let Some(sec) = active_section.take()
                {
                    if active_section_has_todo {
                        todo_sections.push(sec.heading.clone());
                    }
                    active_section_has_todo = false;
                    sections.push(sec);
                }
                current_heading_level = Some(lvl);
                current_heading_line = line_number_at(body, range.start, base_lines);
                current_heading_buf.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(lvl) = current_heading_level.take() {
                    let heading_text = current_heading_buf.trim().to_string();
                    if lvl == 1 && h1_title.is_none() {
                        h1_title = Some(heading_text.clone());
                    } else if lvl == 2 {
                        active_section = Some(MarkdownSection {
                            heading: heading_text,
                            level: 2,
                            content: String::new(),
                            line: current_heading_line,
                        });
                    } else if lvl > 2
                        && let Some(sec) = &mut active_section
                    {
                        if !sec.content.is_empty() {
                            sec.content.push('\n');
                        }
                        sec.content.push_str(&heading_text);
                        sec.content.push('\n');
                    }
                }
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                if !in_code_block {
                    active_link_dest = Some(dest_url.to_string());
                    active_link_line = line_number_at(body, range.start, base_lines);
                    active_link_label.clear();
                }
            }
            Event::End(TagEnd::Link) => {
                if let Some(dest) = active_link_dest.take() {
                    let label = active_link_label.trim().to_string();
                    if is_adr_link_target(&dest, naming) {
                        let resolved_id = resolve_link_target_id(&dest, naming);
                        inline_links.push(InlineLink {
                            label,
                            target: dest,
                            resolved_id,
                            line: active_link_line,
                        });
                    }
                }
            }
            Event::Text(text) => {
                let s = text.as_ref();
                if current_heading_level.is_some() {
                    current_heading_buf.push_str(s);
                } else {
                    if active_link_dest.is_some() {
                        active_link_label.push_str(s);
                    }
                    if !in_code_block {
                        if let Some(sec) = &mut active_section {
                            sec.content.push_str(s);
                            if contains_todo_marker(s) {
                                active_section_has_todo = true;
                            }
                        }
                        if active_link_dest.is_none() {
                            let line = line_number_at(body, range.start, base_lines);
                            extract_soft_mentions(s, line, naming, &mut soft_mentions);
                        }
                    }
                }
            }
            Event::Code(code) => {
                let s = code.as_ref();
                if current_heading_level.is_some() {
                    current_heading_buf.push_str(s);
                } else {
                    if active_link_dest.is_some() {
                        active_link_label.push_str(s);
                    }
                    if !in_code_block
                        && let Some(sec) = &mut active_section
                    {
                        sec.content.push_str(s);
                    }
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if !in_code_block
                    && current_heading_level.is_none()
                    && let Some(sec) = &mut active_section
                {
                    sec.content.push('\n');
                }
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item) => {
                if !in_code_block
                    && let Some(sec) = &mut active_section
                {
                    sec.content.push('\n');
                }
            }
            _ => {}
        }
    }

    if let Some(sec) = active_section.take() {
        if active_section_has_todo {
            todo_sections.push(sec.heading.clone());
        }
        sections.push(sec);
    }

    ParsedBody {
        h1_title,
        sections,
        inline_links,
        soft_mentions,
        todo_sections,
    }
}

fn is_adr_link_target(dest: &str, naming: &NamingConfig) -> bool {
    let trimmed = dest.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("mailto:")
        || trimmed.starts_with('#')
    {
        return false;
    }

    let path_only = trimmed.split('#').next().unwrap_or(trimmed);
    if path_only.ends_with(".md") {
        let filename = Path::new(path_only)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if filename.eq_ignore_ascii_case("readme.md") {
            return false;
        }
        return true;
    }

    AdrId::parse(path_only, &naming.id_prefix, naming.id_padding).is_ok()
}

pub fn resolve_link_target_id(dest: &str, naming: &NamingConfig) -> Option<String> {
    let path_only = dest.trim().split('#').next().unwrap_or(dest.trim());
    if let Ok(parsed) = AdrId::parse(path_only, &naming.id_prefix, naming.id_padding) {
        return Some(parsed.raw);
    }
    let filename = Path::new(path_only)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())?;
    if let Some(num) = naming.extract_filename_number(&filename) {
        return Some(AdrId::format_id(&naming.id_prefix, num, naming.id_padding));
    }
    // Also recognize `{id}-{slug}.md` regardless of configured pattern when resolving links.
    let prefix_dash = format!("{}-", naming.id_prefix);
    if let Some(rest) = filename.strip_prefix(&prefix_dash) {
        let digits = rest.split(['-', '.']).next()?;
        if digits.len() >= naming.id_padding
            && digits.bytes().all(|b| b.is_ascii_digit())
            && let Ok(num) = digits.parse::<u32>()
        {
            return Some(AdrId::format_id(&naming.id_prefix, num, naming.id_padding));
        }
    }
    None
}

fn extract_soft_mentions(
    text: &str,
    line: usize,
    naming: &NamingConfig,
    out: &mut Vec<SoftMention>,
) {
    let needle = format!("{}-", naming.id_prefix);
    let bytes = text.as_bytes();
    let mut search_from = 0usize;

    while let Some(rel) = text[search_from..].find(&needle) {
        let start = search_from + rel;
        let boundary_before = start == 0
            || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        let digits_start = start + needle.len();
        let mut digits_end = digits_start;
        while digits_end < bytes.len() && bytes[digits_end].is_ascii_digit() {
            digits_end += 1;
        }
        let boundary_after = digits_end == bytes.len()
            || !(bytes[digits_end].is_ascii_alphanumeric() || bytes[digits_end] == b'_');

        if boundary_before
            && boundary_after
            && digits_end - digits_start >= naming.id_padding
        {
            let candidate = &text[start..digits_end];
            if AdrId::parse(candidate, &naming.id_prefix, naming.id_padding).is_ok() {
                out.push(SoftMention {
                    adr_id: candidate.to_string(),
                    line,
                });
            }
        }
        search_from = digits_start;
    }
}

pub fn contains_todo_marker(text: &str) -> bool {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < len && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word = &text[start..i];
            if word.eq_ignore_ascii_case("todo") || word.eq_ignore_ascii_case("tbd") {
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}

pub fn is_ignored_markdown_file(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    lower == "readme.md" || lower == "template.md" || lower == "_template.md"
}

pub fn load_project_adrs(project: &ResolvedProject) -> Result<LoadedProjectAdrs, AdrError> {
    let mut documents = Vec::new();
    let mut parse_failures = Vec::new();

    if !project.adr_dir.exists() {
        return Ok(LoadedProjectAdrs {
            documents,
            parse_failures,
        });
    }

    let mut entries: Vec<std::path::PathBuf> = Vec::new();
    for entry_res in fs::read_dir(&project.adr_dir)
        .map_err(|e| AdrError::io_with_path(project.adr_dir.clone(), e))?
    {
        let entry = entry_res.map_err(|e| AdrError::io_with_path(project.adr_dir.clone(), e))?;
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .map(|ext| ext.eq_ignore_ascii_case("md"))
                .unwrap_or(false)
        {
            let fname = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if !is_ignored_markdown_file(&fname) {
                entries.push(path);
            }
        }
    }

    entries.sort();

    for path in entries {
        match parse_adr_file(&path, &project.config.naming) {
            Ok(doc) => documents.push(doc),
            Err(err) => {
                let filename = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                parse_failures.push(ParseFailure {
                    path,
                    filename,
                    message: err.to_string(),
                });
            }
        }
    }

    Ok(LoadedProjectAdrs {
        documents,
        parse_failures,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn parses_valid_adr_sections_links_and_ignores_code_blocks() {
        let raw = r#"---
id: ADR-0002
title: Use SQLite Cache
status: accepted
date: "2026-12-25"
depends_on:
  - ADR-0001
---

# Use SQLite Cache

## Context and Problem Statement

Building on [ADR-0001](0001-foundation.md) and noting ADR-0003 as future work.

```markdown
TODO: this inside a fenced code block must be ignored, along with ADR-9999 and [broken](9999-fake.md).
```

## Decision Outcome

Use SQLite FTS5.

## Consequences

Fast queries.
"#;
        let doc = parse_adr_str(
            &PathBuf::from("docs/adrs/0002-use-sqlite-cache.md"),
            raw,
            &NamingConfig::default(),
        )
        .expect("should parse");

        assert_eq!(doc.h1_title.as_deref(), Some("Use SQLite Cache"));
        assert_eq!(doc.sections.len(), 3);
        assert!(doc.todo_sections.is_empty());
        assert_eq!(doc.inline_links.len(), 1);
        assert_eq!(doc.inline_links[0].resolved_id.as_deref(), Some("ADR-0001"));
        assert_eq!(doc.soft_mentions.len(), 1);
        assert_eq!(doc.soft_mentions[0].adr_id, "ADR-0003");
    }
}
