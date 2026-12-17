//! REST API for manual financial items, valuations, holdings, property, mortgages,
//! forecasts, and net worth. Authentication is the same `require_auth` layer as the
//! rest of `/api`. Existing `/api/holdings` (broker/Yahoo) is unchanged.

use crate::finance::{self, FinanceError};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub fn http_err(e: FinanceError) -> (StatusCode, String) {
    match e {
        FinanceError::Invalid(m) => (StatusCode::BAD_REQUEST, m),
        FinanceError::NotFound(m) => (StatusCode::NOT_FOUND, m),
        FinanceError::Conflict(m) => (StatusCode::CONFLICT, m),
    }
}

fn internal<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{e}"))
}

fn default_currency() -> String {
    "GBP".to_string()
}

#[derive(Debug, Deserialize)]
pub struct ItemListQuery {
    pub class: Option<String>,
    pub owner_entity: Option<String>,
    pub is_asset: Option<bool>,
    pub is_liability: Option<bool>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct CreateItemBody {
    pub name: String,
    pub class: String,
    pub item_type: String,
    pub owner_entity: String,
    pub provider: Option<String>,
    pub reference: Option<String>,
    pub parent_item_id: Option<i64>,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default)]
    pub is_rollup: bool,
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateItemBody {
    pub name: String,
    pub item_type: String,
    pub owner_entity: String,
    pub provider: Option<String>,
    pub reference: Option<String>,
    pub parent_item_id: Option<i64>,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default)]
    pub is_rollup: bool,
    #[serde(default = "default_true")]
    pub is_active: bool,
    pub notes: Option<String>,
}
fn default_true() -> bool {
    true
}

pub async fn list_items(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ItemListQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut items = state.db.list_financial_items().await.map_err(internal)?;
    if let Some(c) = q.class.as_deref() {
        items.retain(|i| i.class == c);
    }
    if let Some(o) = q.owner_entity.as_deref() {
        items.retain(|i| i.owner_entity == o);
    }
    if let Some(a) = q.is_asset {
        items.retain(|i| (i.is_asset == 1) == a);
    }
    if let Some(l) = q.is_liability {
        items.retain(|i| (i.is_liability == 1) == l);
    }
    if let Some(a) = q.is_active {
        items.retain(|i| (i.is_active == 1) == a);
    }

    let (stale_on, stale_thresholds) = stale_config(&state.db).await?;
    let stale_today = chrono::Utc::now().date_naive();
    let world = state.db.load_finance_world().await.map_err(internal)?;
    let report = finance::compute_net_worth(&world, None);
    let counted_by: std::collections::HashMap<i64, &finance::CountedLine> = report
        .counted
        .iter()
        .filter_map(|c| c.financial_item_id.map(|id| (id, c)))
        .collect();
    let unrec_by: std::collections::HashMap<i64, &finance::UnreconciledLine> = report
        .unreconciled
        .iter()
        .map(|u| (u.financial_item_id, u))
        .collect();

    let mut out = Vec::new();
    for item in items {
        let latest = state
            .db
            .list_valuations(item.id)
            .await
            .map_err(internal)?
            .into_iter()
            .next();
        let freshness = if stale_on {
            Some(crate::stale_holdings::classify_item(
                &crate::stale_holdings::valuation_item(
                    &item.name,
                    &item.class,
                    &item.item_type,
                    item.is_active == 1,
                    latest.as_ref().map(|v| v.valuation_date.as_str()),
                    latest.as_ref().map(|v| v.source_type.as_str()),
                    latest.as_ref().and_then(|v| v.source_reference.as_deref()),
                ),
                &stale_thresholds,
                stale_today,
            ))
        } else {
            None
        };
        let counted = counted_by.get(&item.id);
        let mut row = json!({
            "item": item,
            "latest_valuation": latest,
            "counted_gbp": counted.map(|c| c.gbp_value),
            "counted_source": counted.map(|c| c.source.clone()),
            "unreconciled": unrec_by.get(&item.id),
        });
        if let Some(freshness) = freshness {
            row["freshness"] = serde_json::to_value(&freshness).map_err(internal)?;
        }
        out.push(row);
    }
    Ok(Json(json!({
        "items": out,
        "classes": finance::ITEM_CLASSES,
        "source_types": finance::SOURCE_TYPES,
        "confidence": finance::CONFIDENCE,
    })))
}

