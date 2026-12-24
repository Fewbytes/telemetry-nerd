//! The one error the pure model raises: Python's `ValueError`, whose text is the contract.

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct ValueError(pub String);

impl ValueError {
    pub fn new(m: impl Into<String>) -> Self {
        ValueError(m.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ValueError {}

pub type Result<T> = std::result::Result<T, ValueError>;
