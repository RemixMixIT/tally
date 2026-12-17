//! Document store: upload checks, SHA-256 files, versions, types, packs,
//! withdraw, reject, revise, navigation links, approval, Verify, void, and
//! registering a document that was signed outside Tally.
//!
//! A dividend voucher proposes a journal. One Approve approves the document
//! and that journal together. A void files a VOID copy and, when the document
//! carried an approved journal, reverses it in the same transaction. The signed
//! original is not rewritten. Times are stored in UTC and shown in Europe/London,
//! because the container clock is UTC.

use crate::access::{self, Caller};
use crate::audit_chain::{self, NewApproval, NewAudit};
use crate::auth::Role;
use crate::db::Db;
use crate::mail_safe;
use crate::pdf_sign::{self, SignRequest};
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate};
use chrono_tz::Europe::London;
use libsql::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const MAX_PDF_BYTES: usize = 25 * 1024 * 1024;

pub const FOLDER_RULES: &[&str] = &[
    "Board Minutes/<YYYY>/",
    "Dividends/<YYYY-MM-DD> <short description>/",
    "Management Accounts/<YYYY-MM>/",
    "Director Loan/<YYYY>/",
    "<Name>/<YYYY>/",
];

const DIVIDEND_JOURNAL_TEMPLATE: &str = concat!(
    r#"{"lines":[{"side":"debit","category_setting":"dividends_category_id"},"#,
    r#"{"side":"credit","category_setting":"director_loan_category_id"}],"#,
    r#""amount_field":"dividend_amount_pence","date_field":"document_date","#,
    r#""settlement_methods":["Credited to director's loan","Paid in cash from Tide"]}"#
);

const SETTLEMENTS: &[&str] = &["Credited to director's loan", "Paid in cash from Tide"];

#[derive(Debug)]
pub struct DocError {
    pub status: StatusCode,
    pub message: &'static str,
}

impl DocError {
    pub(crate) fn bad(message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message,
        }
    }
    pub(crate) fn forbidden() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: "forbidden",
        }
    }
    pub(crate) fn not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: "not found",
        }
    }
    pub(crate) fn conflict(message: &'static str) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message,
        }
    }
    pub(crate) fn internal() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "internal error",
        }
    }
    fn step_refused() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: "step-up refused",
        }
    }
}

pub fn documents_dir() -> PathBuf {
    match std::env::var("TALLY_DATA_DIR") {
        Ok(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()).join("documents"),
        _ => PathBuf::from("/app/data/documents"),
    }
}

pub fn display_id(id: i64) -> String {
    format!("D-{id:06}")
}

pub fn journal_display_id(id: i64) -> String {
    format!("J-{id:06}")
}

/// Europe/London wall time with GMT or BST. `utc` is an RFC 3339 timestamp.
pub fn london_display(utc: &str) -> Option<String> {
    let parsed = DateTime::parse_from_rfc3339(utc).ok()?;
    let local = parsed.with_timezone(&London);
    let zone = local.format("%Z").to_string();
    let day = local.format("%d").to_string();
    let day = day.trim_start_matches('0');
    let rest = local.format("%b %Y %H:%M").to_string();
    Some(format!("{day} {rest} {zone}"))
}

pub fn check_size(len: usize) -> Result<(), DocError> {
    if len == 0 {
        return Err(DocError::bad("pdf only"));
    }
    if len > MAX_PDF_BYTES {
        return Err(DocError::bad("file is over the 25 MiB cap"));
    }
    Ok(())
}

/// PDF only, must parse, and must not be encrypted or already signed.
/// Returns the page count when the page objects are visible in the file.
pub fn inspect_pdf(bytes: &[u8]) -> Result<Option<i64>, DocError> {
    check_size(bytes.len())?;
    if !bytes.starts_with(b"%PDF-") {
        return Err(DocError::bad("pdf only"));
    }
    if !pdf_parsed(bytes) {
        return Err(DocError::bad("could not parse pdf"));
    }
    if has_pdf_token(bytes, b"/Encrypt") {
        return Err(DocError::bad("encrypted pdf"));
    }
    if has_pdf_token(bytes, b"/ByteRange") || has_signature(bytes) {
        return Err(DocError::bad("signed pdf"));
    }
    Ok(page_count(bytes))
}

pub fn content_disposition(filename: &str, inline: bool) -> String {
    let kind = if inline { "inline" } else { "attachment" };
    let name = header_filename(filename);
    format!("{kind}; filename=\"{name}\"")
}

pub fn can_open(role: Option<Role>) -> bool {
    matches!(role, Some(Role::Approver | Role::Preparer))
}

#[derive(Debug)]
pub struct UploadInput {
    pub filename: String,
    pub bytes: Vec<u8>,
    pub type_id: i64,
    pub description: String,
    pub document_date: String,
    pub dividend_pack_id: Option<i64>,
    pub pack_description: Option<String>,
    pub dividend_amount: Option<String>,
    pub settlement_method: Option<String>,
    pub replaces_document_id: Option<i64>,
}

#[derive(Debug)]
pub struct ReviseInput {
    pub filename: String,
    pub bytes: Vec<u8>,
    pub type_id: Option<i64>,
    pub description: Option<String>,
    pub document_date: Option<String>,
    pub dividend_pack_id: Option<i64>,
    pub pack_description: Option<String>,
    pub dividend_amount: Option<String>,
    pub settlement_method: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct NewType {
    pub name: String,
    pub folder_rule: String,
    pub proposes_journal: bool,
}

#[derive(Debug, Deserialize)]
pub struct NewPack {
    pub document_date: String,
    pub short_description: String,
}

#[derive(Debug, Deserialize)]
pub struct NewLink {
    pub to_document_id: Option<i64>,
    pub to_journal_id: Option<i64>,
}

#[derive(Serialize)]
pub struct TypeList {
    pub types: Vec<TypeRow>,
    pub folder_rules: &'static [&'static str],
}

#[derive(Serialize)]
pub struct TypeRow {
    pub id: i64,
    pub name: String,
    pub code: String,
    pub folder_rule: String,
    pub proposes_journal: bool,
}

#[derive(Serialize)]
pub struct PackRow {
    pub id: i64,
    pub document_date: String,
    pub short_description: String,
    pub label: String,
}

#[derive(Serialize)]
pub struct Summary {
    pub id: i64,
    pub display_id: String,
    pub status: String,
    pub type_name: Option<String>,
    pub description: Option<String>,
    pub original_filename: Option<String>,
    pub document_date: Option<String>,
    pub uploaded_by: Option<String>,
    pub uploaded_at: Option<String>,
    pub uploaded_at_london: Option<String>,
    pub sha256: Option<String>,
    pub version_id: Option<i64>,
    pub dividend_pack_id: Option<i64>,
    pub filing_status: Option<String>,
    pub filing_flag: Option<String>,
}

#[derive(Serialize)]
pub struct DocumentDetail {
    pub id: i64,
    pub display_id: String,
    pub status: String,
    pub created_at: String,
    pub created_at_london: Option<String>,
    pub current_version_id: Option<i64>,
    pub versions: Vec<VersionJson>,
    pub links: Vec<LinkJson>,
    pub rejection: Option<RejectionJson>,
    pub approval: Option<ApprovalView>,
    pub filing_status: Option<String>,
    pub filing_flag: Option<String>,
    pub replaces_document_id: Option<i64>,
    pub replaces_display_id: Option<String>,
    pub replaced_by: Vec<ReplacementJson>,
    pub carried_journal: Option<CarriedJournal>,
    pub actions: Actions,
}

#[derive(Serialize)]
pub struct ReplacementJson {
    pub id: i64,
    pub display_id: String,
}

#[derive(Serialize)]
pub struct CarriedJournal {
    pub id: i64,
    pub display_id: String,
    pub status: String,
    pub journal_date: String,
}

