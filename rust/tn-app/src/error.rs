//! Errors as the Python daemon raises them: `NotFound`, `WrongWorkspace`, `ValueError` (a refusal
//! whose text is the contract), a bare tool error (no hint), and `not yet ported` (a tool or
//! route the Rust daemon does not have yet: it fails loudly, never answers differently).

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum AppError {
    /// `NotFound`: tools add "(hint: check the id against workspace_get)", HTTP answers 404.
    NotFound(String),
    /// `ValueError`: tools add "(hint: check the arguments)", HTTP answers 400.
    Invalid(String),
    /// A `ToolError` raised as is: the text is the whole message.
    Tool(String),
    /// `WrongWorkspace`: an update to an object of another workspace (HTTP 409).
    WrongWorkspace { message: String, workspace: String },
    /// Not ported to the Rust daemon yet.
    NotPorted(String),
    /// A bug (an exception no tool anticipated).
    Internal(String),
    /// A source's `SourceError` (`LimitExceeded`, `SourceUnavailable`, ...): tools answer
    /// "msg (hint: ...)", HTTP 400 with `error` and `hint`.
    Source(tn_sources::SourceError),
}

pub type Result<T> = std::result::Result<T, AppError>;

impl AppError {
    pub fn invalid(m: impl Into<String>) -> Self {
        AppError::Invalid(m.into())
    }
    pub fn not_found(m: impl Into<String>) -> Self {
        AppError::NotFound(m.into())
    }
    pub fn tool(m: impl Into<String>) -> Self {
        AppError::Tool(m.into())
    }

    /// The text of the error as `_fail` words it for a tool result.
    pub fn tool_text(&self) -> String {
        match self {
            AppError::NotFound(m) => format!("{m} (hint: check the id against workspace_get)"),
            AppError::Invalid(m) => format!("{m} (hint: check the arguments)"),
            AppError::WrongWorkspace { message, .. } => format!("{message} (hint: check the arguments)"),
            AppError::Tool(m) | AppError::NotPorted(m) => m.clone(),
            AppError::Internal(m) => m.clone(),
            AppError::Source(e) => match &e.hint {
                Some(h) => format!("{} (hint: {h})", e.message),
                None => e.message.clone(),
            },
        }
    }

    /// The bare message (HTTP `error`).
    pub fn message(&self) -> &str {
        match self {
            AppError::NotFound(m)
            | AppError::Invalid(m)
            | AppError::Tool(m)
            | AppError::NotPorted(m)
            | AppError::Internal(m) => m,
            AppError::WrongWorkspace { message, .. } => message,
            AppError::Source(e) => &e.message,
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for AppError {}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        AppError::Internal(format!("{e:#}"))
    }
}

impl From<rusqlite::Error> for AppError {
    fn from(e: rusqlite::Error) -> Self {
        AppError::Internal(e.to_string())
    }
}

impl From<duckdb::Error> for AppError {
    fn from(e: duckdb::Error) -> Self {
        AppError::Internal(e.to_string())
    }
}

impl From<tn_model::ValueError> for AppError {
    fn from(e: tn_model::ValueError) -> Self {
        AppError::Invalid(e.0)
    }
}

impl From<serde_json::Error> for AppError {
    fn from(e: serde_json::Error) -> Self {
        AppError::Internal(e.to_string())
    }
}

impl From<tn_sources::SourceError> for AppError {
    fn from(e: tn_sources::SourceError) -> Self {
        AppError::Source(e)
    }
}
