//! Document routes. C1 decides who may call them. Lists, upload, and approval
//! records are later jobs. The waiting count is live: pending documents and
//! proposed journals, or zero when those tables are not there yet.

use crate::access::{self, Caller};
use crate::AppState;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/waiting-count", get(waiting_count))
        .route("/step-up", axum::routing::post(super::step_up::post))
        .route("/", get(collection))
        .fallback(not_built)
        .route_layer(axum::middleware::from_fn_with_state(
            state,
            access::require_named_tally_user,
        ))
}

async fn waiting_count(
    State(state): State<Arc<AppState>>,
    Extension(_caller): Extension<Caller>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (documents, journals) = access::waiting_counts(&state.db).await.map_err(internal)?;
    Ok(Json(json!({
        "documents_waiting": documents,
        "journals_waiting": journals,
    })))
}

async fn collection(
    Extension(caller): Extension<Caller>,
) -> Result<Json<Value>, (StatusCode, &'static str)> {
    access::require_document_role(&caller)?;
    Ok(Json(json!({ "documents": [] })))
}

async fn not_built(
    Extension(caller): Extension<Caller>,
    req: axum::extract::Request,
) -> (StatusCode, &'static str) {
    if access::require_document_role(&caller).is_err()
        || access::preparer_refused_on_approve(caller.user.role, req.uri().path())
    {
        return (StatusCode::FORBIDDEN, "forbidden");
    }
    (StatusCode::NOT_FOUND, "not found")
}

fn internal(err: impl std::fmt::Display) -> (StatusCode, String) {
    let _ = err;
    tracing::error!("documents route failed");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
}
