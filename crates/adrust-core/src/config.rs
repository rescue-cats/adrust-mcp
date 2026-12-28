use crate::error::AdrError;
use crate::model::AdrStatus;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSection {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_adr_dir")]
    pub adr_dir: String,
}

impl Default for ProjectSection {
    fn default() -> ProjectSection {
        ProjectSection {
            name: None,
            adr_dir: default_adr_dir(),
        }
    }
}

fn default_adr_dir() -> String {
    "docs/adrs".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamingConfig {
    #[serde(default = "default_id_prefix")]
    pub id_prefix: String,
    #[serde(default = "default_id_padding")]
    pub id_padding: usize,
    #[serde(default = "default_filename_pattern")]
    pub filename_pattern: String,
}

impl Default for NamingConfig {
    fn default() -> NamingConfig {
        NamingConfig {
            id_prefix: default_id_prefix(),
            id_padding: default_id_padding(),
            filename_pattern: default_filename_pattern(),
        }
    }
}

fn default_id_prefix() -> String {
    "ADR".to_string()
}

fn default_id_padding() -> usize {
    4
}

fn default_filename_pattern() -> String {
    "{number}-{slug}.md".to_string()
}

impl NamingConfig {
    pub fn format_filename(&self, number: u32, slug: &str) -> String {
        let num_str = format!("{:0width$}", number, width = self.id_padding);
        let id_str = format!("{}-{}", self.id_prefix, num_str);
        self.filename_pattern
            .replace("{id}", &id_str)
            .replace("{number}", &num_str)
            .replace("{slug}", slug)
    }

    pub fn extract_filename_number(&self, filename: &str) -> Option<u32> {
        if !filename.ends_with(".md") {
            return None;
        }
        let stem = &filename[..filename.len() - 3];
        if self.filename_pattern.starts_with("{id}-") {
            let prefix_dash = format!("{}-", self.id_prefix);
            let rest = stem.strip_prefix(&prefix_dash)?;
            let digits = rest.split('-').next()?;
            if digits.len() < self.id_padding || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            return digits.parse::<u32>().ok();
        }

        // Default `{number}-{slug}.md` (also accepts `{id}-{slug}.md` only if pattern configured).
        let digits = stem.split('-').next()?;
        if digits.len() < self.id_padding || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.parse::<u32>().ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LintConfig {
    #[serde(default = "default_true")]
    pub strict_frontmatter: bool,
    #[serde(default = "default_require_madr_sections_for")]
    pub require_madr_sections_for: Vec<AdrStatus>,
}

impl Default for LintConfig {
    fn default() -> LintConfig {
        LintConfig {
            strict_frontmatter: true,
            require_madr_sections_for: default_require_madr_sections_for(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_require_madr_sections_for() -> Vec<AdrStatus> {
    vec![AdrStatus::Accepted, AdrStatus::Superseded]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HooksConfig {
    #[serde(default)]
    pub always_lint_all: bool,
    #[serde(default = "default_true")]
    pub post_tool_feedback: bool,
    #[serde(default = "default_session_start_max_chars")]
    pub session_start_max_chars: usize,
    #[serde(default = "default_reminder_interval_calls")]
    pub reminder_interval_calls: usize,
    #[serde(default)]
    pub verify_on_stop: bool,
}

impl Default for HooksConfig {
    fn default() -> HooksConfig {
        HooksConfig {
            always_lint_all: false,
            post_tool_feedback: true,
            session_start_max_chars: default_session_start_max_chars(),
            reminder_interval_calls: default_reminder_interval_calls(),
            verify_on_stop: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeadAppliesToPolicy {
    #[default]
    Error,
    Warning,
    Off,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyConfig {
    #[serde(default)]
    pub dead_applies_to: DeadAppliesToPolicy,
    #[serde(default)]
    pub exclude: Vec<String>,
}

fn default_session_start_max_chars() -> usize {
    1500
}

fn default_reminder_interval_calls() -> usize {
    15
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_embed_model")]
    pub model: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
}

impl Default for EmbeddingsConfig {
    fn default() -> EmbeddingsConfig {
        EmbeddingsConfig {
            enabled: false,
            provider: default_provider(),
            base_url: default_base_url(),
            model: default_embed_model(),
            api_key_env: None,
        }
    }
}

fn default_provider() -> String {
    "openai-compatible".to_string()
}

fn default_base_url() -> String {
    "http://127.0.0.1:11434/v1".to_string()
}

fn default_embed_model() -> String {
    "nomic-embed-text".to_string()
}

/// Per-project configuration read from `<project_root>/adrust.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectConfig {
    #[serde(default)]
    pub project: ProjectSection,
    #[serde(default)]
    pub naming: NamingConfig,
    #[serde(default)]
    pub lint: LintConfig,
    #[serde(default)]
    pub hooks: HooksConfig,
    #[serde(default)]
    pub verify: VerifyConfig,
    #[serde(default)]
    pub embeddings: EmbeddingsConfig,
}

/// Global user configuration read from `~/.config/adrust/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserConfig {
    #[serde(default)]
    pub projects: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub embeddings: Option<EmbeddingsConfig>,
}

/// Fully resolved project context isolated to a single workspace root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProject {
    pub name: String,
    pub root: PathBuf,
    pub adr_dir: PathBuf,
    pub cache_db_path: PathBuf,
    pub config: ProjectConfig,
}

pub fn user_config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("adrust").join("config.toml");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".config")
        .join("adrust")
        .join("config.toml")
}

pub fn cache_root_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("adrust");
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".cache").join("adrust")
}

pub fn load_user_config() -> Result<UserConfig, AdrError> {
    let path = user_config_path();
    if !path.exists() {
        return Ok(UserConfig::default());
    }
    let raw = fs::read_to_string(&path).map_err(|e| AdrError::io_with_path(path.clone(), e))?;
    let cfg: UserConfig = toml::from_str(&raw)?;
    Ok(cfg)
}

pub fn save_user_config(cfg: &UserConfig) -> Result<(), AdrError> {
    let path = user_config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| AdrError::io_with_path(parent.to_path_buf(), e))?;
    }
    let rendered = toml::to_string_pretty(cfg)
        .map_err(|e| AdrError::Config(format!("failed to serialize user config: {}", e)))?;
    fs::write(&path, rendered).map_err(|e| AdrError::io_with_path(path, e))
}

pub fn load_project_config(root: &Path) -> Result<ProjectConfig, AdrError> {
    let path = root.join("adrust.toml");
    if !path.exists() {
        return Ok(ProjectConfig::default());
    }
    let raw = fs::read_to_string(&path).map_err(|e| AdrError::io_with_path(path.clone(), e))?;
    let cfg: ProjectConfig = toml::from_str(&raw)?;
    Ok(cfg)
}

/// Discover the nearest project root by walking upward for `adrust.toml`, `.git`,
/// `.agents/plugins/adrust-mcp`, or `docs/adrs`.
pub fn discover_project_root(start_dir: &Path) -> PathBuf {
    let abs = fs::canonicalize(start_dir).unwrap_or_else(|_| start_dir.to_path_buf());
    let mut current = abs.as_path();
    let mut git_fallback: Option<PathBuf> = None;
    let mut marker_fallback: Option<PathBuf> = None;

    loop {
        if current.join("adrust.toml").is_file() {
            return current.to_path_buf();
        }
        if git_fallback.is_none() && current.join(".git").exists() {
            git_fallback = Some(current.to_path_buf());
        }
        if marker_fallback.is_none()
            && (current.join(".agents").join("plugins").join("adrust-mcp").is_dir()
                || current.join("docs").join("adrs").is_dir())
        {
            marker_fallback = Some(current.to_path_buf());
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }

    git_fallback.or(marker_fallback).unwrap_or(abs)
}

pub fn resolve_project(root_hint: &Path, user_config: &UserConfig) -> Result<ResolvedProject, AdrError> {
    let root = discover_project_root(root_hint);
    let mut config = load_project_config(&root)?;

    // Apply user-global embedding defaults only when project config did not enable embeddings.
    if !config.embeddings.enabled
        && let Some(global_embed) = &user_config.embeddings
        && global_embed.enabled
    {
        config.embeddings = global_embed.clone();
    }

    let name = config
        .project
        .name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            root.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "default".to_string())
        });

    let adr_dir_rel = Path::new(&config.project.adr_dir);
    if adr_dir_rel.is_absolute()
        || adr_dir_rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(AdrError::Config(format!(
            "adr_dir '{}' must be a relative path inside the project root (no leading '/' or '..')",
            config.project.adr_dir
        )));
    }
    let adr_dir = root.join(adr_dir_rel);
    let cache_db_path = project_cache_db_path(&root);

    Ok(ResolvedProject {
        name,
        root,
        adr_dir,
        cache_db_path,
        config,
    })
}

