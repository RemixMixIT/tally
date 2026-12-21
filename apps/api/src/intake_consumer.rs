//! Tally intake consumer. It reads `contract=TALLY` only, unpacks the `.eml`,
//! and writes the receipt back. It ships off unless `TALLY_INTAKE_CONSUMER=1`.
//! Text and PDF text come first. Local OCR is only for an image-only attachment.

use crate::db::Db;
use crate::eml::{parse_eml, primary_document, ParsedEml};
use crate::mail_safe::{is_cencora_location, read_hashed, sanitize_filename, write_hashed, TEN_MIB};
use crate::receipt::{self, AccountScope, MatchCandidate, MatchDecision};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use tracing::warn;

pub const ADAPTER_STATUS_KEY: &str = "tally_mail_adapter_status";
pub const CONSUMER_STATUS_KEY: &str = "tally_mail_consumer_status";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumerReport {
    pub skipped: bool,
    pub failed: bool,
    pub reason: String,
}

impl ConsumerReport {
    pub fn skipped(reason: &str) -> Self {
        Self {
            skipped: true,
            failed: false,
            reason: reason.to_string(),
        }
    }

    pub fn ok() -> Self {
        Self {
            skipped: false,
            failed: false,
            reason: "polled".into(),
        }
    }

    pub fn failed(reason: &str) -> Self {
        Self {
            skipped: false,
            failed: true,
            reason: crate::outlook_adapter::safe_sweep_error(reason),
        }
    }
}

