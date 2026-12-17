//! Pending-receipt claim flags.
//!
//! GET   /api/pending-receipts
//! PATCH /api/pending-receipts/{id}  { claim_flags: ["RemixMix", "Cencora"] }
//!
//! Transaction flags use PATCH /api/transactions/{id} with the same array.
//! Creating a pending receipt is the receipt module (B4–B6), not this route.

use crate::claims::{self, is_dual};
use crate::models::PendingReceipt;
use crate::receipt;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    /// `1` keeps only receipts that still need amount, date, merchant, payment, or scope.
    pub needs_details: Option<String>,
}

pub fn receipt_json(r: &PendingReceipt, linked_is_business: Option<bool>) -> Value {
    receipt_json_with(r, None, false, &[], linked_is_business)
}

pub fn receipt_json_with(
    r: &PendingReceipt,
    client_name: Option<&str>,
    on_final_pack: bool,
    files: &[Value],
    linked_is_business: Option<bool>,
) -> Value {
    let paying = claims::paying_side_of_receipt(
        r.linked_transaction_id.is_some(),
        linked_is_business,
        r.payment_kind.as_deref(),
        r.account_scope.as_deref(),
    );
    let derived = claims::derive_claim(claims::parse_purpose(r.purpose.as_deref()), paying);
    let needs_details = if r.source.as_deref() == Some("manual") {
        receipt::manual_expense_needs_details(
            r.extracted_amount,
            r.extracted_date,
            r.extracted_supplier.as_deref(),
            r.payment_kind.as_deref(),
            r.account_scope.as_deref(),
        )
    } else {
        receipt::needs_details(
            r.extracted_amount,
            r.extracted_date,
            r.extracted_supplier.as_deref(),
            r.payment_kind.as_deref(),
            r.account_scope.as_deref(),
        )
    };
    json!({
        "id": r.id,
        "photo_id": r.photo_id,
        "extracted_amount": r.extracted_amount,
        "extracted_date": r.extracted_date,
        "extracted_supplier": r.extracted_supplier,
        "status": r.status,
        "linked_transaction_id": r.linked_transaction_id,
        "flagged_for_review": r.flagged_for_review,
        "account_scope": r.account_scope,
        "payment_kind": r.payment_kind,
        "source": r.source,
        "detail_source": r.detail_source,
        "ocr_text": r.ocr_text,
        "notes": r.notes,
        "currency": r.currency,
        "original_amount_cents": r.original_amount_cents,
        "category_id": r.category_id,
        "client_id": r.client_id,
        "client_name": client_name,
        "voided_at": r.voided_at,
        "void_reason": r.void_reason,
        "intake_item_id": r.intake_item_id,
        "intake_ref": r.intake_ref,
        "email_subject": r.email_subject,
        "email_from": r.email_from,
        "email_received_at": r.email_received_at,
        "primary_file_id": r.primary_file_id,
        "files": files,
        "on_final_pack": on_final_pack,
        "needs_details": needs_details,
        "claim_flags": r.claim_flags,
        "dual": is_dual(&r.claim_flags),
        "purpose": claims::parse_purpose(r.purpose.as_deref()).map(|purpose| match purpose {
            claims::Purpose::Personal => claims::PURPOSE_PERSONAL,
            claims::Purpose::RemixMix => claims::PURPOSE_REMIX,
            claims::Purpose::Cencora => claims::PURPOSE_CENCORA,
        }),
        "paying": paying.as_str(),
        "claim_summary": derived.summary,
        "created_at": r.created_at,
        "updated_at": r.updated_at,
    })
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let rows = state.db.list_pending_receipts().await.map_err(internal)?;
    let linked = claims::linked_business_map(&state.db).await.map_err(internal)?;
    let files = crate::intake_consumer::receipt_files(&state.db).await.map_err(internal)?;
    let names = state.db.claim_client_names().await.map_err(internal)?;
    let locked = state.db.final_pack_pending_ids().await.map_err(internal)?;
    let only_gaps = matches!(query.needs_details.as_deref(), Some("1") | Some("true"));
    let pending_receipts: Vec<Value> = rows
        .iter()
        .filter(|r| {
            let needs = if r.source.as_deref() == Some("manual") {
                receipt::manual_expense_needs_details(
                    r.extracted_amount,
                    r.extracted_date,
                    r.extracted_supplier.as_deref(),
                    r.payment_kind.as_deref(),
                    r.account_scope.as_deref(),
                )
            } else {
                receipt::needs_details(
                    r.extracted_amount,
                    r.extracted_date,
                    r.extracted_supplier.as_deref(),
                    r.payment_kind.as_deref(),
                    r.account_scope.as_deref(),
                )
            };
            !only_gaps || needs
        })
        .map(|r| {
            let client_name = r
                .client_id
                .and_then(|id| names.get(&id))
                .map(String::as_str);
            let own: Vec<Value> = files
                .iter()
                .filter(|f| f.get("pending_receipt_id").and_then(|v| v.as_i64()) == Some(r.id))
                .cloned()
                .collect();
            receipt_json_with(
                r,
                client_name,
                locked.contains(&r.id),
                &own,
                linked.get(&r.id).copied(),
            )
        })
        .collect();
    Ok(Json(json!({ "pending_receipts": pending_receipts })))
}