pub async fn create_item(
    State(state): State<Arc<AppState>>,
    Json(b): Json<CreateItemBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let item = state
        .db
        .create_financial_item(
            &b.name,
            &b.class,
            &b.item_type,
            &b.owner_entity,
            b.provider.as_deref(),
            b.reference.as_deref(),
            b.parent_item_id,
            &b.currency,
            b.is_rollup,
            b.notes.as_deref(),
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "item": item })))
}

pub async fn get_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let item = state
        .db
        .get_financial_item(id)
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "financial item not found".into()))?;
    let valuations = state.db.list_valuations(id).await.map_err(internal)?;
    let holdings = state.db.list_item_holdings(id).await.map_err(internal)?;
    let property = state.db.get_property(id).await.map_err(internal)?;
    let mortgage = state.db.get_mortgage(id).await.map_err(internal)?;
    let tax = state.db.get_tax_details(id).await.map_err(internal)?;
    let receivable = state.db.get_receivable(id).await.map_err(internal)?;
    let children: Vec<_> = state
        .db
        .list_financial_items()
        .await
        .map_err(internal)?
        .into_iter()
        .filter(|i| i.parent_item_id == Some(id))
        .collect();
    let parent = match item.parent_item_id {
        Some(pid) => state.db.get_financial_item(pid).await.map_err(internal)?,
        None => None,
    };
    let holdings_gbp: f64 = holdings.iter().map(|h| h.gbp_value).sum();
    let parent_gbp = valuations.first().map(|v| v.gbp_value);
    let unreconciled = parent_gbp.and_then(|p| {
        if holdings.is_empty() {
            None
        } else if (p - holdings_gbp).abs()
            > finance::RECONCILE_FLOOR_GBP.max(p.abs() * finance::RECONCILE_PCT)
        {
            Some(json!({
                "parent_gbp": p,
                "holdings_gbp": holdings_gbp,
                "difference_gbp": p - holdings_gbp,
            }))
        } else {
            None
        }
    });
    let linked_mortgages = if item.class == "property" {
        state
            .db
            .list_mortgages_for_property(id)
            .await
            .map_err(internal)?
    } else {
        Vec::new()
    };
    let linked_mortgage = linked_mortgages.first().cloned();
    Ok(Json(json!({
        "item": item,
        "valuations": valuations,
        "holdings": holdings,
        "holdings_total_gbp": holdings_gbp,
        "unreconciled": unreconciled,
        "property": property,
        "mortgage": mortgage,
        "linked_mortgage": linked_mortgage,
        "linked_mortgages": linked_mortgages,
        "tax": tax,
        "receivable": receivable,
        "children": children,
        "parent": parent,
        "suggested_item_types": finance::suggested_item_types(&item.class),
    })))
}

pub async fn update_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(b): Json<UpdateItemBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let item = state
        .db
        .update_financial_item(
            id,
            &b.name,
            &b.item_type,
            &b.owner_entity,
            b.provider.as_deref(),
            b.reference.as_deref(),
            b.parent_item_id,
            &b.currency,
            b.is_rollup,
            b.is_active,
            b.notes.as_deref(),
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "item": item })))
}