#[derive(Serialize)]
pub struct ApprovalView {
    pub version_id: i64,
    pub original_sha256: String,
    pub stamped_body_sha256: String,
    pub signed_sha256: String,
    /// SHA-256 of the VOID copy, from the add-only approval row. Empty until a void is approved.
    pub void_copy_sha256: Option<String>,
    pub approver_name: String,
    pub approver_user_id: i64,
    pub auth_method: String,
    pub approved_at_utc: String,
    pub approved_at_london: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveDocument {
    pub code: String,
    pub version_id: i64,
    pub sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackMember {
    pub id: i64,
    pub version_id: i64,
    pub sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovePack {
    pub code: String,
    pub documents: Vec<PackMember>,
}

#[derive(Serialize)]
pub struct VerifyView {
    pub matched: bool,
    pub kind: Option<String>,
    pub sha256: String,
    pub display_id: Option<String>,
    pub type_name: Option<String>,
    pub approver_name: Option<String>,
    pub approved_at_utc: Option<String>,
    pub approved_at_london: Option<String>,
    pub voided: bool,
    pub audit_chain: String,
    pub message: Option<String>,
}

#[derive(Serialize)]
pub struct VersionJson {
    pub id: i64,
    pub version_no: i64,
    pub type_id: i64,
    pub type_name: String,
    pub type_code: String,
    pub description: String,
    pub document_date: String,
    pub original_filename: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub page_count: Option<i64>,
    pub uploaded_by: Option<String>,
    pub uploaded_at: String,
    pub uploaded_at_london: Option<String>,
    pub dividend_pack_id: Option<i64>,
    pub pack_label: Option<String>,
    pub settlement_method: Option<String>,
    pub has_amount: bool,
    pub amount_unmatched: bool,
}

#[derive(Serialize)]
pub struct LinkJson {
    pub id: i64,
    pub to_document_id: Option<i64>,
    pub to_document_display_id: Option<String>,
    pub to_journal_id: Option<i64>,
    pub to_journal_display_id: Option<String>,
    pub created_at: String,
    pub created_at_london: Option<String>,
}

#[derive(Serialize)]
pub struct RejectionJson {
    pub reason: String,
    pub by: String,
    pub at: String,
    pub at_london: Option<String>,
}

#[derive(Serialize)]
pub struct Actions {
    pub withdraw: bool,
    pub reject: bool,
    pub revise: bool,
    pub link: bool,
    pub approve: bool,
    pub retry_filing: bool,
    pub recheck: bool,
    pub request_void: bool,
    pub approve_void: bool,
    pub reject_void: bool,
    pub import_signed: bool,
}

pub struct StoredFile {
    pub bytes: Vec<u8>,
    pub filename: String,
}

pub async fn list_documents(
    db: &Db,
    caller: &Caller,
    status: Option<&str>,
) -> Result<Vec<Summary>, DocError> {
    ensure_role(caller)?;
    if let Some(status) = status {
        if !is_document_status(status) {
            return Err(DocError::bad("unknown status"));
        }
    }
    let sql = "SELECT d.id, d.status, t.name, v.description, v.original_filename, \
               v.document_date, u.username, v.uploaded_at, v.sha256, v.id, v.dividend_pack_id, \
               (SELECT j.state FROM filing_job j WHERE j.document_id = d.id \
                ORDER BY j.id DESC LIMIT 1) \
               FROM document d \
               LEFT JOIN document_version v ON v.id = d.current_version_id \
               LEFT JOIN document_type t ON t.id = v.type_id \
               LEFT JOIN users u ON u.id = v.uploaded_by \
               WHERE (?1 IS NULL OR d.status = ?1) \
               ORDER BY d.id DESC";
    let mut rows = db.conn.query(sql, params![status]).await.map_err(map_sql)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_sql)? {
        let id: i64 = row.get(0).map_err(map_sql)?;
        let status: String = row.get(1).map_err(map_sql)?;
        let type_name: Option<String> = row.get(2).map_err(map_sql)?;
        let description: Option<String> = row.get(3).map_err(map_sql)?;
        let original_filename: Option<String> = row.get(4).map_err(map_sql)?;
        let document_date: Option<String> = row.get(5).map_err(map_sql)?;
        let uploaded_by: Option<String> = row.get(6).map_err(map_sql)?;
        let uploaded_at: Option<String> = row.get(7).map_err(map_sql)?;
        let sha256: Option<String> = row.get(8).map_err(map_sql)?;
        let version_id: Option<i64> = row.get(9).map_err(map_sql)?;
        let dividend_pack_id: Option<i64> = row.get(10).map_err(map_sql)?;
        let filing_status: Option<String> = row.get(11).map_err(map_sql)?;
        out.push(Summary {
            id,
            display_id: display_id(id),
            status,
            type_name,
            description,
            original_filename,
            document_date,
            uploaded_by,
            uploaded_at_london: uploaded_at.as_deref().and_then(london_display),
            uploaded_at,
            sha256,
            version_id,
            dividend_pack_id,
            filing_flag: crate::filing::flag_for(filing_status.as_deref()),
            filing_status,
        });
    }
    Ok(out)
}

pub async fn get_document(db: &Db, caller: &Caller, id: i64) -> Result<DocumentDetail, DocError> {
    ensure_role(caller)?;
    load(db, caller, id).await
}

pub async fn upload(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    input: UploadInput,
) -> Result<DocumentDetail, DocError> {
    ensure_role(caller)?;
    let description = clean_text(&input.description, 500, "description")?;
    let document_date = clean_date(&input.document_date)?;
    let filename = safe_store_name(&input.filename);
    let pages = inspect_pdf(&input.bytes)?;
    let sha = mail_safe::sha256_hex(&input.bytes);
    let kind = load_type(db, input.type_id).await?;
    let (pack_id, amount, settlement) = resolve_pack_and_amount(
        db,
        &kind,
        input.dividend_pack_id,
        input.pack_description.as_deref(),
        input.dividend_amount.as_deref(),
        input.settlement_method.as_deref(),
        None,
    )
    .await?;
    if let Some(replaces) = input.replaces_document_id {
        ensure_replaces(db, replaces).await?;
    }
    let unmatched = match (kind.proposes_journal, amount) {
        (true, Some(pence)) => amount_unmatched(&input.bytes, pence),
        _ => false,
    };
    let path = write_pdf(files_dir, &sha, &input.bytes).await?;
    let storage = path.to_string_lossy().to_string();
    let now = now_utc();

    begin(&db.conn).await?;
    let created = async {
        let pack_id = materialise_pack(&db.conn, caller, pack_id, &document_date, &now).await?;
        db.conn
            .execute(
                "INSERT INTO document (created_by, created_at, status, replaces_document_id) \
                 VALUES (?1, ?2, 'pending', ?3)",
                params![caller.user.id, now.clone(), input.replaces_document_id],
            )
            .await
            .map_err(map_sql)?;
        let doc_id = last_id(&db.conn).await?;
        insert_version(
            &db.conn,
            VersionInsert {
                document_id: doc_id,
                version_no: 1,
                type_id: kind.id,
                description: &description,
                document_date: &document_date,
                pack_id,
                filename: &filename,
                sha: &sha,
                size_bytes: input.bytes.len() as i64,
                pages,
                storage: &storage,
                uploaded_by: caller.user.id,
                uploaded_at: &now,
                amount,
                settlement: settlement.as_deref(),
                unmatched,
            },
        )
        .await?;
        let version_id = last_id(&db.conn).await?;
        let changed = db
            .conn
            .execute(
                "UPDATE document SET current_version_id = ?1 WHERE id = ?2 AND status = 'pending'",
                params![version_id, doc_id],
            )
            .await
            .map_err(map_sql)?;
        if changed != 1 {
            return Err(DocError::conflict("that change is not allowed"));
        }
        if kind.proposes_journal {
            let pence = amount.ok_or_else(|| DocError::bad("amount is not a number of pounds"))?;
            crate::journals::propose_document_journal(
                db,
                caller,
                doc_id,
                version_id,
                &document_date,
                &description,
                pence,
                &now,
            )
            .await
            .map_err(from_journal)?;
        }
        write_event(
            &db.conn,
            caller,
            "upload",
            &display_id(doc_id),
            None,
            json!({
                "version_id": version_id,
                "sha256": sha,
                "type": kind.code,
            }),
            &now,
        )
        .await?;
        Ok(doc_id)
    }
    .await;
    match created {
        Ok(doc_id) => {
            commit(&db.conn).await?;
            load(db, caller, doc_id).await
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

pub async fn revise(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    id: i64,
    input: ReviseInput,
) -> Result<DocumentDetail, DocError> {
    ensure_role(caller)?;
    let filename = safe_store_name(&input.filename);
    let pages = inspect_pdf(&input.bytes)?;
    let sha = mail_safe::sha256_hex(&input.bytes);
    let path = write_pdf(files_dir, &sha, &input.bytes).await?;
    let storage = path.to_string_lossy().to_string();
    let now = now_utc();

    begin(&db.conn).await?;
    let created = async {
        let current = lock_current(&db.conn, id).await?;
        if current.status != "revision_needed" {
            return Err(DocError::conflict(
                "that document is not waiting for a revision",
            ));
        }
        if current.uploaded_by != Some(caller.user.id) {
            return Err(DocError::forbidden());
        }
        let type_id = input.type_id.unwrap_or(current.type_id);
        let kind = load_type(db, type_id).await?;
        let description = match input.description.as_deref() {
            Some(text) => clean_text(text, 500, "description")?,
            None => current.description.clone(),
        };
        let document_date = match input.document_date.as_deref() {
            Some(date) => clean_date(date)?,
            None => current.document_date.clone(),
        };
        let pack_given = input
            .dividend_pack_id
            .or(if input.pack_description.is_some() {
                None
            } else {
                current.dividend_pack_id
            });
        let keep_amount = if input.dividend_amount.is_none() {
            current.dividend_amount_pence
        } else {
            None
        };
        let (pack_id, amount, settlement) = resolve_pack_and_amount(
            db,
            &kind,
            pack_given,
            input.pack_description.as_deref(),
            input.dividend_amount.as_deref(),
            input
                .settlement_method
                .as_deref()
                .or(current.settlement_method.as_deref()),
            keep_amount,
        )
        .await?;
        let pack_id = materialise_pack(&db.conn, caller, pack_id, &document_date, &now).await?;
        let version_no = current.version_no + 1;
        let unmatched = match (kind.proposes_journal, amount) {
            (true, Some(pence)) => amount_unmatched(&input.bytes, pence),
            _ => false,
        };
        insert_version(
            &db.conn,
            VersionInsert {
                document_id: id,
                version_no,
                type_id: kind.id,
                description: &description,
                document_date: &document_date,
                pack_id,
                filename: &filename,
                sha: &sha,
                size_bytes: input.bytes.len() as i64,
                pages,
                storage: &storage,
                uploaded_by: caller.user.id,
                uploaded_at: &now,
                amount,
                settlement: settlement.as_deref(),
                unmatched,
            },
        )
        .await?;
        let version_id = last_id(&db.conn).await?;
        let changed = db
            .conn
            .execute(
                "UPDATE document SET status = 'pending', current_version_id = ?1 \
                 WHERE id = ?2 AND status = 'revision_needed'",
                params![version_id, id],
            )
            .await
            .map_err(map_sql)?;
        if changed != 1 {
            return Err(DocError::conflict("that change is not allowed"));
        }
        crate::journals::close_document_journal(
            db,
            caller,
            current.version_id,
            "rejected",
            None,
            &now,
        )
        .await
        .map_err(from_journal)?;
        if kind.proposes_journal {
            let pence = amount.ok_or_else(|| DocError::bad("amount is not a number of pounds"))?;
            crate::journals::propose_document_journal(
                db,
                caller,
                id,
                version_id,
                &document_date,
                &description,
                pence,
                &now,
            )
            .await
            .map_err(from_journal)?;
        }
        write_event(
            &db.conn,
            caller,
            "revise",
            &display_id(id),
            None,
            json!({
                "version_id": version_id,
                "sha256": sha,
                "type": kind.code,
            }),
            &now,
        )
        .await?;
        Ok(id)
    }
    .await;
    match created {
        Ok(doc_id) => {
            commit(&db.conn).await?;
            load(db, caller, doc_id).await
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

pub async fn withdraw(db: &Db, caller: &Caller, id: i64) -> Result<DocumentDetail, DocError> {
    ensure_role(caller)?;
    let now = now_utc();
    begin(&db.conn).await?;
    let result = async {
        let current = lock_current(&db.conn, id).await?;
        if current.status != "pending" {
            return Err(DocError::conflict("that document is not pending"));
        }
        if !may_withdraw(caller, current.uploaded_by) {
            return Err(DocError::forbidden());
        }
        let changed = db
            .conn
            .execute(
                "UPDATE document SET status = 'withdrawn' WHERE id = ?1 AND status = 'pending'",
                params![id],
            )
            .await
            .map_err(map_sql)?;
        if changed != 1 {
            return Err(DocError::conflict("that change is not allowed"));
        }
        crate::journals::close_document_journal(
            db,
            caller,
            current.version_id,
            "withdrawn",
            None,
            &now,
        )
        .await
        .map_err(from_journal)?;
        write_event(
            &db.conn,
            caller,
            "withdraw",
            &display_id(id),
            None,
            json!({ "version_id": current.version_id }),
            &now,
        )
        .await?;
        Ok(id)
    }
    .await;
    match result {
        Ok(doc_id) => {
            commit(&db.conn).await?;
            load(db, caller, doc_id).await
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

pub async fn reject(
    db: &Db,
    caller: &Caller,
    id: i64,
    reason: &str,
) -> Result<DocumentDetail, DocError> {
    ensure_role(caller)?;
    if caller.user.role != Some(Role::Approver) {
        return Err(DocError::forbidden());
    }
    let reason = clean_text(reason, 500, "reason")?;
    let now = now_utc();
    begin(&db.conn).await?;
    let result = async {
        let current = lock_current(&db.conn, id).await?;
        if current.status != "pending" {
            return Err(DocError::conflict("that document is not pending"));
        }
        let changed = db
            .conn
            .execute(
                "UPDATE document SET status = 'revision_needed' WHERE id = ?1 AND status = 'pending'",
                params![id],
            )
            .await
            .map_err(map_sql)?;
        if changed != 1 {
            return Err(DocError::conflict("that change is not allowed"));
        }
        crate::journals::close_document_journal(
            db,
            caller,
            current.version_id,
            "rejected",
            Some(&reason),
            &now,
        )
        .await
        .map_err(from_journal)?;
        write_event(
            &db.conn,
            caller,
            "reject",
            &display_id(id),
            Some(reason.clone()),
            json!({ "version_id": current.version_id }),
            &now,
        )
        .await?;
        Ok(id)
    }
    .await;
    match result {
        Ok(doc_id) => {
            commit(&db.conn).await?;
            load(db, caller, doc_id).await
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

pub async fn add_link(
    db: &Db,
    caller: &Caller,
    id: i64,
    link: NewLink,
) -> Result<DocumentDetail, DocError> {
    ensure_role(caller)?;
    match (link.to_document_id, link.to_journal_id) {
        (Some(to), None) if to != id => {}
        (None, Some(_)) => {}
        (Some(to), None) if to == id => {
            return Err(DocError::bad("a document cannot link to itself"))
        }
        _ => return Err(DocError::bad("link to a document or a journal")),
    }
    let now = now_utc();
    begin(&db.conn).await?;
    let result = async {
        let current = lock_current(&db.conn, id).await?;
        let _ = current;
        if let Some(to) = link.to_document_id {
            let mut rows = db
                .conn
                .query("SELECT 1 FROM document WHERE id = ?1", params![to])
                .await
                .map_err(map_sql)?;
            if rows.next().await.map_err(map_sql)?.is_none() {
                return Err(DocError::not_found());
            }
        }
        if let Some(to) = link.to_journal_id {
            let mut rows = db
                .conn
                .query("SELECT 1 FROM journal WHERE id = ?1", params![to])
                .await
                .map_err(map_sql)?;
            if rows.next().await.map_err(map_sql)?.is_none() {
                return Err(DocError::not_found());
            }
        }
        db.conn
            .execute(
                "INSERT INTO document_link (from_document_id, to_document_id, to_journal_id, created_by, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    id,
                    link.to_document_id,
                    link.to_journal_id,
                    caller.user.id,
                    now.clone()
                ],
            )
            .await
            .map_err(map_sql)?;
        write_event(
            &db.conn,
            caller,
            "link",
            &display_id(id),
            None,
            json!({
                "to_document_id": link.to_document_id,
                "to_journal_id": link.to_journal_id,
            }),
            &now,
        )
        .await?;
        Ok(id)
    }
    .await;
    match result {
        Ok(doc_id) => {
            commit(&db.conn).await?;
            load(db, caller, doc_id).await
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

pub async fn list_types(db: &Db, caller: &Caller) -> Result<TypeList, DocError> {
    ensure_role(caller)?;
    Ok(TypeList {
        types: query_types(db).await?,
        folder_rules: FOLDER_RULES,
    })
}

pub async fn add_type(db: &Db, caller: &Caller, input: NewType) -> Result<TypeList, DocError> {
    ensure_role(caller)?;
    let name = clean_text(&input.name, 80, "type name")?;
    let folder_rule = folder_for(&input.folder_rule, &name)?;
    let code = code_from_name(&name);
    if code.is_empty() {
        return Err(DocError::bad("type name is empty"));
    }
    let template = if input.proposes_journal {
        Some(DIVIDEND_JOURNAL_TEMPLATE.to_string())
    } else {
        None
    };
    let proposes = if input.proposes_journal { 1 } else { 0 };
    let now = now_utc();
    begin(&db.conn).await?;
    let result = async {
        db.conn
            .execute(
                "INSERT INTO document_type (name, code, folder_rule, proposes_journal, journal_template, created_by, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![name.clone(), code.clone(), folder_rule, proposes, template, caller.user.id, now.clone()],
            )
            .await
            .map_err(map_sql)?;
        write_event(
            &db.conn,
            caller,
            "type_added",
            &code,
            None,
            json!({ "name": name }),
            &now,
        )
        .await?;
        Ok(())
    }
    .await;
    match result {
        Ok(()) => {
            commit(&db.conn).await?;
            list_types(db, caller).await
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

pub async fn list_packs(db: &Db, caller: &Caller) -> Result<Vec<PackRow>, DocError> {
    ensure_role(caller)?;
    query_packs(db).await
}

pub async fn add_pack(db: &Db, caller: &Caller, input: NewPack) -> Result<PackRow, DocError> {
    ensure_role(caller)?;
    let document_date = clean_date(&input.document_date)?;
    let short_description = clean_text(&input.short_description, 120, "short description")?;
    let now = now_utc();
    begin(&db.conn).await?;
    let result = async {
        let id = insert_pack(&db.conn, caller, &document_date, &short_description, &now).await?;
        write_event(
            &db.conn,
            caller,
            "pack_added",
            &format!("pack:{id}"),
            None,
            json!({ "document_date": document_date }),
            &now,
        )
        .await?;
        Ok(id)
    }
    .await;
    match result {
        Ok(id) => {
            commit(&db.conn).await?;
            let packs = query_packs(db).await?;
            packs
                .into_iter()
                .find(|p| p.id == id)
                .ok_or_else(DocError::internal)
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

pub async fn read_file(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    id: i64,
    version_id: Option<i64>,
) -> Result<StoredFile, DocError> {
    ensure_role(caller)?;
    let sql = match version_id {
        Some(_) => {
            "SELECT storage_path, original_filename FROM document_version \
             WHERE document_id = ?1 AND id = ?2"
        }
        None => {
            "SELECT v.storage_path, v.original_filename FROM document d \
             JOIN document_version v ON v.id = d.current_version_id \
             WHERE d.id = ?1 AND (?2 IS NULL OR v.id = ?2)"
        }
    };
    let mut rows = db
        .conn
        .query(sql, params![id, version_id])
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Err(DocError::not_found());
    };
    let storage: String = row.get(0).map_err(map_sql)?;
    let filename: String = row.get(1).map_err(map_sql)?;
    let path = PathBuf::from(&storage);
    let root = tokio::fs::canonicalize(files_dir)
        .await
        .map_err(|_| DocError::not_found())?;
    let file = tokio::fs::canonicalize(&path)
        .await
        .map_err(|_| DocError::not_found())?;
    if !file.starts_with(&root) {
        tracing::error!("document file path is outside the store");
        return Err(DocError::not_found());
    }
    let bytes = tokio::fs::read(&file)
        .await
        .map_err(|_| DocError::not_found())?;
    Ok(StoredFile { bytes, filename })
}

fn ensure_role(caller: &Caller) -> Result<(), DocError> {
    if can_open(caller.user.role) {
        Ok(())
    } else {
        Err(DocError::forbidden())
    }
}

fn may_withdraw(caller: &Caller, uploaded_by: Option<i64>) -> bool {
    match caller.user.role {
        Some(Role::Preparer) => true,
        Some(Role::Approver) => uploaded_by == Some(caller.user.id),
        None => false,
    }
}

fn is_document_status(status: &str) -> bool {
    matches!(
        status,
        "pending" | "approved" | "withdrawn" | "revision_needed" | "void_requested" | "voided"
            | "signed_outside"
    )
}

struct TypeKind {
    id: i64,
    code: String,
    proposes_journal: bool,
}

async fn load_type(db: &Db, id: i64) -> Result<TypeKind, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, code, proposes_journal, retired_at FROM document_type WHERE id = ?1",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Err(DocError::bad("unknown type"));
    };
    let id: i64 = row.get(0).map_err(map_sql)?;
    let code: String = row.get(1).map_err(map_sql)?;
    let proposes: i64 = row.get(2).map_err(map_sql)?;
    let retired: Option<String> = row.get(3).map_err(map_sql)?;
    if retired.is_some() {
        return Err(DocError::bad("unknown type"));
    }
    Ok(TypeKind {
        id,
        code,
        proposes_journal: proposes != 0,
    })
}

enum PackChoice {
    None,
    Existing(i64),
    Create(String),
}

async fn resolve_pack_and_amount(
    db: &Db,
    kind: &TypeKind,
    pack_id: Option<i64>,
    pack_description: Option<&str>,
    amount_raw: Option<&str>,
    settlement_raw: Option<&str>,
    keep_amount: Option<i64>,
) -> Result<(PackChoice, Option<i64>, Option<String>), DocError> {
    let description = match pack_description.map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => Some(clean_text(text, 120, "short description")?),
        None => None,
    };
    if pack_id.is_some() && description.is_some() {
        return Err(DocError::bad("choose a pack or a new pack description"));
    }
    let pack = if let Some(id) = pack_id {
        let mut rows = db
            .conn
            .query("SELECT 1 FROM dividend_pack WHERE id = ?1", params![id])
            .await
            .map_err(map_sql)?;
        if rows.next().await.map_err(map_sql)?.is_none() {
            return Err(DocError::bad("unknown pack"));
        }
        PackChoice::Existing(id)
    } else if let Some(desc) = description {
        PackChoice::Create(desc)
    } else {
        PackChoice::None
    };
    if kind.proposes_journal {
        if matches!(pack, PackChoice::None) {
            return Err(DocError::bad("a dividend voucher needs a pack"));
        }
        let amount = if let Some(amount_raw) = amount_raw {
            pounds_to_pence(amount_raw)?
        } else {
            keep_amount.ok_or_else(|| DocError::bad("amount is not a number of pounds"))?
        };
        let settlement = settlement_raw
            .map(str::trim)
            .filter(|s| SETTLEMENTS.contains(s))
            .ok_or_else(|| DocError::bad("choose how the dividend is settled"))?;
        Ok((pack, Some(amount), Some(settlement.to_string())))
    } else if amount_raw.map(str::trim).is_some_and(|s| !s.is_empty())
        || settlement_raw.map(str::trim).is_some_and(|s| !s.is_empty())
    {
        Err(DocError::bad("this type does not take an amount"))
    } else {
        Ok((pack, None, None))
    }
}

struct VersionInsert<'a> {
    document_id: i64,
    version_no: i64,
    type_id: i64,
    description: &'a str,
    document_date: &'a str,
    pack_id: Option<i64>,
    filename: &'a str,
    sha: &'a str,
    size_bytes: i64,
    pages: Option<i64>,
    storage: &'a str,
    uploaded_by: i64,
    uploaded_at: &'a str,
    amount: Option<i64>,
    settlement: Option<&'a str>,
    unmatched: bool,
}

async fn insert_version(conn: &libsql::Connection, row: VersionInsert<'_>) -> Result<(), DocError> {
    conn.execute(
        "INSERT INTO document_version (
            document_id, version_no, type_id, description, document_date,
            dividend_pack_id, original_filename, sha256, size_bytes, page_count,
            storage_path, uploaded_by, uploaded_at, dividend_amount_pence, settlement_method,
            amount_unmatched
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            row.document_id,
            row.version_no,
            row.type_id,
            row.description,
            row.document_date,
            row.pack_id,
            row.filename,
            row.sha,
            row.size_bytes,
            row.pages,
            row.storage,
            row.uploaded_by,
            row.uploaded_at,
            row.amount,
            row.settlement,
            if row.unmatched { 1 } else { 0 },
        ],
    )
    .await
    .map_err(map_sql)?;
    Ok(())
}

async fn materialise_pack(
    conn: &libsql::Connection,
    caller: &Caller,
    pack: PackChoice,
    document_date: &str,
    now: &str,
) -> Result<Option<i64>, DocError> {
    Ok(match pack {
        PackChoice::Existing(id) => Some(id),
        PackChoice::Create(desc) => {
            Some(insert_pack(conn, caller, document_date, &desc, now).await?)
        }
        PackChoice::None => None,
    })
}

async fn insert_pack(
    conn: &libsql::Connection,
    caller: &Caller,
    document_date: &str,
    short_description: &str,
    now: &str,
) -> Result<i64, DocError> {
    conn.execute(
        "INSERT INTO dividend_pack (document_date, short_description, created_by, created_at) \
         VALUES (?1, ?2, ?3, ?4)",
        params![document_date, short_description, caller.user.id, now],
    )
    .await
    .map_err(map_sql)?;
    last_id(conn).await
}

struct Current {
    status: String,
    version_id: i64,
    version_no: i64,
    type_id: i64,
    description: String,
    document_date: String,
    dividend_pack_id: Option<i64>,
    uploaded_by: Option<i64>,
    dividend_amount_pence: Option<i64>,
    settlement_method: Option<String>,
}

async fn lock_current(conn: &libsql::Connection, id: i64) -> Result<Current, DocError> {
    let mut rows = conn
        .query(
            "SELECT d.status, v.id, v.version_no, v.type_id, v.description, v.document_date, \
                    v.dividend_pack_id, v.uploaded_by, v.dividend_amount_pence, v.settlement_method \
             FROM document d \
             JOIN document_version v ON v.id = d.current_version_id \
             WHERE d.id = ?1",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Err(DocError::not_found());
    };
    Ok(Current {
        status: row.get(0).map_err(map_sql)?,
        version_id: row.get(1).map_err(map_sql)?,
        version_no: row.get(2).map_err(map_sql)?,
        type_id: row.get(3).map_err(map_sql)?,
        description: row.get(4).map_err(map_sql)?,
        document_date: row.get(5).map_err(map_sql)?,
        dividend_pack_id: row.get(6).map_err(map_sql)?,
        uploaded_by: row.get(7).map_err(map_sql)?,
        dividend_amount_pence: row.get(8).map_err(map_sql)?,
        settlement_method: row.get(9).map_err(map_sql)?,
    })
}

async fn load(db: &Db, caller: &Caller, id: i64) -> Result<DocumentDetail, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, status, created_at, current_version_id, replaces_document_id \
             FROM document WHERE id = ?1",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Err(DocError::not_found());
    };
    let id: i64 = row.get(0).map_err(map_sql)?;
    let status: String = row.get(1).map_err(map_sql)?;
    let created_at: String = row.get(2).map_err(map_sql)?;
    let current_version_id: Option<i64> = row.get(3).map_err(map_sql)?;
    let replaces_document_id: Option<i64> = row.get(4).map_err(map_sql)?;
    let versions = load_versions(db, id).await?;
    let current = versions.iter().find(|v| Some(v.id) == current_version_id);
    let uploaded_by_id = current_uploaded_by(db, current_version_id).await?;
    let filing = crate::filing::view(&db.conn, id, &status).await?;
    let approver = caller.user.role == Some(Role::Approver);
    let staff = matches!(caller.user.role, Some(Role::Approver | Role::Preparer));
    let actions = Actions {
        withdraw: status == "pending" && may_withdraw(caller, uploaded_by_id),
        reject: status == "pending" && approver,
        revise: status == "revision_needed" && uploaded_by_id == Some(caller.user.id),
        link: true,
        approve: status == "pending" && approver,
        retry_filing: filing.retry,
        recheck: filing.recheck,
        request_void: status == "approved" && staff,
        approve_void: status == "void_requested" && approver,
        reject_void: status == "void_requested" && approver,
        import_signed: approver,
    };
    let _ = current;
    Ok(DocumentDetail {
        display_id: display_id(id),
        id,
        status,
        created_at_london: london_display(&created_at),
        created_at,
        current_version_id,
        versions,
        links: load_links(db, id).await?,
        rejection: load_rejection(db, &display_id(id)).await?,
        approval: load_approval(db, id).await?,
        filing_flag: filing.flag,
        filing_status: filing.status,
        replaces_display_id: replaces_document_id.map(display_id),
        replaces_document_id,
        replaced_by: load_replacements(db, id).await?,
        carried_journal: load_carried(db, current_version_id).await?,
        actions,
    })
}

async fn current_uploaded_by(db: &Db, version_id: Option<i64>) -> Result<Option<i64>, DocError> {
    let Some(version_id) = version_id else {
        return Ok(None);
    };
    let mut rows = db
        .conn
        .query(
            "SELECT uploaded_by FROM document_version WHERE id = ?1",
            params![version_id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Ok(None);
    };
    Ok(row.get(0).map_err(map_sql)?)
}

async fn load_versions(db: &Db, id: i64) -> Result<Vec<VersionJson>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT v.id, v.version_no, v.type_id, t.name, t.code, v.description, v.document_date, \
                    v.original_filename, v.sha256, v.size_bytes, v.page_count, u.username, v.uploaded_at, \
                    v.dividend_pack_id, p.document_date, p.short_description, v.settlement_method, \
                    v.dividend_amount_pence, v.amount_unmatched \
             FROM document_version v \
             JOIN document_type t ON t.id = v.type_id \
             LEFT JOIN dividend_pack p ON p.id = v.dividend_pack_id \
             LEFT JOIN users u ON u.id = v.uploaded_by \
             WHERE v.document_id = ?1 \
             ORDER BY v.version_no",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_sql)? {
        let pack_date: Option<String> = row.get(14).map_err(map_sql)?;
        let pack_desc: Option<String> = row.get(15).map_err(map_sql)?;
        let pack_label = match (pack_date, pack_desc) {
            (Some(date), Some(desc)) => Some(format!("{date} {desc}")),
            _ => None,
        };
        let uploaded_at: String = row.get(12).map_err(map_sql)?;
        let amount: Option<i64> = row.get(17).map_err(map_sql)?;
        let unmatched: i64 = row.get(18).map_err(map_sql)?;
        out.push(VersionJson {
            id: row.get(0).map_err(map_sql)?,
            version_no: row.get(1).map_err(map_sql)?,
            type_id: row.get(2).map_err(map_sql)?,
            type_name: row.get(3).map_err(map_sql)?,
            type_code: row.get(4).map_err(map_sql)?,
            description: row.get(5).map_err(map_sql)?,
            document_date: row.get(6).map_err(map_sql)?,
            original_filename: row.get(7).map_err(map_sql)?,
            sha256: row.get(8).map_err(map_sql)?,
            size_bytes: row.get(9).map_err(map_sql)?,
            page_count: row.get(10).map_err(map_sql)?,
            uploaded_by: row.get(11).map_err(map_sql)?,
            uploaded_at_london: london_display(&uploaded_at),
            uploaded_at,
            dividend_pack_id: row.get(13).map_err(map_sql)?,
            pack_label,
            settlement_method: row.get(16).map_err(map_sql)?,
            has_amount: amount.is_some(),
            amount_unmatched: unmatched == 1,
        });
    }
    Ok(out)
}

async fn load_links(db: &Db, id: i64) -> Result<Vec<LinkJson>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, to_document_id, to_journal_id, created_at FROM document_link \
             WHERE from_document_id = ?1 ORDER BY id",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_sql)? {
        let to_document_id: Option<i64> = row.get(1).map_err(map_sql)?;
        let to_journal_id: Option<i64> = row.get(2).map_err(map_sql)?;
        let created_at: String = row.get(3).map_err(map_sql)?;
        out.push(LinkJson {
            id: row.get(0).map_err(map_sql)?,
            to_document_display_id: to_document_id.map(display_id),
            to_document_id,
            to_journal_display_id: to_journal_id.map(journal_display_id),
            to_journal_id,
            created_at_london: london_display(&created_at),
            created_at,
        });
    }
    Ok(out)
}

async fn load_rejection(db: &Db, target: &str) -> Result<Option<RejectionJson>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT reason, actor_name, at_utc FROM audit_event \
             WHERE event_type = 'reject' AND target = ?1 \
             ORDER BY seq DESC LIMIT 1",
            params![target],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Ok(None);
    };
    let reason: Option<String> = row.get(0).map_err(map_sql)?;
    let by: String = row.get(1).map_err(map_sql)?;
    let at: String = row.get(2).map_err(map_sql)?;
    Ok(Some(RejectionJson {
        reason: reason.unwrap_or_default(),
        by,
        at_london: london_display(&at),
        at,
    }))
}

async fn query_types(db: &Db) -> Result<Vec<TypeRow>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, name, code, folder_rule, proposes_journal FROM document_type \
             WHERE retired_at IS NULL ORDER BY id",
            (),
        )
        .await
        .map_err(map_sql)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_sql)? {
        let proposes: i64 = row.get(4).map_err(map_sql)?;
        out.push(TypeRow {
            id: row.get(0).map_err(map_sql)?,
            name: row.get(1).map_err(map_sql)?,
            code: row.get(2).map_err(map_sql)?,
            folder_rule: row.get(3).map_err(map_sql)?,
            proposes_journal: proposes != 0,
        });
    }
    Ok(out)
}

async fn query_packs(db: &Db) -> Result<Vec<PackRow>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, document_date, short_description FROM dividend_pack ORDER BY id DESC",
            (),
        )
        .await
        .map_err(map_sql)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_sql)? {
        let document_date: String = row.get(1).map_err(map_sql)?;
        let short_description: String = row.get(2).map_err(map_sql)?;
        out.push(PackRow {
            id: row.get(0).map_err(map_sql)?,
            label: format!("{document_date} {short_description}"),
            document_date,
            short_description,
        });
    }
    Ok(out)
}

async fn write_event(
    conn: &libsql::Connection,
    caller: &Caller,
    event_type: &str,
    target: &str,
    reason: Option<String>,
    detail: Value,
    now: &str,
) -> Result<(), DocError> {
    audit_chain::write_audit(
        conn,
        NewAudit {
            event_type: event_type.to_string(),
            actor_user_id: Some(caller.user.id),
            actor_name: caller.user.username.clone(),
            target: Some(target.to_string()),
            reason,
            detail: Some(detail.to_string()),
            at_utc: now.to_string(),
        },
    )
    .await
    .map_err(|err| {
        tracing::error!("audit write failed: {err:#}");
        DocError::internal()
    })?;
    Ok(())
}

async fn write_pdf(dir: &Path, sha: &str, bytes: &[u8]) -> Result<PathBuf, DocError> {
    tokio::fs::create_dir_all(dir).await.map_err(|err| {
        tracing::error!("document dir: {err}");
        DocError::internal()
    })?;
    let path = dir.join(format!("{sha}.pdf"));
    if tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Ok(path);
    }
    let tmp = dir.join(format!("{sha}.pdf.part"));
    tokio::fs::write(&tmp, bytes).await.map_err(|err| {
        tracing::error!("document write: {err}");
        DocError::internal()
    })?;
    tokio::fs::rename(&tmp, &path).await.map_err(|err| {
        tracing::error!("document rename: {err}");
        DocError::internal()
    })?;
    Ok(path)
}

async fn begin(conn: &libsql::Connection) -> Result<(), DocError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .await
        .map_err(map_sql)?;
    Ok(())
}

async fn commit(conn: &libsql::Connection) -> Result<(), DocError> {
    conn.execute_batch("COMMIT").await.map_err(map_sql)?;
    Ok(())
}

async fn rollback(conn: &libsql::Connection) {
    let _ = conn.execute_batch("ROLLBACK").await;
}

async fn last_id(conn: &libsql::Connection) -> Result<i64, DocError> {
    let mut rows = conn
        .query("SELECT last_insert_rowid()", ())
        .await
        .map_err(map_sql)?;
    let row = rows
        .next()
        .await
        .map_err(map_sql)?
        .ok_or_else(DocError::internal)?;
    row.get(0).map_err(map_sql)
}

fn now_utc() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn clean_text(raw: &str, max: usize, label: &'static str) -> Result<String, DocError> {
    let text = raw.trim();
    if text.is_empty() || text.chars().any(|c| c.is_control()) || text.chars().count() > max {
        let message = match label {
            "description" => "description is required",
            "reason" => "a reason is required",
            "type name" => "type name is required",
            "short description" => "short description is required",
            _ => "that text is not allowed",
        };
        return Err(DocError::bad(message));
    }
    Ok(text.to_string())
}

fn clean_date(raw: &str) -> Result<String, DocError> {
    let text = raw.trim();
    if NaiveDate::parse_from_str(text, "%Y-%m-%d").is_err() {
        return Err(DocError::bad("document date must be YYYY-MM-DD"));
    }
    Ok(text.to_string())
}

fn pounds_to_pence(raw: &str) -> Result<i64, DocError> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('-') || s.starts_with('+') {
        return Err(DocError::bad("amount is not a number of pounds"));
    }
    let (whole, frac) = match s.split_once('.') {
        Some((whole, frac)) => (whole, frac),
        None => (s, ""),
    };
    if whole.is_empty()
        || !whole.chars().all(|c| c.is_ascii_digit())
        || frac.len() > 2
        || !frac.chars().all(|c| c.is_ascii_digit())
    {
        return Err(DocError::bad("amount is not a number of pounds"));
    }
    let pounds: i64 = whole
        .parse()
        .map_err(|_| DocError::bad("amount is not a number of pounds"))?;
    let frac_padded = format!("{frac:0<2}");
    let pence: i64 = frac_padded[..2]
        .parse()
        .map_err(|_| DocError::bad("amount is not a number of pounds"))?;
    let total = pounds
        .checked_mul(100)
        .and_then(|n| n.checked_add(pence))
        .ok_or_else(|| DocError::bad("amount is not a number of pounds"))?;
    if total <= 0 {
        return Err(DocError::bad("amount is not a number of pounds"));
    }
    Ok(total)
}