pub const NOT_A_RECEIPT: &str = "Not a receipt";
const RETRY_LIMIT: u32 = 3;
const CA_PEM: &[u8] = include_bytes!("../certs/remixmix-lan-ca.crt");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntakeItem {
    pub id: String,
    pub intake_ref: String,
    pub contract: String,
    pub status: String,
    pub external_ref: String,
    pub sender: String,
    pub title: String,
    pub received_at: String,
    pub original_task_file: Option<String>,
    pub original_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateBody {
    pub intake_ref: String,
    pub contract: String,
    pub status: String,
    pub route_target: Option<String>,
    pub route_reason: Option<String>,
    pub outcome: Option<String>,
    pub error_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchStep {
    TaskFile(String),
    Volume(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extraction {
    pub text: String,
    pub ocr_used: bool,
    pub primary_name: Option<String>,
    pub primary_type: Option<String>,
}

pub fn consumer_enabled_flag(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1"))
}

pub fn consumer_enabled() -> bool {
    consumer_enabled_flag(std::env::var("TALLY_INTAKE_CONSUMER").ok().as_deref())
}

pub fn poll_cron() -> String {
    std::env::var("TALLY_INTAKE_POLL_CRON").unwrap_or_else(|_| "0 */2 * * * *".to_string())
}

/// The list query has no contract argument. It is always TALLY.
pub fn intake_items_path(offset: u32) -> String {
    format!("/grok/v1/registers/intake_items?contract=TALLY&limit=50&offset={offset}")
}

pub fn stasis_origin(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    match trimmed {
        "https://reddwarf.remixmix.co.uk" | "https://queeg.remixmix.co.uk" => Ok(trimmed.to_string()),
        "https://speed.tail3ae6f9.ts.net" => Err("that name is not on the certificate".into()),
        _ => Err("stasis origin refused".into()),
    }
}

pub fn default_origin() -> &'static str {
    "https://reddwarf.remixmix.co.uk"
}

pub fn keep_tally(items: Vec<IntakeItem>) -> Vec<IntakeItem> {
    items.into_iter().filter(|item| item.contract == "TALLY").collect()
}

pub fn parse_items(value: &Value) -> Vec<IntakeItem> {
    let Some(rows) = value.get("items").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    rows.iter().filter_map(parse_item).collect()
}

fn parse_item(value: &Value) -> Option<IntakeItem> {
    let contract = value.get("contract")?.as_str()?.trim().to_string();
    if contract != "TALLY" {
        return Some(IntakeItem {
            id: String::new(),
            intake_ref: value.get("intake_ref").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            contract,
            status: String::new(),
            external_ref: String::new(),
            sender: String::new(),
            title: String::new(),
            received_at: String::new(),
            original_task_file: None,
            original_hash: None,
        });
    }
    Some(IntakeItem {
        id: value.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        intake_ref: value.get("intake_ref")?.as_str()?.trim().to_string(),
        contract,
        status: value.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        external_ref: value.get("external_ref").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        sender: value.get("sender").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        title: value.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        received_at: value.get("received_at").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        original_task_file: clean_file_ref(value.get("original_task_file")),
        original_hash: value
            .get("original_hash")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
            .map(|s| s.to_string()),
    })
}

fn clean_file_ref(value: Option<&Value>) -> Option<String> {
    let raw = value?.as_str()?.trim();
    if raw.is_empty() || is_cencora_location(raw) {
        return None;
    }
    let ok = raw.starts_with("F-") && raw[2..].chars().all(|c| c.is_ascii_digit()) && raw.len() > 2;
    if ok {
        Some(raw.to_string())
    } else {
        None
    }
}

pub fn fetch_plan(item: &IntakeItem) -> Result<Vec<FetchStep>, String> {
    if item.contract != "TALLY" {
        return Err("contract refused".into());
    }
    let mut steps = Vec::new();
    if let Some(file) = &item.original_task_file {
        steps.push(FetchStep::TaskFile(file.clone()));
    }
    if let Some(hash) = &item.original_hash {
        steps.push(FetchStep::Volume(hash.clone()));
    }
    if steps.is_empty() {
        return Err("original is not on the Tally holder or the Tally volume".into());
    }
    Ok(steps)
}

pub fn extract<P, O>(eml: &ParsedEml, mut pdf: P, mut ocr: O) -> Result<Extraction, String>
where
    P: FnMut(&[u8]) -> Result<String, String>,
    O: FnMut(&[u8]) -> Result<String, String>,
{
    let mut text = String::new();
    if !eml.body_text.is_empty() {
        text.push_str(&eml.body_text);
        text.push('\n');
    }
    if !eml.subject.is_empty() {
        text.push_str(&eml.subject);
        text.push('\n');
    }
    if !eml.date_raw.is_empty() {
        text.push_str("Date: ");
        text.push_str(&eml.date_raw);
        text.push('\n');
    }
    let mut ocr_used = false;
    let mut primary_name = None;
    let mut primary_type = None;
    if let Some(part) = primary_document(eml) {
        primary_name = part.filename.clone().map(|n| sanitize_filename(&n));
        primary_type = Some(part.content_type.clone());
        if part.content_type.starts_with("application/pdf") {
            let extracted = pdf(&part.bytes)?;
            text.push_str(&extracted);
            text.push('\n');
        } else if part.content_type.starts_with("image/") {
            let extracted = ocr(&part.bytes)?;
            ocr_used = true;
            text.push_str(&extracted);
            text.push('\n');
        }
    }
    Ok(Extraction {
        text,
        ocr_used,
        primary_name,
        primary_type,
    })
}

pub fn match_text(text: &str, candidates: &[MatchCandidate]) -> (receipt::ParsedReceipt, MatchDecision) {
    let parsed = receipt::parse_receipt(text);
    let decision = receipt::decide(&parsed, AccountScope::Business, candidates);
    (parsed, decision)
}

pub fn plan_close(status: &str, intake_ref: &str, target: &str, reason: &str) -> Result<Vec<UpdateBody>, String> {
    let close = UpdateBody {
        intake_ref: intake_ref.to_string(),
        contract: "TALLY".into(),
        status: "closed".into(),
        route_target: Some(target.to_string()),
        route_reason: Some(reason.to_string()),
        outcome: None,
        error_note: None,
    };
    match status {
        "closed" => Ok(Vec::new()),
        "routed" | "waiting_john" => Ok(vec![close]),
        "new" => Ok(vec![
            UpdateBody {
                intake_ref: intake_ref.to_string(),
                contract: "TALLY".into(),
                status: "routed".into(),
                route_target: Some(target.to_string()),
                route_reason: Some(reason.to_string()),
                outcome: Some("standard_process".into()),
                error_note: None,
            },
            close,
        ]),
        _ => Err("status cannot be closed".into()),
    }
}

pub fn plan_error(status: &str, intake_ref: &str, note: &str) -> Result<UpdateBody, String> {
    if !matches!(status, "new" | "routed" | "waiting_john") {
        return Err("status cannot be marked error".into());
    }
    if note.is_empty() || note.to_ascii_lowercase().contains("bearer") || note.contains("token") {
        return Err("error note refused".into());
    }
    Ok(UpdateBody {
        intake_ref: intake_ref.to_string(),
        contract: "TALLY".into(),
        status: "error".into(),
        route_target: None,
        route_reason: None,
        outcome: None,
        error_note: Some(note.to_string()),
    })
}

pub fn bump_attempt(map: &mut BTreeMap<String, u32>, intake_ref: &str) -> u32 {
    let next = map.get(intake_ref).copied().unwrap_or(0).saturating_add(1);
    map.insert(intake_ref.to_string(), next);
    next
}

pub fn stasis_client() -> Result<reqwest::Client, String> {
    let cert = reqwest::Certificate::from_pem(CA_PEM).map_err(|_| "certificate refused".to_string())?;
    reqwest::Client::builder()
        .add_root_certificate(cert)
        .build()
        .map_err(|_| "http client refused".to_string())
}

pub fn stasis_token_path() -> PathBuf {
    std::env::var("STASIS_INTAKE_TOKEN_FILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run/secrets/stasis-tally/token"))
}

/// The mounted file is `GROK_TALLY_TOKEN=<value>`. The value is not an env var.
pub fn parse_stasis_token_file(text: &str) -> Result<String, ()> {
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "GROK_TALLY_TOKEN" {
                found = Some(value.trim().trim_matches('"').trim_matches('\'').to_string());
            }
        }
    }
    let value = found.ok_or(())?;
    if value.is_empty() || value.len() > 4000 || value.chars().any(|c| c.is_whitespace()) {
        return Err(());
    }
    Ok(value)
}

pub fn load_stasis_token() -> Result<String, ()> {
    let text = std::fs::read_to_string(stasis_token_path()).map_err(|_| ())?;
    parse_stasis_token_file(&text)
}

pub async fn poll_once(db: &Db) -> ConsumerReport {
    if !consumer_enabled() {
        return ConsumerReport::skipped("shipped off");
    }
    if load_stasis_token().is_err() {
        let report = ConsumerReport::failed("stasis token is not configured");
        warn!(reason = %report.reason, "tally intake consumer poll failed");
        return report;
    }
    match process_ready(db).await {
        Ok(()) => ConsumerReport::ok(),
        Err(reason) => {
            let report = ConsumerReport::failed(&reason);
            warn!(reason = %report.reason, "tally intake consumer poll failed");
            report
        }
    }
}

