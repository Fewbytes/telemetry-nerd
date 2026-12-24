//! `GET /api/panels/{id}/data`: not yet ported (the render core lands with plot_data).

use axum::Router;

use crate::Api;

pub fn routes() -> Router<Api> {
    Router::new()
}
