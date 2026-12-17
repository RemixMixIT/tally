//! OneDrive filing queue. Approval writes a job and a manifest under the data
//! directory. The host script copies the files. Tally reads `result.json` and
//! records `filing_event` rows. A failed check does not change the approval.

use crate::access::Caller;
use crate::audit_chain::{self, NewAudit};
use crate::db::Db;
use crate::doc_store::{self, DocError};
use chrono::{DateTime, NaiveDate};
use chrono_tz::Europe::London;
use libsql::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const FILING_ROOT: &str = "Documents/Financial/RemixMix";
pub const FILING_FLAG: &str = "Filing check failed";

#[derive(Clone, Copy)]
pub enum FileMarker {
    Original,
    Signed,
    Void,
}

pub struct FolderSpec<'a> {
    pub folder_rule: &'a str,
    pub description: &'a str,
    pub document_date: &'a str,
    pub pack_date: Option<&'a str>,
    pub pack_description: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilingView {
    pub status: Option<String>,
    pub flag: Option<String>,
    pub retry: bool,
    pub recheck: bool,
}

#[derive(Serialize)]
struct ManifestFile {
    role: String,
    name: String,
    sha256: String,
    rel_path: String,
}

#[derive(Serialize)]
struct Manifest {
    job_id: i64,
    document_id: i64,
    display_id: String,
    kind: String,
    target_folder: String,
    files: Vec<ManifestFile>,
    max_attempts: u8,
    #[serde(skip_serializing_if = "is_false")]
    test_only_bad_target: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Deserialize)]
struct JobResult {
    job_id: i64,
    state: String,
    attempts: Vec<AttemptIn>,
}

#[derive(Deserialize)]
struct AttemptIn {
    attempt: i64,
    result: String,
    observed_sha256: Option<String>,
    error: Option<String>,
    at_utc: String,
}

struct PlannedFile {
    role: String,
    name: String,
    sha256: String,
}

pub fn data_root() -> PathBuf {
    match std::env::var("TALLY_DATA_DIR") {
        Ok(dir) if !dir.trim().is_empty() => PathBuf::from(dir.trim()),
        _ => PathBuf::from("/app/data"),
    }
}

/// The documents directory is `<data>/documents` in the container. Tests pass
/// the directory that already holds the PDFs.
pub fn data_root_from_files(files_dir: &Path) -> PathBuf {
    if files_dir.file_name().is_some_and(|name| name == "documents") {
        files_dir.parent().unwrap_or(files_dir).to_path_buf()
    } else {
        files_dir.to_path_buf()
    }
}

pub fn signing_date(utc: &str) -> Result<String, DocError> {
    let parsed = DateTime::parse_from_rfc3339(utc).map_err(|_| DocError::internal())?;
    Ok(parsed.with_timezone(&London).format("%Y-%m-%d").to_string())
}

/// Replace characters OneDrive refuses and collapse the spaces that leaves.
pub fn sanitise_segment(raw: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in raw.chars() {
        if matches!(c, '"' | '*' | ':' | '<' | '>' | '?' | '/' | '\\' | '|') || c.is_control() {
            if !out.is_empty() && !space {
                out.push(' ');
                space = true;
            }
            continue;
        }
        if c.is_whitespace() {
            if !out.is_empty() && !space {
                out.push(' ');
                space = true;
            }
            continue;
        }
        out.push(c);
        space = false;
    }
    out.trim().trim_end_matches('.').trim().to_string()
}

pub fn file_name(
    signing_date: &str,
    type_name: &str,
    description: &str,
    marker: FileMarker,
) -> String {
    let kind = {
        let clean = sanitise_segment(type_name);
        if clean.is_empty() {
            "Document".to_string()
        } else {
            clean
        }
    };
    let desc = {
        let clean = sanitise_segment(description);
        if clean.is_empty() {
            "document".to_string()
        } else {
            clean
        }
    };
    let suffix = match marker {
        FileMarker::Original => "",
        FileMarker::Signed => " SIGNED",
        FileMarker::Void => " VOID",
    };
    let prefix = format!("{signing_date} {kind} ");
    let room = 180usize.saturating_sub(prefix.chars().count() + suffix.chars().count());
    let desc: String = desc.chars().take(room).collect();
    let desc = desc.trim().trim_end_matches('.').trim();
    format!("{prefix}{desc}{suffix}.pdf")
}

pub fn with_doc_suffix(name: &str, display_id: &str) -> String {
    let suffix = format!(" (Doc {display_id})");
    match name.strip_suffix(".pdf") {
        Some(stem) => format!("{stem}{suffix}.pdf"),
        None => format!("{name}{suffix}"),
    }
}

