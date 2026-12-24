//! Telemetry Nerd chart logic (port of `src/telemetry_nerd/charts/`): the chart spec and its
//! validator, y-axis units and views, natural and derived bounds, context lines, the series
//! cut over the line budget and the indexed view. Pure: no I/O, no database. Catalog facts come
//! in through callbacks (`units::Lookup`), as Python's `lookup` callables.
//!
//! The pydantic models of `spec`, `yview` and `dataview` validate like pydantic (`pyd`) and dump
//! in pydantic's field order; `tn_model::pyjson::dumps` of a `model_dump()` is Python's
//! `json.dumps(model.model_dump())` text.

pub mod pyd;
pub mod pyre;

pub mod cautious;
pub mod context_lines;
pub mod dataview;
pub mod derived_bounds;
pub mod indexed;
pub mod mergeability;
pub mod name_facts;
pub mod series_cut;
pub mod spec;
pub mod unit_check;
pub mod units;
pub mod ycontext;
pub mod yview;

pub use name_facts::{Facts, facts_from_name};
pub use pyd::ValidationError;
pub use spec::{ChartSpec, Layer, ValidationIssue, auto_spec, validate};
