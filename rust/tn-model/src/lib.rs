//! Telemetry Nerd model (spec section 4.1, `tn-model`): pure data and algorithms the daemon
//! needs without Python, ported from `model/` and the Both part of `analysis/`. No I/O, no
//! database: callers pass rows in and get rows out.
//!
//! Module owners during the P4 port (69ix.24): `error`, `pyjson`, `time`, `series`,
//! `distribution`, `discovery` (shared types); `bucket_state`, `caveats`, `calendar` (the
//! bucket_state slice); `exprkind`, `mergekind`, `observed`, `histogram`, `quantiles`,
//! `distlod`, `resample`, `fraction`, `outcome`, `family_query`, `member_gaps`, `claim_scope`
//! (the expression slice); `companions` after both.

pub mod bucket_state;
pub mod calendar;
pub mod caveats;
pub mod claim_scope;
pub mod companions;
pub mod coverage_check;
pub mod dataset;
pub mod discovery;
pub mod distlod;
pub mod distribution;
pub mod error;
pub mod evidence_discipline;
pub mod exprkind;
pub mod family_query;
pub mod fraction;
pub mod histogram;
pub mod ids;
pub mod member_gaps;
pub mod mergekind;
pub mod observed;
pub mod outcome;
pub mod pyjson;
pub mod pytext;
pub mod quantiles;
pub mod resample;
pub mod samples;
pub mod series;
pub mod series_interval;
pub mod summary;
pub mod time;

pub use error::{Result, ValueError};