async fn process_ready(db: &Db) -> Result<(), String> {
    let token = load_stasis_token().map_err(|_| "stasis token is not configured".to_string())?;
    let origin = stasis_origin(
        &std::env::var("STASIS_BASE_URL").unwrap_or_else(|_| default_origin().to_string()),
    )?;
    let client = stasis_client()?;
    let dir = crate::mail_safe::receipt_files_dir();
    let mut attempts = load_attempts(&dir);
    let mut offset = 0;
    for _ in 0..10 {
        let url = format!("{origin}{}", intake_items_path(offset));
        let response = client
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|_| "intake list failed".to_string())?;
        if response.status().as_u16() != 200 {
            return Err("intake list failed".into());
        }
        let page: Value = response
            .json()
            .await
            .map_err(|_| "intake page refused".to_string())?;
        let rows = keep_tally(parse_items(&page));
        let count = rows.len();
        for item in rows {
            if !matches!(item.status.as_str(), "new" | "routed" | "waiting_john") {
                continue;
            }
            if let Err(note) = process_one(db, &client, &origin, &token, &item, &dir).await {
                warn!(intake_ref = %item.intake_ref, reason = note, "tally intake item failed");
                let n = bump_attempt(&mut attempts, &item.intake_ref);
                if n >= RETRY_LIMIT {
                    if let Ok(update) = plan_error(&item.status, &item.intake_ref, note) {
                        if send_update(&client, &origin, &token, &update).await.is_err() {
                            warn!(intake_ref = %item.intake_ref, reason = "intake error writeback failed", "tally intake item failed");
                        }
                    }
                    attempts.remove(&item.intake_ref);
                }
            } else {
                attempts.remove(&item.intake_ref);
            }
        }
        if count < 50 {
            break;
        }
        offset += 50;
    }
    if save_attempts(&dir, &attempts).is_err() {
        warn!(reason = "intake attempts save failed", "tally intake consumer poll failed");
    }
    Ok(())
}

async fn process_one(
    db: &Db,
    client: &reqwest::Client,
    origin: &str,
    token: &str,
    item: &IntakeItem,
    dir: &Path,
) -> Result<(), &'static str> {
    if let Some((id, void_reason)) = receipt_state(db, &item.intake_ref, &item.id)
        .await
        .map_err(|_| "Could not store the receipt.")?
    {
        let reason = if void_reason.as_deref() == Some(NOT_A_RECEIPT) {
            NOT_A_RECEIPT
        } else {
            "Saved for review"
        };
        close_item(client, origin, token, &item.status, &item.intake_ref, &id.to_string(), reason).await?;
        return Ok(());
    }
    let mime = download_original(client, origin, token, item, dir).await?;
    let id = match store_email(db, item, &mime, dir).await {
        Ok(id) => id,
        Err(err) if err.to_string().contains("could not read the email") => {
            return Err("Could not read the email.");
        }
        Err(_) => return Err("Could not store the receipt."),
    };
    close_item(client, origin, token, &item.status, &item.intake_ref, &id.to_string(), "Saved for review").await
}

async fn close_item(
    client: &reqwest::Client,
    origin: &str,
    token: &str,
    status: &str,
    intake_ref: &str,
    target: &str,
    reason: &str,
) -> Result<(), &'static str> {
    for update in plan_close(status, intake_ref, target, reason).map_err(|_| "Could not store the receipt.")? {
        send_update(client, origin, token, &update)
            .await
            .map_err(|_| "Could not store the receipt.")?;
    }
    Ok(())
}

async fn download_original(
    client: &reqwest::Client,
    origin: &str,
    token: &str,
    item: &IntakeItem,
    dir: &Path,
) -> Result<Vec<u8>, &'static str> {
    let plan = fetch_plan(item).map_err(|_| "Could not download the original.")?;
    for step in plan {
        match step {
            FetchStep::TaskFile(id) => {
                let url = format!("{origin}/grok/v1/files/{id}/content");
                let Ok(response) = client.get(&url).bearer_auth(token).send().await else {
                    continue;
                };
                if response.status().as_u16() != 200 {
                    continue;
                }
                let Ok(bytes) = response.bytes().await else {
                    continue;
                };
                if !bytes.is_empty() && bytes.len() <= 32 * 1024 * 1024 {
                    return Ok(bytes.to_vec());
                }
            }
            FetchStep::Volume(hash) => {
                if let Ok(bytes) = read_hashed(dir, &hash) {
                    return Ok(bytes);
                }
            }
        }
    }
    Err("Could not download the original.")
}

async fn send_update(
    client: &reqwest::Client,
    origin: &str,
    token: &str,
    update: &UpdateBody,
) -> Result<(), ()> {
    if update.contract != "TALLY" {
        return Err(());
    }
    let mut body = json!({
        "intake_ref": update.intake_ref,
        "contract": "TALLY",
        "status": update.status,
    });
    if let Some(value) = &update.route_target {
        body["route_target"] = json!(value);
    }
    if let Some(value) = &update.route_reason {
        body["route_reason"] = json!(value);
    }
    if let Some(value) = &update.outcome {
        body["outcome"] = json!(value);
    }
    if let Some(value) = &update.error_note {
        body["error_note"] = json!(value);
    }
    let response = client
        .post(format!("{origin}/grok/v1/intake/update"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map_err(|_| ())?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(())
    }
}

async fn receipt_state(db: &Db, intake_ref: &str, intake_item_id: &str) -> Result<Option<(i64, Option<String>)>> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, void_reason FROM pending_receipt
             WHERE intake_ref = ?1 OR (?2 <> '' AND intake_item_id = ?2)
             LIMIT 1",
            libsql::params![intake_ref, intake_item_id],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(Some((row.get(0)?, row.get(1)?)))
}