fn folder_for(rule: &str, name: &str) -> Result<String, DocError> {
    if !FOLDER_RULES.contains(&rule) {
        return Err(DocError::bad("folder rule is not one of the templates"));
    }
    if rule == "<Name>/<YYYY>/" {
        let clean = folder_name(name)?;
        Ok(format!("{clean}/<YYYY>/"))
    } else {
        Ok(rule.to_string())
    }
}

fn folder_name(name: &str) -> Result<String, DocError> {
    let mut out = String::new();
    for c in name.chars() {
        if matches!(c, '"' | '*' | ':' | '<' | '>' | '?' | '/' | '\\' | '|') {
            continue;
        }
        out.push(c);
    }
    let out = out.trim().to_string();
    if out.is_empty() {
        Err(DocError::bad("type name is required"))
    } else {
        Ok(out)
    }
}

fn code_from_name(name: &str) -> String {
    let mut out = String::new();
    let mut prev_us = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us && !out.is_empty() {
            out.push('_');
            prev_us = true;
        }
    }
    out.trim_matches('_').to_string()
}

fn safe_store_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut out = String::new();
    for c in base.chars() {
        if c.is_control() || matches!(c, '"' | '\\' | ';') {
            continue;
        }
        out.push(c);
        if out.chars().count() >= 180 {
            break;
        }
    }
    let out = out.trim().to_string();
    if out.is_empty() {
        "document.pdf".into()
    } else {
        out
    }
}

fn header_filename(name: &str) -> String {
    let stored = safe_store_name(name);
    let ascii: String = stored
        .chars()
        .filter(|c| c.is_ascii() && !c.is_control() && *c != '"' && *c != '\\')
        .collect();
    if ascii.is_empty() {
        "document.pdf".into()
    } else {
        ascii
    }
}

fn pdf_parsed(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    text.contains("startxref")
        && text.contains("%%EOF")
        && (text.contains("endobj") || text.contains("endstream"))
}

fn has_pdf_token(bytes: &[u8], token: &[u8]) -> bool {
    bytes.windows(token.len()).enumerate().any(|(i, window)| {
        if window != token {
            return false;
        }
        !matches!(
            bytes.get(i + token.len()).copied(),
            Some(b) if b.is_ascii_alphanumeric()
        )
    })
}

fn has_signature(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    text.contains("/Type /Sig") || text.contains("/Type/Sig")
}

fn page_count(bytes: &[u8]) -> Option<i64> {
    let text = String::from_utf8_lossy(bytes);
    let mut count = 0i64;
    let mut rest = text.as_ref();
    while let Some(index) = rest.find("/Type") {
        let after = rest[index + 5..].trim_start();
        if after.starts_with("/Pages") {
        } else if after.starts_with("/Page") {
            count += 1;
        }
        rest = &rest[index + 5..];
    }
    if count > 0 {
        Some(count)
    } else {
        None
    }
}

struct ApprovalSource {
    id: i64,
    status: String,
    version_id: i64,
    version_no: i64,
    type_name: String,
    description: String,
    document_date: String,
    original_filename: String,
    sha256: String,
    storage_path: String,
    uploaded_by: String,
    uploaded_at: String,
    pack_id: Option<i64>,
}

struct PreparedApproval {
    source: ApprovalSource,
    original_sha: String,
    stamped_sha: String,
    signed_sha: String,
    signed: Vec<u8>,
    storage: String,
}

struct VerifyHit {
    kind: String,
    id: i64,
    status: String,
    type_name: String,
    approver_name: Option<String>,
    approved_at_utc: Option<String>,
}

pub async fn approve_document(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    id: i64,
    input: ApproveDocument,
) -> Result<DocumentDetail, DocError> {
    ensure_approver(caller)?;
    let at = now_utc();
    let mut prepared =
        vec![prepare_one(db, caller, id, &input.sha256, input.version_id, None, &at).await?];
    let step = require_step(db, caller, &input.code).await?;
    write_signed(files_dir, &mut prepared).await?;
    store_approvals(db, files_dir, caller, prepared, &step, &at, None).await?;
    load(db, caller, id).await
}