pub fn target_folder(spec: &FolderSpec<'_>) -> Result<String, DocError> {
    let date = NaiveDate::parse_from_str(spec.document_date, "%Y-%m-%d")
        .map_err(|_| DocError::internal())?;
    if let (Some(pack_date), Some(pack_desc)) = (spec.pack_date, spec.pack_description) {
        let _ = NaiveDate::parse_from_str(pack_date, "%Y-%m-%d").map_err(|_| DocError::internal())?;
        let desc = filled_segment(pack_desc);
        return Ok(format!("{FILING_ROOT}/Dividends/{pack_date} {desc}"));
    }
    let rule = spec.folder_rule;
    if rule.starts_with("Dividends/") {
        let desc = filled_segment(spec.description);
        return Ok(format!(
            "{FILING_ROOT}/Dividends/{} {desc}",
            spec.document_date
        ));
    }
    if let Some(prefix) = rule.strip_suffix("/<YYYY-MM>/") {
        let name = filled_segment(prefix);
        return Ok(format!(
            "{FILING_ROOT}/{name}/{}",
            date.format("%Y-%m")
        ));
    }
    if let Some(prefix) = rule.strip_suffix("/<YYYY>/") {
        let name = filled_segment(prefix);
        return Ok(format!("{FILING_ROOT}/{name}/{}", date.format("%Y")));
    }
    Err(DocError::internal())
}

fn filled_segment(raw: &str) -> String {
    let clean = sanitise_segment(raw);
    if clean.is_empty() {
        "document".to_string()
    } else {
        clean
    }
}

pub fn flag_for(state: Option<&str>) -> Option<String> {
    match state {
        Some("failed") => Some(FILING_FLAG.to_string()),
        _ => None,
    }
}

pub async fn view(conn: &libsql::Connection, document_id: i64, status: &str) -> Result<FilingView, DocError> {
    let latest = latest_job(conn, document_id).await?;
    let state = latest.as_ref().map(|job| job.state.clone());
    let kind = latest.as_ref().map(|job| job.kind.clone());
    let active = matches!(state.as_deref(), Some("queued" | "running"));
    let failed = state.as_deref() == Some("failed");
    let checked = matches!(state.as_deref(), Some("filed" | "failed"));
    let retry = !active
        && failed
        && match (status, kind.as_deref()) {
            ("approved", Some("approval" | "recheck")) => true,
            ("voided", Some("void")) => true,
            ("signed_outside", Some("recheck")) => true,
            _ => false,
        };
    let recheck = !active
        && checked
        && matches!(status, "approved" | "signed_outside");
    Ok(FilingView {
        flag: flag_for(state.as_deref()),
        retry,
        recheck,
        status: state,
    })
}

pub async fn failed_count(db: &Db) -> Result<i64, DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT COUNT(*) FROM document d \
             WHERE ( \
                 SELECT state FROM filing_job j \
                 WHERE j.document_id = d.id ORDER BY j.id DESC LIMIT 1 \
             ) = 'failed'",
            (),
        )
        .await
        .map_err(|_| DocError::internal())?;
    let Some(row) = rows.next().await.map_err(|_| DocError::internal())? else {
        return Ok(0);
    };
    row.get(0).map_err(|_| DocError::internal())
}

pub async fn insert_approval_job(
    conn: &libsql::Connection,
    document_id: i64,
    at: &str,
) -> Result<i64, DocError> {
    let source = load_plan(conn, document_id, at).await?;
    insert_job(conn, document_id, "approval", &source.folder, &source.files, at).await
}

/// Queue the VOID copy only. The signed original is not in the file list.
pub async fn insert_void_job(
    conn: &libsql::Connection,
    document_id: i64,
    at: &str,
) -> Result<i64, DocError> {
    let named_at = approval_time(conn, document_id).await?.unwrap_or_else(|| at.to_string());
    let source = load_plan(conn, document_id, &named_at).await?;
    let void_sha = file_sha(conn, document_id, "void").await?;
    let name = void_name_from(&source)?;
    let files = vec![PlannedFile {
        role: "void".into(),
        name,
        sha256: void_sha,
    }];
    insert_job(conn, document_id, "void", &source.folder, &files, at).await
}

/// Recheck the signed file already in OneDrive. Nothing is copied.
pub async fn insert_recheck_job(
    conn: &libsql::Connection,
    document_id: i64,
    at: &str,
) -> Result<i64, DocError> {
    let source = load_plan(conn, document_id, at).await?;
    let files: Vec<PlannedFile> = source
        .files
        .into_iter()
        .filter(|item| item.role == "signed")
        .collect();
    if files.is_empty() {
        return Err(DocError::internal());
    }
    insert_job(conn, document_id, "recheck", &source.folder, &files, at).await
}