pub async fn delete_item(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let result = state
        .db
        .delete_or_deactivate_financial_item(id)
        .await
        .map_err(http_err)?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
pub struct ValuationBody {
    pub valuation_date: String,
    pub native_value: f64,
    #[serde(default = "default_currency")]
    pub currency: String,
    pub gbp_value: Option<f64>,
    pub fx_rate: Option<f64>,
    pub fx_rate_date: Option<String>,
    pub source_type: String,
    pub source_reference: Option<String>,
    pub confidence: String,
    pub contributions: Option<f64>,
    pub withdrawals: Option<f64>,
    pub notes: Option<String>,
}

pub async fn list_valuations(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if state
        .db
        .get_financial_item(id)
        .await
        .map_err(internal)?
        .is_none()
    {
        return Err((StatusCode::NOT_FOUND, "financial item not found".into()));
    }
    let valuations = state.db.list_valuations(id).await.map_err(internal)?;
    Ok(Json(json!({ "valuations": valuations })))
}

pub async fn create_valuation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(b): Json<ValuationBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let v = state
        .db
        .create_valuation(
            id,
            &b.valuation_date,
            b.native_value,
            &b.currency,
            b.gbp_value,
            b.fx_rate,
            b.fx_rate_date.as_deref(),
            &b.source_type,
            b.source_reference.as_deref(),
            &b.confidence,
            b.contributions,
            b.withdrawals,
            b.notes.as_deref(),
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "valuation": v })))
}

pub async fn update_valuation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(b): Json<ValuationBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let v = state
        .db
        .update_valuation(
            id,
            &b.valuation_date,
            b.native_value,
            &b.currency,
            b.gbp_value,
            b.fx_rate,
            b.fx_rate_date.as_deref(),
            &b.source_type,
            b.source_reference.as_deref(),
            &b.confidence,
            b.contributions,
            b.withdrawals,
            b.notes.as_deref(),
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "valuation": v })))
}

#[derive(Debug, Deserialize)]
pub struct HoldingBody {
    pub holding_name: String,
    pub ticker_or_identifier: Option<String>,
    pub units: Option<f64>,
    pub price: Option<f64>,
    pub price_currency: Option<String>,
    pub cost_basis: Option<f64>,
    pub target_allocation: Option<f64>,
    pub target_return: Option<f64>,
    pub valuation_date: String,
    pub native_value: f64,
    #[serde(default = "default_currency")]
    pub currency: String,
    pub gbp_value: Option<f64>,
    pub source_reference: Option<String>,
    pub notes: Option<String>,
}

pub async fn list_item_holdings(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if state
        .db
        .get_financial_item(id)
        .await
        .map_err(internal)?
        .is_none()
    {
        return Err((StatusCode::NOT_FOUND, "financial item not found".into()));
    }
    let holdings = state.db.list_item_holdings(id).await.map_err(internal)?;
    let total: f64 = holdings.iter().map(|h| h.gbp_value).sum();
    Ok(Json(json!({ "holdings": holdings, "total_gbp": total })))
}

pub async fn list_register_holdings(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let items = state.db.list_financial_items().await.map_err(internal)?;
    let all = state
        .db
        .list_all_item_holdings()
        .await
        .map_err(internal)?;
    let mut by_item: std::collections::HashMap<i64, Vec<crate::models::InvestmentHolding>> =
        std::collections::HashMap::new();
    for h in all {
        by_item.entry(h.financial_item_id).or_default().push(h);
    }
    let mut groups = Vec::new();
    for item in items {
        if item.is_active != 1 {
            continue;
        }
        let Some(holdings) = by_item.remove(&item.id) else {
            continue;
        };
        if holdings.is_empty() {
            continue;
        }
        let total_gbp: f64 = holdings.iter().map(|h| h.gbp_value).sum();
        groups.push(json!({
            "item": item,
            "holdings": holdings,
            "total_gbp": total_gbp,
        }));
    }
    Ok(Json(json!({ "groups": groups })))
}

pub async fn create_item_holding(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(b): Json<HoldingBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let h = state
        .db
        .create_item_holding(
            id,
            &b.holding_name,
            b.ticker_or_identifier.as_deref(),
            b.units,
            b.price,
            b.price_currency.as_deref(),
            b.cost_basis,
            b.target_allocation,
            b.target_return,
            &b.valuation_date,
            b.native_value,
            &b.currency,
            b.gbp_value,
            b.source_reference.as_deref(),
            b.notes.as_deref(),
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "holding": h })))
}

pub async fn update_item_holding(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(b): Json<HoldingBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let h = state
        .db
        .update_item_holding(
            id,
            &b.holding_name,
            b.ticker_or_identifier.as_deref(),
            b.units,
            b.price,
            b.price_currency.as_deref(),
            b.cost_basis,
            b.target_allocation,
            b.target_return,
            &b.valuation_date,
            b.native_value,
            &b.currency,
            b.gbp_value,
            b.source_reference.as_deref(),
            b.notes.as_deref(),
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "holding": h })))
}