pub async fn approve_pack(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    pack_id: i64,
    input: ApprovePack,
) -> Result<Vec<DocumentDetail>, DocError> {
    ensure_approver(caller)?;
    let pending = pending_in_pack(db, pack_id).await?;
    if pending.is_empty() {
        return Err(DocError::conflict("nothing to approve"));
    }
    let mut requested: Vec<i64> = input.documents.iter().map(|member| member.id).collect();
    requested.sort_unstable();
    let unique = requested.len() == input.documents.len()
        && requested.windows(2).all(|pair| pair[0] != pair[1]);
    if !unique || requested != pending {
        return Err(DocError::conflict("the pack does not match"));
    }
    let at = now_utc();
    let mut prepared = Vec::with_capacity(input.documents.len());
    for member in &input.documents {
        prepared.push(
            prepare_one(
                db,
                caller,
                member.id,
                &member.sha256,
                member.version_id,
                Some(pack_id),
                &at,
            )
            .await?,
        );
    }
    let step = require_step(db, caller, &input.code).await?;
    let ids: Vec<i64> = prepared.iter().map(|item| item.source.id).collect();
    write_signed(files_dir, &mut prepared).await?;
    store_approvals(db, files_dir, caller, prepared, &step, &at, Some(pack_id)).await?;
    let mut details = Vec::with_capacity(ids.len());
    for id in ids {
        details.push(load(db, caller, id).await?);
    }
    Ok(details)
}

pub async fn verify_bytes(db: &Db, caller: &Caller, bytes: &[u8]) -> Result<VerifyView, DocError> {
    ensure_role(caller)?;
    check_size(bytes.len())?;
    let sha = mail_safe::sha256_hex(bytes);
    let chain = audit_chain::check_and_record(&db.conn)
        .await
        .map_err(|_| DocError::internal())?;
    let intact = chain.intact();
    let hit = find_hit(db, &sha).await?;
    let view = VerifyView {
        matched: hit.is_some(),
        kind: hit.as_ref().map(|item| item.kind.clone()),
        sha256: sha.clone(),
        display_id: hit.as_ref().map(|item| display_id(item.id)),
        type_name: hit.as_ref().map(|item| item.type_name.clone()),
        approver_name: hit.as_ref().and_then(|item| item.approver_name.clone()),
        approved_at_london: hit
            .as_ref()
            .and_then(|item| item.approved_at_utc.as_deref().and_then(london_display)),
        approved_at_utc: hit.as_ref().and_then(|item| item.approved_at_utc.clone()),
        voided: hit
            .as_ref()
            .is_some_and(|item| item.kind == "void" || item.status == "voided"),
        audit_chain: if intact { "ok" } else { "broken" }.to_string(),
        message: if intact {
            None
        } else {
            Some("Audit chain broken".to_string())
        },
    };
    let now = now_utc();
    begin(&db.conn).await?;
    let recorded = write_event(
        &db.conn,
        caller,
        "verify",
        view.display_id.as_deref().unwrap_or("verify"),
        None,
        json!({
            "sha256": sha,
            "result": if view.matched { "match" } else { "no_match" },
            "matched": view.kind,
        }),
        &now,
    )
    .await;
    match recorded {
        Ok(()) => commit(&db.conn).await?,
        Err(err) => {
            rollback(&db.conn).await;
            return Err(err);
        }
    }
    Ok(view)
}

pub async fn read_signed(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    id: i64,
) -> Result<StoredFile, DocError> {
    ensure_role(caller)?;
    let mut rows = db
        .conn
        .query(
            "SELECT storage_path FROM signed_file \
             WHERE document_id = ?1 AND kind = 'signed' ORDER BY id DESC LIMIT 1",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Err(DocError::not_found());
    };
    let storage: String = row.get(0).map_err(map_sql)?;
    let path = PathBuf::from(&storage);
    let root = tokio::fs::canonicalize(files_dir)
        .await
        .map_err(|_| DocError::not_found())?;
    let file = tokio::fs::canonicalize(&path)
        .await
        .map_err(|_| DocError::not_found())?;
    if !file.starts_with(&root) {
        return Err(DocError::not_found());
    }
    let bytes = tokio::fs::read(&file)
        .await
        .map_err(|_| DocError::not_found())?;
    Ok(StoredFile {
        bytes,
        filename: format!("{} SIGNED.pdf", display_id(id)),
    })
}

async fn prepare_one(
    db: &Db,
    caller: &Caller,
    id: i64,
    shown_sha: &str,
    shown_version: i64,
    expect_pack: Option<i64>,
    at: &str,
) -> Result<PreparedApproval, DocError> {
    let source = load_source(&db.conn, id).await?;
    if source.status != "pending" {
        return Err(DocError::conflict("that change is not allowed"));
    }
    if source.version_id != shown_version {
        return Err(DocError::conflict("the document changed"));
    }
    if let Some(pack_id) = expect_pack {
        if source.pack_id != Some(pack_id) {
            return Err(DocError::conflict("the pack does not match"));
        }
    }
    let shown = normal_sha(shown_sha)?;
    let bytes = tokio::fs::read(&source.storage_path)
        .await
        .map_err(|_| DocError::conflict("the file does not match"))?;
    let original_sha = mail_safe::sha256_hex(&bytes);
    if original_sha != source.sha256 || original_sha != shown {
        return Err(DocError::conflict("the file does not match"));
    }
    let name = approver_display_name(&caller.user.username);
    let stamp = stamp_line(&name, at, &display_id(id))?;
    let lines = certificate_lines(db, caller, &source, &name, at, &original_sha).await?;
    let signed = pdf_sign::sign_pdf(
        &bytes,
        SignRequest {
            stamp_line: &stamp,
            certificate_lines: &lines,
        },
    )
    .map_err(|_| DocError::bad("could not parse pdf"))?;
    let stamped_sha = mail_safe::sha256_hex(&signed.stamped_body);
    if !lines.iter().any(|line| line.contains(&stamped_sha)) {
        tracing::error!("certificate was built before the stamped hash");
        return Err(DocError::internal());
    }
    let signed_sha = mail_safe::sha256_hex(&signed.signed);
    if signed
        .signed
        .windows(signed_sha.len())
        .any(|window| window == signed_sha.as_bytes())
    {
        tracing::error!("signed file contains its own hash");
        return Err(DocError::internal());
    }
    Ok(PreparedApproval {
        source,
        original_sha,
        stamped_sha,
        signed_sha,
        signed: signed.signed,
        storage: String::new(),
    })
}

async fn certificate_lines(
    db: &Db,
    caller: &Caller,
    source: &ApprovalSource,
    approver_name: &str,
    at: &str,
    original_sha: &str,
) -> Result<Vec<String>, DocError> {
    let approved = london_display(at).ok_or_else(DocError::internal)?;
    let uploaded =
        london_display(&source.uploaded_at).unwrap_or_else(|| source.uploaded_at.clone());
    let bytes = tokio::fs::read(&source.storage_path)
        .await
        .map_err(|_| DocError::conflict("the file does not match"))?;
    let stamped = pdf_sign::sign_pdf(
        &bytes,
        SignRequest {
            stamp_line: &stamp_line(approver_name, at, &display_id(source.id))?,
            certificate_lines: &[],
        },
    )
    .map_err(|_| DocError::bad("could not parse pdf"))?;
    let _ = stamped.signed;
    let stamped_sha = mail_safe::sha256_hex(&stamped.stamped_body);
    let journal = linked_journal_line(db, source.version_id).await?;
    Ok(vec![
        format!(
            "Approver: {approver_name}, Tally user ID {}.",
            caller.user.id
        ),
        format!("How he signed in: {}.", caller.sign_in.auth_method()),
        format!("Approved: {approved}, and UTC {at}."),
        format!(
            "Document: {}, {}, {}, {}, version {}.",
            display_id(source.id),
            source.type_name,
            source.description,
            source.document_date,
            source.version_no
        ),
        format!("Original file name: {}.", source.original_filename),
        format!("Uploaded by {} at {uploaded}.", source.uploaded_by),
        format!("SHA-256 of the original upload: {original_sha}."),
        format!("SHA-256 of the stamped pages: {stamped_sha}."),
        journal,
        "Check this file at Tally > Verify.".to_string(),
    ])
}

async fn write_signed(dir: &Path, prepared: &mut [PreparedApproval]) -> Result<(), DocError> {
    for item in prepared {
        let path = write_pdf(dir, &item.signed_sha, &item.signed).await?;
        item.storage = path.to_string_lossy().to_string();
    }
    Ok(())
}

pub async fn retry_filing(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    id: i64,
) -> Result<DocumentDetail, DocError> {
    ensure_role(caller)?;
    crate::filing::retry(db, files_dir, caller, id).await?;
    load(db, caller, id).await
}

