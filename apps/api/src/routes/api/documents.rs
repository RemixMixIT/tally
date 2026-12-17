//! Document routes. C1 decides who may call them. Approve is approver-only
//! and asks for the one-time code. Verify is open to preparer and approver.
//! A preparer is refused on approve and on void approval. Retry filing and
//! re-check are open to preparer and approver. A preparer may request a void.

use crate::access::{self, Caller};
use crate::doc_store::{
    self, CodeBody, DocError, ImportInput, NewLink, NewPack, NewType, ReasonBody, ReviseInput,
    UploadInput,
};
use crate::AppState;
use axum::extract::{DefaultBodyLimit, Extension, Multipart, Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/waiting-count", get(waiting_count))
        .route("/step-up", axum::routing::post(super::step_up::post))
        .route("/types", get(list_types).post(add_type))
        .route("/packs", get(list_packs).post(add_pack))
        .route("/packs/{id}/approve", axum::routing::post(approve_pack))
        .route("/verify", axum::routing::post(verify))
        .route("/import", axum::routing::post(import_signed))
        .route("/", get(list_documents).post(upload))
        .route("/{id}/approve", axum::routing::post(approve_one))
        .route("/{id}/void", axum::routing::post(request_void))
        .route("/{id}/void-approve", axum::routing::post(approve_void))
        .route("/{id}/void-reject", axum::routing::post(reject_void))
        .route("/{id}/void-copy", get(file_void))
        .route("/{id}/filing/retry", axum::routing::post(retry_filing))
        .route("/{id}/filing/recheck", axum::routing::post(recheck_filing))
        .route("/{id}/signed", get(file_signed))
        .route("/{id}/file/{version_id}", get(file_version))
        .route("/{id}/file", get(file_current))
        .route("/{id}/versions", axum::routing::post(revise))
        .route("/{id}/withdraw", axum::routing::post(withdraw))
        .route("/{id}/reject", axum::routing::post(reject))
        .route("/{id}/links", axum::routing::post(add_link))
        .route("/{id}", get(detail).delete(no_delete))
        .fallback(not_built)
        .route_layer(axum::middleware::from_fn_with_state(
            state,
            access::require_named_tally_user,
        ))
        // 25 MiB file plus the multipart wrapper. The store still refuses past the cap.
        .layer(DefaultBodyLimit::max(26 * 1024 * 1024))
}

async fn waiting_count(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let (documents, journals) = access::waiting_counts(&state.db).await.map_err(internal)?;
    let filing_failed = crate::filing::failed_count(&state.db)
        .await
        .map_err(fail)?;
    Ok(Json(json!({
        "documents_waiting": documents,
        "journals_waiting": journals,
        "filing_failed": filing_failed,
        "can_open": doc_store::can_open(caller.user.role),
    })))
}

#[derive(Deserialize)]
struct ListQuery {
    status: Option<String>,
}

async fn list_documents(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let documents = doc_store::list_documents(&state.db, &caller, query.status.as_deref())
        .await
        .map_err(fail)?;
    Ok(Json(json!({
        "documents": documents,
        "can_approve": caller.user.role == Some(crate::auth::Role::Approver),
    })))
}

async fn detail(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    doc_store::get_document(&state.db, &caller, id)
        .await
        .map(Json)
        .map_err(fail)
}