pub async fn delete_item_holding(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, String)> {
    state.db.delete_item_holding(id).await.map_err(http_err)?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn get_property(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let item = state
        .db
        .get_financial_item(id)
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "financial item not found".into()))?;
    if item.class != "property" {
        return Err((StatusCode::BAD_REQUEST, "item is not a property".into()));
    }
    let details = state.db.get_property(id).await.map_err(internal)?;
    let latest = state
        .db
        .list_valuations(id)
        .await
        .map_err(internal)?
        .into_iter()
        .next();
    let mortgages = state
        .db
        .list_mortgages_for_property(id)
        .await
        .map_err(internal)?;
    let mut linked = Vec::new();
    let mut mortgage_gbp = 0.0;
    for m in mortgages {
        let Some(mtg_item) = state
            .db
            .get_financial_item(m.financial_item_id)
            .await
            .map_err(internal)?
        else {
            continue;
        };
        let latest_mtg = state
            .db
            .list_valuations(m.financial_item_id)
            .await
            .map_err(internal)?
            .into_iter()
            .next();
        let counted = latest_mtg
            .as_ref()
            .map(|v| v.gbp_value)
            .unwrap_or(m.outstanding_balance);
        mortgage_gbp += counted;
        linked.push(json!({
            "item": mtg_item,
            "mortgage": m,
            "counted_balance_gbp": counted,
        }));
    }
    let property_gbp = latest.as_ref().map(|v| v.gbp_value).unwrap_or(0.0);
    Ok(Json(json!({
        "item": item,
        "property": details,
        "latest_valuation": latest,
        "linked_mortgages": linked,
        "equity_gbp": property_gbp - mortgage_gbp,
    })))
}

#[derive(Debug, Deserialize)]
pub struct PropertyBody {
    pub region: String,
    pub postcode_area: Option<String>,
    pub valuation_method: String,
    pub valuation_url: Option<String>,
    pub valuation_cadence: String,
    pub comparable_sales_notes: Option<String>,
    pub valuation_confidence: String,
    pub last_reviewed: Option<String>,
}

pub async fn put_property(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(b): Json<PropertyBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let details = state
        .db
        .upsert_property(
            id,
            &b.region,
            b.postcode_area.as_deref(),
            &b.valuation_method,
            b.valuation_url.as_deref(),
            &b.valuation_cadence,
            b.comparable_sales_notes.as_deref(),
            &b.valuation_confidence,
            b.last_reviewed.as_deref(),
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "property": details })))
}

pub async fn get_mortgage(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let item = state
        .db
        .get_financial_item(id)
        .await
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "financial item not found".into()))?;
    if item.class != "mortgage" {
        return Err((StatusCode::BAD_REQUEST, "item is not a mortgage".into()));
    }
    let details = state.db.get_mortgage(id).await.map_err(internal)?;
    let latest = state
        .db
        .list_valuations(id)
        .await
        .map_err(internal)?
        .into_iter()
        .next();
    let mut property = None;
    let mut property_val = None;
    if let Some(pid) = details.as_ref().and_then(|d| d.property_item_id) {
        match state.db.get_financial_item(pid).await.map_err(internal)? {
            Some(p) if p.class == "property" => {
                property_val = state
                    .db
                    .list_valuations(p.id)
                    .await
                    .map_err(internal)?
                    .into_iter()
                    .next();
                property = Some(p);
            }
            Some(_) | None => {
                // Linked id missing or no longer a property — treat as unlinked for display.
            }
        }
    }
    let balance = latest
        .as_ref()
        .map(|v| v.gbp_value)
        .or_else(|| details.as_ref().map(|d| d.outstanding_balance))
        .unwrap_or(0.0);
    let equity_impact = property_val.as_ref().map(|v| v.gbp_value - balance);
    Ok(Json(json!({
        "item": item,
        "mortgage": details,
        "latest_valuation": latest,
        "property": property,
        "property_valuation": property_val,
        "counted_balance_gbp": balance,
        "equity_impact_gbp": equity_impact,
    })))
}