pub async fn recheck_filing(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    id: i64,
) -> Result<DocumentDetail, DocError> {
    ensure_role(caller)?;
    crate::filing::recheck(db, files_dir, caller, id).await?;
    load(db, caller, id).await
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReasonBody {
    pub reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodeBody {
    pub code: String,
}

pub struct ImportInput {
    pub upload: UploadInput,
    pub code: String,
}

pub async fn request_void(
    db: &Db,
    caller: &Caller,
    id: i64,
    reason: &str,
) -> Result<DocumentDetail, DocError> {
    ensure_role(caller)?;
    let reason = clean_text(reason, 500, "reason")?;
    let now = now_utc();
    begin(&db.conn).await?;
    let result = async {
        let current = lock_current(&db.conn, id).await?;
        if current.status != "approved" {
            return Err(DocError::conflict("that document is not approved"));
        }
        let changed = db
            .conn
            .execute(
                "UPDATE document SET status = 'void_requested' WHERE id = ?1 AND status = 'approved'",
                params![id],
            )
            .await
            .map_err(map_sql)?;
        if changed != 1 {
            return Err(DocError::conflict("that change is not allowed"));
        }
        write_event(
            &db.conn,
            caller,
            "void_request",
            &display_id(id),
            Some(reason.clone()),
            json!({ "version_id": current.version_id }),
            &now,
        )
        .await?;
        Ok(id)
    }
    .await;
    finish_doc(db, caller, result).await
}

pub async fn reject_void(
    db: &Db,
    caller: &Caller,
    id: i64,
    reason: &str,
) -> Result<DocumentDetail, DocError> {
    ensure_approver(caller)?;
    let reason = clean_text(reason, 500, "reason")?;
    let now = now_utc();
    begin(&db.conn).await?;
    let result = async {
        let current = lock_current(&db.conn, id).await?;
        if current.status != "void_requested" {
            return Err(DocError::conflict("that document is not waiting for a void"));
        }
        let changed = db
            .conn
            .execute(
                "UPDATE document SET status = 'approved' \
                 WHERE id = ?1 AND status = 'void_requested'",
                params![id],
            )
            .await
            .map_err(map_sql)?;
        if changed != 1 {
            return Err(DocError::conflict("that change is not allowed"));
        }
        write_event(
            &db.conn,
            caller,
            "void_rejected",
            &display_id(id),
            Some(reason),
            json!({ "version_id": current.version_id }),
            &now,
        )
        .await?;
        Ok(id)
    }
    .await;
    finish_doc(db, caller, result).await
}

pub async fn approve_void(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    id: i64,
    code: &str,
) -> Result<DocumentDetail, DocError> {
    ensure_approver(caller)?;
    let source = load_source(&db.conn, id).await?;
    if source.status != "void_requested" {
        return Err(DocError::conflict("that document is not waiting for a void"));
    }
    let request = latest_void_request(db, id).await?;
    let signed = read_signed_row(db, id).await?;
    let signed_bytes = tokio::fs::read(&signed.storage)
        .await
        .map_err(|_| DocError::conflict("the file does not match"))?;
    if mail_safe::sha256_hex(&signed_bytes) != signed.sha256 {
        return Err(DocError::conflict("the file does not match"));
    }
    let at = now_utc();
    let when = london_display(&at).ok_or_else(DocError::internal)?;
    let note = vec![
        "VOID".to_string(),
        format!("Reason: {}", request.reason),
        format!("Requested by {}.", request.by),
        format!(
            "Approved by {}.",
            approver_display_name(&caller.user.username)
        ),
        format!("When: {when}, and UTC {at}."),
        format!("SHA-256 of the signed file: {}.", signed.sha256),
        "The signed original is unchanged.".to_string(),
    ];
    let voided = pdf_sign::void_pdf(&signed_bytes, &note).map_err(|_| DocError::bad("could not parse pdf"))?;
    let void_sha = mail_safe::sha256_hex(&voided);
    let step = require_step(db, caller, code).await?;
    let path = write_pdf(files_dir, &void_sha, &voided).await?;
    let storage = path.to_string_lossy().to_string();
    let signed_sha = signed.sha256.clone();
    begin(&db.conn).await?;
    let result = async {
        let current = load_source(&db.conn, id).await?;
        if current.status != "void_requested" || current.version_id != source.version_id {
            return Err(DocError::conflict("the document changed"));
        }
        let still = read_signed_row(db, id).await?;
        if still.sha256 != signed_sha {
            return Err(DocError::conflict("the file does not match"));
        }
        db.conn
            .execute(
                "INSERT INTO signed_file \
                    (document_id, version_id, kind, sha256, storage_path, created_at) \
                 VALUES (?1, ?2, 'void', ?3, ?4, ?5)",
                params![id, current.version_id, void_sha.clone(), storage, at.clone()],
            )
            .await
            .map_err(map_sql)?;
        audit_chain::write_approval(
            &db.conn,
            NewApproval {
                event_type: "void".into(),
                document_id: Some(id),
                version_id: Some(current.version_id),
                journal_id: None,
                original_sha256: None,
                signed_sha256: Some(signed_sha.clone()),
                stamped_body_sha256: None,
                void_copy_sha256: Some(void_sha.clone()),
                approver_user_id: step.approver_user_id,
                approver_name: approver_display_name(&caller.user.username),
                auth_method: step.auth_method.to_string(),
                reason: Some(request.reason.clone()),
                approved_at_utc: at.clone(),
            },
        )
        .await
        .map_err(|_| DocError::internal())?;
        crate::journals::reverse_carried_journal(
            db,
            caller,
            id,
            current.version_id,
            &step,
            &at,
        )
        .await
        .map_err(from_journal)?;
        let changed = db
            .conn
            .execute(
                "UPDATE document SET status = 'voided' \
                 WHERE id = ?1 AND status = 'void_requested'",
                params![id],
            )
            .await
            .map_err(map_sql)?;
        if changed != 1 {
            return Err(DocError::conflict("that change is not allowed"));
        }
        let job_id = crate::filing::insert_void_job(&db.conn, id, &at).await?;
        write_event(
            &db.conn,
            caller,
            "void_approved",
            &display_id(id),
            Some(request.reason.clone()),
            json!({
                "version_id": current.version_id,
                "void_copy_sha256": void_sha,
                "signed_sha256": signed_sha,
            }),
            &at,
        )
        .await?;
        Ok(job_id)
    }
    .await;
    match result {
        Ok(job_id) => {
            commit(&db.conn).await?;
            let root = crate::filing::data_root_from_files(files_dir);
            if let Err(err) = crate::filing::write_manifest(db, &root, job_id).await {
                tracing::error!("filing manifest {job_id}: {}", err.message);
            }
            load(db, caller, id).await
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

pub async fn import_signed(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    input: ImportInput,
) -> Result<DocumentDetail, DocError> {
    ensure_approver(caller)?;
    let upload = input.upload;
    let description = clean_text(&upload.description, 500, "description")?;
    let document_date = clean_date(&upload.document_date)?;
    let filename = safe_store_name(&upload.filename);
    let pages = inspect_pdf_import(&upload.bytes)?;
    let sha = mail_safe::sha256_hex(&upload.bytes);
    let kind = load_type(db, upload.type_id).await?;
    let (pack_id, amount, settlement) = resolve_pack_and_amount(
        db,
        &kind,
        upload.dividend_pack_id,
        upload.pack_description.as_deref(),
        upload.dividend_amount.as_deref(),
        upload.settlement_method.as_deref(),
        None,
    )
    .await?;
    if let Some(replaces) = upload.replaces_document_id {
        ensure_replaces(db, replaces).await?;
    }
    let unmatched = match (kind.proposes_journal, amount) {
        (true, Some(pence)) => amount_unmatched(&upload.bytes, pence),
        _ => false,
    };
    let step = require_step(db, caller, &input.code).await?;
    let path = write_pdf(files_dir, &sha, &upload.bytes).await?;
    let storage = path.to_string_lossy().to_string();
    let now = now_utc();
    begin(&db.conn).await?;
    let created = async {
        let pack_id = materialise_pack(&db.conn, caller, pack_id, &document_date, &now).await?;
        db.conn
            .execute(
                "INSERT INTO document (created_by, created_at, status, replaces_document_id) \
                 VALUES (?1, ?2, 'pending', ?3)",
                params![caller.user.id, now.clone(), upload.replaces_document_id],
            )
            .await
            .map_err(map_sql)?;
        let doc_id = last_id(&db.conn).await?;
        insert_version(
            &db.conn,
            VersionInsert {
                document_id: doc_id,
                version_no: 1,
                type_id: kind.id,
                description: &description,
                document_date: &document_date,
                pack_id,
                filename: &filename,
                sha: &sha,
                size_bytes: upload.bytes.len() as i64,
                pages,
                storage: &storage,
                uploaded_by: caller.user.id,
                uploaded_at: &now,
                amount,
                settlement: settlement.as_deref(),
                unmatched,
            },
        )
        .await?;
        let version_id = last_id(&db.conn).await?;
        let changed = db
            .conn
            .execute(
                "UPDATE document SET status = 'signed_outside', current_version_id = ?1 \
                 WHERE id = ?2 AND status = 'pending' AND current_version_id IS NULL",
                params![version_id, doc_id],
            )
            .await
            .map_err(map_sql)?;
        if changed != 1 {
            return Err(DocError::conflict("that change is not allowed"));
        }
        db.conn
            .execute(
                "INSERT INTO signed_file \
                    (document_id, version_id, kind, sha256, storage_path, created_at) \
                 VALUES (?1, ?2, 'signed', ?3, ?4, ?5)",
                params![doc_id, version_id, sha.clone(), storage.clone(), now.clone()],
            )
            .await
            .map_err(map_sql)?;
        audit_chain::write_approval(
            &db.conn,
            NewApproval {
                event_type: "import_signed_outside".into(),
                document_id: Some(doc_id),
                version_id: Some(version_id),
                journal_id: None,
                original_sha256: Some(sha.clone()),
                signed_sha256: Some(sha.clone()),
                stamped_body_sha256: None,
                void_copy_sha256: None,
                approver_user_id: step.approver_user_id,
                approver_name: approver_display_name(&caller.user.username),
                auth_method: step.auth_method.to_string(),
                reason: None,
                approved_at_utc: now.clone(),
            },
        )
        .await
        .map_err(|_| DocError::internal())?;
        let job_id = crate::filing::insert_recheck_job(&db.conn, doc_id, &now).await?;
        write_event(
            &db.conn,
            caller,
            "import_signed_outside",
            &display_id(doc_id),
            None,
            json!({ "version_id": version_id, "sha256": sha }),
            &now,
        )
        .await?;
        Ok((doc_id, job_id))
    }
    .await;
    match created {
        Ok((doc_id, job_id)) => {
            commit(&db.conn).await?;
            let root = crate::filing::data_root_from_files(files_dir);
            if let Err(err) = crate::filing::write_manifest(db, &root, job_id).await {
                tracing::error!("filing manifest {job_id}: {}", err.message);
            }
            load(db, caller, doc_id).await
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

pub async fn read_void(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    id: i64,
) -> Result<StoredFile, DocError> {
    ensure_role(caller)?;
    let mut rows = db
        .conn
        .query(
            "SELECT storage_path FROM signed_file \
             WHERE document_id = ?1 AND kind = 'void' ORDER BY id DESC LIMIT 1",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Err(DocError::not_found());
    };
    let storage: String = row.get(0).map_err(map_sql)?;
    let bytes = read_under(files_dir, &storage).await?;
    Ok(StoredFile {
        bytes,
        filename: format!("{} VOID.pdf", display_id(id)),
    })
}

async fn store_approvals(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    prepared: Vec<PreparedApproval>,
    step: &access::StepUp,
    at: &str,
    pack_id: Option<i64>,
) -> Result<(), DocError> {
    begin(&db.conn).await?;
    let result = async {
        let mut names = Vec::new();
        let mut job_ids = Vec::new();
        for item in &prepared {
            recheck(&db.conn, item).await?;
            let changed = db
                .conn
                .execute(
                    "UPDATE document SET status = 'approved' \
                     WHERE id = ?1 AND status = 'pending' AND current_version_id = ?2",
                    params![item.source.id, item.source.version_id],
                )
                .await
                .map_err(map_sql)?;
            if changed != 1 {
                return Err(DocError::conflict("the document changed"));
            }
            db.conn
                .execute(
                    "INSERT INTO signed_file \
                        (document_id, version_id, kind, sha256, storage_path, created_at) \
                     VALUES (?1, ?2, 'signed', ?3, ?4, ?5)",
                    params![
                        item.source.id,
                        item.source.version_id,
                        item.signed_sha.clone(),
                        item.storage.clone(),
                        at,
                    ],
                )
                .await
                .map_err(map_sql)?;
            audit_chain::write_approval(
                &db.conn,
                NewApproval {
                    event_type: "approve".into(),
                    document_id: Some(item.source.id),
                    version_id: Some(item.source.version_id),
                    journal_id: None,
                    original_sha256: Some(item.original_sha.clone()),
                    signed_sha256: Some(item.signed_sha.clone()),
                    stamped_body_sha256: Some(item.stamped_sha.clone()),
                    void_copy_sha256: None,
                    approver_user_id: step.approver_user_id,
                    approver_name: approver_display_name(&caller.user.username),
                    auth_method: step.auth_method.to_string(),
                    reason: None,
                    approved_at_utc: at.to_string(),
                },
            )
            .await
            .map_err(|_| DocError::internal())?;
            let journal_id = crate::journals::approve_carried_journal(
                db,
                caller,
                item.source.version_id,
                step,
                at,
            )
            .await
            .map_err(from_journal)?;
            if journal_id.is_none() && version_proposes(&db.conn, item.source.version_id).await? {
                return Err(DocError::conflict("the voucher has no journal"));
            }
            let name = display_id(item.source.id);
            write_event(
                &db.conn,
                caller,
                "document_approved",
                &name,
                None,
                json!({
                    "version_id": item.source.version_id,
                    "original_sha256": item.original_sha,
                    "stamped_body_sha256": item.stamped_sha,
                    "signed_sha256": item.signed_sha,
                }),
                at,
            )
            .await?;
            names.push(name);
            job_ids.push(crate::filing::insert_approval_job(&db.conn, item.source.id, at).await?);
        }
        if let Some(pack_id) = pack_id {
            write_event(
                &db.conn,
                caller,
                "pack_approved",
                &format!("pack {pack_id}"),
                None,
                json!({ "pack_id": pack_id, "documents": names }),
                at,
            )
            .await?;
        }
        Ok(job_ids)
    }
    .await;
    match result {
        Ok(job_ids) => {
            commit(&db.conn).await?;
            let root = crate::filing::data_root_from_files(files_dir);
            for job_id in job_ids {
                if let Err(err) = crate::filing::write_manifest(db, &root, job_id).await {
                    tracing::error!("filing manifest {job_id}: {}", err.message);
                }
            }
            Ok(())
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

async fn recheck(conn: &libsql::Connection, item: &PreparedApproval) -> Result<(), DocError> {
    let source = load_source(conn, item.source.id).await?;
    if source.status != "pending"
        || source.version_id != item.source.version_id
        || source.sha256 != item.original_sha
    {
        return Err(DocError::conflict("the document changed"));
    }
    let bytes = tokio::fs::read(&source.storage_path)
        .await
        .map_err(|_| DocError::conflict("the file does not match"))?;
    if mail_safe::sha256_hex(&bytes) != item.original_sha {
        return Err(DocError::conflict("the file does not match"));
    }
    Ok(())
}

async fn load_source(conn: &libsql::Connection, id: i64) -> Result<ApprovalSource, DocError> {
    let mut rows = conn
        .query(
            "SELECT d.status, v.id, v.version_no, t.name, v.description, v.document_date, \
                    v.original_filename, v.sha256, v.storage_path, \
                    COALESCE(u.username, 'unknown'), v.uploaded_at, v.dividend_pack_id \
             FROM document d \
             JOIN document_version v ON v.id = d.current_version_id \
             JOIN document_type t ON t.id = v.type_id \
             LEFT JOIN users u ON u.id = v.uploaded_by \
             WHERE d.id = ?1",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Err(DocError::not_found());
    };
    Ok(ApprovalSource {
        id,
        status: row.get(0).map_err(map_sql)?,
        version_id: row.get(1).map_err(map_sql)?,
        version_no: row.get(2).map_err(map_sql)?,
        type_name: row.get(3).map_err(map_sql)?,
        description: row.get(4).map_err(map_sql)?,
        document_date: row.get(5).map_err(map_sql)?,
        original_filename: row.get(6).map_err(map_sql)?,
        sha256: row.get(7).map_err(map_sql)?,
        storage_path: row.get(8).map_err(map_sql)?,
        uploaded_by: row.get(9).map_err(map_sql)?,
        uploaded_at: row.get(10).map_err(map_sql)?,
        pack_id: row.get(11).map_err(map_sql)?,
    })
}

async fn pending_in_pack(db: &Db, pack_id: i64) -> Result<Vec<i64>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT d.id FROM document d \
             JOIN document_version v ON v.id = d.current_version_id \
             WHERE v.dividend_pack_id = ?1 AND d.status = 'pending' \
             ORDER BY d.id",
            params![pack_id],
        )
        .await
        .map_err(map_sql)?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_sql)? {
        ids.push(row.get(0).map_err(map_sql)?);
    }
    Ok(ids)
}

async fn linked_journal_line(db: &Db, version_id: i64) -> Result<String, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT j.id, v.dividend_amount_pence \
             FROM journal j \
             JOIN document_version v ON v.id = j.document_version_id \
             WHERE j.document_version_id = ?1 AND j.source = 'document' \
               AND j.status IN ('proposed', 'approved') \
             ORDER BY j.id DESC LIMIT 1",
            params![version_id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Ok("Linked journal: none.".to_string());
    };
    let id: i64 = row.get(0).map_err(map_sql)?;
    let amount: Option<i64> = row.get(1).map_err(map_sql)?;
    match amount {
        Some(pence) => Ok(format!(
            "Linked journal: {}, {}.",
            journal_display_id(id),
            pence_label(pence)
        )),
        None => Ok(format!("Linked journal: {}.", journal_display_id(id))),
    }
}

async fn load_approval(db: &Db, id: i64) -> Result<Option<ApprovalView>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT version_id, original_sha256, stamped_body_sha256, signed_sha256, \
                    approver_name, approver_user_id, auth_method, approved_at_utc \
             FROM approval_event \
             WHERE document_id = ?1 AND event_type = 'approve' \
             ORDER BY seq DESC LIMIT 1",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Ok(None);
    };
    let version_id: Option<i64> = row.get(0).map_err(map_sql)?;
    let original_sha256: Option<String> = row.get(1).map_err(map_sql)?;
    let stamped_body_sha256: Option<String> = row.get(2).map_err(map_sql)?;
    let signed_sha256: Option<String> = row.get(3).map_err(map_sql)?;
    let approved_at_utc: String = row.get(7).map_err(map_sql)?;
    let (Some(version_id), Some(original_sha256), Some(stamped_body_sha256), Some(signed_sha256)) = (
        version_id,
        original_sha256,
        stamped_body_sha256,
        signed_sha256,
    ) else {
        return Ok(None);
    };
    let void_copy_sha256 = latest_void_copy_sha256(db, id).await?;
    Ok(Some(ApprovalView {
        version_id,
        original_sha256,
        stamped_body_sha256,
        signed_sha256,
        void_copy_sha256,
        approver_name: row.get(4).map_err(map_sql)?,
        approver_user_id: row.get(5).map_err(map_sql)?,
        auth_method: row.get(6).map_err(map_sql)?,
        approved_at_london: london_display(&approved_at_utc),
        approved_at_utc,
    }))
}

async fn latest_void_copy_sha256(db: &Db, id: i64) -> Result<Option<String>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT void_copy_sha256 FROM approval_event \
             WHERE document_id = ?1 AND event_type = 'void' AND void_copy_sha256 IS NOT NULL \
             ORDER BY seq DESC LIMIT 1",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Ok(None);
    };
    row.get(0).map_err(map_sql)
}

async fn find_hit(db: &Db, sha: &str) -> Result<Option<VerifyHit>, DocError> {
    if let Some(hit) = signed_hit(db, sha).await? {
        return Ok(Some(hit));
    }
    if let Some(hit) = hash_hit(
        db,
        sha,
        "stamped",
        "ae.stamped_body_sha256 = ?1 AND ae.event_type = 'approve'",
    )
    .await?
    {
        return Ok(Some(hit));
    }
    if let Some(hit) = hash_hit(
        db,
        sha,
        "void",
        "ae.void_copy_sha256 = ?1 AND ae.event_type = 'void'",
    )
    .await?
    {
        return Ok(Some(hit));
    }
    original_hit(db, sha).await
}

async fn signed_hit(db: &Db, sha: &str) -> Result<Option<VerifyHit>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT sf.kind, d.id, d.status, t.name, ae.approver_name, ae.approved_at_utc \
             FROM signed_file sf \
             JOIN document d ON d.id = sf.document_id \
             JOIN document_version v ON v.id = sf.version_id \
             JOIN document_type t ON t.id = v.type_id \
             LEFT JOIN approval_event ae \
               ON ae.document_id = d.id AND ae.version_id = sf.version_id AND ae.event_type = 'approve' \
             WHERE sf.sha256 = ?1 \
             ORDER BY sf.id LIMIT 1",
            params![sha],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Ok(None);
    };
    let stored: String = row.get(0).map_err(map_sql)?;
    let kind = if stored == "void" { "void" } else { "signed" };
    Ok(Some(VerifyHit {
        kind: kind.to_string(),
        id: row.get(1).map_err(map_sql)?,
        status: row.get(2).map_err(map_sql)?,
        type_name: row.get(3).map_err(map_sql)?,
        approver_name: row.get(4).map_err(map_sql)?,
        approved_at_utc: row.get(5).map_err(map_sql)?,
    }))
}

async fn hash_hit(
    db: &Db,
    sha: &str,
    kind: &str,
    predicate: &str,
) -> Result<Option<VerifyHit>, DocError> {
    let sql = format!(
        "SELECT d.id, d.status, t.name, ae.approver_name, ae.approved_at_utc \
         FROM approval_event ae \
         JOIN document d ON d.id = ae.document_id \
         JOIN document_version v ON v.id = ae.version_id \
         JOIN document_type t ON t.id = v.type_id \
         WHERE {predicate} \
         ORDER BY ae.seq LIMIT 1"
    );
    let mut rows = db.conn.query(&sql, params![sha]).await.map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Ok(None);
    };
    Ok(Some(VerifyHit {
        kind: kind.to_string(),
        id: row.get(0).map_err(map_sql)?,
        status: row.get(1).map_err(map_sql)?,
        type_name: row.get(2).map_err(map_sql)?,
        approver_name: row.get(3).map_err(map_sql)?,
        approved_at_utc: row.get(4).map_err(map_sql)?,
    }))
}

async fn original_hit(db: &Db, sha: &str) -> Result<Option<VerifyHit>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT d.id, d.status, t.name, ae.approver_name, ae.approved_at_utc \
             FROM document_version v \
             JOIN document d ON d.id = v.document_id \
             JOIN document_type t ON t.id = v.type_id \
             LEFT JOIN approval_event ae \
               ON ae.document_id = d.id AND ae.version_id = v.id AND ae.event_type = 'approve' \
             WHERE v.sha256 = ?1 \
             ORDER BY d.id LIMIT 1",
            params![sha],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Ok(None);
    };
    Ok(Some(VerifyHit {
        kind: "original".to_string(),
        id: row.get(0).map_err(map_sql)?,
        status: row.get(1).map_err(map_sql)?,
        type_name: row.get(2).map_err(map_sql)?,
        approver_name: row.get(3).map_err(map_sql)?,
        approved_at_utc: row.get(4).map_err(map_sql)?,
    }))
}

fn ensure_approver(caller: &Caller) -> Result<(), DocError> {
    if caller.user.role == Some(Role::Approver) {
        Ok(())
    } else {
        Err(DocError::forbidden())
    }
}

async fn require_step(db: &Db, caller: &Caller, code: &str) -> Result<access::StepUp, DocError> {
    let code = code.trim();
    if code.is_empty() || code.len() > 16 {
        return Err(DocError::step_refused());
    }
    access::step_up(db, caller, code).await.map_err(step_err)
}

fn step_err(err: access::StepUpError) -> DocError {
    match err {
        access::StepUpError::NotApprover => DocError::forbidden(),
        access::StepUpError::Refused => DocError::step_refused(),
        access::StepUpError::Unavailable => DocError::internal(),
    }
}

fn approver_display_name(username: &str) -> String {
    if username.eq_ignore_ascii_case("john") {
        "John Lancaster".to_string()
    } else {
        username.to_string()
    }
}