pub fn resolve_named_project(
    project_name: &str,
    default_project: &ResolvedProject,
    user_config: &UserConfig,
) -> Result<ResolvedProject, AdrError> {
    if project_name == default_project.name {
        return Ok(default_project.clone());
    }
    if let Some(path) = user_config.projects.get(project_name) {
        return resolve_project(path, user_config);
    }
    Err(AdrError::ProjectNotFound(format!(
        "project '{}' is not registered (active project is '{}')",
        project_name, default_project.name
    )))
}

pub fn project_hash_prefix(project_root: &Path) -> String {
    let canonical = fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    encode_hex(&digest[..8])
}

pub fn project_cache_db_path(project_root: &Path) -> PathBuf {
    cache_root_dir().join(format!("{}.db", project_hash_prefix(project_root)))
}

pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::discover_project_root;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn discover_project_root_walks_up_from_antigravity_plugin_dir() {
        let dir = TempDir::new().expect("tempdir");
        let root = fs::canonicalize(dir.path()).expect("canonical");
        let plugin_dir = root.join(".agents").join("plugins").join("adrust-mcp");
        fs::create_dir_all(&plugin_dir).expect("mkdir plugin");

        // Even with no `adrust.toml` or `.git`, `.agents/plugins/adrust-mcp` resolves repo root.
        assert_eq!(discover_project_root(&plugin_dir), root);

        // With `adrust.toml`, it still resolves to `root`.
        fs::write(root.join("adrust.toml"), "[project]\nname = \"demo\"\n").expect("write toml");
        assert_eq!(discover_project_root(&plugin_dir), root);
    }
}