#[derive(Debug, Deserialize)]
pub struct MortgageBody {
    pub property_item_id: Option<i64>,
    pub repayment_type: String,
    pub outstanding_balance: f64,
    pub interest_rate: Option<f64>,
    pub rate_type: Option<String>,
    pub fixed_period_expiry: Option<String>,
    pub payment_amount: Option<f64>,
    pub payment_frequency: Option<String>,
    pub term_end_date: Option<String>,
    pub overpayment_total: Option<f64>,
    pub projected_balance: Option<f64>,
    pub notes: Option<String>,
}

pub async fn put_mortgage(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(b): Json<MortgageBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let details = state
        .db
        .upsert_mortgage(
            id,
            b.property_item_id,
            &b.repayment_type,
            b.outstanding_balance,
            b.interest_rate,
            b.rate_type.as_deref(),
            b.fixed_period_expiry.as_deref(),
            b.payment_amount,
            b.payment_frequency.as_deref(),
            b.term_end_date.as_deref(),
            b.overpayment_total,
            b.projected_balance,
            b.notes.as_deref(),
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "mortgage": details })))
}

#[derive(Debug, Deserialize)]
pub struct ReceivableBody {
    pub debtor: String,
    pub invoice_reference: String,
    pub due_date: String,
    pub expected_amount: f64,
    #[serde(default = "default_currency")]
    pub currency: String,
    pub gbp_value: Option<f64>,
    pub status: String,
}

pub async fn put_receivable(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(b): Json<ReceivableBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let details = state
        .db
        .upsert_receivable(
            id,
            &b.debtor,
            &b.invoice_reference,
            &b.due_date,
            b.expected_amount,
            &b.currency,
            b.gbp_value,
            &b.status,
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "receivable": details })))
}

#[derive(Debug, Deserialize)]
pub struct ForecastBody {
    pub name: String,
    pub scenario_type: String,
    pub financial_item_id: Option<i64>,
    pub forecast_start: String,
    pub forecast_end: String,
    pub starting_gbp_value: f64,
    pub target_return: Option<f64>,
    pub property_growth_rate: Option<f64>,
    pub mortgage_rate: Option<f64>,
    pub repayment_assumption: Option<String>,
    pub fx_assumption: Option<f64>,
    pub contributions: Option<f64>,
    pub withdrawals: Option<f64>,
    pub ending_projected_value: Option<f64>,
    #[serde(default)]
    pub assumptions: String,
    pub notes: Option<String>,
}

pub async fn list_forecasts(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let forecasts = state.db.list_forecasts().await.map_err(internal)?;
    Ok(Json(json!({
        "forecasts": forecasts,
        "note": "Projected values are not actual net worth.",
    })))
}

pub async fn create_forecast(
    State(state): State<Arc<AppState>>,
    Json(b): Json<ForecastBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let f = state
        .db
        .create_forecast(
            &b.name,
            &b.scenario_type,
            b.financial_item_id,
            &b.forecast_start,
            &b.forecast_end,
            b.starting_gbp_value,
            b.target_return,
            b.property_growth_rate,
            b.mortgage_rate,
            b.repayment_assumption.as_deref(),
            b.fx_assumption,
            b.contributions,
            b.withdrawals,
            b.ending_projected_value,
            &b.assumptions,
            b.notes.as_deref(),
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "forecast": f })))
}

pub async fn update_forecast(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(b): Json<ForecastBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let f = state
        .db
        .update_forecast(
            id,
            &b.name,
            &b.scenario_type,
            b.financial_item_id,
            &b.forecast_start,
            &b.forecast_end,
            b.starting_gbp_value,
            b.target_return,
            b.property_growth_rate,
            b.mortgage_rate,
            b.repayment_assumption.as_deref(),
            b.fx_assumption,
            b.contributions,
            b.withdrawals,
            b.ending_projected_value,
            &b.assumptions,
            b.notes.as_deref(),
        )
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "forecast": f })))
}

