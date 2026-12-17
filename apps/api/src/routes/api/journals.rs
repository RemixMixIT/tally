//! Journal routes. Propose, withdraw, reject, approve, and reverse.
//! The read-only gate already lets `preparer` through on `/api/journals`.
//! Approve stays approver-only, and still asks for the one-time code.

use crate::access::{self, Caller};
use crate::journals::{self, ApproveInput, JournalError, ProposeInput, RejectInput};
use crate::AppState;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/step-up", axum::routing::post(super::step_up::post))
        .route("/categories", get(categories))
        .route("/reports", get(reports))
        .route("/director-loan", get(director_loan))
        .route("/", get(list).post(propose))
        .route("/{id}/withdraw", axum::routing::post(withdraw))
        .route("/{id}/reject", axum::routing::post(reject))
        .route("/{id}/approve", axum::routing::post(approve))
        .route("/{id}/reverse", axum::routing::post(reverse))
        .route("/{id}", get(detail).delete(no_delete))
        .fallback(not_built)
        .route_layer(axum::middleware::from_fn_with_state(
            state,
            access::require_named_tally_user,
        ))
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
}

#[derive(Deserialize)]
struct FormatQuery {
    format: Option<String>,
}

async fn categories(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let categories = journals::list_categories(&state.db, &caller)
        .await
        .map_err(fail)?;
    Ok(Json(json!({ "categories": categories })))
}

async fn list(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let journals = journals::list_journals(&state.db, &caller, query.status.as_deref())
        .await
        .map_err(fail)?;
    Ok(Json(json!({ "journals": journals })))
}

async fn detail(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<journals::JournalDetail>, (StatusCode, String)> {
    journals::get_journal(&state.db, &caller, id)
        .await
        .map(Json)
        .map_err(fail)
}

async fn propose(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(body): Json<ProposeInput>,
) -> Result<Json<journals::JournalDetail>, (StatusCode, String)> {
    journals::propose(&state.db, &caller, body)
        .await
        .map(Json)
        .map_err(fail)
}

async fn withdraw(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<journals::JournalDetail>, (StatusCode, String)> {
    journals::withdraw(&state.db, &caller, id)
        .await
        .map(Json)
        .map_err(fail)
}

async fn reject(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(body): Json<RejectInput>,
) -> Result<Json<journals::JournalDetail>, (StatusCode, String)> {
    journals::reject(&state.db, &caller, id, body)
        .await
        .map(Json)
        .map_err(fail)
}

async fn approve(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(body): Json<ApproveInput>,
) -> Result<Json<journals::JournalDetail>, (StatusCode, String)> {
    if access::preparer_refused_on_approve(caller.user.role, "/api/journals/approve")
        || caller.user.role != Some(crate::auth::Role::Approver)
    {
        return Err((StatusCode::FORBIDDEN, "forbidden".into()));
    }
    journals::approve(&state.db, &caller, id, body)
        .await
        .map(Json)
        .map_err(fail)
}

async fn reverse(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<journals::JournalDetail>, (StatusCode, String)> {
    journals::reverse(&state.db, &caller, id)
        .await
        .map(Json)
        .map_err(fail)
}

async fn reports(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<journals::CategoryReport>, (StatusCode, String)> {
    journals::category_report(&state.db, &caller)
        .await
        .map(Json)
        .map_err(fail)
}

async fn director_loan(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<FormatQuery>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let statement = journals::director_loan(&state.db, &caller)
        .await
        .map_err(fail)?;
    match query.format.as_deref() {
        Some("csv") => Ok((
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"director-loan.csv\"".to_string(),
                ),
                (header::CACHE_CONTROL, "private, no-store".to_string()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            ],
            statement.to_csv(),
        )
            .into_response()),
        Some(_) => Err((StatusCode::BAD_REQUEST, "unknown format".into())),
        None => Ok(Json(statement).into_response()),
    }
}

async fn no_delete(Extension(_caller): Extension<Caller>) -> (StatusCode, &'static str) {
    (StatusCode::FORBIDDEN, "forbidden")
}

async fn not_built(
    Extension(caller): Extension<Caller>,
    req: axum::extract::Request,
) -> (StatusCode, &'static str) {
    if req.method() == axum::http::Method::DELETE {
        return (StatusCode::FORBIDDEN, "forbidden");
    }
    if access::require_document_role(&caller).is_err()
        || access::preparer_refused_on_approve(caller.user.role, req.uri().path())
    {
        return (StatusCode::FORBIDDEN, "forbidden");
    }
    (StatusCode::NOT_FOUND, "not found")
}

fn fail(err: JournalError) -> (StatusCode, String) {
    (err.status, err.message.to_string())
}