async fn approval_time(conn: &libsql::Connection, document_id: i64) -> Result<Option<String>, DocError> {
    let mut rows = conn
        .query(
            "SELECT approved_at_utc FROM approval_event \
             WHERE document_id = ?1 AND event_type = 'approve' \
             ORDER BY seq DESC LIMIT 1",
            params![document_id],
        )
        .await
        .map_err(|_| DocError::internal())?;
    let Some(row) = rows.next().await.map_err(|_| DocError::internal())? else {
        return Ok(None);
    };
    Ok(Some(row.get(0).map_err(|_| DocError::internal())?))
}

fn void_name_from(source: &Plan) -> Result<String, DocError> {
    let signed = source
        .files
        .iter()
        .find(|item| item.role == "signed")
        .ok_or_else(DocError::internal)?;
    let name = signed
        .name
        .strip_suffix(" SIGNED.pdf")
        .map(|stem| format!("{stem} VOID.pdf"))
        .ok_or_else(DocError::internal)?;
    Ok(name)
}

async fn file_sha(conn: &libsql::Connection, document_id: i64, kind: &str) -> Result<String, DocError> {
    let mut rows = conn
        .query(
            "SELECT sha256 FROM signed_file \
             WHERE document_id = ?1 AND kind = ?2 ORDER BY id DESC LIMIT 1",
            params![document_id, kind],
        )
        .await
        .map_err(|_| DocError::internal())?;
    let Some(row) = rows.next().await.map_err(|_| DocError::internal())? else {
        return Err(DocError::internal());
    };
    row.get(0).map_err(|_| DocError::internal())
}

pub async fn retry(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    document_id: i64,
) -> Result<(), DocError> {
    let latest = latest_job(&db.conn, document_id).await?;
    let kind = match latest.as_ref().map(|job| job.kind.as_str()) {
        Some("void") => "void",
        Some("recheck") => "recheck",
        _ => "approval",
    };
    queue_follow_up(db, files_dir, caller, document_id, kind).await
}

pub async fn recheck(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    document_id: i64,
) -> Result<(), DocError> {
    queue_follow_up(db, files_dir, caller, document_id, "recheck").await
}

pub async fn poll(db: &Db) {
    if let Err(err) = sync_and_ingest(db, &data_root()).await {
        tracing::error!("filing poll: {}", err.message);
    }
}

pub async fn sync_and_ingest(db: &Db, root: &Path) -> Result<(), DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id FROM filing_job WHERE state = 'queued' ORDER BY id",
            (),
        )
        .await
        .map_err(|_| DocError::internal())?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().await.map_err(|_| DocError::internal())? {
        ids.push(row.get::<i64>(0).map_err(|_| DocError::internal())?);
    }
    drop(rows);
    for id in ids {
        let dir = root.join("filing-outbox").join(id.to_string());
        if !dir.join("manifest.json").is_file() {
            write_manifest(db, root, id).await?;
        }
    }
    ingest(db, root).await
}

async fn queue_follow_up(
    db: &Db,
    files_dir: &Path,
    caller: &Caller,
    document_id: i64,
    kind: &str,
) -> Result<(), DocError> {
    if kind != "approval" && kind != "recheck" && kind != "void" {
        return Err(DocError::bad("unknown filing kind"));
    }
    let status = document_status(&db.conn, document_id).await?;
    let latest = latest_job(&db.conn, document_id).await?;
    let Some(latest) = latest else {
        return Err(DocError::conflict("nothing to file"));
    };
    let allowed = match (status.as_str(), kind, latest.kind.as_str()) {
        ("approved", "approval", "approval") => true,
        ("approved", "recheck", _) => true,
        ("signed_outside", "recheck", "recheck") => true,
        ("voided", "void", "void") => true,
        _ => false,
    };
    if !allowed {
        return Err(DocError::conflict("that document is not approved"));
    }
    if latest.state == "queued" || latest.state == "running" {
        return Err(DocError::conflict("filing is already queued"));
    }
    if kind != "recheck" && latest.state != "failed" {
        return Err(DocError::conflict("filing has not failed"));
    }
    if kind == "recheck" && latest.state != "filed" && latest.state != "failed" {
        return Err(DocError::conflict("nothing to re-check"));
    }
    let at = now_utc();
    begin(&db.conn).await?;
    let queued = async {
        let job_id = insert_job(
            &db.conn,
            document_id,
            kind,
            &latest.target_folder,
            &latest.files,
            &at,
        )
        .await?;
        audit_chain::write_audit(
            &db.conn,
            NewAudit {
                event_type: if kind == "recheck" {
                    "filing_recheck".into()
                } else {
                    "filing_retry".into()
                },
                actor_user_id: Some(caller.user.id),
                actor_name: caller.user.username.clone(),
                target: Some(doc_store::display_id(document_id)),
                reason: None,
                detail: Some(json!({ "job_id": job_id }).to_string()),
                at_utc: at.clone(),
            },
        )
        .await
        .map_err(|_| DocError::internal())?;
        Ok(job_id)
    }
    .await;
    let job_id = match queued {
        Ok(job_id) => {
            commit(&db.conn).await?;
            job_id
        }
        Err(err) => {
            rollback(&db.conn).await;
            return Err(err);
        }
    };
    let root = data_root_from_files(files_dir);
    if let Err(err) = write_manifest(db, &root, job_id).await {
        tracing::error!("filing manifest {job_id}: {}", err.message);
    }
    Ok(())
}