pub async fn delete_forecast(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Value>, (StatusCode, String)> {
    state.db.delete_forecast(id).await.map_err(http_err)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Deserialize)]
pub struct NetWorthQuery {
    pub as_of: Option<String>,
}

pub async fn net_worth(
    State(state): State<Arc<AppState>>,
    Query(q): Query<NetWorthQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if let Some(d) = q.as_of.as_deref() {
        finance::validate_iso_date("as_of", d).map_err(http_err)?;
    }
    let world = state.db.load_finance_world().await.map_err(internal)?;
    let report = finance::compute_net_worth(&world, q.as_of.as_deref());
    Ok(Json(json!({ "net_worth": report })))
}

pub async fn net_worth_explanation(
    State(state): State<Arc<AppState>>,
    Query(q): Query<NetWorthQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if let Some(d) = q.as_of.as_deref() {
        finance::validate_iso_date("as_of", d).map_err(http_err)?;
    }
    let world = state.db.load_finance_world().await.map_err(internal)?;
    let report = finance::compute_net_worth(&world, q.as_of.as_deref());
    Ok(Json(json!({
        "net_worth": report,
        "rules": [
            "Actual net worth is assets minus liabilities.",
            "Latest valid snapshot is the current value; history is never overwritten.",
            "If a parent has holdings it is a roll-up: holdings are counted, not the parent total.",
            "If no holdings exist, the parent account total is counted.",
            "Property is an asset; mortgage is a liability counted once (snapshot or outstanding balance, not both).",
            "A mortgage may link to a property for traceability. The link does not subtract the mortgage twice: count the property once and the mortgage once.",
            "Receivables are assets; tax liabilities are liabilities.",
            "Enabled bank and manual account balances are included (cards, mortgages, and tax-type accounts as liabilities).",
            "Broker/Yahoo holdings are included at latest market value.",
            "Do not also enter the same bank cash, card, or broker position as a valuation item.",
            "Bank and broker figures are the latest available balances, not reconstructed historically.",
            "Inactive items, forecasts, and transactions are excluded.",
            "Duplicate snapshots are not summed — only the latest as-of date counts.",
        ],
    })))
}

pub async fn net_worth_history(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let world = state.db.load_finance_world().await.map_err(internal)?;
    let mut dates: Vec<String> = world
        .snapshots
        .iter()
        .map(|s| s.valuation_date.clone())
        .collect();
    dates.extend(world.holdings.iter().map(|h| h.valuation_date.clone()));
    dates.sort();
    dates.dedup();
    let points: Vec<Value> = dates
        .iter()
        .map(|d| {
            let r = finance::compute_net_worth(&world, Some(d.as_str()));
            json!({
                "date": d,
                "assets_gbp": r.assets_gbp,
                "liabilities_gbp": r.liabilities_gbp,
                "net_worth_gbp": r.net_worth_gbp,
            })
        })
        .collect();
    Ok(Json(json!({ "points": points })))
}

pub async fn retirement(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let items = state.db.list_financial_items().await.map_err(internal)?;
    let snaps = state.db.list_all_valuations().await.map_err(internal)?;
    let as_of = chrono::Utc::now().date_naive();
    let report = crate::retirement::build_report(&items, &snaps, as_of);
    let (stale_on, stale_thresholds) = stale_config(&state.db).await?;
    let mut body = serde_json::to_value(&report).map_err(internal)?;
    if stale_on {
        if let Some(books) = body.get_mut("books").and_then(|b| b.as_array_mut()) {
            for book in books {
                let Some(id) = book.get("id").and_then(|v| v.as_i64()) else {
                    continue;
                };
                let Some(item) = items.iter().find(|i| i.id == id) else {
                    continue;
                };
                let date = book.get("valuation_date").and_then(|v| v.as_str());
                let snap = date.and_then(|d| {
                    snaps
                        .iter()
                        .filter(|s| s.financial_item_id == id && s.valuation_date == d)
                        .max_by_key(|s| s.id)
                });
                let freshness = crate::stale_holdings::classify_item(
                    &crate::stale_holdings::valuation_item(
                        &item.name,
                        &item.class,
                        &item.item_type,
                        item.is_active == 1,
                        date,
                        snap.map(|s| s.source_type.as_str()),
                        snap.and_then(|s| s.source_reference.as_deref()),
                    ),
                    &stale_thresholds,
                    as_of,
                );
                book["freshness"] = serde_json::to_value(&freshness).map_err(internal)?;
            }
        }
    }
    Ok(Json(json!({ "retirement": body })))
}