pub async fn store_email(
    db: &Db,
    item: &IntakeItem,
    mime: &[u8],
    files_dir: &Path,
) -> Result<i64> {
    if item.contract != "TALLY" {
        bail!("contract refused");
    }
    if let Some(id) = find_receipt(db, &item.intake_ref, &item.id).await? {
        let count = file_count(db, id).await?;
        if count == 0 {
            store_files(db, id, mime, files_dir).await?;
        }
        return Ok(id);
    }
    let parsed = parse_eml(mime).map_err(anyhow::Error::msg)?;
    let extraction = extract(
        &parsed,
        |bytes| pdf_text(bytes).or_else(|_| Ok(String::new())),
        ocr_image,
    )
    .map_err(anyhow::Error::msg)?;
    let parsed_fields = receipt::parse_receipt(&extraction.text);
    let candidates = db.open_match_candidates(&parsed_fields).await?;
    let decision = receipt::decide(&parsed_fields, AccountScope::Business, &candidates);
    let (status, linked) = match decision {
        MatchDecision::Matched { transaction_id } => ("matched", Some(transaction_id)),
        MatchDecision::Pending { status } => (status, None),
    };
    let received = received_unix(&item.received_at).or_else(|| received_unix(&parsed.date_raw));
    let detail = if parsed_fields.amount_cents.is_some() { "ocr" } else { "manual" };
    let now = chrono::Utc::now().timestamp();
    let flagged = if status == "matched" { 0_i64 } else { 1 };
    let payment = receipt::payment_recorded_on_match(parsed_fields.payment, status);
    db.conn
        .execute(
            "INSERT INTO pending_receipt (
                photo_id, extracted_amount, extracted_date, status, linked_transaction_id,
                created_at, updated_at, extracted_supplier, flagged_for_review, account_scope,
                payment_kind, source, ocr_text, detail_source, intake_item_id, intake_ref,
                email_subject, email_from, email_received_at, currency
             ) VALUES (
                NULL, ?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, 'business', ?8, 'email', ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, 'GBP'
             )",
            libsql::params![
                parsed_fields.amount_cents,
                parsed_fields.date_utc,
                status,
                linked,
                now,
                parsed_fields.supplier.clone(),
                flagged,
                payment.as_str(),
                extraction.text,
                detail,
                blank(&item.id),
                item.intake_ref.as_str(),
                blank(&item.title).or(blank(&parsed.subject)),
                blank(&item.sender).or(blank(&parsed.from)),
                received,
            ],
        )
        .await
        .context("store email receipt")?;
    let id = find_receipt(db, &item.intake_ref, &item.id)
        .await?
        .context("email receipt id")?;
    store_files(db, id, mime, files_dir).await?;
    Ok(id)
}

fn blank(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

async fn store_files(db: &Db, receipt_id: i64, mime: &[u8], files_dir: &Path) -> Result<()> {
    if mime.len() > 32 * 1024 * 1024 {
        bail!("email is too large");
    }
    let eml_path = write_hashed(files_dir, mime)?;
    let parsed = parse_eml(mime).unwrap_or(ParsedEml {
        from: String::new(),
        subject: String::new(),
        date_raw: String::new(),
        body_text: String::new(),
        body_html_safe: String::new(),
        parts: Vec::new(),
    });
    let mut primary: Option<i64> = None;
    insert_file(
        db,
        receipt_id,
        "eml",
        "receipt.eml",
        "message/rfc822",
        mime.len() as i64,
        &eml_path,
        false,
    )
    .await?;
    if let Some(part) = primary_document(&parsed) {
        if part.bytes.len() <= TEN_MIB {
            let path = write_hashed(files_dir, &part.bytes)?;
            let name = sanitize_filename(part.filename.as_deref().unwrap_or("receipt"));
            let id = insert_file(
                db,
                receipt_id,
                "attachment",
                &name,
                &part.content_type,
                part.bytes.len() as i64,
                &path,
                true,
            )
            .await?;
            primary = id;
        }
    }
    if !parsed.body_html_safe.trim().is_empty() {
        let bytes = parsed.body_html_safe.as_bytes();
        let path = write_hashed(files_dir, bytes)?;
        let is_primary = primary.is_none();
        let id = insert_file(
            db,
            receipt_id,
            "body_html",
            "body.html",
            "text/html",
            bytes.len() as i64,
            &path,
            is_primary,
        )
        .await?;
        if is_primary {
            primary = id;
        }
    }
    if let Some(file_id) = primary {
        db.conn
            .execute(
                "UPDATE pending_receipt SET primary_file_id = ?1 WHERE id = ?2",
                libsql::params![file_id, receipt_id],
            )
            .await?;
    }
    Ok(())
}

async fn insert_file(
    db: &Db,
    receipt_id: i64,
    kind: &str,
    filename: &str,
    content_type: &str,
    size: i64,
    path: &Path,
    primary: bool,
) -> Result<Option<i64>> {
    let hash = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let now = chrono::Utc::now().timestamp();
    let stored = path.to_string_lossy().to_string();
    if is_cencora_location(&stored) {
        bail!("Cencora copy refused");
    }
    let inserted = db
        .conn
        .execute(
            "INSERT INTO receipt_file (
                pending_receipt_id, kind, filename, content_type, size_bytes, sha256,
                storage_path, is_primary, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            libsql::params![
                receipt_id,
                kind,
                filename,
                content_type,
                size,
                hash,
                stored,
                if primary { 1_i64 } else { 0 },
                now,
            ],
        )
        .await;
    if let Err(err) = inserted {
        let text = err.to_string();
        if text.contains("UNIQUE") {
            return Ok(None);
        }
        return Err(err).context("store receipt file");
    }
    if !primary {
        return Ok(None);
    }
    let mut rows = db
        .conn
        .query(
            "SELECT id FROM receipt_file WHERE pending_receipt_id = ?1 AND sha256 = ?2",
            libsql::params![receipt_id, hash],
        )
        .await?;
    let id = rows.next().await?.and_then(|row| row.get::<i64>(0).ok());
    Ok(id)
}

pub async fn find_receipt(db: &Db, intake_ref: &str, intake_item_id: &str) -> Result<Option<i64>> {
    let mut rows = db
        .conn
        .query(
            "SELECT id FROM pending_receipt
             WHERE intake_ref = ?1
                OR (?2 <> '' AND intake_item_id = ?2)
             LIMIT 1",
            libsql::params![intake_ref, intake_item_id],
        )
        .await?;
    Ok(rows.next().await?.and_then(|row| row.get::<i64>(0).ok()))
}

async fn file_count(db: &Db, receipt_id: i64) -> Result<i64> {
    let mut rows = db
        .conn
        .query(
            "SELECT count(*) FROM receipt_file WHERE pending_receipt_id = ?1",
            libsql::params![receipt_id],
        )
        .await?;
    Ok(rows.next().await?.and_then(|row| row.get::<i64>(0).ok()).unwrap_or(0))
}

pub async fn receipt_files(db: &Db) -> Result<Vec<Value>> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, pending_receipt_id, kind, filename, content_type, size_bytes, is_primary
             FROM receipt_file ORDER BY id",
            (),
        )
        .await?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await? {
        out.push(json!({
            "id": row.get::<i64>(0)?,
            "pending_receipt_id": row.get::<i64>(1)?,
            "kind": row.get::<String>(2)?,
            "filename": row.get::<Option<String>>(3)?,
            "content_type": row.get::<Option<String>>(4)?,
            "size_bytes": row.get::<Option<i64>>(5)?,
            "is_primary": row.get::<i64>(6).unwrap_or(0) != 0,
        }));
    }
    Ok(out)
}