async fn insert_job(
    conn: &libsql::Connection,
    document_id: i64,
    kind: &str,
    folder: &str,
    files: &[PlannedFile],
    at: &str,
) -> Result<i64, DocError> {
    let payload = serde_json::to_string(files).map_err(|_| DocError::internal())?;
    conn.execute(
        "INSERT INTO filing_job \
            (document_id, kind, target_folder, files, state, attempts, created_at) \
         VALUES (?1, ?2, ?3, ?4, 'queued', 0, ?5)",
        params![document_id, kind, folder, payload, at],
    )
    .await
    .map_err(|_| DocError::internal())?;
    last_id(conn).await
}

struct Plan {
    folder: String,
    files: Vec<PlannedFile>,
}

async fn load_plan(conn: &libsql::Connection, document_id: i64, at: &str) -> Result<Plan, DocError> {
    let mut rows = conn
        .query(
            "SELECT t.name, t.folder_rule, v.description, v.document_date, v.sha256, \
                    p.document_date, p.short_description, s.sha256 \
             FROM document d \
             JOIN document_version v ON v.id = d.current_version_id \
             JOIN document_type t ON t.id = v.type_id \
             LEFT JOIN dividend_pack p ON p.id = v.dividend_pack_id \
             LEFT JOIN signed_file s ON s.document_id = d.id AND s.kind = 'signed' \
                AND s.id = ( \
                    SELECT id FROM signed_file \
                    WHERE document_id = d.id AND kind = 'signed' \
                    ORDER BY id DESC LIMIT 1 \
                ) \
             WHERE d.id = ?1",
            params![document_id],
        )
        .await
        .map_err(|_| DocError::internal())?;
    let Some(row) = rows.next().await.map_err(|_| DocError::internal())? else {
        return Err(DocError::not_found());
    };
    let type_name: String = row.get(0).map_err(|_| DocError::internal())?;
    let folder_rule: String = row.get(1).map_err(|_| DocError::internal())?;
    let description: String = row.get(2).map_err(|_| DocError::internal())?;
    let document_date: String = row.get(3).map_err(|_| DocError::internal())?;
    let original_sha: String = row.get(4).map_err(|_| DocError::internal())?;
    let pack_date: Option<String> = row.get(5).map_err(|_| DocError::internal())?;
    let pack_desc: Option<String> = row.get(6).map_err(|_| DocError::internal())?;
    let signed_sha: Option<String> = row.get(7).map_err(|_| DocError::internal())?;
    let signed_sha = signed_sha.ok_or_else(DocError::internal)?;
    let signed_on = signing_date(at)?;
    let folder = target_folder(&FolderSpec {
        folder_rule: &folder_rule,
        description: &description,
        document_date: &document_date,
        pack_date: pack_date.as_deref(),
        pack_description: pack_desc.as_deref(),
    })?;
    Ok(Plan {
        folder,
        files: vec![
            PlannedFile {
                role: "original".into(),
                name: file_name(&signed_on, &type_name, &description, FileMarker::Original),
                sha256: original_sha,
            },
            PlannedFile {
                role: "signed".into(),
                name: file_name(&signed_on, &type_name, &description, FileMarker::Signed),
                sha256: signed_sha,
            },
        ],
    })
}

pub async fn write_manifest(db: &Db, root: &Path, job_id: i64) -> Result<(), DocError> {
    let mut rows = db
        .conn
        .query(
            "SELECT document_id, kind, target_folder, files, state FROM filing_job WHERE id = ?1",
            params![job_id],
        )
        .await
        .map_err(|_| DocError::internal())?;
    let Some(row) = rows.next().await.map_err(|_| DocError::internal())? else {
        return Err(DocError::not_found());
    };
    let document_id: i64 = row.get(0).map_err(|_| DocError::internal())?;
    let kind: String = row.get(1).map_err(|_| DocError::internal())?;
    let target_folder: String = row.get(2).map_err(|_| DocError::internal())?;
    let files_json: String = row.get(3).map_err(|_| DocError::internal())?;
    let state: String = row.get(4).map_err(|_| DocError::internal())?;
    drop(rows);
    if state != "queued" {
        return Ok(());
    }
    let planned: Vec<PlannedFile> =
        serde_json::from_str(&files_json).map_err(|_| DocError::internal())?;
    let mut files = Vec::with_capacity(planned.len());
    for item in planned {
        let storage = storage_for(&db.conn, document_id, &item.role, &item.sha256).await?;
        let rel = rel_under(root, &storage)?;
        files.push(ManifestFile {
            role: item.role,
            name: item.name,
            sha256: item.sha256,
            rel_path: rel,
        });
    }
    let manifest = Manifest {
        job_id,
        document_id,
        display_id: doc_store::display_id(document_id),
        kind,
        target_folder,
        files,
        max_attempts: 3,
        test_only_bad_target: false,
    };
    let dir = root.join("filing-outbox").join(job_id.to_string());
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|_| DocError::internal())?;
    let body = serde_json::to_vec_pretty(&manifest).map_err(|_| DocError::internal())?;
    let tmp = dir.join("manifest.json.part");
    tokio::fs::write(&tmp, &body)
        .await
        .map_err(|_| DocError::internal())?;
    tokio::fs::rename(&tmp, dir.join("manifest.json"))
        .await
        .map_err(|_| DocError::internal())?;
    Ok(())
}