async fn list_types(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<doc_store::TypeList>, (StatusCode, String)> {
    doc_store::list_types(&state.db, &caller)
        .await
        .map(Json)
        .map_err(fail)
}

async fn add_type(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(body): Json<NewType>,
) -> Result<Json<doc_store::TypeList>, (StatusCode, String)> {
    doc_store::add_type(&state.db, &caller, body)
        .await
        .map(Json)
        .map_err(fail)
}

async fn list_packs(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let packs = doc_store::list_packs(&state.db, &caller)
        .await
        .map_err(fail)?;
    Ok(Json(json!({ "packs": packs })))
}

async fn add_pack(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(body): Json<NewPack>,
) -> Result<Json<doc_store::PackRow>, (StatusCode, String)> {
    doc_store::add_pack(&state.db, &caller, body)
        .await
        .map(Json)
        .map_err(fail)
}

async fn upload(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    multipart: Multipart,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    let input = read_upload(multipart).await?;
    doc_store::upload(&state.db, &doc_store::documents_dir(), &caller, input)
        .await
        .map(Json)
        .map_err(fail)
}

async fn revise(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    multipart: Multipart,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    let input = read_revise(multipart).await?;
    doc_store::revise(&state.db, &doc_store::documents_dir(), &caller, id, input)
        .await
        .map(Json)
        .map_err(fail)
}

async fn withdraw(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    doc_store::withdraw(&state.db, &caller, id)
        .await
        .map(Json)
        .map_err(fail)
}

#[derive(Deserialize)]
struct RejectBody {
    reason: String,
}

async fn reject(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(body): Json<RejectBody>,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    doc_store::reject(&state.db, &caller, id, &body.reason)
        .await
        .map(Json)
        .map_err(fail)
}

async fn approve_one(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(body): Json<doc_store::ApproveDocument>,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    if access::preparer_refused_on_approve(caller.user.role, "/api/documents/approve")
        || caller.user.role != Some(crate::auth::Role::Approver)
    {
        return Err((StatusCode::FORBIDDEN, "forbidden".into()));
    }
    doc_store::approve_document(&state.db, &doc_store::documents_dir(), &caller, id, body)
        .await
        .map(Json)
        .map_err(fail)
}

async fn approve_pack(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(body): Json<doc_store::ApprovePack>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if access::preparer_refused_on_approve(caller.user.role, "/api/documents/packs/approve")
        || caller.user.role != Some(crate::auth::Role::Approver)
    {
        return Err((StatusCode::FORBIDDEN, "forbidden".into()));
    }
    let documents =
        doc_store::approve_pack(&state.db, &doc_store::documents_dir(), &caller, id, body)
            .await
            .map_err(fail)?;
    Ok(Json(json!({ "documents": documents })))
}

async fn retry_filing(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    doc_store::retry_filing(&state.db, &doc_store::documents_dir(), &caller, id)
        .await
        .map(Json)
        .map_err(fail)
}

async fn recheck_filing(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    doc_store::recheck_filing(&state.db, &doc_store::documents_dir(), &caller, id)
        .await
        .map(Json)
        .map_err(fail)
}

async fn verify(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    multipart: Multipart,
) -> Result<Json<doc_store::VerifyView>, (StatusCode, String)> {
    let bytes = read_verify_file(multipart).await?;
    doc_store::verify_bytes(&state.db, &caller, &bytes)
        .await
        .map(Json)
        .map_err(fail)
}

async fn file_signed(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Query(query): Query<ViewQuery>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let file = doc_store::read_signed(&state.db, &doc_store::documents_dir(), &caller, id)
        .await
        .map_err(fail)?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/pdf".to_string()),
            (
                header::CONTENT_DISPOSITION,
                doc_store::content_disposition(&file.filename, query.view == Some(1)),
            ),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        file.bytes,
    )
        .into_response())
}

async fn add_link(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(body): Json<NewLink>,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    doc_store::add_link(&state.db, &caller, id, body)
        .await
        .map(Json)
        .map_err(fail)
}

#[derive(Deserialize)]
struct ViewQuery {
    view: Option<i64>,
}

async fn file_current(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Query(query): Query<ViewQuery>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    send_file(&state, &caller, id, None, query.view == Some(1)).await
}

async fn file_version(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path((id, version_id)): Path<(i64, i64)>,
    Query(query): Query<ViewQuery>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    send_file(&state, &caller, id, Some(version_id), query.view == Some(1)).await
}

async fn send_file(
    state: &AppState,
    caller: &Caller,
    id: i64,
    version_id: Option<i64>,
    inline: bool,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let file = doc_store::read_file(
        &state.db,
        &doc_store::documents_dir(),
        caller,
        id,
        version_id,
    )
    .await
    .map_err(fail)?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/pdf".to_string()),
            (
                header::CONTENT_DISPOSITION,
                doc_store::content_disposition(&file.filename, inline),
            ),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        file.bytes,
    )
        .into_response())
}

