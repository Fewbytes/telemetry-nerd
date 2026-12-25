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
    /// `ComputeUnavailable` (spec 5.1): `message` is `str(e)`; tools answer `payload()` (no
    /// "Error executing tool" prefix), HTTP 409 (panel data) or 400. `reason`: disabled
    /// (TN_COMPUTE=off), not_installed, version_mismatch, crashed, crash_loop, timeout.
    ComputeUnavailable {
        features: Vec<String>,
        message: String,
        reason: String,
        detail: Option<String>,
        log: Option<String>,
    },
}

/// What works with no compute at all (`panel_compute.WITHOUT_COMPUTE`).
pub const WITHOUT_COMPUTE: &str = "query, show (plain marks), plot_data, plot_csv, query_distribution, fraction_over, the \
catalog, workspace and evidence tools all work now.";

/// Where the compute install is described (`panel_compute.INSTALL_DOC`).
pub const INSTALL_DOC: &str = "https://github.com/Fewbytes/telemetry-nerd/blob/master/docs/install.md#compute";

/// Why compute could not answer, as the message says it (`panel_compute.REASONS`).
pub fn reason_text(reason: &str) -> &str {
    match reason {
        "disabled" => "compute is turned off for this daemon (TN_COMPUTE=off: agent-only mode)",
        "not_installed" => "the Telemetry Nerd compute package (Python) is not installed on this machine",
        "version_mismatch" => "the installed compute package is not the version this daemon needs",
        "crashed" => "the compute process crashed",
        "crash_loop" => "the compute process keeps crashing, so compute is paused for a minute",
        "timeout" => "the computation ran past its deadline and was stopped",
        other => other,
    }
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

    /// `ComputeUnavailable(features, plain)` with reason "disabled" (TN_COMPUTE=off).
    pub fn compute_unavailable(features: &[&str], plain: &str) -> Self {
        Self::compute_unavailable_because(features, plain, "disabled", None, None)
    }

    /// `ComputeUnavailable(features, plain, reason=..., detail=..., log=...)`.
    pub fn compute_unavailable_because(
        features: &[&str],
        plain: &str,
        reason: &str,
        detail: Option<String>,
        log: Option<String>,
    ) -> Self {
        let mut features: Vec<String> = features.iter().map(|f| f.to_string()).collect();
        features.sort();
        let message = unavailable_text(&features, plain, reason, detail.as_deref());
        AppError::ComputeUnavailable {
            message,
            features,
            reason: reason.to_string(),
            detail,
            log: log.filter(|l| !l.is_empty()),
        }
    }

    /// `ComputeUnavailable.retarget(features)` with a new `plain`: the caller's feature named.
    pub fn retarget(self, features: &[&str], plain: &str) -> Self {
        match self {
            AppError::ComputeUnavailable {
                reason, detail, log, ..
            } => Self::compute_unavailable_because(features, plain, &reason, detail, log),
            other => other,
        }
    }

    /// `ComputeUnavailable.ask_user()`.
    fn ask_user(reason: &str) -> Option<String> {
        Some(match reason {
            "not_installed" => format!(
                "Ask the user whether to install it. It needs Python >= 3.12 and uv; see {INSTALL_DOC}. Do not \
                 install anything without the user's permission. Nothing needs restarting: the next call finds it."
            ),
            "version_mismatch" => format!(
                "Ask the user whether to reinstall the compute package at this daemon's version (uv tool install \
                 --reinstall, see {INSTALL_DOC}). Do not install anything without the user's permission."
            ),
            "crashed" | "crash_loop" => "Retry once; if it fails again, tell the user and report the issue.".into(),
            "timeout" => "Narrow the time range (or a coarser step) and retry.".into(),
            _ => return None,
        })
    }

    /// `ComputeUnavailable.payload()`, for a compute refusal (else None).
    pub fn compute_payload(&self) -> Option<serde_json::Value> {
        match self {
            AppError::ComputeUnavailable {
                features,
                message,
                reason,
                log,
                ..
            } => {
                let mut out = serde_json::json!({
                    "error": "compute_unavailable",
                    "reason": reason,
                    "feature": features.join(", "),
                    "features": features,
                    "message": message,
                    "without_compute": WITHOUT_COMPUTE,
                });
                if let Some(ask) = Self::ask_user(reason) {
                    out["ask_user"] = serde_json::json!(ask);
                }
                if reason == "not_installed" || reason == "version_mismatch" {
                    out["install_doc"] = serde_json::json!(INSTALL_DOC);
                }
                if let Some(l) = log {
                    out["log"] = serde_json::json!(l);
                }
                Some(out)
            }
            _ => None,
        }
    }

    /// The HTTP 409 body's extra keys (`_compute_unavailable`): code, features, reason, and
    /// ask_user / without_compute / install_doc when the payload has them.
    pub fn compute_http_extra(&self) -> Option<serde_json::Value> {
        let p = self.compute_payload()?;
        let mut out =
            serde_json::json!({"code": "compute_unavailable", "features": p["features"], "reason": p["reason"]});
        for k in ["ask_user", "without_compute", "install_doc"] {
            if let Some(v) = p.get(k) {
                out[k] = v.clone();
            }
        }
        Some(out)
    }

    /// The text of the error as `_fail` words it for a tool result.
    pub fn tool_text(&self) -> String {
        match self {
            AppError::NotFound(m) => format!("{m} (hint: check the id against workspace_get)"),
            AppError::Invalid(m) => format!("{m} (hint: check the arguments)"),
            AppError::WrongWorkspace { message, .. } => format!("{message} (hint: check the arguments)"),
            AppError::Tool(m) | AppError::NotPorted(m) => m.clone(),
            AppError::Internal(m) => m.clone(),
            AppError::ComputeUnavailable { message, .. } => message.clone(),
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
            AppError::WrongWorkspace { message, .. } | AppError::ComputeUnavailable { message, .. } => message,
            AppError::Source(e) => &e.message,
        }
    }
}

/// `ComputeUnavailable._text()`.
fn unavailable_text(features: &[String], plain: &str, reason: &str, detail: Option<&str>) -> String {
    let names = features.join(", ");
    let needs = if features.len() == 1 { "needs" } else { "need" };
    if reason == "disabled" {
        return format!(
            "compute_unavailable: {names} {needs} a compute server and none is attached; {plain} to draw the plain chart"
        );
    }
    let why = reason_text(reason);
    let detail = detail.map(|d| format!(" ({d})")).unwrap_or_default();
    format!(
        "compute_unavailable: {names} {needs} the compute process and {why}{detail}; {plain} to draw the plain chart"
    )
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