async fn storage_for(
    conn: &libsql::Connection,
    document_id: i64,
    role: &str,
    sha: &str,
) -> Result<String, DocError> {
    let sql = if role == "signed" || role == "void" {
        "SELECT storage_path FROM signed_file \
         WHERE document_id = ?1 AND sha256 = ?2 ORDER BY id DESC LIMIT 1"
    } else {
        "SELECT storage_path FROM document_version \
         WHERE document_id = ?1 AND sha256 = ?2 ORDER BY id DESC LIMIT 1"
    };
    let mut rows = conn
        .query(sql, params![document_id, sha])
        .await
        .map_err(|_| DocError::internal())?;
    let Some(row) = rows.next().await.map_err(|_| DocError::internal())? else {
        return Err(DocError::internal());
    };
    row.get(0).map_err(|_| DocError::internal())
}

fn rel_under(root: &Path, storage: &str) -> Result<String, DocError> {
    let rel = Path::new(storage)
        .strip_prefix(root)
        .map_err(|_| DocError::internal())?;
    let rel = rel.to_string_lossy().replace('\\', "/");
    if rel.is_empty() || rel.split('/').any(|part| part == "..") {
        return Err(DocError::internal());
    }
    Ok(rel)
}

async fn ingest(db: &Db, root: &Path) -> Result<(), DocError> {
    let outbox = root.join("filing-outbox");
    let mut entries = match tokio::fs::read_dir(&outbox).await {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(DocError::internal()),
    };
    let mut dirs = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(|_| DocError::internal())? {
        if entry.file_type().await.map_err(|_| DocError::internal())?.is_dir() {
            dirs.push(entry.path());
        }
    }
    for dir in dirs {
        let result_path = dir.join("result.json");
        if !result_path.is_file() || dir.join("ingested").is_file() {
            continue;
        }
        let body = tokio::fs::read(&result_path)
            .await
            .map_err(|_| DocError::internal())?;
        let parsed: JobResult = match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(_) => {
                tracing::error!("filing result in {} could not be read", dir.display());
                continue;
            }
        };
        apply_result(db, &dir, parsed).await?;
    }
    Ok(())
}

async fn apply_result(db: &Db, dir: &Path, parsed: JobResult) -> Result<(), DocError> {
    let Some(job_name) = dir.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    let Ok(dir_id) = job_name.parse::<i64>() else {
        return Ok(());
    };
    if dir_id != parsed.job_id || (parsed.state != "filed" && parsed.state != "failed") {
        tracing::error!("filing result {dir_id} was refused");
        return Ok(());
    }
    if parsed.attempts.is_empty() || parsed.attempts.len() > 12 {
        tracing::error!("filing result {dir_id} had no usable attempts");
        return Ok(());
    }
    let mut rows = db
        .conn
        .query(
            "SELECT state, document_id FROM filing_job WHERE id = ?1",
            params![parsed.job_id],
        )
        .await
        .map_err(|_| DocError::internal())?;
    let Some(row) = rows.next().await.map_err(|_| DocError::internal())? else {
        return Ok(());
    };
    let state: String = row.get(0).map_err(|_| DocError::internal())?;
    let document_id: i64 = row.get(1).map_err(|_| DocError::internal())?;
    drop(rows);
    if state != "queued" && state != "running" {
        mark_ingested(dir).await;
        return Ok(());
    }
    let attempts = parsed
        .attempts
        .iter()
        .map(|item| item.attempt)
        .max()
        .unwrap_or(0);
    let at = now_utc();
    begin(&db.conn).await?;
    let applied = async {
        for item in &parsed.attempts {
            if item.attempt < 1 {
                return Err(DocError::internal());
            }
            let observed = clean_sha(item.observed_sha256.as_deref());
            let when = if looks_like_utc(&item.at_utc) {
                item.at_utc.clone()
            } else {
                at.clone()
            };
            db.conn
                .execute(
                    "INSERT INTO filing_event \
                        (job_id, attempt, result, observed_sha256, error, at_utc) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        parsed.job_id,
                        item.attempt,
                        item.result.clone(),
                        observed,
                        item.error.clone(),
                        when,
                    ],
                )
                .await
                .map_err(|_| DocError::internal())?;
        }
        let changed = db
            .conn
            .execute(
                "UPDATE filing_job SET state = ?1, attempts = ?2 \
                 WHERE id = ?3 AND state IN ('queued', 'running')",
                params![parsed.state.clone(), attempts, parsed.job_id],
            )
            .await
            .map_err(|_| DocError::internal())?;
        if changed != 1 {
            return Err(DocError::conflict("filing is already queued"));
        }
        audit_chain::write_audit(
            &db.conn,
            NewAudit {
                event_type: "filing_result".into(),
                actor_user_id: None,
                actor_name: "tally".into(),
                target: Some(doc_store::display_id(document_id)),
                reason: None,
                detail: Some(
                    json!({
                        "job_id": parsed.job_id,
                        "state": parsed.state,
                        "attempts": attempts,
                    })
                    .to_string(),
                ),
                at_utc: at.clone(),
            },
        )
        .await
        .map_err(|_| DocError::internal())?;
        Ok(())
    }
    .await;
    match applied {
        Ok(()) => {
            commit(&db.conn).await?;
            mark_ingested(dir).await;
            Ok(())
        }
        Err(err) => {
            rollback(&db.conn).await;
            Err(err)
        }
    }
}