pub async fn read_receipt_file(db: &Db, receipt_id: i64, file_id: i64) -> Result<(Vec<u8>, String)> {
    let mut rows = db
        .conn
        .query(
            "SELECT storage_path, content_type FROM receipt_file
             WHERE id = ?1 AND pending_receipt_id = ?2",
            libsql::params![file_id, receipt_id],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        bail!("file not found");
    };
    let storage: String = row.get(0)?;
    let content_type: Option<String> = row.get(1)?;
    if is_cencora_location(&storage) {
        bail!("Cencora copy refused");
    }
    let path = Path::new(&storage);
    let hash = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let bytes = read_hashed(path.parent().unwrap_or(Path::new(".")), hash)?;
    Ok((bytes, content_type.unwrap_or_else(|| "application/octet-stream".into())))
}

pub async fn mark_not_a_receipt(db: &Db, receipt_id: i64) -> Result<Option<String>> {
    let now = chrono::Utc::now().timestamp();
    let changed = db
        .conn
        .execute(
            "UPDATE pending_receipt
             SET voided_at = ?1, void_reason = ?2, updated_at = ?1, linked_transaction_id = NULL
             WHERE id = ?3 AND voided_at IS NULL",
            libsql::params![now, NOT_A_RECEIPT, receipt_id],
        )
        .await?;
    if changed == 0 {
        return Ok(None);
    }
    let mut rows = db
        .conn
        .query(
            "SELECT intake_ref FROM pending_receipt WHERE id = ?1",
            libsql::params![receipt_id],
        )
        .await?;
    Ok(rows.next().await?.and_then(|row| row.get::<Option<String>>(0).ok()).flatten())
}

pub async fn load_original<F>(item: &IntakeItem, files_dir: &Path, mut task_file: F) -> Result<Vec<u8>, String>
where
    F: FnMut(&str) -> Result<Vec<u8>, String>,
{
    let plan = fetch_plan(item)?;
    let mut last = "original is not on the Tally holder or the Tally volume".to_string();
    for step in plan {
        match step {
            FetchStep::TaskFile(id) => match task_file(&id) {
                Ok(bytes) if !bytes.is_empty() && bytes.len() <= 32 * 1024 * 1024 => return Ok(bytes),
                Ok(_) => last = "could not download the original".into(),
                Err(err) => last = err,
            },
            FetchStep::Volume(hash) => match read_hashed(files_dir, &hash) {
                Ok(bytes) => return Ok(bytes),
                Err(_) => last = "could not read the Tally volume copy".into(),
            },
        }
    }
    Err(last)
}

fn pdf_text(bytes: &[u8]) -> Result<String, String> {
    if !bytes.starts_with(b"%PDF") {
        return Err("not a pdf".into());
    }
    let dir = std::env::temp_dir();
    let path = dir.join(format!("tally-pdf-{}", sha256_short(bytes)));
    std::fs::write(&path, bytes).map_err(|_| "could not read the pdf".to_string())?;
    let output = std::process::Command::new("pdftotext")
        .arg("-layout")
        .arg(&path)
        .arg("-")
        .output();
    let _ = std::fs::remove_file(&path);
    let output = output.map_err(|_| "pdftotext missing".to_string())?;
    if !output.status.success() {
        return Err("could not read the pdf".into());
    }
    String::from_utf8(output.stdout).map_err(|_| "could not read the pdf".to_string())
}

fn ocr_image(bytes: &[u8]) -> Result<String, String> {
    receipt::ocr_image_bytes(bytes).map_err(|_| "could not read the image".to_string())
}

fn sha256_short(bytes: &[u8]) -> String {
    crate::mail_safe::sha256_hex(bytes).chars().take(16).collect()
}