#[derive(Debug, Deserialize)]
pub struct ValuationFeedQuery {
    #[serde(default)]
    pub force: bool,
}

pub async fn import_valuation_feed(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ValuationFeedQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let path = crate::valuation_feed::feed_path();
    let report = crate::valuation_feed::import_path(&state.db, &path, q.force)
        .await
        .map_err(http_err)?;
    Ok(Json(json!({ "report": report })))
}

async fn stale_config(
    db: &crate::db::Db,
) -> Result<(bool, crate::stale_holdings::Thresholds), (StatusCode, String)> {
    let enabled_raw = db
        .get_setting(crate::stale_holdings::SETTING_ENABLED)
        .await
        .map_err(internal)?;
    let thresholds_raw = db
        .get_setting(crate::stale_holdings::SETTING_THRESHOLDS)
        .await
        .map_err(internal)?;
    let thresholds = match thresholds_raw.as_deref() {
        Some(raw) => crate::stale_holdings::thresholds_from_json(raw),
        None => crate::stale_holdings::default_thresholds(),
    };
    Ok((
        crate::stale_holdings::enabled_from_setting(enabled_raw.as_deref()),
        thresholds,
    ))
}

fn snapshot_views(snaps: &[crate::models::ValuationSnapshot]) -> Vec<finance::SnapshotView> {
    snaps
        .iter()
        .map(|s| finance::SnapshotView {
            id: s.id,
            financial_item_id: s.financial_item_id,
            valuation_date: s.valuation_date.clone(),
            native_value: s.native_value,
            currency: s.currency.clone(),
            gbp_value: s.gbp_value,
            confidence: s.confidence.clone(),
            source_type: s.source_type.clone(),
        })
        .collect()
}