fn clean_sha(value: Option<&str>) -> Option<String> {
    let value = value?.trim().to_ascii_lowercase();
    if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(value)
    } else {
        None
    }
}

fn looks_like_utc(value: &str) -> bool {
    DateTime::parse_from_rfc3339(value).is_ok()
}

async fn mark_ingested(dir: &Path) {
    let _ = tokio::fs::write(dir.join("ingested"), b"ingested\n").await;
}

async fn latest_state(conn: &libsql::Connection, document_id: i64) -> Result<Option<String>, DocError> {
    Ok(latest_job(conn, document_id).await?.map(|job| job.state))
}

struct JobRow {
    state: String,
    kind: String,
    target_folder: String,
    files: Vec<PlannedFile>,
}

async fn latest_job(conn: &libsql::Connection, document_id: i64) -> Result<Option<JobRow>, DocError> {
    let mut rows = conn
        .query(
            "SELECT state, kind, target_folder, files FROM filing_job \
             WHERE document_id = ?1 ORDER BY id DESC LIMIT 1",
            params![document_id],
        )
        .await
        .map_err(|_| DocError::internal())?;
    let Some(row) = rows.next().await.map_err(|_| DocError::internal())? else {
        return Ok(None);
    };
    let files: String = row.get(3).map_err(|_| DocError::internal())?;
    let files: Vec<PlannedFile> = serde_json::from_str(&files).map_err(|_| DocError::internal())?;
    Ok(Some(JobRow {
        state: row.get(0).map_err(|_| DocError::internal())?,
        kind: row.get(1).map_err(|_| DocError::internal())?,
        target_folder: row.get(2).map_err(|_| DocError::internal())?,
        files,
    }))
}

async fn document_status(conn: &libsql::Connection, document_id: i64) -> Result<String, DocError> {
    let mut rows = conn
        .query(
            "SELECT status FROM document WHERE id = ?1",
            params![document_id],
        )
        .await
        .map_err(|_| DocError::internal())?;
    let Some(row) = rows.next().await.map_err(|_| DocError::internal())? else {
        return Err(DocError::not_found());
    };
    row.get(0).map_err(|_| DocError::internal())
}

async fn last_id(conn: &libsql::Connection) -> Result<i64, DocError> {
    let mut rows = conn
        .query("SELECT last_insert_rowid()", ())
        .await
        .map_err(|_| DocError::internal())?;
    let Some(row) = rows.next().await.map_err(|_| DocError::internal())? else {
        return Err(DocError::internal());
    };
    row.get(0).map_err(|_| DocError::internal())
}

fn now_utc() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

async fn begin(conn: &libsql::Connection) -> Result<(), DocError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .await
        .map_err(|_| DocError::internal())?;
    Ok(())
}

async fn commit(conn: &libsql::Connection) -> Result<(), DocError> {
    conn.execute_batch("COMMIT")
        .await
        .map_err(|_| DocError::internal())?;
    Ok(())
}

async fn rollback(conn: &libsql::Connection) {
    let _ = conn.execute_batch("ROLLBACK").await;
}

impl Serialize for PlannedFile {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut out = serializer.serialize_struct("PlannedFile", 3)?;
        out.serialize_field("role", &self.role)?;
        out.serialize_field("name", &self.name)?;
        out.serialize_field("sha256", &self.sha256)?;
        out.end()
    }
}