fn stamp_line(name: &str, at: &str, display: &str) -> Result<String, DocError> {
    let london = london_display(at).ok_or_else(DocError::internal)?;
    Ok(format!("Approved by {name}, {london}, Doc {display}"))
}

fn normal_sha(value: &str) -> Result<String, DocError> {
    let value = value.trim().to_ascii_lowercase();
    if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(value)
    } else {
        Err(DocError::conflict("the document changed"))
    }
}

fn from_journal(err: crate::journals::JournalError) -> DocError {
    DocError {
        status: err.status,
        message: err.message,
    }
}

async fn finish_doc(
    db: &Db,
    caller: &Caller,
    result: Result<i64, DocError>,
) -> Result<DocumentDetail, DocError> {
    match result {
        Ok(id) => {
            commit(&db.conn).await?;
            load(db, caller, id).await
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

async fn ensure_replaces(db: &Db, id: i64) -> Result<(), DocError> {
    let mut rows = db
        .conn
        .query("SELECT 1 FROM document WHERE id = ?1", params![id])
        .await
        .map_err(map_sql)?;
    if rows.next().await.map_err(map_sql)?.is_none() {
        return Err(DocError::bad("replacement target was not found"));
    }
    Ok(())
}

async fn version_proposes(conn: &libsql::Connection, version_id: i64) -> Result<bool, DocError> {
    let mut rows = conn
        .query(
            "SELECT t.proposes_journal FROM document_version v \
             JOIN document_type t ON t.id = v.type_id WHERE v.id = ?1",
            params![version_id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Ok(false);
    };
    let flag: i64 = row.get(0).map_err(map_sql)?;
    Ok(flag == 1)
}

async fn load_replacements(db: &Db, id: i64) -> Result<Vec<ReplacementJson>, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id FROM document WHERE replaces_document_id = ?1 ORDER BY id",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(map_sql)? {
        let replaced: i64 = row.get(0).map_err(map_sql)?;
        out.push(ReplacementJson {
            display_id: display_id(replaced),
            id: replaced,
        });
    }
    Ok(out)
}

async fn load_carried(db: &Db, version_id: Option<i64>) -> Result<Option<CarriedJournal>, DocError> {
    let Some(version_id) = version_id else {
        return Ok(None);
    };
    let mut rows = db
        .conn
        .query(
            "SELECT id, status, journal_date FROM journal \
             WHERE document_version_id = ?1 AND source = 'document' \
             ORDER BY id DESC LIMIT 1",
            params![version_id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Ok(None);
    };
    let id: i64 = row.get(0).map_err(map_sql)?;
    Ok(Some(CarriedJournal {
        display_id: journal_display_id(id),
        id,
        status: row.get(1).map_err(map_sql)?,
        journal_date: row.get(2).map_err(map_sql)?,
    }))
}

struct SignedRow {
    sha256: String,
    storage: String,
}

async fn read_signed_row(db: &Db, id: i64) -> Result<SignedRow, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT sha256, storage_path FROM signed_file \
             WHERE document_id = ?1 AND kind = 'signed' ORDER BY id DESC LIMIT 1",
            params![id],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Err(DocError::conflict("the file does not match"));
    };
    Ok(SignedRow {
        sha256: row.get(0).map_err(map_sql)?,
        storage: row.get(1).map_err(map_sql)?,
    })
}

struct VoidAsk {
    reason: String,
    by: String,
}

async fn latest_void_request(db: &Db, id: i64) -> Result<VoidAsk, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT reason, actor_name FROM audit_event \
             WHERE event_type = 'void_request' AND target = ?1 \
             ORDER BY seq DESC LIMIT 1",
            params![display_id(id)],
        )
        .await
        .map_err(map_sql)?;
    let Some(row) = rows.next().await.map_err(map_sql)? else {
        return Err(DocError::conflict("a reason is required"));
    };
    let reason: Option<String> = row.get(0).map_err(map_sql)?;
    let by: String = row.get(1).map_err(map_sql)?;
    let reason = reason.filter(|text| !text.trim().is_empty()).ok_or_else(|| DocError::bad("a reason is required"))?;
    Ok(VoidAsk { reason, by })
}

async fn read_under(files_dir: &Path, storage: &str) -> Result<Vec<u8>, DocError> {
    let path = PathBuf::from(storage);
    let root = tokio::fs::canonicalize(files_dir)
        .await
        .map_err(|_| DocError::not_found())?;
    let file = tokio::fs::canonicalize(&path)
        .await
        .map_err(|_| DocError::not_found())?;
    if !file.starts_with(&root) {
        return Err(DocError::not_found());
    }
    tokio::fs::read(&file)
        .await
        .map_err(|_| DocError::not_found())
}

fn inspect_pdf_import(bytes: &[u8]) -> Result<Option<i64>, DocError> {
    check_size(bytes.len())?;
    if !bytes.starts_with(b"%PDF-") {
        return Err(DocError::bad("pdf only"));
    }
    if !pdf_parsed(bytes) {
        return Err(DocError::bad("could not parse pdf"));
    }
    if has_pdf_token(bytes, b"/Encrypt") {
        return Err(DocError::bad("encrypted pdf"));
    }
    Ok(page_count(bytes))
}

fn pence_label(pence: i64) -> String {
    format!("{}.{:02}", pence / 100, pence.abs() % 100)
}

fn amount_unmatched(bytes: &[u8], pence: i64) -> bool {
    match pdf_text(bytes) {
        Ok(text) => !amount_seen(&text, pence),
        Err(()) => true,
    }
}

fn amount_seen(text: &str, pence: i64) -> bool {
    let plain = pence_label(pence);
    let grouped = grouped_pence(pence);
    let folded = text.replace(',', "");
    text.contains(&plain) || text.contains(&grouped) || folded.contains(&plain)
}

fn grouped_pence(pence: i64) -> String {
    let whole = (pence / 100).abs().to_string();
    let frac = pence.abs() % 100;
    let mut chars: Vec<char> = whole.chars().rev().collect();
    let mut out = String::new();
    for (index, ch) in chars.drain(..).enumerate() {
        if index > 0 && index % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    let whole: String = out.chars().rev().collect();
    format!("{whole}.{frac:02}")
}

fn pdf_text(bytes: &[u8]) -> Result<String, ()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("tally-text-{}-{nanos}.pdf", std::process::id()));
    std::fs::write(&path, bytes).map_err(|_| ())?;
    let output = std::process::Command::new("pdftotext")
        .arg("-layout")
        .arg(&path)
        .arg("-")
        .output();
    let _ = std::fs::remove_file(&path);
    let output = output.map_err(|_| ())?;
    if !output.status.success() {
        return Err(());
    }
    String::from_utf8(output.stdout).map_err(|_| ())
}

