//! Stand-ins for the query pipeline's `companions` and `summary` modules (69ix.24, ported on
//! another branch). They fail loudly ("not yet ported") until that branch is merged, when this
//! file is deleted and the real modules take their paths.

use crate::error::AppError;

fn pending(what: &str) -> AppError {
    AppError::NotPorted(format!(
        "{what} is not yet ported to the Rust daemon (TN_DAEMON=rust): it would not answer as the Python daemon does, \
         so it refuses (hint: unset TN_DAEMON to use the Python daemon for it)"
    ))
}

pub mod companions {
    use tn_model::bucket_state::StateRow;
    use tn_model::caveats::Caveat;
    use tn_model::dataset::DatasetMeta;
    use tn_model::series::FetchResult;

    use crate::app::App;
    use crate::error::Result;

    /// `DatasetBundle`: a dataset's companion frames and located caveats.
    #[derive(Clone, Debug, Default)]
    pub struct Bundle {
        pub bucket_state: Option<Vec<StateRow>>,
        pub caveats: Vec<Caveat>,
    }

    pub fn dataset_bundle(_app: &App, _meta: &DatasetMeta, _result: &FetchResult) -> Result<Bundle> {
        Err(super::pending("the bucket_state of a queried dataset"))
    }
}

pub mod summary {
    use serde_json::{Map, Value};
    use tn_model::dataset::DatasetMeta;
    use tn_model::distribution::DistResult;
    use tn_model::series::FetchResult;

    use super::companions::Bundle;
    use crate::app::App;
    use crate::error::Result;

    pub fn time_summary(
        _app: &App,
        _meta: &DatasetMeta,
        _result: &FetchResult,
        _now_ms: i64,
        _bundle: Option<&Bundle>,
    ) -> Result<Map<String, Value>> {
        Err(super::pending("the summary of a queried dataset"))
    }

    pub fn summarize_distribution(
        _app: &App,
        _meta: &DatasetMeta,
        _dist: &DistResult,
        _now_ms: i64,
    ) -> Result<Map<String, Value>> {
        Err(super::pending("the summary of a distribution dataset"))
    }
}
