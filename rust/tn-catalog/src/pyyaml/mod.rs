//! `yaml.safe_load` (PyYAML 6.0, the pure-Python `SafeLoader`), ported so the YAML context
//! extractor reads every file as the Python daemon does: YAML 1.1 implicit types (yes/no/on/off
//! booleans, `0`-octal, `0b`/`0x`, sexagesimal ints and floats, `~`, timestamps), merge keys,
//! anchors and aliases (shared, possibly recursive), the explicit `!!` tags SafeConstructor
//! knows, duplicate keys (the last value wins, at the first key's place), its deferred
//! construction order, and its errors.
//!
//! An error is what `catalog_context` reports of it: a YAMLError as the first line of its
//! `str()`, a ValueError (an invalid date, `!!int x`) as its text, any other exception
//! (`!!bool x` raises KeyError) as "Type: message". What this port does not reproduce is
//! [`LoadError::NotPorted`]: strings with lone surrogates (`"\ud800"`), and nesting deeper than
//! 200 levels (where Python's recursion limit, not the document, decides).

mod construct;
mod parse;
mod scan;

use crate::pyval::{Doc, PyErr, V};

#[derive(Clone, Debug, PartialEq)]
pub enum LoadError {
    /// a `yaml.YAMLError`: the first line of `str(e)`
    Yaml(String),
    /// a ValueError: `str(e)`
    Value(String),
    /// another exception: "Type: message"
    Crash(String),
    /// what this port does not reproduce (the why)
    NotPorted(String),
}

impl From<PyErr> for LoadError {
    fn from(e: PyErr) -> Self {
        match e {
            PyErr::Crash(m) => LoadError::Crash(m),
            PyErr::Value(m) => LoadError::Value(m),
            PyErr::NotPorted(m) => LoadError::NotPorted(m),
        }
    }
}

/// `yaml.safe_load(text)`: the document (None for an empty stream) and the arena its
/// containers live in.
pub fn safe_load(text: &str) -> Result<(Doc, V), LoadError> {
    let scanner = scan::Scanner::new(text)?;
    let parser = parse::Parser::new(scanner);
    construct::load(parser)
}

#[cfg(test)]
mod tests;
