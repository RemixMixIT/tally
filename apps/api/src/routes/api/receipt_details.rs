//! Hand-entered receipt details.
//!
//! PUT  /api/pending-receipts/{id}/details
//! POST /api/pending-receipts/{id}/unlink
//! GET  /api/pending-receipts/{id}/image
//! GET  /api/pending-receipts/{id}/full

use super::claims::receipt_json;
use crate::receipt::{self, ManualDetails};
use crate::AppState;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub struct SaveBody {
    pub amount: String,
    pub date: String,
    pub supplier: String,
    pub payment_kind: String,
    pub account_scope: String,
}

pub async fn save(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(body): Json<SaveBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let amount = receipt::parse_manual_amount(&body.amount).map_err(bad)?;
    let date = receipt::parse_manual_date(&body.date).map_err(bad)?;
    let payment = receipt::parse_payment_kind(&body.payment_kind).map_err(bad)?;
    let scope = receipt::parse_account_scope(&body.account_scope).map_err(bad)?;
    let supplier = {
        let trimmed = body.supplier.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    };
    let saved = state
        .db
        .apply_manual_details(
            id,
            ManualDetails {
                amount_cents: amount,
                date_utc: date,
                supplier,
                payment,
                scope,
            },
        )
        .await
        .map_err(internal)?;
    let Some(row) = saved else {
        return Err((StatusCode::NOT_FOUND, "pending receipt not found".into()));
    };
    let linked = crate::claims::linked_business_map(&state.db)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "pending_receipt": receipt_json(&row, linked.get(&row.id).copied()) })))
}

pub async fn unlink(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let saved = state.db.unlink_receipt(id).await.map_err(internal)?;
    let Some(row) = saved else {
        return Err((StatusCode::NOT_FOUND, "pending receipt not found".into()));
    };
    let linked = crate::claims::linked_business_map(&state.db)
        .await
        .map_err(internal)?;
    Ok(Json(json!({ "pending_receipt": receipt_json(&row, linked.get(&row.id).copied()) })))
}

pub async fn image(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let row = state
        .db
        .get_pending_receipt(id)
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "pending receipt not found".into()))?;
    let Some(photo_id) = row.photo_id.as_deref().filter(|s| !s.is_empty()) else {
        return Err((StatusCode::NOT_FOUND, "thumbnail unavailable".into()));
    };
    match receipt::receipt_thumbnail(photo_id).await {
        Ok((bytes, content_type)) => Ok(image_response(content_type, bytes)),
        Err(e) => {
            tracing::warn!(receipt_id = id, "receipt thumbnail unavailable: {e:#}");
            Err((StatusCode::NOT_FOUND, "thumbnail unavailable".into()))
        }
    }
}

/// Full-resolution receipt. Same session gate as the thumbnail. The body is image bytes
/// from the server-side Immich proxy or the local copy. No Immich address or key is added.
pub async fn full(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let row = state
        .db
        .get_pending_receipt(id)
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "pending receipt not found".into()))?;
    let Some(photo_id) = row.photo_id.as_deref().filter(|s| !s.is_empty()) else {
        return file_inline(&state, id, row.primary_file_id).await;
    };
    match receipt::receipt_full_image(photo_id).await {
        Ok((bytes, content_type)) => Ok(image_response(content_type, bytes)),
        Err(e) => {
            tracing::warn!(receipt_id = id, "receipt full image unavailable: {e:#}");
            Err((StatusCode::NOT_FOUND, "full image unavailable".into()))
        }
    }
}

fn image_response(content_type: String, bytes: Vec<u8>) -> axum::response::Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, "inline".into()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
        ],
        bytes,
    )
        .into_response()
}

pub async fn file(
    State(state): State<Arc<AppState>>,
    Path((id, file_id)): Path<(i64, i64)>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    match crate::intake_consumer::read_receipt_file(&state.db, id, file_id).await {
        Ok((bytes, content_type)) => Ok(document_response(content_type, bytes)),
        Err(_) => Err((StatusCode::NOT_FOUND, "file unavailable".into())),
    }
}

pub async fn not_a_receipt(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let intake = crate::intake_consumer::mark_not_a_receipt(&state.db, id)
        .await
        .map_err(internal)?;
    let Some(intake_ref) = intake else {
        return Err((StatusCode::NOT_FOUND, "pending receipt not found".into()));
    };
    Ok(Json(json!({
        "voided": true,
        "intake_ref": intake_ref,
        "reason": crate::intake_consumer::NOT_A_RECEIPT,
    })))
}

pub async fn email_health(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(crate::intake_consumer::health_view(&state.db).await)
}

pub async fn email_poll(State(state): State<Arc<AppState>>) -> Json<Value> {
    let adapter = crate::outlook_adapter::poll_once().await;
    crate::intake_consumer::record_adapter_status(&state.db, &adapter).await;
    if adapter.failed {
        tracing::warn!(
            skipped = adapter.skipped,
            failed = adapter.failed,
            reason = %adapter.reason,
            submitted = adapter.submitted,
            "outlook adapter poll failed"
        );
    }
    let consumer = crate::intake_consumer::poll_once(&state.db).await;
    crate::intake_consumer::record_consumer_status(&state.db, &consumer).await;
    let mut health = crate::intake_consumer::health_view(&state.db).await;
    health["polled"] = json!(!adapter.skipped || !consumer.skipped);
    health["adapter_failed"] = json!(adapter.failed);
    health["consumer_failed"] = json!(consumer.failed);
    health["result"] = json!(if adapter.failed {
        adapter.reason.clone()
    } else if consumer.failed {
        consumer.reason.clone()
    } else if adapter.skipped && consumer.skipped {
        "shipped off".to_string()
    } else {
        consumer.reason.clone()
    });
    Json(health)
}

async fn file_inline(
    state: &AppState,
    receipt_id: i64,
    file_id: Option<i64>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let Some(file_id) = file_id else {
        return Err((StatusCode::NOT_FOUND, "full image unavailable".into()));
    };
    match crate::intake_consumer::read_receipt_file(&state.db, receipt_id, file_id).await {
        Ok((bytes, content_type)) => Ok(document_response(content_type, bytes)),
        Err(_) => Err((StatusCode::NOT_FOUND, "full image unavailable".into())),
    }
}

fn document_response(content_type: String, bytes: Vec<u8>) -> axum::response::Response {
    let csp = if content_type.starts_with("text/html") {
        "default-src 'none'; style-src 'unsafe-inline'; img-src 'none'; frame-ancestors 'self'"
    } else {
        "default-src 'none'; frame-ancestors 'self'"
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::CONTENT_DISPOSITION, "inline".into()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
            (header::CONTENT_SECURITY_POLICY, csp.into()),
        ],
        bytes,
    )
        .into_response()
}

fn bad(message: String) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, message)
}

fn internal<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}"))
}
