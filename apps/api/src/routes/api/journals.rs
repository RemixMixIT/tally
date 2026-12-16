//! Journal routes. C1 decides who may call them. The journal form is a later job.

use crate::access::{self, Caller};
use crate::AppState;
use axum::extract::Extension;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/step-up", axum::routing::post(super::step_up::post))
        .route("/", get(collection))
        .fallback(not_built)
        .route_layer(axum::middleware::from_fn_with_state(
            state,
            access::require_named_tally_user,
        ))
}

async fn collection(
    Extension(caller): Extension<Caller>,
) -> Result<Json<Value>, (StatusCode, &'static str)> {
    access::require_document_role(&caller)?;
    Ok(Json(json!({ "journals": [] })))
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
