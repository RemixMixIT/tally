//! No-receipt manual expenses.
//!
//! POST /api/manual-expenses
//! GET  /api/manual-expenses?from=&to=
//! PUT  /api/manual-expenses/{id}
//! POST /api/manual-expenses/{id}/void
//!
//! A thin layer over `pending_receipt` with source `manual`.

use super::claims::receipt_json_with;
use crate::claims;
use crate::receipt::{self, ManualExpenseInput, ManualWriteError};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SaveBody {
    pub date: String,
    pub merchant: String,
    pub amount: String,
    pub currency: Option<String>,
    pub original_amount: Option<String>,
    pub payment_kind: String,
    pub account_scope: String,
    pub category_id: Option<i64>,
    pub claim_flags: Option<Vec<String>>,
    /// Stored when `set_purpose` is true. Null or blank clears it.
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub set_purpose: bool,
    pub client: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct VoidBody {
    pub reason: Option<String>,
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let from = match query.from.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(receipt::require_date(raw).map_err(bad)?),
        _ => None,
    };
    let to = match query.to.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(receipt::require_date(raw).map_err(bad)?),
        _ => None,
    };
    let rows = state
        .db
        .list_manual_expenses(from, to)
        .await
        .map_err(internal)?;
    let body = rows_json(&state, &rows).await?;
    Ok(Json(json!({ "manual_expenses": body })))
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SaveBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let input = input_from(&body)?;
    let saved = state
        .db
        .save_manual_expense(None, &input)
        .await
        .map_err(map_write)?;
    Ok(Json(saved_json(&state, &saved).await?))
}

pub async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(body): Json<SaveBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let input = input_from(&body)?;
    let saved = state
        .db
        .save_manual_expense(Some(id), &input)
        .await
        .map_err(map_write)?;
    Ok(Json(saved_json(&state, &saved).await?))
}

pub async fn void(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(body): Json<VoidBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let reason = body.reason.as_deref();
    let row = state
        .db
        .void_manual_expense(id, reason)
        .await
        .map_err(map_write)?;
    let names = state.db.claim_client_names().await.map_err(internal)?;
    let linked = claims::linked_business_map(&state.db).await.map_err(internal)?;
    let client_name = row
        .client_id
        .and_then(|cid| names.get(&cid))
        .map(String::as_str);
    Ok(Json(json!({
        "manual_expense": receipt_json_with(&row, client_name, false, &[], linked.get(&row.id).copied()),
    })))
}

fn input_from(body: &SaveBody) -> Result<ManualExpenseInput, (StatusCode, String)> {
    if body.payment_kind.trim().is_empty() {
        return Err(bad("payment kind is required".into()));
    }
    let payment = receipt::parse_payment_kind(&body.payment_kind).map_err(bad)?;
    let scope = receipt::parse_account_scope(&body.account_scope).map_err(bad)?;
    let currency = receipt::parse_currency(body.currency.as_deref().unwrap_or("")).map_err(bad)?;
    let original_amount_cents = if currency == "GBP" {
        None
    } else {
        Some(receipt::require_amount(body.original_amount.as_deref().unwrap_or("")).map_err(bad)?)
    };
    let (claim_flags, set_claim_flags) = match &body.claim_flags {
        Some(flags) => (
            claims::normalize_claim_flags(flags).map_err(bad)?,
            true,
        ),
        None => (None, false),
    };
    let purpose = if body.set_purpose {
        claims::normalize_purpose(body.purpose.as_deref()).map_err(bad)?
    } else {
        None
    };
    if let Some(category_id) = body.category_id {
        if category_id <= 0 {
            return Err(bad("category not found".into()));
        }
    }
    Ok(ManualExpenseInput {
        date_utc: receipt::require_date(&body.date).map_err(bad)?,
        merchant: body.merchant.trim().to_string(),
        amount_cents: receipt::require_amount(&body.amount).map_err(bad)?,
        currency,
        original_amount_cents,
        payment,
        scope,
        category_id: body.category_id,
        claim_flags,
        set_claim_flags,
        purpose,
        set_purpose: body.set_purpose,
        client_name: body.client.clone(),
        notes: body.notes.clone(),
    })
}

async fn rows_json(
    state: &AppState,
    rows: &[crate::models::PendingReceipt],
) -> Result<Vec<Value>, (StatusCode, String)> {
    let names = state.db.claim_client_names().await.map_err(internal)?;
    let locked = state.db.final_pack_pending_ids().await.map_err(internal)?;
    let linked = claims::linked_business_map(&state.db).await.map_err(internal)?;
    Ok(rows
        .iter()
        .map(|row| {
            let client_name = row
                .client_id
                .and_then(|id| names.get(&id))
                .map(String::as_str);
            receipt_json_with(
                row,
                client_name,
                locked.contains(&row.id),
                &[],
                linked.get(&row.id).copied(),
            )
        })
        .collect())
}

async fn saved_json(
    state: &AppState,
    saved: &receipt::ManualExpenseSaved,
) -> Result<Value, (StatusCode, String)> {
    let names = state.db.claim_client_names().await.map_err(internal)?;
    let locked = state
        .db
        .pending_on_final_pack(saved.row.id)
        .await
        .map_err(internal)?;
    let linked = claims::linked_business_map(&state.db).await.map_err(internal)?;
    let client_name = saved
        .row
        .client_id
        .and_then(|id| names.get(&id))
        .map(String::as_str);
    Ok(json!({
        "manual_expense": receipt_json_with(
            &saved.row,
            client_name,
            locked,
            &[],
            linked.get(&saved.row.id).copied(),
        ),
        "duplicates": saved.duplicates.iter().map(|dup| json!({
            "id": dup.id,
            "merchant": dup.merchant,
            "date": dup.date_utc,
            "amount_cents": dup.amount_cents,
            "source": dup.source,
        })).collect::<Vec<_>>(),
    }))
}

fn map_write(err: ManualWriteError) -> (StatusCode, String) {
    match err {
        ManualWriteError::NotFound => (StatusCode::NOT_FOUND, "manual expense not found".into()),
        ManualWriteError::FinalPack => (
            StatusCode::CONFLICT,
            "this expense is on a final pack".into(),
        ),
        ManualWriteError::Invalid(message) => (StatusCode::BAD_REQUEST, message),
        ManualWriteError::Db(err) => internal(err),
    }
}

fn bad(message: String) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, message)
}

fn internal<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}"))
}