/// No delete action exists. The row stays.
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

async fn read_verify_file(mut multipart: Multipart) -> Result<Vec<u8>, (StatusCode, String)> {
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?
    {
        if field.name().unwrap_or("") == "file" {
            let data = field
                .bytes()
                .await
                .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?;
            return Ok(data.to_vec());
        }
    }
    Err((StatusCode::BAD_REQUEST, "file is required".into()))
}

async fn request_void(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(body): Json<ReasonBody>,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    doc_store::request_void(&state.db, &caller, id, &body.reason)
        .await
        .map(Json)
        .map_err(fail)
}

async fn approve_void(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(body): Json<CodeBody>,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    if access::preparer_refused_on_approve(caller.user.role, "/api/documents/void-approve")
        || caller.user.role != Some(crate::auth::Role::Approver)
    {
        return Err((StatusCode::FORBIDDEN, "forbidden".into()));
    }
    doc_store::approve_void(
        &state.db,
        &doc_store::documents_dir(),
        &caller,
        id,
        &body.code,
    )
    .await
    .map(Json)
    .map_err(fail)
}

async fn reject_void(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(body): Json<ReasonBody>,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    if caller.user.role != Some(crate::auth::Role::Approver) {
        return Err((StatusCode::FORBIDDEN, "forbidden".into()));
    }
    doc_store::reject_void(&state.db, &caller, id, &body.reason)
        .await
        .map(Json)
        .map_err(fail)
}

async fn import_signed(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    multipart: Multipart,
) -> Result<Json<doc_store::DocumentDetail>, (StatusCode, String)> {
    if caller.user.role != Some(crate::auth::Role::Approver) {
        return Err((StatusCode::FORBIDDEN, "forbidden".into()));
    }
    let (upload, code) = read_import(multipart).await?;
    doc_store::import_signed(
        &state.db,
        &doc_store::documents_dir(),
        &caller,
        ImportInput { upload, code },
    )
    .await
    .map(Json)
    .map_err(fail)
}

async fn file_void(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Query(query): Query<ViewQuery>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let file = doc_store::read_void(&state.db, &doc_store::documents_dir(), &caller, id)
        .await
        .map_err(fail)?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/pdf".to_string()),
            (
                header::CONTENT_DISPOSITION,
                doc_store::content_disposition(&file.filename, query.view == Some(1)),
            ),
            (header::CACHE_CONTROL, "private, no-store".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        file.bytes,
    )
        .into_response())
}

async fn read_upload(mut multipart: Multipart) -> Result<UploadInput, (StatusCode, String)> {
    let mut filename = None;
    let mut bytes = None;
    let mut type_id = None;
    let mut description = None;
    let mut document_date = None;
    let mut dividend_pack_id = None;
    let mut pack_description = None;
    let mut dividend_amount = None;
    let mut settlement_method = None;
    let mut replaces_document_id = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            filename = Some(field.file_name().unwrap_or("document.pdf").to_string());
            let data = field
                .bytes()
                .await
                .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?;
            bytes = Some(data.to_vec());
        } else {
            let text = field
                .text()
                .await
                .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?;
            match name.as_str() {
                "type_id" => type_id = text.trim().parse().ok(),
                "description" => description = Some(text),
                "document_date" => document_date = Some(text),
                "dividend_pack_id" => dividend_pack_id = text.trim().parse().ok(),
                "pack_description" => pack_description = Some(text),
                "dividend_amount" => dividend_amount = Some(text),
                "settlement_method" => settlement_method = Some(text),
                "replaces_document_id" => replaces_document_id = text.trim().parse().ok(),
                _ => {}
            }
        }
    }
    Ok(UploadInput {
        filename: filename.ok_or((StatusCode::BAD_REQUEST, "pdf only".into()))?,
        bytes: bytes.ok_or((StatusCode::BAD_REQUEST, "pdf only".into()))?,
        type_id: type_id.ok_or((StatusCode::BAD_REQUEST, "unknown type".into()))?,
        description: description.unwrap_or_default(),
        document_date: document_date.unwrap_or_default(),
        dividend_pack_id,
        pack_description,
        dividend_amount,
        settlement_method,
        replaces_document_id,
    })
}