fn map_sql(err: impl std::fmt::Display) -> DocError {
    let msg = err.to_string();
    tracing::error!("document sql: {msg}");
    if msg.contains("UNIQUE") {
        DocError::conflict("that record already exists")
    } else if msg.contains("refused:") {
        DocError::conflict("that change is not allowed")
    } else {
        DocError::internal()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{Caller, SignInRoute};
    use crate::auth::{self, Role};
    use crate::crypto::Crypto;
    use crate::db::Db;
    use axum::http::Method;
    use base64::engine::general_purpose::STANDARD as B64STD;
    use base64::Engine;
    use std::sync::atomic::{AtomicU64, Ordering};

    const MINIMAL_PDF: &[u8] = b"%PDF-1.4\n\
1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n\
3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>\nendobj\n\
trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n0\n%%EOF\n";

    async fn test_db() -> Db {
        let crypto = Crypto::from_b64(&B64STD.encode([7u8; 32])).unwrap();
        let database = libsql::Builder::new_local(":memory:")
            .build()
            .await
            .unwrap();
        let conn = database.connect().unwrap();
        crate::migrate::run(&conn).await.unwrap();
        Db {
            conn: std::sync::Arc::new(conn),
            crypto,
        }
    }

    async fn user_with_role(
        db: &Db,
        username: &str,
        role: Option<&str>,
        admin: i64,
    ) -> crate::auth::User {
        let id = auth::create_user(db, username, "a-strong-password")
            .await
            .unwrap();
        db.conn
            .execute(
                "UPDATE users SET role = ?1, is_admin = ?2 WHERE id = ?3",
                params![role, admin, id],
            )
            .await
            .unwrap();
        auth::find_user_by_id(db, id).await.unwrap().unwrap()
    }

    fn caller(user: crate::auth::User) -> Caller {
        Caller {
            user,
            sign_in: SignInRoute::TallySession,
        }
    }

    static TEMPS: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let n = TEMPS.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tally-c3-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn type_id(db: &Db, code: &str) -> i64 {
        let mut rows = db
            .conn
            .query(
                "SELECT id FROM document_type WHERE code = ?1",
                params![code],
            )
            .await
            .unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    fn upload_minutes(type_id: i64, name: &str) -> UploadInput {
        UploadInput {
            filename: name.into(),
            bytes: MINIMAL_PDF.to_vec(),
            type_id,
            description: "Synthetic test record".into(),
            document_date: "2026-12-16".into(),
            dividend_pack_id: None,
            pack_description: None,
            dividend_amount: None,
            settlement_method: None,
            replaces_document_id: None,
        }
    }

    #[test]
    fn london_shows_gmt_in_winter_and_bst_in_summer() {
        assert_eq!(
            london_display("2026-12-16T14:05:00Z").as_deref(),
            Some("16 Dec 2026 14:05 GMT")
        );
        assert_eq!(
            london_display("2026-07-01T12:00:00Z").as_deref(),
            Some("1 Jul 2026 13:00 BST")
        );
        assert_eq!(
            london_display("2026-03-29T00:30:00Z").as_deref(),
            Some("29 Mar 2026 00:30 GMT")
        );
        assert_eq!(
            london_display("2026-03-29T01:00:00Z").as_deref(),
            Some("29 Mar 2026 02:00 BST")
        );
        assert_eq!(
            london_display("2026-10-25T00:30:00Z").as_deref(),
            Some("25 Oct 2026 01:30 BST")
        );
        assert_eq!(
            london_display("2026-10-25T01:00:00Z").as_deref(),
            Some("25 Oct 2026 01:00 GMT")
        );
    }

    #[test]
    fn size_cap_refuses_an_empty_file_and_a_file_over_25_mib() {
        assert_eq!(check_size(0).unwrap_err().message, "pdf only");
        assert!(check_size(MAX_PDF_BYTES).is_ok());
        assert_eq!(
            check_size(MAX_PDF_BYTES + 1).unwrap_err().message,
            "file is over the 25 MiB cap"
        );
    }

    #[test]
    fn non_pdf_encrypted_and_signed_files_are_refused() {
        assert_eq!(inspect_pdf(b"not a pdf").unwrap_err().message, "pdf only");
        assert_eq!(inspect_pdf(MINIMAL_PDF).unwrap(), Some(1));
        let mut encrypted = MINIMAL_PDF.to_vec();
        encrypted.extend_from_slice(b"\n/Encrypt 9 0 R\n");
        assert_eq!(
            inspect_pdf(&encrypted).unwrap_err().message,
            "encrypted pdf"
        );
        let mut signed = MINIMAL_PDF.to_vec();
        signed.extend_from_slice(b"\n/ByteRange [0 0 0 0]\n");
        assert_eq!(inspect_pdf(&signed).unwrap_err().message, "signed pdf");
        let mut typed = MINIMAL_PDF.to_vec();
        typed.extend_from_slice(b"\n/Type /Sig\n");
        assert_eq!(inspect_pdf(&typed).unwrap_err().message, "signed pdf");
        assert_eq!(
            inspect_pdf(b"%PDF-1.4\nhello").unwrap_err().message,
            "could not parse pdf"
        );
    }

    #[test]
    fn content_disposition_strips_header_breaks() {
        let header = content_disposition("minute\".pdf\r\nX: y", false);
        assert!(header.starts_with("attachment; filename=\""));
        assert!(!header.contains('\n'));
        assert!(!header.contains('\r'));
        assert_eq!(header.matches('"').count(), 2);
    }

    #[tokio::test]
    async fn da01_to_da05_upload_list_and_visibility() {
        let db = test_db().await;
        let dir = temp_dir();
        let preparer = caller(user_with_role(&db, "finance-preparer", Some("preparer"), 0).await);
        let approver = caller(user_with_role(&db, "john", Some("approver"), 1).await);
        let reader = caller(user_with_role(&db, "finance-ro", None, 0).await);
        let plain = caller(user_with_role(&db, "finance-categorise", None, 1).await);

        let types = list_types(&db, &preparer).await.unwrap();
        let names: Vec<_> = types.types.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Board minutes",
                "Written resolutions",
                "Dividend vouchers",
                "Interim and management accounts",
                "Director's loan statements",
            ]
        );

        let minutes = type_id(&db, "board_minutes").await;
        let doc = upload(&db, &dir, &preparer, upload_minutes(minutes, "minute.pdf"))
            .await
            .unwrap();
        assert!(doc.display_id.starts_with("D-"));
        assert_eq!(doc.versions[0].type_name, "Board minutes");
        assert_eq!(doc.versions[0].original_filename, "minute.pdf");
        assert_eq!(doc.versions[0].description, "Synthetic test record");
        assert_eq!(
            doc.versions[0].uploaded_by.as_deref(),
            Some("finance-preparer")
        );
        assert!(
            doc.versions[0]
                .uploaded_at_london
                .as_deref()
                .unwrap()
                .contains("GMT")
                || doc.versions[0]
                    .uploaded_at_london
                    .as_deref()
                    .unwrap()
                    .contains("BST")
        );
        let stored = mail_safe::sha256_hex(MINIMAL_PDF);
        assert_eq!(doc.versions[0].sha256, stored);
        assert!(dir.join(format!("{stored}.pdf")).is_file());

        let johns = upload(&db, &dir, &approver, upload_minutes(minutes, "john.pdf"))
            .await
            .unwrap();
        assert_eq!(johns.versions[0].uploaded_by.as_deref(), Some("john"));

        let listed = list_documents(&db, &approver, None).await.unwrap();
        assert_eq!(listed.len(), 2);
        assert!(list_documents(&db, &reader, None).await.is_err());
        assert!(get_document(&db, &plain, doc.id).await.is_err());
        assert!(read_file(&db, &dir, &reader, doc.id, None).await.is_err());
        let file = read_file(&db, &dir, &preparer, doc.id, None).await.unwrap();
        assert_eq!(file.bytes, MINIMAL_PDF);

        assert!(!can_open(reader.user.role));
        assert!(can_open(preparer.user.role));
        assert!(crate::access::gate(
            true,
            None,
            &Method::GET,
            "/api/documents/waiting-count"
        ));
        assert!(!crate::access::gate(
            true,
            None,
            &Method::GET,
            "/api/documents"
        ));
        for path in [
            "/api/documents",
            "/api/documents/1/versions",
            "/api/documents/1/withdraw",
            "/api/documents/1/reject",
            "/api/documents/types",
            "/api/documents/packs",
            "/api/documents/1/links",
            "/api/documents/verify",
            "/api/documents/1/approve",
            "/api/documents/packs/1/approve",
        ] {
            assert!(
                !crate::middleware::read_only_refuses(0, Some(Role::Preparer), &Method::POST, path),
                "{path}"
            );
            assert!(
                crate::middleware::read_only_refuses(0, None, &Method::POST, path),
                "{path}"
            );
            assert!(!crate::access::gate(
                false,
                Some(Role::Preparer),
                &Method::POST,
                path
            ));
        }
        assert!(crate::access::preparer_refused_on_approve(
            Some(Role::Preparer),
            "/api/documents/1/approve"
        ));
        assert!(crate::access::preparer_refused_on_approve(
            Some(Role::Preparer),
            "/api/documents/packs/1/approve"
        ));
        assert!(!crate::access::preparer_refused_on_approve(
            Some(Role::Approver),
            "/api/documents/1/approve"
        ));
        assert!(!crate::access::preparer_refused_on_approve(
            Some(Role::Preparer),
            "/api/documents/verify"
        ));
    }

    #[tokio::test]
    async fn da03_both_roles_add_a_type_and_it_is_logged() {
        let db = test_db().await;
        let preparer = caller(user_with_role(&db, "finance-preparer", Some("preparer"), 0).await);
        let approver = caller(user_with_role(&db, "john", Some("approver"), 1).await);
        add_type(
            &db,
            &approver,
            NewType {
                name: "Synthetic test record contracts".into(),
                folder_rule: "<Name>/<YYYY>/".into(),
                proposes_journal: false,
            },
        )
        .await
        .unwrap();
        add_type(
            &db,
            &preparer,
            NewType {
                name: "Synthetic test record letters".into(),
                folder_rule: "Board Minutes/<YYYY>/".into(),
                proposes_journal: false,
            },
        )
        .await
        .unwrap();
        let types = list_types(&db, &preparer).await.unwrap();
        assert!(types
            .types
            .iter()
            .any(|t| t.name == "Synthetic test record contracts"));
        assert!(types
            .types
            .iter()
            .any(|t| t.name == "Synthetic test record letters"));
        assert!(types
            .types
            .iter()
            .any(|t| t.folder_rule == "Synthetic test record contracts/<YYYY>/"));
        let mut rows = db
            .conn
            .query(
                "SELECT actor_name, at_utc FROM audit_event WHERE event_type = 'type_added' ORDER BY seq",
                (),
            )
            .await
            .unwrap();
        let first = rows.next().await.unwrap().unwrap();
        let actor: String = first.get(0).unwrap();
        let at: String = first.get(1).unwrap();
        assert_eq!(actor, "john");
        assert!(
            london_display(&at).unwrap().contains("GMT")
                || london_display(&at).unwrap().contains("BST")
        );
        let second = rows.next().await.unwrap().unwrap();
        let actor: String = second.get(0).unwrap();
        assert_eq!(actor, "finance-preparer");
        assert!(add_type(
            &db,
            &preparer,
            NewType {
                name: "Nope".into(),
                folder_rule: "Anywhere/<YYYY>/".into(),
                proposes_journal: false,
            },
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn da15_withdraw_keeps_the_record() {
        let db = test_db().await;
        let dir = temp_dir();
        let preparer = caller(user_with_role(&db, "finance-preparer", Some("preparer"), 0).await);
        let approver = caller(user_with_role(&db, "john", Some("approver"), 1).await);
        let minutes = type_id(&db, "board_minutes").await;
        let theirs = upload(&db, &dir, &preparer, upload_minutes(minutes, "a.pdf"))
            .await
            .unwrap();
        let mine = upload(&db, &dir, &approver, upload_minutes(minutes, "b.pdf"))
            .await
            .unwrap();
        assert!(withdraw(&db, &approver, theirs.id).await.is_err());
        let withdrawn = withdraw(&db, &preparer, theirs.id).await.unwrap();
        assert_eq!(withdrawn.status, "withdrawn");
        assert_eq!(withdrawn.versions.len(), 1);
        let own = withdraw(&db, &approver, mine.id).await.unwrap();
        assert_eq!(own.status, "withdrawn");
        let mut rows = db
            .conn
            .query("SELECT COUNT(*) FROM document_version", ())
            .await
            .unwrap();
        let n: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
        assert_eq!(n, 2);
    }

    #[tokio::test]
    async fn da16_reject_needs_a_reason_and_revise_keeps_every_hash() {
        let db = test_db().await;
        let dir = temp_dir();
        let preparer = caller(user_with_role(&db, "finance-preparer", Some("preparer"), 0).await);
        let approver = caller(user_with_role(&db, "john", Some("approver"), 1).await);
        let minutes = type_id(&db, "board_minutes").await;
        let doc = upload(&db, &dir, &preparer, upload_minutes(minutes, "a.pdf"))
            .await
            .unwrap();
        let first_hash = doc.versions[0].sha256.clone();
        assert_eq!(
            reject(&db, &approver, doc.id, "  ")
                .await
                .err()
                .unwrap()
                .message,
            "a reason is required"
        );
        assert!(reject(&db, &preparer, doc.id, "Synthetic test record")
            .await
            .is_err());
        let rejected = reject(&db, &approver, doc.id, "Synthetic test record")
            .await
            .unwrap();
        assert_eq!(rejected.status, "revision_needed");
        assert_eq!(
            rejected.rejection.as_ref().unwrap().reason,
            "Synthetic test record"
        );
        assert!(revise(
            &db,
            &dir,
            &approver,
            doc.id,
            ReviseInput {
                filename: "b.pdf".into(),
                bytes: MINIMAL_PDF.to_vec(),
                type_id: None,
                description: None,
                document_date: None,
                dividend_pack_id: None,
                pack_description: None,
                dividend_amount: None,
                settlement_method: None,
            },
        )
        .await
        .is_err());
        let mut revised_bytes = MINIMAL_PDF.to_vec();
        revised_bytes.extend_from_slice(b"% comment\n");
        let revised = revise(
            &db,
            &dir,
            &preparer,
            doc.id,
            ReviseInput {
                filename: "b.pdf".into(),
                bytes: revised_bytes.clone(),
                type_id: None,
                description: Some("Synthetic test record revised".into()),
                document_date: None,
                dividend_pack_id: None,
                pack_description: None,
                dividend_amount: None,
                settlement_method: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(revised.status, "pending");
        assert_eq!(revised.versions.len(), 2);
        assert_eq!(revised.versions[0].sha256, first_hash);
        assert_eq!(
            revised.versions[1].sha256,
            mail_safe::sha256_hex(&revised_bytes)
        );
        assert_ne!(revised.versions[0].sha256, revised.versions[1].sha256);
        assert_eq!(revised.current_version_id, Some(revised.versions[1].id));
        let chain = audit_chain::check(&db.conn).await.unwrap();
        assert!(chain.audit_ok);
    }

    #[tokio::test]
    async fn da19_delete_is_refused_and_rows_remain() {
        let db = test_db().await;
        let dir = temp_dir();
        let preparer = caller(user_with_role(&db, "finance-preparer", Some("preparer"), 0).await);
        let minutes = type_id(&db, "board_minutes").await;
        let doc = upload(&db, &dir, &preparer, upload_minutes(minutes, "a.pdf"))
            .await
            .unwrap();
        for sql in [
            "DELETE FROM document WHERE id = 1",
            "DELETE FROM document_version WHERE id = 1",
            "DELETE FROM document_type WHERE id = 1",
            "DELETE FROM audit_event WHERE seq = 1",
        ] {
            let err = db.conn.execute(sql, ()).await.unwrap_err();
            let text = err.to_string();
            assert!(text.contains("refused"), "{sql}: {text}");
        }
        let still = get_document(&db, &preparer, doc.id).await.unwrap();
        assert_eq!(still.versions.len(), 1);
    }

    #[tokio::test]
    async fn dividend_pack_is_required_on_a_voucher_and_links_do_not_post() {
        let db = test_db().await;
        let dir = temp_dir();
        let preparer = caller(user_with_role(&db, "finance-preparer", Some("preparer"), 0).await);
        let voucher = type_id(&db, "dividend_voucher").await;
        let minutes = type_id(&db, "board_minutes").await;
        let missing = upload(
            &db,
            &dir,
            &preparer,
            UploadInput {
                filename: "v.pdf".into(),
                bytes: MINIMAL_PDF.to_vec(),
                type_id: voucher,
                description: "Synthetic test record".into(),
                document_date: "2026-12-16".into(),
                dividend_pack_id: None,
                pack_description: None,
                dividend_amount: Some("1.00".into()),
                settlement_method: Some("Credited to director's loan".into()),
                replaces_document_id: None,
            },
        )
        .await;
        assert!(missing.is_err());
        let pack = add_pack(
            &db,
            &preparer,
            NewPack {
                document_date: "2026-12-16".into(),
                short_description: "Synthetic test record".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(pack.label, "2026-12-16 Synthetic test record");
        db.conn
            .execute_batch(
                "INSERT INTO categories (id, name, parent_id, created_at) VALUES \
                    (14, 'RemixMix', NULL, 1), \
                    (125, 'Business: Director Loan', 14, 1), \
                    (129, 'Business: Dividends', 14, 1);",
            )
            .await
            .unwrap();
        let doc = upload(
            &db,
            &dir,
            &preparer,
            UploadInput {
                filename: "v.pdf".into(),
                bytes: MINIMAL_PDF.to_vec(),
                type_id: voucher,
                description: "Synthetic test record".into(),
                document_date: "2026-12-16".into(),
                dividend_pack_id: Some(pack.id),
                pack_description: None,
                dividend_amount: Some("1.00".into()),
                settlement_method: Some("Credited to director's loan".into()),
                replaces_document_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(doc.versions[0].dividend_pack_id, Some(pack.id));
        assert_eq!(
            doc.versions[0].settlement_method.as_deref(),
            Some("Credited to director's loan")
        );
        assert!(doc.versions[0].has_amount);
        assert!(doc.versions[0].amount_unmatched);
        assert_eq!(
            doc.carried_journal.as_ref().map(|journal| journal.status.as_str()),
            Some("proposed")
        );
        let minute = upload(&db, &dir, &preparer, upload_minutes(minutes, "m.pdf"))
            .await
            .unwrap();
        db.conn
            .execute(
                "UPDATE document SET status = 'approved' WHERE id = ?1",
                params![minute.id],
            )
            .await
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO journal (journal_date, narration, status, source, prepared_at) \
                 VALUES ('2026-12-16', 'Synthetic test record', 'proposed', 'manual', '2026-12-16T00:00:00Z')",
                (),
            )
            .await
            .unwrap();
        let linked = add_link(
            &db,
            &preparer,
            minute.id,
            NewLink {
                to_document_id: Some(doc.id),
                to_journal_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(linked.status, "approved");
        assert_eq!(linked.links.len(), 1);
        assert_eq!(
            linked.links[0].to_document_display_id.as_deref(),
            Some(doc.display_id.as_str())
        );
        let linked = add_link(
            &db,
            &preparer,
            minute.id,
            NewLink {
                to_document_id: None,
                to_journal_id: Some(1),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            linked.links[1].to_journal_display_id.as_deref(),
            Some("J-000001")
        );
        let mut rows = db
            .conn
            .query("SELECT COUNT(*) FROM journal_line", ())
            .await
            .unwrap();
        let lines: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
        assert_eq!(lines, 2);
        let mut rows = db
            .conn
            .query("SELECT status FROM journal WHERE id = 1", ())
            .await
            .unwrap();
        let status: String = rows.next().await.unwrap().unwrap().get(0).unwrap();
        assert_eq!(status, "proposed");
    }

    fn sample(label: &'static str, rotate: i32, landscape: bool) -> Vec<u8> {
        let (width, height) = if landscape {
            (792.0, 612.0)
        } else {
            (612.0, 792.0)
        };
        crate::pdf_sign::sample_pdf(&[crate::pdf_sign::SamplePage {
            width,
            height,
            rotate,
            inherit_media_box: rotate == 90,
            label,
        }])
        .unwrap()
    }

    fn three_pages() -> Vec<u8> {
        crate::pdf_sign::sample_pdf(&[
            crate::pdf_sign::SamplePage {
                width: 612.0,
                height: 792.0,
                rotate: 0,
                inherit_media_box: false,
                label: "Synthetic test record portrait",
            },
            crate::pdf_sign::SamplePage {
                width: 792.0,
                height: 612.0,
                rotate: 0,
                inherit_media_box: false,
                label: "Synthetic test record landscape",
            },
            crate::pdf_sign::SamplePage {
                width: 612.0,
                height: 792.0,
                rotate: 90,
                inherit_media_box: true,
                label: "Synthetic test record rotated",
            },
        ])
        .unwrap()
    }

    async fn enrol(db: &Db, id: i64, username: &str) -> String {
        let secret = auth::fresh_totp_secret();
        auth::save_totp_secret(db, id, &secret, &auth::new_recovery_codes(1))
            .await
            .unwrap();
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        auth::make_totp(&secret, username)
            .unwrap()
            .generate((now / 30) * 30)
    }

    async fn totp_step(db: &Db, id: i64) -> i64 {
        let mut rows = db
            .conn
            .query(
                "SELECT last_totp_step FROM users WHERE id = ?1",
                params![id],
            )
            .await
            .unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    async fn scalar(db: &Db, sql: &str) -> i64 {
        let mut rows = db.conn.query(sql, ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    fn err_of<T>(result: Result<T, DocError>) -> DocError {
        match result {
            Err(err) => err,
            Ok(_) => panic!("expected an error"),
        }
    }

    fn sha256sum(path: &std::path::Path) -> String {
        let output = std::process::Command::new("sha256sum")
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_string()
    }

    fn upload_bytes(
        type_id: i64,
        name: &str,
        bytes: Vec<u8>,
        pack_id: Option<i64>,
        pack_description: Option<String>,
    ) -> UploadInput {
        UploadInput {
            filename: name.into(),
            bytes,
            type_id,
            description: "Synthetic test record".into(),
            document_date: "2026-12-16".into(),
            dividend_pack_id: pack_id,
            pack_description,
            dividend_amount: None,
            settlement_method: None,
            replaces_document_id: None,
        }
    }

    #[tokio::test]
    async fn c4_approve_stamps_verifies_and_refuses_changes() {
        let db = test_db().await;
        let dir = temp_dir();
        let preparer_user = user_with_role(&db, "finance-preparer", Some("preparer"), 0).await;
        let john_user = user_with_role(&db, "john", Some("approver"), 1).await;
        let ro = caller(user_with_role(&db, "finance-ro", None, 0).await);
        let plain = caller(user_with_role(&db, "finance-categorise", None, 1).await);
        let preparer = caller(preparer_user);
        let approver = caller(john_user.clone());
        let code = enrol(&db, john_user.id, "john").await;
        let minutes = type_id(&db, "board_minutes").await;
        let bytes = three_pages();
        assert!(inspect_pdf(&bytes).is_ok());
        let doc = upload(
            &db,
            &dir,
            &preparer,
            upload_bytes(minutes, "minute.pdf", bytes, None, None),
        )
        .await
        .unwrap();
        assert!(upload(
            &db,
            &dir,
            &ro,
            upload_bytes(minutes, "ro.pdf", three_pages(), None, None),
        )
        .await
        .is_err());
        assert!(verify_bytes(&db, &ro, b"synthetic").await.is_err());
        assert!(verify_bytes(&db, &plain, b"synthetic").await.is_err());
        let checked = verify_bytes(&db, &preparer, b"synthetic test record")
            .await
            .unwrap();
        assert!(!checked.matched);
        assert_eq!(checked.audit_chain, "ok");
        let version = &doc.versions[0];
        let refused = err_of(
            approve_document(
                &db,
                &dir,
                &preparer,
                doc.id,
                ApproveDocument {
                    code: code.clone(),
                    version_id: version.id,
                    sha256: version.sha256.clone(),
                },
            )
            .await,
        );
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        assert_eq!(totp_step(&db, john_user.id).await, 0);
        let wrong = err_of(
            approve_document(
                &db,
                &dir,
                &approver,
                doc.id,
                ApproveDocument {
                    code: "000000".into(),
                    version_id: version.id,
                    sha256: version.sha256.clone(),
                },
            )
            .await,
        );
        assert_eq!(wrong.message, "step-up refused");
        assert_eq!(totp_step(&db, john_user.id).await, 0);
        let raced = err_of(
            approve_document(
                &db,
                &dir,
                &approver,
                doc.id,
                ApproveDocument {
                    code: code.clone(),
                    version_id: version.id + 1,
                    sha256: version.sha256.clone(),
                },
            )
            .await,
        );
        assert_eq!(raced.message, "the document changed");
        assert_eq!(totp_step(&db, john_user.id).await, 0);

        let approved = approve_document(
            &db,
            &dir,
            &approver,
            doc.id,
            ApproveDocument {
                code: code.clone(),
                version_id: version.id,
                sha256: version.sha256.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(approved.status, "approved");
        assert!(!approved.actions.approve);
        let approval = approved.approval.as_ref().unwrap();
        assert_eq!(approval.approver_name, "John Lancaster");
        assert_eq!(approval.approver_user_id, john_user.id);
        assert_eq!(
            approval.auth_method,
            "Tally session; one-time code re-entered at approval"
        );
        assert!(!approval.auth_method.contains(&code));
        let original_path = dir.join(format!("{}.pdf", version.sha256));
        let signed_path = dir.join(format!("{}.pdf", approval.signed_sha256));
        assert_eq!(sha256sum(&original_path), version.sha256);
        assert_eq!(sha256sum(&signed_path), approval.signed_sha256);
        assert_eq!(approval.original_sha256, version.sha256);
        assert!(approval.void_copy_sha256.is_none());
        let signed_bytes = std::fs::read(&signed_path).unwrap();
        assert!(!signed_bytes
            .windows(code.len())
            .any(|window| window == code.as_bytes()));
        assert!(!signed_bytes
            .windows(64)
            .any(|window| window == approval.signed_sha256.as_bytes()));
        let pages = crate::pdf_sign::page_texts(&signed_bytes).unwrap();
        assert!(pages.len() >= 4);
        let stamp = format!(
            "Approved by John Lancaster, {}, Doc {}",
            approval.approved_at_london.as_deref().unwrap(),
            approved.display_id
        );
        for page in &pages {
            assert!(page.contains(&stamp), "{page}");
        }
        let certificate = pages.last().unwrap();
        for item in [
            "Approver: John Lancaster, Tally user ID",
            "How he signed in: Tally session; one-time code re-entered at approval.",
            "and UTC",
            &approved.display_id,
            "Board minutes",
            "Synthetic test record",
            "2026-12-16",
            "version 1",
            "Original file name: minute.pdf.",
            "Uploaded by finance-preparer",
            "SHA-256 of the original upload:",
            &approval.original_sha256,
            "SHA-256 of the stamped pages:",
            &approval.stamped_body_sha256,
            "Linked journal: none.",
            "Check this file at Tally > Verify.",
        ] {
            assert!(certificate.contains(item), "{item}");
        }
        assert!(
            approval
                .approved_at_london
                .as_deref()
                .unwrap()
                .ends_with("GMT")
                || approval
                    .approved_at_london
                    .as_deref()
                    .unwrap()
                    .ends_with("BST")
        );

        let matched = verify_bytes(&db, &preparer, &signed_bytes).await.unwrap();
        assert!(matched.matched);
        assert_eq!(matched.kind.as_deref(), Some("signed"));
        assert_eq!(
            matched.display_id.as_deref(),
            Some(approved.display_id.as_str())
        );
        assert!(!matched.voided);
        let original = std::fs::read(&original_path).unwrap();
        let as_original = verify_bytes(&db, &approver, &original).await.unwrap();
        assert_eq!(as_original.kind.as_deref(), Some("original"));
        let mut altered = signed_bytes.clone();
        let index = altered.len() / 2;
        altered[index] ^= 0xff;
        let missed = verify_bytes(&db, &preparer, &altered).await.unwrap();
        assert!(!missed.matched);
        assert!(missed.message.is_none());

        assert_eq!(
            err_of(withdraw(&db, &preparer, doc.id).await).message,
            "that document is not pending"
        );
        assert_eq!(
            err_of(reject(&db, &approver, doc.id, "Synthetic test record").await).message,
            "that document is not pending"
        );
        assert!(revise(
            &db,
            &dir,
            &preparer,
            doc.id,
            ReviseInput {
                filename: "minute.pdf".into(),
                bytes: three_pages(),
                type_id: None,
                description: None,
                document_date: None,
                dividend_pack_id: None,
                pack_description: None,
                dividend_amount: None,
                settlement_method: None,
            },
        )
        .await
        .is_err());
        assert!(approve_document(
            &db,
            &dir,
            &approver,
            doc.id,
            ApproveDocument {
                code: code.clone(),
                version_id: version.id,
                sha256: version.sha256.clone(),
            },
        )
        .await
        .is_err());
        let version_update = db
            .conn
            .execute(
                "UPDATE document_version SET description = 'changed' WHERE document_id = ?1",
                params![doc.id],
            )
            .await;
        assert!(version_update.is_err());
        let status_update = db
            .conn
            .execute(
                "UPDATE document SET status = 'withdrawn' WHERE id = ?1",
                params![doc.id],
            )
            .await;
        assert!(status_update.is_err());
        let other = upload(
            &db,
            &dir,
            &preparer,
            upload_bytes(
                minutes,
                "other.pdf",
                sample("Synthetic test record other", 0, false),
                None,
                None,
            ),
        )
        .await
        .unwrap();
        assert!(add_link(
            &db,
            &preparer,
            doc.id,
            NewLink {
                to_document_id: Some(other.id),
                to_journal_id: None,
            },
        )
        .await
        .is_ok());
        let mut rows = db
            .conn
            .query(
                "SELECT auth_method, approver_name, COALESCE(reason, '') FROM approval_event",
                (),
            )
            .await
            .unwrap();
        while let Some(row) = rows.next().await.unwrap() {
            let auth_method: String = row.get(0).unwrap();
            let name: String = row.get(1).unwrap();
            let reason: String = row.get(2).unwrap();
            assert!(!auth_method.contains(&code));
            assert!(!name.contains(&code));
            assert!(!reason.contains(&code));
        }
        assert!(audit_chain::check(&db.conn).await.unwrap().intact());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn c4_one_code_approves_a_pack_and_one_failure_approves_nothing() {
        let db = test_db().await;
        let dir = temp_dir();
        let preparer = caller(user_with_role(&db, "finance-preparer", Some("preparer"), 0).await);
        let john_user = user_with_role(&db, "john", Some("approver"), 1).await;
        let approver = caller(john_user.clone());
        let code = enrol(&db, john_user.id, "john").await;
        let minutes = type_id(&db, "board_minutes").await;
        let first = upload(
            &db,
            &dir,
            &preparer,
            upload_bytes(
                minutes,
                "one.pdf",
                sample("Synthetic test record one", 0, false),
                None,
                Some("Synthetic test record".into()),
            ),
        )
        .await
        .unwrap();
        let pack_id = first.versions[0].dividend_pack_id.unwrap();
        let second = upload(
            &db,
            &dir,
            &preparer,
            upload_bytes(
                minutes,
                "two.pdf",
                sample("Synthetic test record two", 0, true),
                Some(pack_id),
                None,
            ),
        )
        .await
        .unwrap();
        let third = upload(
            &db,
            &dir,
            &preparer,
            upload_bytes(
                minutes,
                "three.pdf",
                sample("Synthetic test record three", 180, false),
                Some(pack_id),
                None,
            ),
        )
        .await
        .unwrap();
        let docs = [&first, &second, &third];
        let members = docs
            .iter()
            .map(|doc| PackMember {
                id: doc.id,
                version_id: doc.versions[0].id,
                sha256: doc.versions[0].sha256.clone(),
            })
            .collect();
        let third_path = dir.join(format!("{}.pdf", third.versions[0].sha256));
        let original = std::fs::read(&third_path).unwrap();
        let mut broken = original.clone();
        broken[40] ^= 0x01;
        std::fs::write(&third_path, &broken).unwrap();
        let failed = err_of(
            approve_pack(
                &db,
                &dir,
                &approver,
                pack_id,
                ApprovePack {
                    code: code.clone(),
                    documents: members,
                },
            )
            .await,
        );
        assert_eq!(failed.message, "the file does not match");
        assert_eq!(totp_step(&db, john_user.id).await, 0);
        assert_eq!(scalar(&db, "SELECT COUNT(*) FROM approval_event").await, 0);
        for doc in docs {
            let current = get_document(&db, &approver, doc.id).await.unwrap();
            assert_eq!(current.status, "pending");
        }
        std::fs::write(&third_path, &original).unwrap();
        let members = docs
            .iter()
            .map(|doc| PackMember {
                id: doc.id,
                version_id: doc.versions[0].id,
                sha256: doc.versions[0].sha256.clone(),
            })
            .collect();
        let approved = approve_pack(
            &db,
            &dir,
            &approver,
            pack_id,
            ApprovePack {
                code,
                documents: members,
            },
        )
        .await
        .unwrap();
        assert_eq!(approved.len(), 3);
        assert!(approved.iter().all(|doc| doc.status == "approved"));
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM approval_event WHERE event_type = 'approve'"
            )
            .await,
            3
        );
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM audit_event WHERE event_type = 'pack_approved'"
            )
            .await,
            1
        );
        assert!(totp_step(&db, john_user.id).await > 0);
        for doc in &approved {
            let approval = doc.approval.as_ref().unwrap();
            let path = dir.join(format!("{}.pdf", approval.signed_sha256));
            assert_eq!(sha256sum(&path), approval.signed_sha256);
            let pages = crate::pdf_sign::page_texts(&std::fs::read(&path).unwrap()).unwrap();
            assert!(pages
                .iter()
                .all(|page| page.contains("Approved by John Lancaster")));
        }
        assert!(audit_chain::check(&db.conn).await.unwrap().intact());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_amount_check_matches_the_figure_and_only_warns() {
        assert!(amount_seen("Synthetic test record 1.00", 100));
        assert!(amount_seen("Synthetic test record 1,000.00", 100_000));
        assert!(!amount_seen("Synthetic test record", 100));
    }

    #[tokio::test]
    async fn da18_mj10_mj11_mj12_void_and_import() {
        let db = test_db().await;
        let dir = temp_dir();
        db.conn
            .execute_batch(
                "INSERT INTO categories (id, name, parent_id, created_at) VALUES \
                    (14, 'RemixMix', NULL, 1), \
                    (125, 'Business: Director Loan', 14, 1), \
                    (129, 'Business: Dividends', 14, 1);",
            )
            .await
            .unwrap();
        let preparer = caller(user_with_role(&db, "finance-preparer", Some("preparer"), 0).await);
        let john = user_with_role(&db, "john", Some("approver"), 1).await;
        let approver = caller(john.clone());
        let secret = auth::fresh_totp_secret();
        auth::save_totp_secret(&db, john.id, &secret, &auth::new_recovery_codes(1))
            .await
            .unwrap();
        let code_for = |secret: &[u8]| {
            let now = chrono::Utc::now().timestamp().max(0) as u64;
            auth::make_totp(secret, "john")
                .unwrap()
                .generate((now / 30) * 30)
        };
        let fresh = || async {
            db.conn
                .execute(
                    "UPDATE users SET last_totp_step = 0 WHERE id = ?1",
                    params![john.id],
                )
                .await
                .unwrap();
            code_for(&secret)
        };

        let voucher = type_id(&db, "dividend_voucher").await;
        let minutes = type_id(&db, "board_minutes").await;
        let pack = add_pack(
            &db,
            &preparer,
            NewPack {
                document_date: "2026-12-16".into(),
                short_description: "Synthetic test record".into(),
            },
        )
        .await
        .unwrap();
        let marked = sample("1.00", 0, false);
        let doc = upload(
            &db,
            &dir,
            &preparer,
            UploadInput {
                filename: "voucher.pdf".into(),
                bytes: marked,
                type_id: voucher,
                description: "Synthetic test record".into(),
                document_date: "2026-12-16".into(),
                dividend_pack_id: Some(pack.id),
                pack_description: None,
                dividend_amount: Some("1.00".into()),
                settlement_method: Some("Paid in cash from Tide".into()),
                replaces_document_id: None,
            },
        )
        .await
        .unwrap();
        if std::process::Command::new("pdftotext")
            .arg("-v")
            .output()
            .is_ok_and(|out| out.status.success() || !out.stderr.is_empty())
        {
            assert!(!doc.versions[0].amount_unmatched);
        } else {
            assert!(doc.versions[0].amount_unmatched);
        }
        let journal = doc.carried_journal.unwrap();
        assert_eq!(journal.status, "proposed");
        assert!(doc.links.iter().any(|link| link.to_journal_id == Some(journal.id)));

        let plain = upload(&db, &dir, &preparer, upload_minutes(minutes, "minute.pdf"))
            .await
            .unwrap();
        let code = fresh().await;
        let approved = approve_document(
            &db,
            &dir,
            &approver,
            doc.id,
            ApproveDocument {
                code,
                version_id: doc.versions[0].id,
                sha256: doc.versions[0].sha256.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(approved.status, "approved");
        assert_eq!(approved.carried_journal.as_ref().unwrap().status, "approved");
        assert_eq!(
            scalar(&db, "SELECT COUNT(*) FROM approval_event WHERE event_type = 'approve'").await,
            1
        );
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM approval_event WHERE event_type = 'journal_approve'"
            )
            .await,
            1
        );
        let signed_before: String = {
            let mut rows = db
                .conn
                .query(
                    "SELECT sha256 FROM signed_file WHERE document_id = ?1 AND kind = 'signed'",
                    params![doc.id],
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        let pages = crate::pdf_sign::page_texts(&std::fs::read(dir.join(format!("{signed_before}.pdf"))).unwrap()).unwrap();
        assert!(pages.iter().any(|page| page.contains(&journal.display_id)));

        assert_eq!(
            err_of(request_void(&db, &preparer, doc.id, "  ").await).message,
            "a reason is required"
        );
        let asked = request_void(&db, &preparer, doc.id, "Synthetic test record")
            .await
            .unwrap();
        assert_eq!(asked.status, "void_requested");
        assert_eq!(
            err_of(approve_void(&db, &dir, &preparer, doc.id, "000000").await).status,
            StatusCode::FORBIDDEN
        );
        let code = fresh().await;
        let voided = approve_void(&db, &dir, &approver, doc.id, &code)
            .await
            .unwrap();
        assert_eq!(voided.status, "voided");
        let signed_after: String = {
            let mut rows = db
                .conn
                .query(
                    "SELECT sha256 FROM signed_file WHERE document_id = ?1 AND kind = 'signed'",
                    params![doc.id],
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(signed_after, signed_before);
        let void_sha: String = {
            let mut rows = db
                .conn
                .query(
                    "SELECT sha256 FROM signed_file WHERE document_id = ?1 AND kind = 'void'",
                    params![doc.id],
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_ne!(void_sha, signed_before);
        assert_eq!(
            voided.approval.as_ref().unwrap().void_copy_sha256.as_deref(),
            Some(void_sha.as_str())
        );
        let recorded_void: String = {
            let mut rows = db
                .conn
                .query(
                    "SELECT void_copy_sha256 FROM approval_event \
                     WHERE document_id = ?1 AND event_type = 'void'",
                    params![doc.id],
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(recorded_void, void_sha);
        let as_void = verify_bytes(
            &db,
            &preparer,
            &std::fs::read(dir.join(format!("{void_sha}.pdf"))).unwrap(),
        )
        .await
        .unwrap();
        assert!(as_void.matched);
        assert_eq!(as_void.kind.as_deref(), Some("void"));
        assert_eq!(
            as_void.display_id.as_deref(),
            Some(voided.display_id.as_str())
        );
        assert!(as_void.voided);
        let void_pages = crate::pdf_sign::page_texts(
            &std::fs::read(dir.join(format!("{void_sha}.pdf"))).unwrap(),
        )
        .unwrap();
        assert!(void_pages.iter().all(|page| page.contains("VOID")));
        assert!(void_pages.iter().any(|page| page.contains("GMT") || page.contains("BST")));
        let files: String = {
            let mut rows = db
                .conn
                .query(
                    "SELECT files FROM filing_job WHERE document_id = ?1 AND kind = 'void'",
                    params![doc.id],
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert!(files.contains("\"role\":\"void\"") || files.contains("\"role\": \"void\""));
        assert!(files.contains("VOID"));
        assert!(!files.contains("SIGNED"));
        assert!(files.contains(&void_sha));
        assert!(!files.contains(&signed_before));
        let reversal_status: String = {
            let mut rows = db
                .conn
                .query(
                    "SELECT status FROM journal WHERE source = 'void_reversal'",
                    (),
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(reversal_status, "approved");
        let swapped: i64 = {
            let mut rows = db
                .conn
                .query(
                    "SELECT COUNT(*) FROM journal_line a \
                     JOIN journal_line b ON a.category_id = b.category_id \
                     JOIN journal original ON original.id = a.journal_id AND original.source = 'document' \
                     JOIN journal reversal ON reversal.id = b.journal_id AND reversal.source = 'void_reversal' \
                     WHERE a.debit_pence = b.credit_pence AND a.credit_pence = b.debit_pence",
                    (),
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(swapped, 2);
        assert!(audit_chain::check(&db.conn).await.unwrap().intact());

        let replacement = upload(
            &db,
            &dir,
            &preparer,
            UploadInput {
                filename: "replacement.pdf".into(),
                bytes: MINIMAL_PDF.to_vec(),
                type_id: minutes,
                description: "Synthetic test record".into(),
                document_date: "2026-12-16".into(),
                dividend_pack_id: None,
                pack_description: None,
                dividend_amount: None,
                settlement_method: None,
                replaces_document_id: Some(doc.id),
            },
        )
        .await
        .unwrap();
        assert_eq!(replacement.replaces_document_id, Some(doc.id));
        let old = get_document(&db, &approver, doc.id).await.unwrap();
        assert!(old.replaced_by.iter().any(|item| item.id == replacement.id));

        let code = fresh().await;
        let mut signed_outside = MINIMAL_PDF.to_vec();
        signed_outside.extend_from_slice(b"\n/ByteRange [0 0 0 0]\n");
        assert_eq!(
            err_of(import_signed(
                &db,
                &dir,
                &preparer,
                ImportInput {
                    upload: upload_minutes(minutes, "outside.pdf"),
                    code: code.clone(),
                },
            )
            .await)
            .status,
            StatusCode::FORBIDDEN
        );
        let imported = import_signed(
            &db,
            &dir,
            &approver,
            ImportInput {
                upload: UploadInput {
                    filename: "outside.pdf".into(),
                    bytes: signed_outside.clone(),
                    type_id: minutes,
                    description: "Synthetic test record".into(),
                    document_date: "2026-12-16".into(),
                    dividend_pack_id: None,
                    pack_description: None,
                    dividend_amount: None,
                    settlement_method: None,
                    replaces_document_id: None,
                },
                code,
            },
        )
        .await
        .unwrap();
        assert_eq!(imported.status, "signed_outside");
        assert!(imported.carried_journal.is_none());
        assert_eq!(
            scalar(
                &db,
                "SELECT COUNT(*) FROM approval_event WHERE event_type = 'import_signed_outside'"
            )
            .await,
            1
        );
        let kind: String = {
            let mut rows = db
                .conn
                .query(
                    "SELECT kind FROM filing_job WHERE document_id = ?1",
                    params![imported.id],
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(kind, "recheck");
        let stored = std::fs::read(dir.join(format!("{}.pdf", imported.versions[0].sha256))).unwrap();
        assert_eq!(stored, signed_outside);
        assert!(plain.id > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
