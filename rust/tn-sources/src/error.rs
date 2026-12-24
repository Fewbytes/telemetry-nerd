//! Typed source failures (port of `sources/base.py`): `hint` tells Claude how to recover.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// `SourceError`
    Error,
    /// `LimitExceeded`: the data exists but the source (or a limit here) refused to serve it
    Limit,
    /// `SourceUnavailable`: unreachable, timed out, overloaded
    Unavailable,
    /// `MissingSecret`: the auth reference resolves to nothing
    MissingSecret,
    /// OAuth login failed (`OAuthLoginFailed`)
    OAuth,
    /// OAuth login timed out (`OAuthLoginTimeout`)
    OAuthTimeout,
    /// HTTP 403 from Elasticsearch (`_Forbidden`; probe() tolerates it on `/`)
    Forbidden,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourceError {
    pub kind: ErrorKind,
    pub message: String,
    pub hint: Option<String>,
}

impl SourceError {
    pub fn new(message: impl Into<String>, hint: Option<&str>) -> SourceError {
        SourceError {
            kind: ErrorKind::Error,
            message: message.into(),
            hint: hint.map(String::from),
        }
    }

    pub fn hinted(message: impl Into<String>, hint: impl Into<String>) -> SourceError {
        SourceError {
            kind: ErrorKind::Error,
            message: message.into(),
            hint: Some(hint.into()),
        }
    }

    pub fn limit(message: impl Into<String>, hint: impl Into<String>) -> SourceError {
        SourceError {
            kind: ErrorKind::Limit,
            message: message.into(),
            hint: Some(hint.into()),
        }
    }

    pub fn unavailable(message: impl Into<String>, hint: impl Into<String>) -> SourceError {
        SourceError {
            kind: ErrorKind::Unavailable,
            message: message.into(),
            hint: Some(hint.into()),
        }
    }

    pub fn with_kind(mut self, kind: ErrorKind) -> SourceError {
        self.kind = kind;
        self
    }

    pub fn is_limit(&self) -> bool {
        self.kind == ErrorKind::Limit
    }

    /// The Python class name (`LimitExceeded`, ...), as `type(e).__name__` prints it.
    pub fn class_name(&self) -> &'static str {
        match self.kind {
            ErrorKind::Error => "SourceError",
            ErrorKind::Limit => "LimitExceeded",
            ErrorKind::Unavailable => "SourceUnavailable",
            ErrorKind::MissingSecret => "MissingSecret",
            ErrorKind::OAuth => "OAuthLoginFailed",
            ErrorKind::OAuthTimeout => "OAuthLoginTimeout",
            ErrorKind::Forbidden => "_Forbidden",
        }
    }
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SourceError {}

pub type Result<T> = std::result::Result<T, SourceError>;