async fn read_import(
    mut multipart: Multipart,
) -> Result<(UploadInput, String), (StatusCode, String)> {
    let mut filename = None;
    let mut bytes = None;
    let mut type_id = None;
    let mut description = None;
    let mut document_date = None;
    let mut dividend_pack_id = None;
    let mut pack_description = None;
    let mut dividend_amount = None;
    let mut settlement_method = None;
    let mut replaces_document_id = None;
    let mut code = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            filename = Some(field.file_name().unwrap_or("document.pdf").to_string());
            let data = field
                .bytes()
                .await
                .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?;
            bytes = Some(data.to_vec());
        } else {
            let text = field
                .text()
                .await
                .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?;
            match name.as_str() {
                "type_id" => type_id = text.trim().parse().ok(),
                "description" => description = Some(text),
                "document_date" => document_date = Some(text),
                "dividend_pack_id" => dividend_pack_id = text.trim().parse().ok(),
                "pack_description" => pack_description = Some(text),
                "dividend_amount" => dividend_amount = Some(text),
                "settlement_method" => settlement_method = Some(text),
                "replaces_document_id" => replaces_document_id = text.trim().parse().ok(),
                "code" => code = Some(text),
                _ => {}
            }
        }
    }
    let upload = UploadInput {
        filename: filename.ok_or((StatusCode::BAD_REQUEST, "pdf only".into()))?,
        bytes: bytes.ok_or((StatusCode::BAD_REQUEST, "pdf only".into()))?,
        type_id: type_id.ok_or((StatusCode::BAD_REQUEST, "unknown type".into()))?,
        description: description.unwrap_or_default(),
        document_date: document_date.unwrap_or_default(),
        dividend_pack_id,
        pack_description,
        dividend_amount,
        settlement_method,
        replaces_document_id,
    };
    let code = code.unwrap_or_default();
    if code.trim().is_empty() {
        return Err((StatusCode::FORBIDDEN, "step-up refused".into()));
    }
    Ok((upload, code))
}

async fn read_revise(mut multipart: Multipart) -> Result<ReviseInput, (StatusCode, String)> {
    let mut filename = None;
    let mut bytes = None;
    let mut type_id = None;
    let mut description = None;
    let mut document_date = None;
    let mut dividend_pack_id = None;
    let mut pack_description = None;
    let mut dividend_amount = None;
    let mut settlement_method = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?
    {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            filename = Some(field.file_name().unwrap_or("document.pdf").to_string());
            let data = field
                .bytes()
                .await
                .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?;
            bytes = Some(data.to_vec());
        } else {
            let text = field
                .text()
                .await
                .map_err(|_| (StatusCode::BAD_REQUEST, "upload could not be read".into()))?;
            match name.as_str() {
                "type_id" => type_id = text.trim().parse().ok(),
                "description" => description = Some(text),
                "document_date" => document_date = Some(text),
                "dividend_pack_id" => dividend_pack_id = text.trim().parse().ok(),
                "pack_description" => pack_description = Some(text),
                "dividend_amount" => dividend_amount = Some(text),
                "settlement_method" => settlement_method = Some(text),
                _ => {}
            }
        }
    }
    Ok(ReviseInput {
        filename: filename.ok_or((StatusCode::BAD_REQUEST, "pdf only".into()))?,
        bytes: bytes.ok_or((StatusCode::BAD_REQUEST, "pdf only".into()))?,
        type_id,
        description,
        document_date,
        dividend_pack_id,
        pack_description,
        dividend_amount,
        settlement_method,
    })
}

fn fail(err: DocError) -> (StatusCode, String) {
    (err.status, err.message.to_string())
}

fn internal(err: impl std::fmt::Display) -> (StatusCode, String) {
    let _ = err;
    tracing::error!("documents route failed");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
}
