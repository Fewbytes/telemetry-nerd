//! Which workspace a call acts in (design section 5, rules R1-R4).
//!
//! - R1: a call's [`Scope`] is resolved once, when it arrives (its explicit `workspace`, else the
//!   session's binding), and passed down; nothing reads a binding later.
//! - R2: creating something writes into the scope.
//! - R3: acting on an existing object by id acts in the object's own workspace ([`home`]); an
//!   explicit `workspace` that names another is refused.
//! - R4: a reference (anchor, evidence, graph link, ...) must be in the same workspace as the
//!   object made or changed ([`require_local`]).

use rusqlite::Connection;

use crate::app::App;
use crate::error::{AppError, Result};

/// The workspace a call acts in, and whether the caller named it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub wid: String,
    /// the call passed `workspace` (else: the session's binding)
    pub explicit: bool,
}

impl Scope {
    pub fn bound(wid: impl Into<String>) -> Scope {
        Scope {
            wid: wid.into(),
            explicit: false,
        }
    }

    pub fn explicit(wid: impl Into<String>) -> Scope {
        Scope {
            wid: wid.into(),
            explicit: true,
        }
    }
}

/// Whether `id` is a panel, object or graph node of the workspace `con` is on.
pub fn holds(con: &Connection, id: &str) -> Result<bool> {
    Ok(con.query_row(
        "SELECT EXISTS (SELECT 1 FROM panels WHERE id = ?1) OR EXISTS (SELECT 1 FROM objects WHERE id = ?1) \
         OR EXISTS (SELECT 1 FROM node WHERE id = ?1)",
        [id],
        |r| r.get(0),
    )?)
}

/// The workspace holding `id`, looking in `first` before the others (open and closed).
pub fn locate(app: &App, id: &str, first: Option<&str>) -> Result<Option<String>> {
    if let Some(w) = first
        && app.ws(w, |con| holds(con, id))?
    {
        return Ok(Some(w.to_string()));
    }
    for r in app.global(crate::workspaces::all)? {
        if Some(r.id.as_str()) == first {
            continue;
        }
        if app.ws(&r.id, |con| holds(con, id))? {
            return Ok(Some(r.id.into_string()));
        }
    }
    Ok(None)
}

/// `wid` with its title, for messages.
pub fn named(app: &App, wid: &str) -> String {
    match app.global(|con| crate::workspaces::row(con, wid)) {
        Ok(r) if !r.title.is_empty() => format!("{wid} '{}'", r.title),
        _ => wid.to_string(),
    }
}

/// R3: the workspace to act on `id` in (its own). An explicit scope naming another is refused.
pub fn home(app: &App, scope: &Scope, id: &str, what: &str) -> Result<String> {
    match locate(app, id, Some(&scope.wid))? {
        None => Err(AppError::not_found(format!("{} {id} not found", noun(what, id)))),
        Some(w) if scope.explicit && w != scope.wid => Err(AppError::WrongWorkspace {
            message: format!(
                "{id} belongs to workspace {}, not {} (the `workspace` passed): omit `workspace` to act on it \
                 where it is",
                named(app, &w),
                named(app, &scope.wid)
            ),
            workspace: w,
        }),
        Some(w) => Ok(w),
    }
}

/// R4: `id`, referenced from workspace `wid` (whose file `con` is on), must be there:
/// NotFound when it is nowhere, WrongWorkspace (naming both) when it is in another workspace.
pub fn require_local(app: &App, con: &Connection, wid: &str, id: &str, what: &str) -> Result<()> {
    if holds(con, id)? {
        return Ok(());
    }
    Err(reference_error(app, wid, id, what))
}

/// The error for a reference from `wid` to `id`, which is not in `wid`.
pub fn reference_error(app: &App, wid: &str, id: &str, what: &str) -> AppError {
    match locate(app, id, None) {
        Ok(Some(other)) if other != wid => wrong_workspace(app, id, &other, wid),
        _ => AppError::not_found(format!("{} {id} not found", noun(what, id))),
    }
}

/// `WrongWorkspace`: `id` is in `owner`, referenced from `wid`.
pub fn wrong_workspace(app: &App, id: &str, owner: &str, wid: &str) -> AppError {
    AppError::WrongWorkspace {
        message: format!(
            "{id} belongs to workspace {}, not {}: references stay inside one workspace",
            named(app, owner),
            named(app, wid)
        ),
        workspace: owner.to_string(),
    }
}

/// What a not-found message calls `id`: `what`, or for a generic "object" its kind's name.
fn noun<'a>(what: &'a str, id: &str) -> &'a str {
    use tn_model::ids::Kind;
    if what != "object" {
        return what;
    }
    match tn_model::ids::kind_of(id) {
        Some(Kind::Panel) => "panel",
        Some(Kind::Annotation) => "annotation",
        Some(Kind::Hypothesis) => "hypothesis",
        Some(Kind::Finding) => "finding",
        Some(Kind::Gap) => "gap",
        Some(Kind::Code) => "code",
        Some(Kind::Thread) => "thread",
        Some(Kind::Message) => "message",
        Some(Kind::Group) => "panel group",
        Some(Kind::Dataset) => "dataset",
        _ => what,
    }
}