impl<'de> Deserialize<'de> for PlannedFile {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let role = value
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("original")
            .to_string();
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| serde::de::Error::missing_field("name"))?
            .to_string();
        let sha256 = value
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| serde::de::Error::missing_field("sha256"))?
            .to_string();
        Ok(Self { role, name, sha256 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_use_the_signing_date_and_drop_characters_onedrive_refuses() {
        let signed = file_name(
            "2026-07-02",
            "Board minutes",
            "A/B:C*D \"quote\"",
            FileMarker::Signed,
        );
        assert_eq!(signed, "2026-07-02 Board minutes A B C D quote SIGNED.pdf");
        let original = file_name(
            "2026-07-02",
            "Board minutes",
            "A/B:C*D \"quote\"",
            FileMarker::Original,
        );
        assert_eq!(original, "2026-07-02 Board minutes A B C D quote.pdf");
        let voided = file_name(
            "2026-12-16",
            "Director's loan statements",
            "Year end",
            FileMarker::Void,
        );
        assert_eq!(
            voided,
            "2026-12-16 Director's loan statements Year end VOID.pdf"
        );
        assert_eq!(
            with_doc_suffix(&signed, "D-000123"),
            "2026-07-02 Board minutes A B C D quote SIGNED (Doc D-000123).pdf"
        );
    }

    #[test]
    fn signing_date_follows_london_across_the_clock_change() {
        assert_eq!(signing_date("2026-12-16T23:30:00Z").unwrap(), "2026-12-16");
        assert_eq!(signing_date("2026-07-01T23:30:00Z").unwrap(), "2026-07-02");
    }

    #[test]
    fn each_kind_of_document_has_its_folder() {
        let board = target_folder(&FolderSpec {
            folder_rule: "Board Minutes/<YYYY>/",
            description: "Quarterly",
            document_date: "2026-12-16",
            pack_date: None,
            pack_description: None,
        })
        .unwrap();
        assert_eq!(board, "Documents/Financial/RemixMix/Board Minutes/2026");
        let resolution = target_folder(&FolderSpec {
            folder_rule: "Board Minutes/<YYYY>/",
            description: "Share allotment",
            document_date: "2025-01-02",
            pack_date: None,
            pack_description: None,
        })
        .unwrap();
        assert_eq!(
            resolution,
            "Documents/Financial/RemixMix/Board Minutes/2025"
        );
        let accounts = target_folder(&FolderSpec {
            folder_rule: "Management Accounts/<YYYY-MM>/",
            description: "November",
            document_date: "2026-11-30",
            pack_date: None,
            pack_description: None,
        })
        .unwrap();
        assert_eq!(
            accounts,
            "Documents/Financial/RemixMix/Management Accounts/2026-11"
        );
        let loan = target_folder(&FolderSpec {
            folder_rule: "Director Loan/<YYYY>/",
            description: "Statement",
            document_date: "2026-03-31",
            pack_date: None,
            pack_description: None,
        })
        .unwrap();
        assert_eq!(loan, "Documents/Financial/RemixMix/Director Loan/2026");
        let added = target_folder(&FolderSpec {
            folder_rule: "Contracts/<YYYY>/",
            description: "Lease",
            document_date: "2024-06-01",
            pack_date: None,
            pack_description: None,
        })
        .unwrap();
        assert_eq!(added, "Documents/Financial/RemixMix/Contracts/2024");
        let packed = target_folder(&FolderSpec {
            folder_rule: "Board Minutes/<YYYY>/",
            description: "Minute of the dividend",
            document_date: "2026-01-01",
            pack_date: Some("2026-12-16"),
            pack_description: Some("DLA clearance"),
        })
        .unwrap();
        assert_eq!(
            packed,
            "Documents/Financial/RemixMix/Dividends/2026-12-16 DLA clearance"
        );
        let voucher = target_folder(&FolderSpec {
            folder_rule: "Dividends/<YYYY-MM-DD> <short description>/",
            description: "Interim",
            document_date: "2026-12-16",
            pack_date: None,
            pack_description: None,
        })
        .unwrap();
        assert_eq!(
            voucher,
            "Documents/Financial/RemixMix/Dividends/2026-12-16 Interim"
        );
    }

    #[tokio::test]
    async fn a_failed_check_keeps_the_approval_and_a_retry_queues_another_job() {
        let db = test_db().await;
        let dir = temp_dir();
        let preparer = caller(user_with_role(&db, "finance-preparer", Some("preparer"), 0).await);
        let john_user = user_with_role(&db, "john", Some("approver"), 1).await;
        let approver = caller(john_user.clone());
        let code = enrol(&db, john_user.id, "john").await;
        let minutes = type_id(&db, "board_minutes").await;
        let doc = doc_store::upload(
            &db,
            &dir,
            &preparer,
            upload_input(minutes, "minute.pdf"),
        )
        .await
        .unwrap();
        let version = &doc.versions[0];
        let approved = doc_store::approve_document(
            &db,
            &dir,
            &approver,
            doc.id,
            doc_store::ApproveDocument {
                code,
                version_id: version.id,
                sha256: version.sha256.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(approved.status, "approved");
        assert_eq!(approved.filing_status.as_deref(), Some("queued"));
        assert!(approved.filing_flag.is_none());
        let manifest_path = dir
            .join("filing-outbox")
            .join("1")
            .join("manifest.json");
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(
            manifest["target_folder"],
            "Documents/Financial/RemixMix/Board Minutes/2026"
        );
        let names: Vec<_> = manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names.len(), 2);
        assert!(names[0].contains("Board minutes"));
        assert!(names[0].contains("Synthetic test record"));
        assert!(!names[0].contains("SIGNED"));
        assert!(names[1].ends_with(" SIGNED.pdf"));
        assert_eq!(manifest["files"][0]["sha256"], version.sha256);
        assert_eq!(
            manifest["files"][1]["sha256"],
            approved.approval.as_ref().unwrap().signed_sha256
        );
        assert!(manifest["test_only_bad_target"].is_null());

        let result = json!({
            "job_id": 1,
            "state": "failed",
            "attempts": [
                {"attempt": 1, "result": "failed", "observed_sha256": null, "error": "test-only bad target", "at_utc": "2026-12-17T00:00:00Z"},
                {"attempt": 2, "result": "failed", "observed_sha256": null, "error": "test-only bad target", "at_utc": "2026-12-17T00:01:00Z"},
                {"attempt": 3, "result": "failed", "observed_sha256": null, "error": "test-only bad target", "at_utc": "2026-12-17T00:06:00Z"}
            ]
        });
        let job_dir = dir.join("filing-outbox").join("1");
        std::fs::write(job_dir.join("result.json"), result.to_string()).unwrap();
        sync_and_ingest(&db, &dir).await.unwrap();
        let after = doc_store::get_document(&db, &approver, doc.id).await.unwrap();
        assert_eq!(after.status, "approved");
        assert_eq!(after.filing_flag.as_deref(), Some(FILING_FLAG));
        assert!(after.actions.retry_filing);
        assert!(after.actions.recheck);
        assert_eq!(failed_count(&db).await.unwrap(), 1);
        let events = scalar(&db, "SELECT COUNT(*) FROM filing_event").await;
        assert_eq!(events, 3);
        let attempts = scalar(&db, "SELECT attempts FROM filing_job WHERE id = 1").await;
        assert_eq!(attempts, 3);

        doc_store::retry_filing(&db, &dir, &preparer, doc.id)
            .await
            .unwrap();
        let retried = doc_store::get_document(&db, &approver, doc.id).await.unwrap();
        assert_eq!(retried.status, "approved");
        assert_eq!(retried.filing_status.as_deref(), Some("queued"));
        assert!(retried.filing_flag.is_none());
        assert!(dir.join("filing-outbox").join("2").join("manifest.json").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn test_db() -> Db {
        let crypto = crate::crypto::Crypto::from_b64(
            &base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [7u8; 32]),
        )
        .unwrap();
        let database = libsql::Builder::new_local(":memory:").build().await.unwrap();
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
        let id = crate::auth::create_user(db, username, "a-strong-password")
            .await
            .unwrap();
        db.conn
            .execute(
                "UPDATE users SET role = ?1, is_admin = ?2 WHERE id = ?3",
                params![role, admin, id],
            )
            .await
            .unwrap();
        crate::auth::find_user_by_id(db, id).await.unwrap().unwrap()
    }

    fn caller(user: crate::auth::User) -> Caller {
        Caller {
            user,
            sign_in: crate::access::SignInRoute::TallySession,
        }
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tally-c5-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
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

    fn upload_input(type_id: i64, name: &str) -> doc_store::UploadInput {
        doc_store::UploadInput {
            filename: name.into(),
            bytes: crate::pdf_sign::sample_pdf(&[crate::pdf_sign::SamplePage {
                width: 612.0,
                height: 792.0,
                rotate: 0,
                inherit_media_box: false,
                label: "Synthetic test record",
            }])
            .unwrap(),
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

    async fn enrol(db: &Db, id: i64, username: &str) -> String {
        let secret = crate::auth::fresh_totp_secret();
        crate::auth::save_totp_secret(db, id, &secret, &crate::auth::new_recovery_codes(1))
            .await
            .unwrap();
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        crate::auth::make_totp(&secret, username)
            .unwrap()
            .generate((now / 30) * 30)
    }

    async fn scalar(db: &Db, sql: &str) -> i64 {
        let mut rows = db.conn.query(sql, ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }
}
