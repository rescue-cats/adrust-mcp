use std::fmt;
use std::path::PathBuf;

/// Concrete error type for `adrust-core` (no `thiserror` proc-macro per ADR-0007).
#[derive(Debug)]
pub enum AdrError {
    Io {
        path: Option<PathBuf>,
        message: String,
    },
    Config(String),
    Parse {
        path: PathBuf,
        message: String,
    },
    Validation(String),
    NotFound(String),
    ProjectNotFound(String),
    Store(String),
    Embedding(String),
    Author(String),
    Hook(String),
}

impl AdrError {
    pub fn io_with_path(path: PathBuf, err: std::io::Error) -> AdrError {
        AdrError::Io {
            path: Some(path),
            message: err.to_string(),
        }
    }
}

impl fmt::Display for AdrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AdrError::Io {
                path: Some(path),
                message,
            } => write!(f, "I/O error at '{}': {}", path.display(), message),
            AdrError::Io {
                path: None,
                message,
            } => write!(f, "I/O error: {}", message),
            AdrError::Config(msg) => write!(f, "configuration error: {}", msg),
            AdrError::Parse { path, message } => {
                write!(f, "parse error in '{}': {}", path.display(), message)
            }
            AdrError::Validation(msg) => write!(f, "validation error: {}", msg),
            AdrError::NotFound(msg) => write!(f, "not found: {}", msg),
            AdrError::ProjectNotFound(msg) => write!(f, "project not found: {}", msg),
            AdrError::Store(msg) => write!(f, "SQLite store error: {}", msg),
            AdrError::Embedding(msg) => write!(f, "embedding error: {}", msg),
            AdrError::Author(msg) => write!(f, "authoring error: {}", msg),
            AdrError::Hook(msg) => write!(f, "hook error: {}", msg),
        }
    }
}

impl std::error::Error for AdrError {}

impl From<std::io::Error> for AdrError {
    fn from(err: std::io::Error) -> AdrError {
        AdrError::Io {
            path: None,
            message: err.to_string(),
        }
    }
}

impl From<rusqlite::Error> for AdrError {
    fn from(err: rusqlite::Error) -> AdrError {
        AdrError::Store(err.to_string())
    }
}

impl From<toml::de::Error> for AdrError {
    fn from(err: toml::de::Error) -> AdrError {
        AdrError::Config(err.to_string())
    }
}

impl From<serde_json::Error> for AdrError {
    fn from(err: serde_json::Error) -> AdrError {
        AdrError::Validation(err.to_string())
    }
}