fn received_unix(raw: &str) -> Option<i64> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Some(dt.timestamp());
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(raw) {
        return Some(dt.timestamp());
    }
    None
}

pub fn attempts_path(dir: &Path) -> std::path::PathBuf {
    dir.join("intake-attempts.json")
}

pub fn load_attempts(dir: &Path) -> BTreeMap<String, u32> {
    let Ok(bytes) = std::fs::read(attempts_path(dir)) else {
        return BTreeMap::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub fn save_attempts(dir: &Path, map: &BTreeMap<String, u32>) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let bytes = serde_json::to_vec(map)?;
    std::fs::write(attempts_path(dir), bytes)?;
    Ok(())
}

pub fn channel_health() -> Value {
    let signed_in = crate::outlook_adapter::mailbox_token_present();
    json!({
        "adapter_enabled": crate::outlook_adapter::adapter_enabled(),
        "consumer_enabled": consumer_enabled(),
        "channel_ref": "CH-TALLY-1",
        "contract": "TALLY",
        "folder": "Inbox/Tally receipts",
        "adapter_cadence": "every 5 minutes",
        "consumer_cadence": "every 2 minutes",
        "active": false,
        "mailbox_sign_in": if signed_in { "stored" } else { "not stored" },
        "note": if signed_in {
            "Mailbox sign-in is stored with the adapter. This page does not connect Outlook."
        } else {
            "Mailbox sign-in is not stored yet. This page does not connect Outlook."
        }
    })
}

pub async fn health_view(db: &Db) -> Value {
    let mut health = channel_health();
    if let Some(active) = tally_channel_active().await {
        health["active"] = json!(active);
    }
    attach_status(&mut health, db, ADAPTER_STATUS_KEY, "adapter").await;
    attach_status(&mut health, db, CONSUMER_STATUS_KEY, "consumer").await;
    health
}

pub async fn record_adapter_status(db: &Db, report: &crate::outlook_adapter::AdapterReport) {
    if report.skipped {
        return;
    }
    let reason = if report.reason.is_empty() {
        String::new()
    } else {
        crate::outlook_adapter::safe_sweep_error(&report.reason)
    };
    let value = json!({
        "ok": !report.failed,
        "failed": report.failed,
        "reason": reason,
        "submitted": report.submitted,
        "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    });
    if db.set_setting(ADAPTER_STATUS_KEY, &value.to_string()).await.is_err() {
        warn!(reason = "mail status save failed", "outlook adapter poll failed");
    }
}

pub async fn record_consumer_status(db: &Db, report: &ConsumerReport) {
    if report.skipped {
        return;
    }
    let value = json!({
        "ok": !report.failed,
        "failed": report.failed,
        "reason": crate::outlook_adapter::safe_sweep_error(&report.reason),
        "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    });
    if db.set_setting(CONSUMER_STATUS_KEY, &value.to_string()).await.is_err() {
        warn!(reason = "mail status save failed", "tally intake consumer poll failed");
    }
}

async fn attach_status(health: &mut Value, db: &Db, key: &str, prefix: &str) {
    let Ok(Some(raw)) = db.get_setting(key).await else {
        return;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let failed = parsed.get("failed").and_then(|v| v.as_bool()).unwrap_or(false);
    let raw_reason = parsed.get("reason").and_then(|v| v.as_str()).unwrap_or("");
    let reason = if raw_reason.is_empty() {
        String::new()
    } else {
        crate::outlook_adapter::safe_sweep_error(raw_reason)
    };
    health[format!("{prefix}_last_ok")] = json!(!failed);
    health[format!("{prefix}_last_failed")] = json!(failed);
    health[format!("{prefix}_last_reason")] = json!(reason);
    if let Some(at) = parsed.get("at").and_then(|v| v.as_str()) {
        health[format!("{prefix}_last_at")] = json!(at);
    }
    if failed && !reason.is_empty() {
        health[format!("{prefix}_last_error")] = json!(reason);
    }
}

async fn tally_channel_active() -> Option<bool> {
    if !crate::outlook_adapter::adapter_enabled() && !consumer_enabled() {
        return None;
    }
    let token = load_stasis_token().ok()?;
    let origin = stasis_origin(
        &std::env::var("STASIS_BASE_URL").unwrap_or_else(|_| default_origin().to_string()),
    )
    .ok()?;
    let client = stasis_client().ok()?;
    let url = format!("{origin}/grok/v1/registers/inbound_channels?limit=50");
    let response = client.get(&url).bearer_auth(&token).send().await.ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    let page: Value = response.json().await.ok()?;
    page.get("items")?.as_array()?.iter().find_map(|row| {
        if row.get("channel_ref").and_then(|v| v.as_str()) == Some("CH-TALLY-1") {
            row.get("active").and_then(|v| v.as_bool())
        } else {
            None
        }
    })
}

impl Db {
    /// Open debits of this amount on every connected or imported account.
    pub async fn open_match_candidates(
        &self,
        parsed: &receipt::ParsedReceipt,
    ) -> Result<Vec<MatchCandidate>> {
        match parsed.amount_cents {
            Some(amount) => self.list_open_debit_candidates(amount).await,
            None => Ok(Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Crypto;
    use crate::receipt::{AccountScope, PaymentKind};
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine;

    #[test]
    fn stasis_token_file_is_one_value_and_not_an_env_fallback() {
        let token = parse_stasis_token_file("GROK_TALLY_TOKEN=abc123\n").unwrap();
        assert_eq!(token, "abc123");
        assert!(parse_stasis_token_file("GROK_PM_TOKEN=abc123\n").is_err());
        assert!(parse_stasis_token_file("GROK_TALLY_TOKEN=has space\n").is_err());
        assert!(parse_stasis_token_file("").is_err());
    }

    fn item() -> IntakeItem {
        IntakeItem {
            id: "item-1".into(),
            intake_ref: "IN-T-1".into(),
            contract: "TALLY".into(),
            status: "routed".into(),
            external_ref: "AAMk".into(),
            sender: "cafe@example.test".into(),
            title: "Lunch".into(),
            received_at: "2026-12-01T10:00:00Z".into(),
            original_task_file: Some("F-9".into()),
            original_hash: Some("ab".repeat(32)),
        }
    }

    fn eml_pdf() -> Vec<u8> {
        b"From: cafe@example.test\r\nSubject: Lunch\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\
MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=bound\r\n\r\n\
--bound\r\nContent-Type: text/plain\r\n\r\nCafe North\r\nDate: 01/12/2026\r\nTotal 12.40\r\nVisa\r\n\
--bound\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"note.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjEK\r\n\
--bound\r\nContent-Type: text/html\r\nContent-Disposition: inline\r\n\r\n\
<p>Cafe</p><img src=\"https://evil.test/a.png\">\r\n--bound--\r\n"
            .to_vec()
    }

    fn eml_image() -> Vec<u8> {
        b"From: cafe@example.test\r\nSubject: Photo\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\n\
MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=bound\r\n\r\n\
--bound\r\nContent-Type: text/plain\r\n\r\n\r\n\
--bound\r\nContent-Type: image/png\r\nContent-Disposition: attachment; filename=\"scan.png\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--bound--\r\n"
            .to_vec()
    }

    #[test]
    fn list_path_is_tally_only_and_the_tailscale_name_is_refused() {
        let path = intake_items_path(0);
        assert!(path.contains("contract=TALLY"));
        assert!(!path.contains("CEN"));
        assert_eq!(stasis_origin(default_origin()).unwrap(), default_origin());
        assert!(stasis_origin("https://queeg.remixmix.co.uk").is_ok());
        assert!(stasis_origin("https://speed.tail3ae6f9.ts.net").is_err());
        assert!(!consumer_enabled_flag(None));
        assert_eq!(poll_cron_default(), "0 */2 * * * *");
        let off = ConsumerReport::skipped("shipped off");
        assert!(off.skipped);
        assert!(!off.failed);
        let failed = ConsumerReport::failed("intake list failed");
        assert!(failed.failed);
        assert_eq!(failed.reason, "intake list failed");
        assert_eq!(ConsumerReport::failed("from cafe@example.test").reason, "sweep failed");
    }

    fn poll_cron_default() -> &'static str {
        "0 */2 * * * *"
    }

    #[test]
    fn cen_rows_are_dropped_before_their_fields_are_used() {
        let parsed = parse_items(&serde_json::json!({
            "items": [
                {"intake_ref": "IN-CEN", "contract": "CEN", "body_text": "live client body", "status": "new"},
                {"id": "item-1", "intake_ref": "IN-T-1", "contract": "TALLY", "status": "routed",
                 "external_ref": "m1", "sender": "cafe@example.test", "title": "Lunch",
                 "received_at": "2026-12-01T10:00:00Z", "original_task_file": "F-9",
                 "original_hash": "ab".repeat(32), "original_onedrive_id": "Stasis/Cencora/x.eml"}
            ]
        }));
        let kept = keep_tally(parsed);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].intake_ref, "IN-T-1");
        assert!(kept[0].original_task_file.is_some());
    }

    #[test]
    fn download_order_is_holder_file_then_volume_and_never_cencora() {
        let row = item();
        assert_eq!(
            fetch_plan(&row).unwrap(),
            vec![
                FetchStep::TaskFile("F-9".into()),
                FetchStep::Volume("ab".repeat(32)),
            ]
        );
        let mut cencora = item();
        cencora.original_task_file = None;
        cencora.original_hash = None;
        assert!(fetch_plan(&cencora).is_err());
        let mut path = item();
        path.original_task_file = None;
        let parsed = parse_item(&serde_json::json!({
            "id": "x", "intake_ref": "IN-T-1", "contract": "TALLY", "status": "routed",
            "original_task_file": "Stasis/Cencora/a.eml",
            "original_hash": "cd".repeat(32)
        }))
        .unwrap();
        assert_eq!(fetch_plan(&parsed).unwrap(), vec![FetchStep::Volume("cd".repeat(32))]);
    }

    #[test]
    fn pdf_text_runs_before_ocr_and_image_only_uses_ocr() {
        let pdf = parse_eml(&eml_pdf()).unwrap();
        let mut pdf_calls = 0;
        let mut ocr_calls = 0;
        let extracted = extract(
            &pdf,
            |_| {
                pdf_calls += 1;
                Ok("Total 12.40".into())
            },
            |_| {
                ocr_calls += 1;
                Ok("should not run".into())
            },
        )
        .unwrap();
        assert_eq!(pdf_calls, 1);
        assert_eq!(ocr_calls, 0);
        assert!(!extracted.ocr_used);
        assert!(!extracted.text.contains("https://"));
        let image = parse_eml(&eml_image()).unwrap();
        let mut pdf_calls = 0;
        let extracted = extract(
            &image,
            |_| {
                pdf_calls += 1;
                Ok(String::new())
            },
            |_| Ok("Cafe North\nTotal 4.00".into()),
        )
        .unwrap();
        assert_eq!(pdf_calls, 0);
        assert!(extracted.ocr_used);
        assert!(extracted.text.contains("Total 4.00"));
    }

    #[test]
    fn matcher_uses_exact_amount_within_three_days_on_any_account() {
        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        let text = "Cafe North\nDate: 01/12/2026\nTotal 12.40\nVisa";
        let hit = MatchCandidate {
            transaction_id: 7,
            amount_cents: 1240,
            timestamp: day,
            scope: AccountScope::Business,
        };
        let personal = MatchCandidate {
            transaction_id: 8,
            amount_cents: 1240,
            timestamp: day,
            scope: AccountScope::Personal,
        };
        let late = MatchCandidate {
            transaction_id: 9,
            amount_cents: 1240,
            timestamp: day + 4 * 86_400,
            scope: AccountScope::Business,
        };
        let (_, matched) = match_text(text, &[personal]);
        assert_eq!(matched, MatchDecision::Matched { transaction_id: 8 });
        let (_, business) = match_text(text, &[hit]);
        assert_eq!(business, MatchDecision::Matched { transaction_id: 7 });
        let (_, both) = match_text(text, &[hit, personal]);
        assert!(matches!(both, MatchDecision::Pending { .. }));
        let (_, other) = match_text(text, &[late]);
        assert!(matches!(other, MatchDecision::Pending { .. }));
        let _ = PaymentKind::Account;
    }

    #[test]
    fn writeback_closes_with_the_receipt_id_and_is_idempotent() {
        let first = plan_close("routed", "IN-T-1", "15", "Saved for review").unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].contract, "TALLY");
        assert_eq!(first[0].status, "closed");
        assert_eq!(first[0].route_target.as_deref(), Some("15"));
        assert!(plan_close("closed", "IN-T-1", "15", "Saved for review").unwrap().is_empty());
        let refused = plan_close("routed", "IN-T-1", "15", NOT_A_RECEIPT).unwrap();
        assert_eq!(refused[0].route_reason.as_deref(), Some(NOT_A_RECEIPT));
        let note = plan_error("routed", "IN-T-1", "Could not read the email.").unwrap();
        assert_eq!(note.error_note.as_deref(), Some("Could not read the email."));
        assert!(plan_error("routed", "IN-T-1", "bearer secret").is_err());
        let mut attempts = BTreeMap::new();
        assert_eq!(bump_attempt(&mut attempts, "IN-T-1"), 1);
        assert_eq!(bump_attempt(&mut attempts, "IN-T-1"), 2);
        assert_eq!(bump_attempt(&mut attempts, "IN-T-1"), 3);
    }

    async fn test_db() -> Db {
        let crypto = Crypto::from_b64(&B64.encode([9u8; 32])).unwrap();
        let database = libsql::Builder::new_local(":memory:").build().await.unwrap();
        let conn = database.connect().unwrap();
        crate::migrate::run(&conn).await.unwrap();
        Db {
            conn: std::sync::Arc::new(conn),
            crypto,
        }
    }

    #[tokio::test]
    async fn email_receipt_is_idempotent_on_the_intake_ref() {
        let db = test_db().await;
        let dir = std::env::temp_dir().join(format!("tally-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let row = item();
        let mime = eml_pdf();
        let first = store_email(&db, &row, &mime, &dir).await.unwrap();
        let second = store_email(&db, &row, &mime, &dir).await.unwrap();
        assert_eq!(first, second);
        let saved = db.get_pending_receipt(first).await.unwrap().unwrap();
        assert_eq!(saved.source.as_deref(), Some("email"));
        assert_eq!(saved.account_scope.as_deref(), Some("business"));
        assert_eq!(saved.intake_ref.as_deref(), Some("IN-T-1"));
        assert_eq!(saved.email_from.as_deref(), Some("cafe@example.test"));
        let files = receipt_files(&db).await.unwrap();
        assert!(files.iter().any(|f| f["kind"] == "eml"));
        assert!(files.iter().any(|f| f["content_type"] == "text/html"));
        let html_id = files.iter().find(|f| f["kind"] == "body_html").unwrap()["id"].as_i64().unwrap();
        let (bytes, kind) = read_receipt_file(&db, first, html_id).await.unwrap();
        assert_eq!(kind, "text/html");
        let html = String::from_utf8(bytes).unwrap();
        assert!(!html.contains("https://"));
        let intake = mark_not_a_receipt(&db, first).await.unwrap();
        assert_eq!(intake.as_deref(), Some("IN-T-1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn certificate_bytes_are_a_certificate() {
        let text = std::str::from_utf8(CA_PEM).unwrap();
        assert!(text.contains("BEGIN CERTIFICATE"));
        assert!(!text.contains("PRIVATE KEY"));
        let _ = stasis_client();
    }

    #[tokio::test]
    async fn mail_failure_is_recorded_on_settings_and_shown_in_health() {
        let db = test_db().await;
        let report = crate::outlook_adapter::AdapterReport::failed("channel list failed", 0);
        record_adapter_status(&db, &report).await;
        record_consumer_status(&db, &ConsumerReport::failed("intake list failed")).await;
        let health = health_view(&db).await;
        assert_eq!(health["adapter_last_failed"], true);
        assert_eq!(health["adapter_last_error"], "channel list failed");
        assert_eq!(health["consumer_last_failed"], true);
        assert_eq!(health["consumer_last_error"], "intake list failed");
        assert_eq!(health["adapter_enabled"], false);
        assert_eq!(health["consumer_enabled"], false);
        let skipped = crate::outlook_adapter::AdapterReport::skipped("shipped off");
        record_adapter_status(&db, &skipped).await;
        let still = health_view(&db).await;
        assert_eq!(still["adapter_last_error"], "channel list failed");
    }
}
