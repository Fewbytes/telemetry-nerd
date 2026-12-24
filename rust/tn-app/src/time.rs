//! Time primitives (moved to tn-model `time`; re-exported here). Their `ValueError` converts
//! into `AppError::Invalid` with `?`.

pub use tn_model::time::*;