pub async fn stale_holdings(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (enabled, thresholds) = stale_config(&state.db).await?;
    if !enabled {
        return Ok(Json(json!({
            "enabled": false,
            "thresholds": thresholds,
            "count": 0,
            "stale_count": 0,
            "feed_stalled_count": 0,
            "items": [],
            "feeds": [],
        })));
    }

    let today = chrono::Utc::now().date_naive();
    let as_of_unix = chrono::Utc::now().timestamp();
    let items = state.db.list_financial_items().await.map_err(internal)?;
    let snaps = state.db.list_all_valuations().await.map_err(internal)?;
    let views = snapshot_views(&snaps);
    let mut rows = Vec::new();
    let mut states = Vec::new();
    for item in &items {
        let latest = finance::latest_snapshot_as_of(&views, item.id, None);
        let full = latest.and_then(|view| snaps.iter().find(|s| s.id == view.id));
        let freshness = crate::stale_holdings::classify_item(
            &crate::stale_holdings::valuation_item(
                &item.name,
                &item.class,
                &item.item_type,
                item.is_active == 1,
                latest.map(|s| s.valuation_date.as_str()),
                full.map(|s| s.source_type.as_str()),
                full.and_then(|s| s.source_reference.as_deref()),
            ),
            &thresholds,
            today,
        );
        states.push(freshness.state);
        rows.push(json!({
            "financial_item_id": item.id,
            "class": item.class,
            "item_type": item.item_type,
            "is_active": item.is_active == 1,
            "state": freshness.state,
            "label": freshness.label,
            "days_since_snapshot": freshness.days_since_snapshot,
            "threshold_days": freshness.threshold_days,
            "latest_snapshot_date": freshness.latest_snapshot_date,
            "reason": freshness.reason,
        }));
    }
    let stale_count = crate::stale_holdings::headline_count(states);

    let consents = state.db.list_consents().await.map_err(internal)?;
    let accounts = state.db.list_all_enabled_accounts().await.map_err(internal)?;
    let brokers = state.db.list_brokers().await.map_err(internal)?;
    let holdings = state.db.list_holdings().await.map_err(internal)?;
    let mut feeds = Vec::new();
    for consent in &consents {
        let stalled = crate::stale_holdings::bank_feed_stalled(&crate::stale_holdings::BankFeedRef {
            enabled: consent.enabled == 1,
            last_sync_status: consent.last_sync_status.as_deref(),
            last_sync_unix: consent.last_sync_at,
            consent_expires_unix: consent.consent_expires_at,
            as_of_unix,
        });
        let state = if stalled {
            crate::stale_holdings::FreshnessState::FeedStalled
        } else {
            crate::stale_holdings::FreshnessState::Fresh
        };
        let account_ids: Vec<i64> = accounts
            .iter()
            .filter(|a| a.consent_id == Some(consent.id))
            .map(|a| a.id)
            .collect();
        feeds.push(json!({
            "kind": "bank",
            "id": consent.id,
            "account_ids": account_ids,
            "state": state,
            "label": state.label(),
            "reason": if stalled { "feed_stopped" } else { "feed_running" },
        }));
    }
    for broker in &brokers {
        let broker_holdings: Vec<_> = holdings
            .iter()
            .filter(|h| h.broker_id == broker.id && h.enabled == 1)
            .collect();
        let latest_synced = broker_holdings.iter().filter_map(|h| h.last_synced_at).max();
        let stalled = crate::stale_holdings::broker_feed_stalled(&crate::stale_holdings::BrokerFeedRef {
            enabled: broker.enabled == 1,
            holding_count: broker_holdings.len() as i64,
            latest_synced_unix: latest_synced,
            as_of_unix,
        });
        let state = if stalled {
            crate::stale_holdings::FreshnessState::FeedStalled
        } else {
            crate::stale_holdings::FreshnessState::Fresh
        };
        feeds.push(json!({
            "kind": "broker",
            "id": broker.id,
            "account_ids": [],
            "state": state,
            "label": state.label(),
            "reason": if stalled { "feed_stopped" } else { "feed_running" },
        }));
    }
    let feed_stalled_count = feeds
        .iter()
        .filter(|f| f["state"].as_str() == Some("feed_stalled"))
        .count() as i64;

    Ok(Json(json!({
        "enabled": true,
        "thresholds": thresholds,
        "count": stale_count,
        "stale_count": stale_count,
        "feed_stalled_count": feed_stalled_count,
        "items": rows,
        "feeds": feeds,
    })))
}

#[derive(Debug, Deserialize)]
pub struct StalePatch {
    pub enabled: Option<bool>,
    pub thresholds: Option<serde_json::Value>,
}

pub async fn update_stale_holdings(
    State(state): State<Arc<AppState>>,
    Json(body): Json<StalePatch>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if body.enabled.is_none() && body.thresholds.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "enabled or thresholds is required".into(),
        ));
    }
    let thresholds_json = if let Some(value) = body.thresholds.as_ref() {
        let raw = serde_json::to_string(value).map_err(internal)?;
        crate::stale_holdings::parse_thresholds_json(&raw).map_err(|m| (StatusCode::BAD_REQUEST, m))?;
        Some(raw)
    } else {
        None
    };
    if let Some(on) = body.enabled {
        state
            .db
            .set_setting(
                crate::stale_holdings::SETTING_ENABLED,
                crate::stale_holdings::enabled_setting_value(on),
            )
            .await
            .map_err(internal)?;
    }
    if let Some(raw) = thresholds_json {
        state
            .db
            .set_setting(crate::stale_holdings::SETTING_THRESHOLDS, &raw)
            .await
            .map_err(internal)?;
    }
    stale_holdings(State(state)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_err_maps_status() {
        let (s, m) = http_err(FinanceError::invalid("bad date"));
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert_eq!(m, "bad date");
        let (s, _) = http_err(FinanceError::not_found("nope"));
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, _) = http_err(FinanceError::conflict("busy"));
        assert_eq!(s, StatusCode::CONFLICT);
    }
}