#[derive(Debug, Deserialize)]
pub struct PatchBody {
    /// Present replaces the stored B22 ticks. Omitted leaves them.
    #[serde(default)]
    pub claim_flags: Option<Vec<String>>,
    /// Stored when `set_purpose` is true. Null or blank clears it.
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub set_purpose: bool,
}

pub async fn patch(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(body): Json<PatchBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let existing = state
        .db
        .get_pending_receipt(id)
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "pending receipt not found".into()))?;
    if existing.voided_at.is_some() {
        return Err((StatusCode::NOT_FOUND, "pending receipt not found".into()));
    }
    if body.set_purpose {
        let stored = claims::normalize_purpose(body.purpose.as_deref())
            .map_err(|m| (StatusCode::BAD_REQUEST, m))?;
        let updated = state
            .db
            .update_pending_receipt_purpose(id, stored.as_deref())
            .await
            .map_err(internal)?;
        if !updated {
            return Err((StatusCode::NOT_FOUND, "pending receipt not found".into()));
        }
    }
    if let Some(flags) = body.claim_flags.as_ref() {
        let stored = claims::normalize_claim_flags(&flags)
            .map_err(|m| (StatusCode::BAD_REQUEST, m))?;
        let updated = state
            .db
            .update_pending_receipt_claim_flags(id, stored.as_deref())
            .await
            .map_err(internal)?;
        if !updated {
            return Err((StatusCode::NOT_FOUND, "pending receipt not found".into()));
        }
    }
    if !body.set_purpose && body.claim_flags.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "send a purpose or claim flags".into(),
        ));
    }
    let row = state
        .db
        .get_pending_receipt(id)
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "pending receipt not found".into()))?;
    let linked = claims::linked_business_map(&state.db)
        .await
        .map_err(internal)?;
    Ok(Json(json!({
        "pending_receipt": receipt_json(&row, linked.get(&row.id).copied())
    })))
}

fn internal<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}"))
}

pub(crate) fn pack_json(pack: &crate::claim_packs::ClaimPack) -> Value {
    json!({
        "id": pack.id,
        "party": crate::claims::party_label(&pack.party),
        "created_at": pack.created_at,
        "total_cents": pack.total_cents,
        "total": pack.total,
        "lines": pack.lines,
        "kind": pack.kind,
        "client_id": pack.client_id,
        "client_name": pack.client_name,
        "trip_start": pack.trip_start,
        "trip_end": pack.trip_end,
        "label": pack.label,
        "status": pack.status,
    })
}

pub async fn list_packs(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let packs = crate::claim_packs::list_saved_packs(&state.db)
        .await
        .map_err(internal)?;
    let mut seen = std::collections::BTreeSet::new();
    let mut source_total_cents = 0;
    for pack in &packs {
        for line in &pack.lines {
            if seen.insert((line.source_kind.clone(), line.source_id)) {
                source_total_cents += line.amount_cents;
            }
        }
    }
    Ok(Json(json!({
        "packs": packs.iter().map(pack_json).collect::<Vec<_>>(),
        "source_total_cents": source_total_cents,
        "source_total": crate::claim_packs::format_gbp(source_total_cents),
    })))
}

pub async fn generate(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let created_at = chrono::Utc::now().timestamp();
    let set = crate::claim_packs::generate(&state.db, created_at)
        .await
        .map_err(internal)?;
    Ok(Json(json!({
        "packs": set.packs.iter().map(pack_json).collect::<Vec<_>>(),
        "source_total_cents": set.source_total_cents(),
        "source_total": crate::claim_packs::format_gbp(set.source_total_cents()),
    })))
}

#[derive(Debug, Deserialize)]
pub struct ShowQuery {
    pub format: Option<String>,
}

pub async fn show_pack(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(query): Query<ShowQuery>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    use axum::response::IntoResponse;
    let packs = crate::claim_packs::list_saved_packs(&state.db)
        .await
        .map_err(internal)?;
    let pack = packs
        .into_iter()
        .find(|pack| pack.id == id)
        .ok_or((StatusCode::NOT_FOUND, "claim pack not found".into()))?;
    let format = query.format.as_deref().unwrap_or("json");
    let response = match format {
        "csv" => (
            [
                (
                    axum::http::header::CONTENT_TYPE,
                    "text/csv; charset=utf-8".to_string(),
                ),
                (
                    axum::http::header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{id}.csv\""),
                ),
            ],
            crate::claim_packs::render_csv(&pack),
        )
            .into_response(),
        "md" => (
            [(
                axum::http::header::CONTENT_TYPE,
                "text/markdown; charset=utf-8".to_string(),
            )],
            crate::claim_packs::render_markdown(&pack),
        )
            .into_response(),
        _ => Json(pack_json(&pack)).into_response(),
    };
    Ok(response)
}
