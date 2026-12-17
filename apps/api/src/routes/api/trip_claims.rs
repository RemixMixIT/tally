//! Trip clients, the candidate list, and draft trip packs.
//!
//! GET    /api/claim-clients
//! POST   /api/claim-clients
//! PUT    /api/claim-clients/{id}
//! GET    /api/claims/trip-candidates
//! POST   /api/claim-packs/trip
//! PUT    /api/claim-packs/{id}
//! POST   /api/claim-packs/{id}/finalise
//! DELETE /api/claim-packs/{id}
//! GET    /api/claim-packs/{id}/evidence.zip

use crate::trip_claims::{self, ItemRef, NewTrip, TripError, TripUpdate};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

fn map_err(err: TripError) -> (StatusCode, String) {
    match err {
        TripError::NotFound => (StatusCode::NOT_FOUND, "not found".into()),
        TripError::Conflict(message) => (StatusCode::CONFLICT, message),
        TripError::Invalid(message) => (StatusCode::BAD_REQUEST, message),
        TripError::Locked => (StatusCode::CONFLICT, "pack is final".into()),
        TripError::Db(err) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{err}")),
    }
}

pub async fn list_clients(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let clients = trip_claims::list_clients(&state.db).await.map_err(map_err)?;
    Ok(Json(json!({ "clients": clients })))
}

#[derive(Debug, Deserialize)]
pub struct ClientBody {
    pub name: String,
    pub short_code: Option<String>,
    pub active: Option<bool>,
}

pub async fn create_client(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ClientBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let client = trip_claims::create_client(
        &state.db,
        &body.name,
        body.short_code.as_deref(),
        body.active.unwrap_or(true),
    )
    .await
    .map_err(map_err)?;
    Ok(Json(json!({ "client": client })))
}

pub async fn update_client(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let name = match body.get("name") {
        Some(value) => Some(
            value
                .as_str()
                .ok_or((StatusCode::BAD_REQUEST, "name must be text".into()))?,
        ),
        None => None,
    };
    let short_code = if body.get("short_code").is_some() {
        let code = body
            .get("short_code")
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty());
        Some(code)
    } else {
        None
    };
    let active = match body.get("active") {
        Some(value) => Some(
            value
                .as_bool()
                .ok_or((StatusCode::BAD_REQUEST, "active must be true or false".into()))?,
        ),
        None => None,
    };
    let client = trip_claims::update_client(&state.db, id, name, short_code, active)
        .await
        .map_err(map_err)?;
    Ok(Json(json!({ "client": client })))
}

#[derive(Debug, Deserialize)]
pub struct CandidateQuery {
    pub from: String,
    pub to: String,
    pub before_days: Option<i64>,
    pub client_id: Option<i64>,
    pub q: Option<String>,
    pub pack_id: Option<String>,
}

pub async fn candidates(
    State(state): State<Arc<AppState>>,
    Query(query): Query<CandidateQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if let Some(client_id) = query.client_id {
        trip_claims::get_client(&state.db, client_id)
            .await
            .map_err(map_err)?;
    }
    let list = trip_claims::trip_candidates(
        &state.db,
        &query.from,
        &query.to,
        query.before_days.unwrap_or(0),
        query.q.as_deref(),
        query.pack_id.as_deref(),
    )
    .await
    .map_err(map_err)?;
    let value = serde_json::to_value(&list)
        .map_err(|err| (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?;
    Ok(Json(value))
}

#[derive(Debug, Deserialize)]
pub struct ItemBody {
    pub kind: String,
    pub id: i64,
}

#[derive(Debug, Deserialize)]
pub struct CreateBody {
    pub client_id: i64,
    pub trip_start: String,
    pub trip_end: String,
    pub label: Option<String>,
    pub items: Vec<ItemBody>,
}

pub async fn create_trip(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let pack = trip_claims::create_trip(
        &state.db,
        NewTrip {
            client_id: body.client_id,
            trip_start: body.trip_start,
            trip_end: body.trip_end,
            label: body.label,
            items: body
                .items
                .into_iter()
                .map(|item| ItemRef {
                    kind: item.kind,
                    id: item.id,
                })
                .collect(),
        },
    )
    .await
    .map_err(map_err)?;
    Ok(Json(json!({ "pack": crate::routes::api::claims::pack_json(&pack) })))
}

#[derive(Debug, Deserialize)]
pub struct UpdateBody {
    pub label: Option<String>,
    pub items: Option<Vec<ItemBody>>,
}

pub async fn update_trip(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let pack = trip_claims::update_trip(
        &state.db,
        &id,
        TripUpdate {
            label: body.label.map(Some),
            items: body.items.map(|items| {
                items
                    .into_iter()
                    .map(|item| ItemRef {
                        kind: item.kind,
                        id: item.id,
                    })
                    .collect()
            }),
        },
    )
    .await
    .map_err(map_err)?;
    Ok(Json(json!({ "pack": crate::routes::api::claims::pack_json(&pack) })))
}

pub async fn finalise(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let pack = trip_claims::finalise_trip(&state.db, &id)
        .await
        .map_err(map_err)?;
    Ok(Json(json!({ "pack": crate::routes::api::claims::pack_json(&pack) })))
}

pub async fn delete_trip(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    trip_claims::delete_trip(&state.db, &id)
        .await
        .map_err(map_err)?;
    Ok(Json(json!({ "deleted": true })))
}

pub async fn evidence_zip(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let bytes = trip_claims::evidence_zip(&state.db, &id)
        .await
        .map_err(map_err)?;
    let response = (
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{id}-evidence.zip\""),
            ),
        ],
        bytes,
    )
        .into_response();
    Ok(response)
}
