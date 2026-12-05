//! Package C receipt intake.
//!
//! A generic trigger event carries a photo and which account scope it belongs to.
//! The first adapter is Immich tags: `Business receipt` and `Personal receipt`.
//! It only lists tags, searches by tag id, and downloads the original. It does not
//! create, update, or untag. The poller is off unless `TALLY_IMMICH_RECEIPTS=1`.
//!
//! New photos are found with a seen-set of asset ids. `updatedAfter` is not the signal.
//! Two solid-colour test photos are ignored and are not stored as receipts.

use crate::db::Db;
use anyhow::{Context, Result};
use chrono::NaiveDate;
use regex::Regex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const BUSINESS_RECEIPT_TAG_ID: &str = "43050eb5-7eec-46b2-bef0-43dee0f43cc2";
pub const PERSONAL_RECEIPT_TAG_ID: &str = "fef84dd6-7e92-4203-a237-c3303e6c5942";

const BUSINESS_RECEIPT_TAG_NAME: &str = "Business receipt";
const PERSONAL_RECEIPT_TAG_NAME: &str = "Personal receipt";

/// Solid-colour leftovers from the tag-creation check. Not receipts.
const TEST_LEFTOVER_ASSETS: &[&str] = &[
    "6e29124b-4e42-4c12-b5fb-bc6c2c50ab12",
    "51432b4d-652b-446c-b817-4bca17be83e2",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountScope {
    Business,
    Personal,
}

impl AccountScope {
    pub fn as_str(self) -> &'static str {
        match self {
            AccountScope::Business => "business",
            AccountScope::Personal => "personal",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentKind {
    Cash,
    Account,
    Unknown,
}

impl PaymentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PaymentKind::Cash => "cash",
            PaymentKind::Account => "account",
            PaymentKind::Unknown => "unknown",
        }
    }
}

/// A linked bank debit is an account payment. On a photo or email receipt,
/// `unknown` means the payment was not set. It must not stay blank once the
/// debit is linked, or the Receipts page keeps showing Needs details.
pub fn payment_recorded_on_match(payment: PaymentKind, status: &str) -> PaymentKind {
    if status == "matched" && payment == PaymentKind::Unknown {
        PaymentKind::Account
    } else {
        payment
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedReceipt {
    pub amount_cents: Option<i64>,
    pub date_utc: Option<i64>,
    pub supplier: Option<String>,
    pub payment: PaymentKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchCandidate {
    pub transaction_id: i64,
    pub amount_cents: i64,
    pub timestamp: i64,
    pub scope: AccountScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchDecision {
    Matched { transaction_id: i64 },
    Pending { status: &'static str },
}

/// Fields for one no-receipt manual expense. Amount is the GBP figure John enters.
#[derive(Debug, Clone)]
pub struct ManualExpenseInput {
    pub date_utc: i64,
    pub merchant: String,
    pub amount_cents: i64,
    pub currency: String,
    pub original_amount_cents: Option<i64>,
    pub payment: PaymentKind,
    pub scope: AccountScope,
    pub category_id: Option<i64>,
    pub claim_flags: Option<String>,
    pub set_claim_flags: bool,
    pub purpose: Option<String>,
    pub set_purpose: bool,
    pub client_name: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualExpenseDuplicate {
    pub id: i64,
    pub merchant: Option<String>,
    pub date_utc: Option<i64>,
    pub amount_cents: Option<i64>,
    pub source: Option<String>,
}

pub struct ManualExpenseSaved {
    pub row: crate::models::PendingReceipt,
    pub duplicates: Vec<ManualExpenseDuplicate>,
}

#[derive(Debug)]
pub enum ManualWriteError {
    NotFound,
    FinalPack,
    Invalid(String),
    Db(anyhow::Error),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PollReport {
    pub ingested: usize,
    pub skipped_seen: usize,
    pub skipped_test: usize,
    pub errors: usize,
}

struct TagSpec {
    id: &'static str,
    name: &'static str,
    scope: AccountScope,
}

fn tag_specs() -> [TagSpec; 2] {
    [
        TagSpec {
            id: BUSINESS_RECEIPT_TAG_ID,
            name: BUSINESS_RECEIPT_TAG_NAME,
            scope: AccountScope::Business,
        },
        TagSpec {
            id: PERSONAL_RECEIPT_TAG_ID,
            name: PERSONAL_RECEIPT_TAG_NAME,
            scope: AccountScope::Personal,
        },
    ]
}

pub fn immich_receipts_enabled() -> bool {
    match std::env::var("TALLY_IMMICH_RECEIPTS") {
        Ok(v) => v == "1" || v.eq_ignore_ascii_case("true"),
        Err(_) => false,
    }
}

pub fn is_test_leftover(asset_id: &str) -> bool {
    TEST_LEFTOVER_ASSETS
        .iter()
        .any(|id| id.eq_ignore_ascii_case(asset_id))
}

/// Business when the account type starts with "business" or the name is Tide.
pub fn scope_of_account(
    account_type: Option<&str>,
    display_name: &str,
    custom_display_name: Option<&str>,
) -> AccountScope {
    if account_type
        .unwrap_or("")
        .to_ascii_lowercase()
        .starts_with("business")
    {
        return AccountScope::Business;
    }
    let custom = custom_display_name.unwrap_or("");
    let blob = format!("{display_name} {custom}").to_ascii_lowercase();
    if blob.contains("tide") {
        AccountScope::Business
    } else {
        AccountScope::Personal
    }
}

pub fn days_apart(txn_ts: i64, receipt_midnight_utc: i64) -> i64 {
    let txn_day = txn_ts.div_euclid(86_400);
    let receipt_day = receipt_midnight_utc.div_euclid(86_400);
    (txn_day - receipt_day).abs()
}

/// Payment-kind rule for a no-receipt manual expense.
/// `cash` and `unknown` are never linked. `account` uses the normal matcher
/// (exact amount, ±3 days, every account) and stays pending when nothing matches.
/// `card` is not a stored kind: the parser already turns it into `account`.
pub fn decide_manual_payment(
    payment: PaymentKind,
    parsed: &ParsedReceipt,
    scope: AccountScope,
    candidates: &[MatchCandidate],
) -> MatchDecision {
    match payment {
        PaymentKind::Cash => MatchDecision::Pending { status: "cash" },
        PaymentKind::Unknown => MatchDecision::Pending {
            status: "unmatched",
        },
        PaymentKind::Account => decide(parsed, scope, candidates),
    }
}

/// Exact amount, transaction date within ±3 calendar days, on any account.
/// `scope` is the receipt's Business/Personal value. It stays on the receipt
/// and does not choose which accounts are searched.
/// Cash is never linked. Zero or several hits stay pending.
pub fn decide(
    parsed: &ParsedReceipt,
    scope: AccountScope,
    candidates: &[MatchCandidate],
) -> MatchDecision {
    let _ = scope;
    if parsed.payment == PaymentKind::Cash {
        return MatchDecision::Pending { status: "cash" };
    }
    let (Some(amount), Some(day)) = (parsed.amount_cents, parsed.date_utc) else {
        return MatchDecision::Pending {
            status: "unmatched",
        };
    };
    let mut hits = candidates
        .iter()
        .filter(|c| c.amount_cents == amount && days_apart(c.timestamp, day) <= 3);
    match (hits.next(), hits.next()) {
        (Some(hit), None) => MatchDecision::Matched {
            transaction_id: hit.transaction_id,
        },
        _ => MatchDecision::Pending {
            status: "unmatched",
        },
    }
}

pub fn parse_receipt(text: &str) -> ParsedReceipt {
    ParsedReceipt {
        amount_cents: parse_amount(text),
        date_utc: parse_date(text),
        supplier: parse_supplier(text),
        payment: parse_payment(text),
    }
}

fn parse_payment(text: &str) -> PaymentKind {
    let cash =
        Regex::new(r"(?i)paid by cash|payment(?:\s+method)?\s*:\s*cash|cash tender|cash sale")
            .expect("cash pattern");
    if cash.is_match(text) || text.lines().any(|l| l.trim().eq_ignore_ascii_case("cash")) {
        return PaymentKind::Cash;
    }
    let card = Regex::new(r"(?i)\b(visa|mastercard|maestro|amex|debit|credit card)\b")
        .expect("card pattern");
    if card.is_match(text) {
        PaymentKind::Account
    } else {
        PaymentKind::Unknown
    }
}

fn parse_amount(text: &str) -> Option<i64> {
    let money = Regex::new(r"(?i)(?:£|\bgbp\b\s*)?(\d{1,7})[.,](\d{2})\b").expect("money");
    let mut on_total: Option<i64> = None;
    let mut last: Option<i64> = None;
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let is_total = (lower.contains("total")
            || lower.contains("amount due")
            || lower.contains("to pay")
            || lower.contains("balance due"))
            && !lower.contains("subtotal")
            && !lower.contains("sub-total");
        for caps in money.captures_iter(line) {
            let pounds: i64 = caps.get(1)?.as_str().parse().ok()?;
            let pence: i64 = caps.get(2)?.as_str().parse().ok()?;
            if pence > 99 {
                continue;
            }
            let cents = pounds * 100 + pence;
            last = Some(cents);
            if is_total {
                on_total = Some(cents);
            }
        }
    }
    on_total.or(last)
}

fn parse_date(text: &str) -> Option<i64> {
    let numeric = Regex::new(r"\b(\d{1,2})[./-](\d{1,2})[./-](\d{2,4})\b").expect("dmy");
    let named = Regex::new(
        r"(?i)\b(\d{1,2})\s+(jan|feb|mar|apr|may|jun|jul|aug|sep|sept|oct|nov|dec)[a-z]*\s+(\d{4})\b",
    )
    .expect("named");
    let mut preferred: Option<i64> = None;
    let mut first: Option<i64> = None;
    for line in text.lines() {
        let on_date_line = line.to_ascii_lowercase().contains("date");
        if let Some(caps) = numeric.captures(line) {
            if let Some(ts) = ymd_midnight(
                caps.get(3)?.as_str().parse().ok()?,
                caps.get(2)?.as_str().parse().ok()?,
                caps.get(1)?.as_str().parse().ok()?,
            ) {
                if first.is_none() {
                    first = Some(ts);
                }
                if on_date_line {
                    preferred = Some(ts);
                }
            }
        }
        if let Some(caps) = named.captures(line) {
            let month = month_index(caps.get(2)?.as_str())?;
            if let Some(ts) = ymd_midnight(
                caps.get(3)?.as_str().parse().ok()?,
                month,
                caps.get(1)?.as_str().parse().ok()?,
            ) {
                if first.is_none() {
                    first = Some(ts);
                }
                if on_date_line {
                    preferred = Some(ts);
                }
            }
        }
    }
    preferred.or(first)
}

fn ymd_midnight(mut year: i32, month: u32, day: u32) -> Option<i64> {
    if year < 100 {
        year += 2000;
    }
    Some(
        NaiveDate::from_ymd_opt(year, month, day)?
            .and_hms_opt(0, 0, 0)?
            .and_utc()
            .timestamp(),
    )
}

fn month_index(name: &str) -> Option<u32> {
    let n = name.to_ascii_lowercase();
    let n = n.as_str();
    Some(match n {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" | "sept" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    })
}

fn parse_supplier(text: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim();
        if t.len() < 3 {
            continue;
        }
        let lower = t.to_ascii_lowercase();
        if lower.starts_with("date")
            || lower.contains("total")
            || lower.contains("vat")
            || lower.contains("visa")
            || lower.contains("mastercard")
            || lower.contains("paid by")
            || lower.contains("receipt")
        {
            continue;
        }
        let letters = t.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if letters < 3 {
            continue;
        }
        return Some(t.chars().take(200).collect());
    }
    None
}

/// A receipt still needs a person to fill it in when amount, date, merchant,
/// payment kind, or account scope is missing.
pub fn needs_details(
    amount: Option<i64>,
    date: Option<i64>,
    supplier: Option<&str>,
    payment: Option<&str>,
    scope: Option<&str>,
) -> bool {
    if amount.is_none() || date.is_none() {
        return true;
    }
    if supplier.map(str::trim).filter(|s| !s.is_empty()).is_none() {
        return true;
    }
    match payment {
        Some("cash") | Some("account") => {}
        _ => return true,
    }
    !matches!(scope, Some("business") | Some("personal"))
}

/// A manual expense with date, merchant, amount, a stored payment kind, and
/// an account scope is complete. `unknown` is an explicit kind here, not a gap.
pub fn manual_expense_needs_details(
    amount: Option<i64>,
    date: Option<i64>,
    supplier: Option<&str>,
    payment: Option<&str>,
    scope: Option<&str>,
) -> bool {
    if amount.is_none() || date.is_none() {
        return true;
    }
    if supplier.map(str::trim).filter(|s| !s.is_empty()).is_none() {
        return true;
    }
    if !matches!(payment, Some("cash") | Some("account") | Some("unknown")) {
        return true;
    }
    !matches!(scope, Some("business") | Some("personal"))
}

/// Pounds, optional £, optional comma decimal. Empty is "not entered".
pub fn parse_manual_amount(raw: &str) -> Result<Option<i64>, String> {
    let t = raw.trim().trim_start_matches(['£', ' ']).trim();
    if t.is_empty() {
        return Ok(None);
    }
    if t.starts_with('-') {
        return Err("amount cannot be negative".into());
    }
    let t = t.replace(',', ".");
    let (pounds_str, pence_str) = if let Some((pounds, pence)) = t.split_once('.') {
        if pence.is_empty() || pence.len() > 2 || !pence.chars().all(|c| c.is_ascii_digit()) {
            return Err("amount needs pounds and up to two pence digits".into());
        }
        let padded = if pence.len() == 1 {
            format!("{pence}0")
        } else {
            pence.to_string()
        };
        (pounds, padded)
    } else {
        (t.as_str(), "00".to_string())
    };
    if pounds_str.is_empty()
        || pounds_str.len() > 7
        || !pounds_str.chars().all(|c| c.is_ascii_digit())
    {
        return Err("amount is not a number of pounds".into());
    }
    let pounds: i64 = pounds_str
        .parse()
        .map_err(|_| "amount is not a number of pounds".to_string())?;
    let pence: i64 = pence_str
        .parse()
        .map_err(|_| "amount is not a number of pounds".to_string())?;
    Ok(Some(pounds * 100 + pence))
}

/// `YYYY-MM-DD`, midnight UTC. Empty is "not entered".
pub fn parse_manual_date(raw: &str) -> Result<Option<i64>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let parts: Vec<&str> = t.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 {
        return Err("date must be YYYY-MM-DD".into());
    }
    let year: i32 = parts[0]
        .parse()
        .map_err(|_| "date must be YYYY-MM-DD".to_string())?;
    let month: u32 = parts[1]
        .parse()
        .map_err(|_| "date must be YYYY-MM-DD".to_string())?;
    let day: u32 = parts[2]
        .parse()
        .map_err(|_| "date must be YYYY-MM-DD".to_string())?;
    ymd_midnight(year, month, day)
        .map(Some)
        .ok_or_else(|| "date is not a real day".into())
}

pub fn parse_payment_kind(raw: &str) -> Result<PaymentKind, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cash" => Ok(PaymentKind::Cash),
        "account" | "card" => Ok(PaymentKind::Account),
        "unknown" | "" => Ok(PaymentKind::Unknown),
        _ => Err("payment kind must be cash, account, or unknown".into()),
    }
}

pub fn parse_account_scope(raw: &str) -> Result<AccountScope, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "business" => Ok(AccountScope::Business),
        "personal" => Ok(AccountScope::Personal),
        _ => Err("account scope must be business or personal".into()),
    }
}

pub fn parse_currency(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok("GBP".into());
    }
    if t.len() != 3 || !t.chars().all(|c| c.is_ascii_alphabetic()) {
        return Err("currency must be a 3-letter code".into());
    }
    Ok(t.to_ascii_uppercase())
}

pub fn require_amount(raw: &str) -> Result<i64, String> {
    parse_manual_amount(raw)?.ok_or_else(|| "amount is required".into())
}

pub fn require_date(raw: &str) -> Result<i64, String> {
    parse_manual_date(raw)?.ok_or_else(|| "date is required".into())
}

/// Body for `POST /api/search/metadata`. Tag ids only; no `updatedAfter`.
pub fn search_body(tag_id: &str, page: u32, cursor: Option<&str>) -> serde_json::Value {
    let mut body = serde_json::json!({
        "tagIds": [tag_id],
        "size": 100,
        "page": page,
    });
    if let Some(cursor) = cursor {
        body["cursor"] = serde_json::json!(cursor);
    }
    body
}

pub struct ImmichConfig {
    pub base_url: String,
    pub api_key: String,
    pub receipt_dir: PathBuf,
}

impl ImmichConfig {
    pub fn from_env() -> Result<Self> {
        let api_key = std::env::var("TALLY_IMMICH_API_KEY")
            .context("TALLY_IMMICH_API_KEY must be set when the receipt poller is enabled")?;
        if api_key.trim().is_empty() {
            anyhow::bail!("TALLY_IMMICH_API_KEY is empty");
        }
        let base_url = std::env::var("TALLY_IMMICH_BASE_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:2283".to_string());
        let receipt_dir =
            std::env::var("TALLY_RECEIPT_DIR").unwrap_or_else(|_| "/app/data/receipts".to_string());
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            receipt_dir: PathBuf::from(receipt_dir),
        })
    }
}

pub async fn poll_immich(db: &Db) -> Result<PollReport> {
    if !immich_receipts_enabled() {
        return Ok(PollReport::default());
    }
    let cfg = ImmichConfig::from_env()?;
    poll_with(db, &cfg).await
}

async fn poll_with(db: &Db, cfg: &ImmichConfig) -> Result<PollReport> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .context("immich http client")?;
    let tags = fetch_tags(&client, cfg).await?;
    let mut report = PollReport::default();
    for spec in tag_specs() {
        let Some(tag_id) = tags.iter().find_map(|tag| {
            if tag.id.eq_ignore_ascii_case(spec.id)
                && (tag.name == spec.name || tag.value == spec.name)
            {
                Some(tag.id.clone())
            } else {
                None
            }
        }) else {
            tracing::warn!(
                tag_id = spec.id,
                "receipt tag missing or renamed; not polling it"
            );
            continue;
        };
        let assets = search_tag(&client, cfg, &tag_id).await?;
        for asset_id in assets {
            if is_test_leftover(&asset_id) {
                report.skipped_test += 1;
                continue;
            }
            if db.receipt_already_known(&asset_id).await? {
                report.skipped_seen += 1;
                continue;
            }
            let meta = match fetch_asset(&client, cfg, &asset_id).await {
                Ok(id) => id,
                Err(e) => {
                    tracing::warn!(asset_id = %asset_id, "receipt metadata failed: {e:#}");
                    report.errors += 1;
                    continue;
                }
            };
            let (bytes, content_type) = match download_original(&client, cfg, &meta).await {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(asset_id = %meta, "receipt download failed: {e:#}");
                    report.errors += 1;
                    continue;
                }
            };
            if let Err(e) = save_original(&cfg.receipt_dir, &meta, &bytes, &content_type) {
                tracing::warn!(asset_id = %meta, "receipt save failed: {e:#}");
            }
            let ocr_text = match ocr_image_bytes(&bytes) {
                Ok(text) => text,
                Err(e) if missing_tesseract(&e) => return Err(e),
                Err(e) => {
                    tracing::warn!(asset_id = %meta, "ocr failed: {e:#}");
                    String::new()
                }
            };
            let parsed = parse_receipt(&ocr_text);
            ingest_parsed(db, &meta, spec.scope, &parsed, "immich", &ocr_text).await?;
            db.mark_receipt_asset_seen(&meta, &tag_id).await?;
            report.ingested += 1;
        }
    }
    Ok(report)
}

fn missing_tesseract(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}");
    text.contains("tesseract not found") || text.contains("No such file")
}

struct ImmichTag {
    id: String,
    name: String,
    value: String,
}

fn api_url(cfg: &ImmichConfig, path: &str) -> String {
    format!("{}{}", cfg.base_url, path)
}

async fn immich_send(
    client: &reqwest::Client,
    cfg: &ImmichConfig,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<reqwest::Response> {
    let url = api_url(cfg, path);
    let mut req = client
        .request(method.clone(), &url)
        .header("x-api-key", &cfg.api_key);
    if let Some(body) = body {
        req = req.json(&body);
    }
    let resp = req
        .send()
        .await
        .with_context(|| format!("immich {method} {path}"))?;
    if !resp.status().is_success() {
        anyhow::bail!("immich {method} {path} -> {}", resp.status());
    }
    Ok(resp)
}

async fn fetch_tags(client: &reqwest::Client, cfg: &ImmichConfig) -> Result<Vec<ImmichTag>> {
    let resp = immich_send(client, cfg, reqwest::Method::GET, "/api/tags", None).await?;
    let value: serde_json::Value = resp.json().await.context("immich tags json")?;
    let rows = value
        .as_array()
        .context("immich tags response was not a list")?;
    let mut out = Vec::new();
    for row in rows {
        let Some(id) = row.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        out.push(ImmichTag {
            id: id.to_string(),
            name: row
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            value: row
                .get("value")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        });
    }
    Ok(out)
}

async fn search_tag(
    client: &reqwest::Client,
    cfg: &ImmichConfig,
    tag_id: &str,
) -> Result<Vec<String>> {
    let mut page = 1u32;
    let mut cursor: Option<String> = None;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for _ in 0..100 {
        let body = search_body(tag_id, page, cursor.as_deref());
        debug_assert!(body.get("updatedAfter").is_none());
        let resp = immich_send(
            client,
            cfg,
            reqwest::Method::POST,
            "/api/search/metadata",
            Some(body),
        )
        .await?;
        let value: serde_json::Value = resp.json().await.context("immich search json")?;
        let items = value
            .pointer("/assets/items")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if items.is_empty() {
            break;
        }
        let mut added = 0;
        for item in items {
            let Some(id) = item.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            if seen.insert(id.to_string()) {
                out.push(id.to_string());
                added += 1;
            }
        }
        if added == 0 {
            break;
        }
        let next_cursor = value
            .pointer("/assets/nextCursor")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let next_page = value
            .pointer("/assets/nextPage")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        if next_cursor.is_none() && next_page.is_none() {
            break;
        }
        cursor = next_cursor;
        page += 1;
    }
    Ok(out)
}

async fn fetch_asset(
    client: &reqwest::Client,
    cfg: &ImmichConfig,
    asset_id: &str,
) -> Result<String> {
    let path = format!("/api/assets/{asset_id}");
    let resp = immich_send(client, cfg, reqwest::Method::GET, &path, None).await?;
    let value: serde_json::Value = resp.json().await.context("immich asset json")?;
    let id = value.get("id").and_then(|v| v.as_str()).unwrap_or(asset_id);
    Ok(id.to_string())
}

async fn download_original(
    client: &reqwest::Client,
    cfg: &ImmichConfig,
    asset_id: &str,
) -> Result<(Vec<u8>, String)> {
    let path = format!("/api/assets/{asset_id}/original");
    let resp = immich_send(client, cfg, reqwest::Method::GET, &path, None).await?;
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes = resp.bytes().await.context("immich original body")?.to_vec();
    Ok((bytes, content_type))
}

fn save_original(dir: &Path, asset_id: &str, bytes: &[u8], content_type: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let ext = if content_type.contains("png") {
        "png"
    } else if content_type.contains("jpeg") || content_type.contains("jpg") {
        "jpg"
    } else {
        "bin"
    };
    let path = dir.join(format!("{asset_id}.{ext}"));
    std::fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

pub fn ocr_image_bytes(bytes: &[u8]) -> Result<String> {
    let prepared = prepare_image(bytes).unwrap_or_else(|_| bytes.to_vec());
    let path = std::env::temp_dir().join(format!(
        "tally-ocr-{}-{}.png",
        std::process::id(),
        chrono::Utc::now().timestamp_millis()
    ));
    std::fs::write(&path, prepared).context("write ocr temp file")?;
    let output = match std::process::Command::new("tesseract")
        .arg(&path)
        .arg("stdout")
        .arg("--psm")
        .arg("6")
        .output()
    {
        Ok(output) => output,
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            return Err(e).context("tesseract not found");
        }
    };
    let _ = std::fs::remove_file(&path);
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("tesseract failed: {err}");
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn prepare_image(bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory(bytes).context("decode receipt image")?;
    let img = if img.width().max(img.height()) > 2000 {
        img.thumbnail(2000, 2000)
    } else {
        img
    };
    let mut buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .context("encode receipt png")?;
    Ok(buf)
}

async fn ingest_parsed(
    db: &Db,
    photo_id: &str,
    scope: AccountScope,
    parsed: &ParsedReceipt,
    source: &str,
    ocr_text: &str,
) -> Result<()> {
    let candidates = match parsed.amount_cents {
        Some(amount) => db.list_open_debit_candidates(amount).await?,
        None => Vec::new(),
    };
    let decision = decide(parsed, scope, &candidates);
    let (status, linked) = match decision {
        MatchDecision::Matched { transaction_id } => {
            let linked = db.attach_receipt_photo(transaction_id, photo_id).await?;
            if linked {
                ("matched", Some(transaction_id))
            } else {
                ("unmatched", None)
            }
        }
        MatchDecision::Pending { status } => (status, None),
    };
    let flagged = status != "matched";
    db.store_receipt_intake(ReceiptIntake {
        photo_id,
        amount_cents: parsed.amount_cents,
        date_utc: parsed.date_utc,
        supplier: parsed.supplier.as_deref(),
        status,
        linked_transaction_id: linked,
        flagged,
        scope,
        payment: payment_recorded_on_match(parsed.payment, status),
        source,
        ocr_text,
    })
    .await
}

/// Values John typed on a pending receipt. Saving these re-runs the matcher.
pub struct ManualDetails {
    pub amount_cents: Option<i64>,
    pub date_utc: Option<i64>,
    pub supplier: Option<String>,
    pub payment: PaymentKind,
    pub scope: AccountScope,
}

struct ReceiptIntake<'a> {
    photo_id: &'a str,
    amount_cents: Option<i64>,
    date_utc: Option<i64>,
    supplier: Option<&'a str>,
    status: &'a str,
    linked_transaction_id: Option<i64>,
    flagged: bool,
    scope: AccountScope,
    payment: PaymentKind,
    source: &'a str,
    ocr_text: &'a str,
}

impl Db {
    async fn receipt_already_known(&self, asset_id: &str) -> Result<bool> {
        let mut seen = self
            .conn
            .query(
                "SELECT 1 FROM receipt_asset_seen WHERE asset_id = ?1
                 UNION ALL
                 SELECT 1 FROM pending_receipt WHERE photo_id = ?1
                 LIMIT 1",
                libsql::params![asset_id],
            )
            .await?;
        Ok(seen.next().await?.is_some())
    }

    async fn mark_receipt_asset_seen(&self, asset_id: &str, tag_id: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO receipt_asset_seen (asset_id, tag_id, seen_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(asset_id) DO NOTHING",
                libsql::params![asset_id, tag_id, chrono::Utc::now().timestamp()],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn list_open_debit_candidates(&self, amount_cents: i64) -> Result<Vec<MatchCandidate>> {
        self.open_debit_candidates(amount_cents, None).await
    }

    /// `except_receipt_id` keeps the debit this receipt already links, so saving
    /// the same details again does not treat that link as a block and clear it.
    async fn open_debit_candidates(
        &self,
        amount_cents: i64,
        except_receipt_id: Option<i64>,
    ) -> Result<Vec<MatchCandidate>> {
        let except = except_receipt_id.unwrap_or(0);
        let mut rows = self
            .conn
            .query(
                "SELECT t.id, t.amount_cents, t.timestamp, a.account_type, a.display_name,
                        a.custom_display_name
                 FROM transactions t
                 JOIN accounts a ON a.id = t.account_id
                 WHERE t.is_credit = 0
                   AND t.amount_cents = ?1
                   AND t.receipt_photo_id IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM pending_receipt p
                       WHERE p.linked_transaction_id = t.id
                         AND p.voided_at IS NULL
                         AND p.id != ?2
                   )",
                libsql::params![amount_cents, except],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let account_type: Option<String> = row.get(3)?;
            let display_name: String = row.get(4)?;
            let custom: Option<String> = row.get(5)?;
            out.push(MatchCandidate {
                transaction_id: row.get(0)?,
                amount_cents: row.get(1)?,
                timestamp: row.get(2)?,
                scope: scope_of_account(account_type.as_deref(), &display_name, custom.as_deref()),
            });
        }
        Ok(out)
    }

    async fn attach_receipt_photo(&self, transaction_id: i64, photo_id: &str) -> Result<bool> {
        let n = self
            .conn
            .execute(
                "UPDATE transactions
                 SET receipt_photo_id = ?1, updated_at = ?2
                 WHERE id = ?3 AND receipt_photo_id IS NULL",
                libsql::params![photo_id, chrono::Utc::now().timestamp(), transaction_id],
            )
            .await?;
        Ok(n > 0)
    }

    async fn store_receipt_intake(&self, row: ReceiptIntake<'_>) -> Result<()> {
        let now = chrono::Utc::now().timestamp();
        self.conn
            .execute(
                "INSERT INTO pending_receipt (
                    photo_id, extracted_amount, extracted_date, status, linked_transaction_id,
                    created_at, updated_at, extracted_supplier, flagged_for_review, account_scope,
                    payment_kind, source, ocr_text, detail_source
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'ocr')",
                libsql::params![
                    row.photo_id,
                    row.amount_cents,
                    row.date_utc,
                    row.status,
                    row.linked_transaction_id,
                    now,
                    now,
                    row.supplier,
                    if row.flagged { 1_i64 } else { 0 },
                    row.scope.as_str(),
                    row.payment.as_str(),
                    row.source,
                    row.ocr_text,
                ],
            )
            .await?;
        Ok(())
    }

    async fn detach_receipt_photo(&self, transaction_id: i64, photo_id: &str) -> Result<()> {
        self.conn
            .execute(
                "UPDATE transactions
                 SET receipt_photo_id = NULL, updated_at = ?1
                 WHERE id = ?2 AND receipt_photo_id = ?3",
                libsql::params![chrono::Utc::now().timestamp(), transaction_id, photo_id],
            )
            .await?;
        Ok(())
    }

    /// Store a hand edit, keep the original OCR text, and match again immediately.
    /// Cash with an amount and a date is recorded as cash and is not flagged.
    /// A card with no single exact hit stays pending and flagged.
    pub async fn apply_manual_details(
        &self,
        id: i64,
        details: ManualDetails,
    ) -> Result<Option<crate::models::PendingReceipt>> {
        let Some(existing) = self.get_pending_receipt(id).await? else {
            return Ok(None);
        };
        if let Some(linked) = existing.linked_transaction_id {
            if let Some(photo) = photo_ref(existing.photo_id.as_deref()) {
                self.detach_receipt_photo(linked, photo).await?;
            }
        }
        let supplier = details
            .supplier
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(200).collect::<String>());
        let parsed = ParsedReceipt {
            amount_cents: details.amount_cents,
            date_utc: details.date_utc,
            supplier: supplier.clone(),
            payment: details.payment,
        };
        let candidates = match parsed.amount_cents {
            Some(amount) if parsed.payment != PaymentKind::Cash => {
                self.open_debit_candidates(amount, Some(id)).await?
            }
            _ => Vec::new(),
        };
        let decision = decide(&parsed, details.scope, &candidates);
        let (status, linked) = match decision {
            MatchDecision::Matched { transaction_id } => {
                let attached = if let Some(photo) = photo_ref(existing.photo_id.as_deref()) {
                    self.attach_receipt_photo(transaction_id, photo).await?
                } else {
                    self.debit_is_open(transaction_id, Some(id)).await?
                };
                if attached {
                    ("matched", Some(transaction_id))
                } else {
                    ("unmatched", None)
                }
            }
            MatchDecision::Pending { status } => (status, None),
        };
        let flagged = match (status, parsed.amount_cents, parsed.date_utc) {
            ("matched", _, _) => false,
            ("cash", Some(_), Some(_)) => false,
            _ => true,
        };
        let now = chrono::Utc::now().timestamp();
        self.conn
            .execute(
                "UPDATE pending_receipt SET
                    extracted_amount = ?1,
                    extracted_date = ?2,
                    extracted_supplier = ?3,
                    status = ?4,
                    linked_transaction_id = ?5,
                    flagged_for_review = ?6,
                    account_scope = ?7,
                    payment_kind = ?8,
                    detail_source = 'manual',
                    updated_at = ?9
                 WHERE id = ?10",
                libsql::params![
                    parsed.amount_cents,
                    parsed.date_utc,
                    supplier,
                    status,
                    linked,
                    if flagged { 1_i64 } else { 0 },
                    details.scope.as_str(),
                    payment_recorded_on_match(details.payment, status).as_str(),
                    now,
                    id,
                ],
            )
            .await?;
        if let Some(transaction_id) = linked {
            self.copy_receipt_claim_to_transaction(id, transaction_id)
                .await?;
        }
        self.get_pending_receipt(id).await
    }

    /// Clear a wrong automatic link. The typed details and the OCR text stay.
    pub async fn unlink_receipt(&self, id: i64) -> Result<Option<crate::models::PendingReceipt>> {
        let Some(existing) = self.get_pending_receipt(id).await? else {
            return Ok(None);
        };
        if let Some(linked) = existing.linked_transaction_id {
            if let Some(photo) = photo_ref(existing.photo_id.as_deref()) {
                self.detach_receipt_photo(linked, photo).await?;
            }
        }
        let status = if existing.payment_kind.as_deref() == Some("cash") {
            "cash"
        } else {
            "unmatched"
        };
        self.conn
            .execute(
                "UPDATE pending_receipt
                 SET linked_transaction_id = NULL, status = ?1, flagged_for_review = 1, updated_at = ?2
                 WHERE id = ?3",
                libsql::params![status, chrono::Utc::now().timestamp(), id],
            )
            .await?;
        self.get_pending_receipt(id).await
    }

    /// True when this debit is still free to link. Does not write a photo id.
    async fn claim_open_transaction(&self, transaction_id: i64) -> Result<bool> {
        self.debit_is_open(transaction_id, None).await
    }

    /// `except_receipt_id` is the receipt being saved. Its own link is not a conflict.
    async fn debit_is_open(
        &self,
        transaction_id: i64,
        except_receipt_id: Option<i64>,
    ) -> Result<bool> {
        let except = except_receipt_id.unwrap_or(0);
        let mut rows = self
            .conn
            .query(
                "SELECT 1 FROM transactions t
                 WHERE t.id = ?1
                   AND t.is_credit = 0
                   AND t.receipt_photo_id IS NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM pending_receipt p
                       WHERE p.linked_transaction_id = t.id
                         AND p.voided_at IS NULL
                         AND p.id != ?2
                   )",
                libsql::params![transaction_id, except],
            )
            .await?;
        Ok(rows.next().await?.is_some())
    }

    pub async fn list_manual_expenses(
        &self,
        from: Option<i64>,
        to: Option<i64>,
    ) -> Result<Vec<crate::models::PendingReceipt>> {
        let rows = self
            .conn
            .query(
                "SELECT * FROM pending_receipt
                 WHERE source = 'manual'
                   AND voided_at IS NULL
                   AND (?1 IS NULL OR extracted_date >= ?1)
                   AND (?2 IS NULL OR extracted_date <= ?2)
                 ORDER BY extracted_date, id",
                libsql::params![from, to],
            )
            .await?;
        crate::db::map_rows(rows).await
    }

    pub async fn save_manual_expense(
        &self,
        id: Option<i64>,
        input: &ManualExpenseInput,
    ) -> Result<ManualExpenseSaved, ManualWriteError> {
        if let Some(id) = id {
            let Some(existing) = self
                .get_pending_receipt(id)
                .await
                .map_err(write_db)?
            else {
                return Err(ManualWriteError::NotFound);
            };
            if existing.source.as_deref() != Some("manual") || existing.voided_at.is_some() {
                return Err(ManualWriteError::NotFound);
            }
            if self
                .pending_on_final_pack(id)
                .await
                .map_err(write_db)?
            {
                return Err(ManualWriteError::FinalPack);
            }
            if let Some(linked) = existing.linked_transaction_id {
                if let Some(photo) = photo_ref(existing.photo_id.as_deref()) {
                    self.detach_receipt_photo(linked, photo)
                        .await
                        .map_err(write_db)?;
                }
            }
        }
        self.validate_manual_input(input)
            .await
            .map_err(ManualWriteError::Invalid)?;
        let (status, linked, flagged) = self
            .match_manual_input(input)
            .await
            .map_err(write_db)?;
        let client_id = match input.client_name.as_deref() {
            Some(name) if !name.trim().is_empty() => Some(
                self.ensure_claim_client(name.trim())
                    .await
                    .map_err(write_db)?,
            ),
            _ => None,
        };
        let now = chrono::Utc::now().timestamp();
        let notes = blank_to_none(input.notes.as_deref());
        let merchant = input.merchant.trim().chars().take(200).collect::<String>();
        let existing_for_keep = if id.is_some() && (!input.set_claim_flags || !input.set_purpose) {
            Some(
                self.get_pending_receipt(id.expect("update id"))
                    .await
                    .map_err(write_db)?
                    .ok_or(ManualWriteError::NotFound)?,
            )
        } else {
            None
        };
        let claim_flags = if input.set_claim_flags || id.is_none() {
            input.claim_flags.clone()
        } else {
            crate::claims::normalize_claim_flags(
                &existing_for_keep
                    .as_ref()
                    .ok_or(ManualWriteError::NotFound)?
                    .claim_flags,
            )
            .unwrap_or(None)
        };
        let purpose = if input.set_purpose || id.is_none() {
            input.purpose.clone()
        } else {
            existing_for_keep
                .as_ref()
                .ok_or(ManualWriteError::NotFound)?
                .purpose
                .clone()
        };
        let id = if let Some(id) = id {
            self.conn
                .execute(
                    "UPDATE pending_receipt SET
                        extracted_amount = ?1,
                        extracted_date = ?2,
                        extracted_supplier = ?3,
                        status = ?4,
                        linked_transaction_id = ?5,
                        flagged_for_review = ?6,
                        account_scope = ?7,
                        payment_kind = ?8,
                        detail_source = 'manual',
                        notes = ?9,
                        currency = ?10,
                        original_amount_cents = ?11,
                        category_id = ?12,
                        client_id = ?13,
                        claim_flags = ?14,
                        purpose = ?15,
                        updated_at = ?16
                     WHERE id = ?17 AND source = 'manual'",
                    libsql::params![
                        input.amount_cents,
                        input.date_utc,
                        merchant,
                        status,
                        linked,
                        if flagged { 1_i64 } else { 0 },
                        input.scope.as_str(),
                        input.payment.as_str(),
                        notes,
                        input.currency.clone(),
                        input.original_amount_cents,
                        input.category_id,
                        client_id,
                        claim_flags.clone(),
                        purpose.clone(),
                        now,
                        id,
                    ],
                )
                .await
                .map_err(write_db)?;
            id
        } else {
            let mut rows = self
                .conn
                .query(
                    "INSERT INTO pending_receipt (
                        photo_id, extracted_amount, extracted_date, extracted_supplier, status,
                        linked_transaction_id, created_at, updated_at, flagged_for_review,
                        account_scope, payment_kind, source, detail_source, notes, currency,
                        original_amount_cents, category_id, client_id, claim_flags, purpose
                     ) VALUES (
                        NULL, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'manual', 'manual',
                        ?11, ?12, ?13, ?14, ?15, ?16, ?17
                     ) RETURNING id",
                    libsql::params![
                        input.amount_cents,
                        input.date_utc,
                        merchant,
                        status,
                        linked,
                        now,
                        now,
                        if flagged { 1_i64 } else { 0 },
                        input.scope.as_str(),
                        input.payment.as_str(),
                        notes,
                        input.currency.clone(),
                        input.original_amount_cents,
                        input.category_id,
                        client_id,
                        claim_flags,
                        purpose,
                    ],
                )
                .await
                .map_err(write_db)?;
            let row = rows
                .next()
                .await
                .map_err(write_db)?
                .ok_or_else(|| ManualWriteError::Invalid("manual expense was not stored".into()))?;
            row.get::<i64>(0).map_err(write_db)?
        };
        let row = self
            .get_pending_receipt(id)
            .await
            .map_err(write_db)?
            .ok_or(ManualWriteError::NotFound)?;
        if let Some(transaction_id) = row.linked_transaction_id {
            self.copy_receipt_claim_to_transaction(id, transaction_id)
                .await
                .map_err(write_db)?;
        }
        let duplicates = self
            .duplicate_expenses(input.amount_cents, input.date_utc, id)
            .await
            .map_err(write_db)?;
        Ok(ManualExpenseSaved { row, duplicates })
    }

    /// The pack line stays on the receipt. The statement row takes its flags and pack ids
    /// so the pair is not packed again.
    pub async fn copy_receipt_claim_to_transaction(
        &self,
        receipt_id: i64,
        transaction_id: i64,
    ) -> Result<()> {
        let mut receipt_rows = self
            .conn
            .query(
                "SELECT claim_flags, claim_pack_id, claim_pack_id_2
                 FROM pending_receipt WHERE id = ?1",
                libsql::params![receipt_id],
            )
            .await?;
        let Some(receipt) = receipt_rows.next().await? else {
            return Ok(());
        };
        let receipt_flags: Option<String> = receipt.get(0)?;
        let receipt_pack: Option<String> = receipt.get(1)?;
        let receipt_pack_2: Option<String> = receipt.get(2)?;
        if receipt_flags.is_none() && receipt_pack.is_none() && receipt_pack_2.is_none() {
            return Ok(());
        }
        let mut txn_rows = self
            .conn
            .query(
                "SELECT claim_flags, claim_pack_id, claim_pack_id_2
                 FROM transactions WHERE id = ?1",
                libsql::params![transaction_id],
            )
            .await?;
        let Some(txn) = txn_rows.next().await? else {
            return Ok(());
        };
        let txn_flags: Option<String> = txn.get(0)?;
        let txn_pack: Option<String> = txn.get(1)?;
        let txn_pack_2: Option<String> = txn.get(2)?;
        let stored = crate::claims::union_claim_flags(
            &crate::claims::parse_stored(txn_flags.as_deref()),
            &crate::claims::parse_stored(receipt_flags.as_deref()),
        )
        .unwrap_or(None);
        let (slot1, slot2) = if txn_pack.is_none() && txn_pack_2.is_none() {
            (receipt_pack, receipt_pack_2)
        } else {
            let mut slots = [txn_pack, txn_pack_2];
            for pack in [receipt_pack, receipt_pack_2].into_iter().flatten() {
                if slots.iter().flatten().any(|slot| slot == &pack) {
                    continue;
                }
                if let Some(empty) = slots.iter_mut().find(|slot| slot.is_none()) {
                    *empty = Some(pack);
                }
            }
            (slots[0].clone(), slots[1].clone())
        };
        self.conn
            .execute(
                "UPDATE transactions
                 SET claim_flags = ?1, claim_pack_id = ?2, claim_pack_id_2 = ?3, updated_at = ?4
                 WHERE id = ?5",
                libsql::params![
                    stored,
                    slot1,
                    slot2,
                    chrono::Utc::now().timestamp(),
                    transaction_id
                ],
            )
            .await?;
        Ok(())
    }

    pub async fn void_manual_expense(
        &self,
        id: i64,
        reason: Option<&str>,
    ) -> Result<crate::models::PendingReceipt, ManualWriteError> {
        let Some(existing) = self
            .get_pending_receipt(id)
            .await
            .map_err(write_db)?
        else {
            return Err(ManualWriteError::NotFound);
        };
        if existing.source.as_deref() != Some("manual") {
            return Err(ManualWriteError::NotFound);
        }
        if existing.voided_at.is_some() {
            return Err(ManualWriteError::Invalid("already voided".into()));
        }
        if self
            .pending_on_final_pack(id)
            .await
            .map_err(write_db)?
        {
            return Err(ManualWriteError::FinalPack);
        }
        let reason = blank_to_none(reason).map(|s| s.chars().take(500).collect::<String>());
        let now = chrono::Utc::now().timestamp();
        self.conn
            .execute(
                "DELETE FROM claim_pack_line
                 WHERE source_kind = 'pending_receipt' AND source_id = ?1",
                libsql::params![id],
            )
            .await
            .map_err(write_db)?;
        self.conn
            .execute(
                "UPDATE pending_receipt
                 SET voided_at = ?1, void_reason = ?2,
                     claim_pack_id = NULL, claim_pack_id_2 = NULL, updated_at = ?1
                 WHERE id = ?3 AND source = 'manual'",
                libsql::params![now, reason, id],
            )
            .await
            .map_err(write_db)?;
        self.get_pending_receipt(id)
            .await
            .map_err(write_db)?
            .ok_or(ManualWriteError::NotFound)
    }

    /// Link a pending photo, email, or manual account receipt to a debit that
    /// is already in Tally. Business/Personal does not limit the account.
    /// Cash, manual unknown, and an already matched receipt are left as they are.
    /// No transaction row is inserted.
    pub async fn link_arrived_account_expenses(&self) -> Result<usize> {
        let mut rows = self
            .conn
            .query(
                "SELECT id FROM pending_receipt
                 WHERE voided_at IS NULL
                   AND linked_transaction_id IS NULL
                   AND extracted_amount IS NOT NULL
                   AND extracted_date IS NOT NULL
                   AND account_scope IN ('business', 'personal')
                   AND COALESCE(payment_kind, '') != 'cash'
                   AND (
                        (COALESCE(source, '') = 'manual' AND payment_kind = 'account')
                     OR COALESCE(source, '') IN ('email', 'immich')
                   )
                 ORDER BY id",
                (),
            )
            .await?;
        let mut ids = Vec::new();
        while let Some(row) = rows.next().await? {
            ids.push(row.get::<i64>(0)?);
        }
        let mut linked = 0;
        for id in ids {
            let Some(existing) = self.get_pending_receipt(id).await? else {
                continue;
            };
            if existing.linked_transaction_id.is_some() {
                continue;
            }
            let Some(amount) = existing.extracted_amount else {
                continue;
            };
            let Some(day) = existing.extracted_date else {
                continue;
            };
            let scope = match existing.account_scope.as_deref() {
                Some("business") => AccountScope::Business,
                Some("personal") => AccountScope::Personal,
                _ => continue,
            };
            let payment = if existing.source.as_deref() == Some("manual") {
                PaymentKind::Account
            } else {
                match existing.payment_kind.as_deref() {
                    Some("cash") => PaymentKind::Cash,
                    Some("account") => PaymentKind::Account,
                    _ => PaymentKind::Unknown,
                }
            };
            let parsed = ParsedReceipt {
                amount_cents: Some(amount),
                date_utc: Some(day),
                supplier: existing.extracted_supplier.clone(),
                payment,
            };
            let candidates = self.list_open_debit_candidates(amount).await?;
            let decision = if existing.source.as_deref() == Some("manual") {
                decide_manual_payment(PaymentKind::Account, &parsed, scope, &candidates)
            } else {
                decide(&parsed, scope, &candidates)
            };
            if let MatchDecision::Matched { transaction_id } = decision {
                let claimed = if let Some(photo) = photo_ref(existing.photo_id.as_deref()) {
                    self.attach_receipt_photo(transaction_id, photo).await?
                } else {
                    self.claim_open_transaction(transaction_id).await?
                };
                if !claimed {
                    continue;
                }
                let now = chrono::Utc::now().timestamp();
                let n = self
                    .conn
                    .execute(
                        "UPDATE pending_receipt
                         SET status = 'matched', linked_transaction_id = ?1,
                             flagged_for_review = 0, updated_at = ?2,
                             payment_kind = CASE
                                 WHEN COALESCE(payment_kind, '') IN ('', 'unknown') THEN 'account'
                                 ELSE payment_kind
                             END
                         WHERE id = ?3 AND linked_transaction_id IS NULL AND voided_at IS NULL",
                        libsql::params![transaction_id, now, id],
                    )
                    .await?;
                if n == 0 {
                    continue;
                }
                self.copy_receipt_claim_to_transaction(id, transaction_id)
                    .await?;
                linked += 1;
            }
        }
        // A receipt matched earlier can still have payment left as Not set.
        // Filling that does not change the link or any unmatched receipt.
        let now = chrono::Utc::now().timestamp();
        self.conn
            .execute(
                "UPDATE pending_receipt
                 SET payment_kind = 'account', updated_at = ?1
                 WHERE voided_at IS NULL
                   AND status = 'matched'
                   AND linked_transaction_id IS NOT NULL
                   AND COALESCE(payment_kind, '') IN ('', 'unknown')
                   AND COALESCE(source, '') != 'manual'",
                libsql::params![now],
            )
            .await?;
        Ok(linked)
    }

    pub async fn pending_on_final_pack(&self, id: i64) -> Result<bool> {
        let mut rows = self
            .conn
            .query(
                "SELECT 1 FROM claim_pack_line l
                 JOIN claim_pack p ON p.id = l.pack_id
                 WHERE l.source_kind = 'pending_receipt'
                   AND l.source_id = ?1
                   AND p.status = 'final'
                 UNION
                 SELECT 1 FROM pending_receipt pr
                 JOIN claim_pack p ON p.status = 'final' AND pr.id = ?1
                   AND (p.id = pr.claim_pack_id OR p.id = pr.claim_pack_id_2)
                 LIMIT 1",
                libsql::params![id],
            )
            .await?;
        Ok(rows.next().await?.is_some())
    }

    pub async fn final_pack_pending_ids(&self) -> Result<std::collections::HashSet<i64>> {
        let mut rows = self
            .conn
            .query(
                "SELECT DISTINCT l.source_id
                 FROM claim_pack_line l
                 JOIN claim_pack p ON p.id = l.pack_id
                 WHERE l.source_kind = 'pending_receipt' AND p.status = 'final'
                 UNION
                 SELECT pr.id FROM pending_receipt pr
                 JOIN claim_pack p ON p.status = 'final'
                   AND (p.id = pr.claim_pack_id OR p.id = pr.claim_pack_id_2)",
                (),
            )
            .await?;
        let mut ids = std::collections::HashSet::new();
        while let Some(row) = rows.next().await? {
            ids.insert(row.get::<i64>(0)?);
        }
        Ok(ids)
    }

    pub async fn claim_client_names(&self) -> Result<std::collections::HashMap<i64, String>> {
        let mut rows = self
            .conn
            .query("SELECT id, name FROM claim_client", ())
            .await?;
        let mut names = std::collections::HashMap::new();
        while let Some(row) = rows.next().await? {
            names.insert(row.get::<i64>(0)?, row.get::<String>(1)?);
        }
        Ok(names)
    }

    pub async fn duplicate_expenses(
        &self,
        amount_cents: i64,
        day: i64,
        except_id: i64,
    ) -> Result<Vec<ManualExpenseDuplicate>> {
        let mut rows = self
            .conn
            .query(
                "SELECT id, extracted_supplier, extracted_date, extracted_amount, source
                 FROM pending_receipt
                 WHERE voided_at IS NULL
                   AND id != ?1
                   AND extracted_amount = ?2
                   AND extracted_date IS NOT NULL",
                libsql::params![except_id, amount_cents],
            )
            .await?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().await? {
            let date: Option<i64> = row.get(2)?;
            let Some(date) = date else { continue };
            if days_apart(date, day) > 3 {
                continue;
            }
            out.push(ManualExpenseDuplicate {
                id: row.get(0)?,
                merchant: row.get(1)?,
                date_utc: Some(date),
                amount_cents: row.get(3)?,
                source: row.get(4)?,
            });
        }
        Ok(out)
    }

    async fn validate_manual_input(&self, input: &ManualExpenseInput) -> Result<(), String> {
        if input.merchant.trim().is_empty() {
            return Err("merchant is required".into());
        }
        if input.currency != "GBP" && input.original_amount_cents.is_none() {
            return Err("foreign cash needs the original amount".into());
        }
        if let Some(category_id) = input.category_id {
            let mut rows = self
                .conn
                .query(
                    "SELECT 1 FROM categories WHERE id = ?1",
                    libsql::params![category_id],
                )
                .await
                .map_err(|e| e.to_string())?;
            if rows.next().await.map_err(|e| e.to_string())?.is_none() {
                return Err("category not found".into());
            }
        }
        Ok(())
    }

    async fn match_manual_input(
        &self,
        input: &ManualExpenseInput,
    ) -> Result<(&'static str, Option<i64>, bool)> {
        let parsed = ParsedReceipt {
            amount_cents: Some(input.amount_cents),
            date_utc: Some(input.date_utc),
            supplier: Some(input.merchant.clone()),
            payment: input.payment,
        };
        let candidates = if input.payment == PaymentKind::Account {
            self.list_open_debit_candidates(input.amount_cents).await?
        } else {
            Vec::new()
        };
        let decision = decide_manual_payment(input.payment, &parsed, input.scope, &candidates);
        let (status, linked) = match decision {
            MatchDecision::Matched { transaction_id } => {
                if self.claim_open_transaction(transaction_id).await? {
                    ("matched", Some(transaction_id))
                } else {
                    ("unmatched", None)
                }
            }
            MatchDecision::Pending { status } => (status, None),
        };
        let flagged = matches!((status, input.payment), ("unmatched", PaymentKind::Account));
        Ok((status, linked, flagged))
    }

    async fn ensure_claim_client(&self, name: &str) -> Result<i64> {
        let name = name.trim().chars().take(200).collect::<String>();
        let mut rows = self
            .conn
            .query(
                "SELECT id FROM claim_client WHERE name = ?1",
                libsql::params![name.clone()],
            )
            .await?;
        if let Some(row) = rows.next().await? {
            return Ok(row.get::<i64>(0)?);
        }
        let now = chrono::Utc::now().timestamp();
        self.conn
            .execute(
                "INSERT INTO claim_client (name, short_code, active, created_at)
                 VALUES (?1, NULL, 1, ?2)",
                libsql::params![name, now],
            )
            .await?;
        Ok(self.conn.last_insert_rowid())
    }
}

fn photo_ref(photo_id: Option<&str>) -> Option<&str> {
    photo_id.map(str::trim).filter(|s| !s.is_empty())
}

fn write_db(err: impl Into<anyhow::Error>) -> ManualWriteError {
    ManualWriteError::Db(err.into())
}

fn blank_to_none(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(2000).collect())
}

const THUMB_MAX: usize = 8_000_000;
const FULL_MAX: usize = 32 * 1024 * 1024;

fn photo_id_ok(photo_id: &str) -> bool {
    !photo_id.is_empty()
        && !photo_id.contains('/')
        && !photo_id.contains('\\')
        && !photo_id.contains("..")
}

/// Thumbnail bytes for a receipt photo. Immich first, then the copy saved at intake.
pub async fn receipt_thumbnail(photo_id: &str) -> Result<(Vec<u8>, String)> {
    if !photo_id_ok(photo_id) {
        anyhow::bail!("bad photo id");
    }
    if let Ok(cfg) = ImmichConfig::from_env() {
        match fetch_immich_thumbnail(&cfg, photo_id).await {
            Ok(found) => return Ok(found),
            Err(e) => tracing::warn!("immich thumbnail failed: {e:#}"),
        }
    }
    if let Some(local) = read_local_receipt(photo_id, THUMB_MAX) {
        return Ok(local);
    }
    anyhow::bail!("thumbnail unavailable")
}

/// Full receipt bytes for the viewer. Immich original, then Immich preview, then the local copy.
/// The Immich key stays on this server. Callers return only image bytes and a content type.
pub async fn receipt_full_image(photo_id: &str) -> Result<(Vec<u8>, String)> {
    if !photo_id_ok(photo_id) {
        anyhow::bail!("bad photo id");
    }
    if let Ok(cfg) = ImmichConfig::from_env() {
        match fetch_immich_full(&cfg, photo_id).await {
            Ok(found) => return Ok(found),
            Err(e) => tracing::warn!("immich full image failed: {e:#}"),
        }
    }
    if let Some(local) = read_local_receipt(photo_id, FULL_MAX) {
        return Ok(local);
    }
    anyhow::bail!("full image unavailable")
}

async fn fetch_immich_thumbnail(cfg: &ImmichConfig, photo_id: &str) -> Result<(Vec<u8>, String)> {
    let client = immich_client(20)?;
    let mut last_err = None;
    for size in ["thumbnail", "preview"] {
        let path = format!("/api/assets/{photo_id}/thumbnail?size={size}");
        match immich_get_image(&client, cfg, &path, THUMB_MAX).await {
            Ok(found) => return Ok(found),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("thumbnail unavailable")))
}

pub(crate) async fn fetch_immich_full(
    cfg: &ImmichConfig,
    photo_id: &str,
) -> Result<(Vec<u8>, String)> {
    fetch_immich_full_limited(cfg, photo_id, FULL_MAX).await
}

async fn fetch_immich_full_limited(
    cfg: &ImmichConfig,
    photo_id: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, String)> {
    let client = immich_client(30)?;
    let original = format!("/api/assets/{photo_id}/original");
    match immich_get_image(&client, cfg, &original, max_bytes).await {
        Ok(found) => return Ok(found),
        Err(e) => tracing::warn!("immich original unavailable, trying preview: {e:#}"),
    }
    let preview = format!("/api/assets/{photo_id}/thumbnail?size=preview");
    immich_get_image(&client, cfg, &preview, max_bytes).await
}

fn immich_client(timeout_secs: u64) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .build()
        .context("immich http client")
}

async fn immich_get_image(
    client: &reqwest::Client,
    cfg: &ImmichConfig,
    path: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, String)> {
    let resp = immich_send(client, cfg, reqwest::Method::GET, path, None).await?;
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/jpeg")
        .to_string();
    if !displayable_image_type(&content_type) {
        anyhow::bail!("unsupported image type");
    }
    let bytes = resp.bytes().await.context("immich image body")?.to_vec();
    if bytes.is_empty() || bytes.len() > max_bytes {
        anyhow::bail!("image size");
    }
    Ok((bytes, normalize_image_type(&content_type)))
}

fn read_local_receipt(photo_id: &str, max_bytes: usize) -> Option<(Vec<u8>, String)> {
    let dir =
        std::env::var("TALLY_RECEIPT_DIR").unwrap_or_else(|_| "/app/data/receipts".to_string());
    for (ext, content_type) in [
        ("jpg", "image/jpeg"),
        ("png", "image/png"),
        ("bin", "image/jpeg"),
    ] {
        let path = Path::new(&dir).join(format!("{photo_id}.{ext}"));
        if let Ok(bytes) = std::fs::read(&path) {
            if !bytes.is_empty() && bytes.len() <= max_bytes {
                return Some((bytes, content_type.to_string()));
            }
        }
    }
    None
}

fn displayable_image_type(content_type: &str) -> bool {
    let base = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    base.is_empty()
        || matches!(
            base.as_str(),
            "image/jpeg"
                | "image/jpg"
                | "image/png"
                | "image/webp"
                | "image/gif"
                | "application/octet-stream"
        )
}

fn normalize_image_type(content_type: &str) -> String {
    let base = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(
        base.as_str(),
        "image/jpeg" | "image/png" | "image/webp" | "image/gif"
    ) {
        base
    } else {
        "image/jpeg".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Crypto;
    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    fn candidate(id: i64, amount: i64, ts: i64, scope: AccountScope) -> MatchCandidate {
        MatchCandidate {
            transaction_id: id,
            amount_cents: amount,
            timestamp: ts,
            scope,
        }
    }

    fn parsed(amount: i64, day: i64, payment: PaymentKind) -> ParsedReceipt {
        ParsedReceipt {
            amount_cents: Some(amount),
            date_utc: Some(day),
            supplier: Some("ACME".into()),
            payment,
        }
    }

    #[test]
    fn exact_amount_within_three_days_matches() {
        let day = ymd_midnight(2026, 11, 12).unwrap();
        let hits = [candidate(7, 1850, day + 12 * 3600, AccountScope::Business)];
        assert_eq!(
            decide(
                &parsed(1850, day, PaymentKind::Account),
                AccountScope::Business,
                &hits
            ),
            MatchDecision::Matched { transaction_id: 7 }
        );
        assert_eq!(
            decide(
                &parsed(1850, day, PaymentKind::Account),
                AccountScope::Business,
                &[candidate(
                    8,
                    1850,
                    day + 3 * 86_400 + 3600,
                    AccountScope::Business
                )]
            ),
            MatchDecision::Matched { transaction_id: 8 }
        );
        assert_eq!(
            decide(
                &parsed(1850, day, PaymentKind::Unknown),
                AccountScope::Business,
                &[candidate(
                    9,
                    1850,
                    day - 3 * 86_400 + 3600,
                    AccountScope::Business
                )]
            ),
            MatchDecision::Matched { transaction_id: 9 }
        );
    }

    #[test]
    fn one_penny_or_four_days_is_pending() {
        let day = ymd_midnight(2026, 11, 12).unwrap();
        let scope = AccountScope::Business;
        let receipt = parsed(1850, day, PaymentKind::Account);
        assert_eq!(
            decide(&receipt, scope, &[candidate(1, 1851, day, scope)]),
            MatchDecision::Pending {
                status: "unmatched"
            }
        );
        assert_eq!(
            decide(&receipt, scope, &[candidate(1, 1849, day, scope)]),
            MatchDecision::Pending {
                status: "unmatched"
            }
        );
        assert_eq!(
            decide(
                &receipt,
                scope,
                &[candidate(1, 1850, day + 4 * 86_400, scope)]
            ),
            MatchDecision::Pending {
                status: "unmatched"
            }
        );
        assert_eq!(
            decide(
                &receipt,
                scope,
                &[candidate(1, 1850, day - 4 * 86_400, scope)]
            ),
            MatchDecision::Pending {
                status: "unmatched"
            }
        );
        assert_eq!(
            decide(
                &receipt,
                scope,
                &[
                    candidate(1, 1850, day, scope),
                    candidate(2, 1850, day + 86_400, scope)
                ]
            ),
            MatchDecision::Pending {
                status: "unmatched"
            }
        );
    }

    #[test]
    fn account_scope_does_not_limit_candidates() {
        let day = ymd_midnight(2026, 11, 12).unwrap();
        let receipt = parsed(1850, day, PaymentKind::Account);
        assert_eq!(
            decide(
                &receipt,
                AccountScope::Business,
                &[candidate(1, 1850, day, AccountScope::Personal)]
            ),
            MatchDecision::Matched { transaction_id: 1 }
        );
        assert_eq!(
            decide(
                &receipt,
                AccountScope::Personal,
                &[candidate(2, 1850, day, AccountScope::Business)]
            ),
            MatchDecision::Matched { transaction_id: 2 }
        );
        assert_eq!(
            decide(
                &receipt,
                AccountScope::Business,
                &[
                    candidate(1, 1850, day, AccountScope::Personal),
                    candidate(2, 1850, day, AccountScope::Business),
                ]
            ),
            MatchDecision::Pending {
                status: "unmatched"
            }
        );
    }

    #[test]
    fn cash_is_pending_even_when_a_transaction_matches() {
        let day = ymd_midnight(2026, 6, 2).unwrap();
        let decision = decide(
            &parsed(420, day, PaymentKind::Cash),
            AccountScope::Personal,
            &[candidate(3, 420, day + 3600, AccountScope::Personal)],
        );
        assert_eq!(decision, MatchDecision::Pending { status: "cash" });
    }

    #[test]
    fn parser_reads_total_date_supplier_and_cash() {
        let card = parse_receipt(
            "ACME SUPPLIES LTD\nDate 12/11/2026\nPaper ream\nTOTAL GBP 18.50\nVISA\n",
        );
        assert_eq!(card.amount_cents, Some(1850));
        assert_eq!(card.date_utc, ymd_midnight(2026, 11, 12));
        assert_eq!(card.supplier.as_deref(), Some("ACME SUPPLIES LTD"));
        assert_eq!(card.payment, PaymentKind::Account);

        let cash =
            parse_receipt("MARKET STALL\nDate 02/06/2026\nFruit\nTOTAL GBP 4.20\nPAID BY CASH\n");
        assert_eq!(cash.amount_cents, Some(420));
        assert_eq!(cash.date_utc, ymd_midnight(2026, 6, 2));
        assert_eq!(cash.supplier.as_deref(), Some("MARKET STALL"));
        assert_eq!(cash.payment, PaymentKind::Cash);
    }

    #[test]
    fn search_body_uses_tag_ids_and_not_updated_after() {
        let body = search_body(BUSINESS_RECEIPT_TAG_ID, 1, None);
        assert_eq!(body["tagIds"][0], BUSINESS_RECEIPT_TAG_ID);
        assert!(body.get("updatedAfter").is_none());
        assert!(body.get("updatedBefore").is_none());
    }

    #[test]
    fn test_leftovers_are_not_receipts() {
        assert!(is_test_leftover("6e29124b-4e42-4c12-b5fb-bc6c2c50ab12"));
        assert!(is_test_leftover("51432b4d-652b-446c-b817-4bca17be83e2"));
        assert!(!is_test_leftover(BUSINESS_RECEIPT_TAG_ID));
    }

    #[test]
    fn tide_and_business_type_are_business_scope() {
        assert_eq!(
            scope_of_account(Some("business_current"), "Tide Current Account", None),
            AccountScope::Business
        );
        assert_eq!(
            scope_of_account(Some("TRANSACTION"), "Tide Current Account", None),
            AccountScope::Business
        );
        assert_eq!(
            scope_of_account(Some("current"), "Barclays Bank Account", None),
            AccountScope::Personal
        );
    }

    async fn test_db() -> Db {
        let crypto = Crypto::from_b64(&B64.encode([9u8; 32])).unwrap();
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

    #[tokio::test]
    async fn ingest_links_exact_and_holds_penny_and_four_day_gaps() {
        let db = test_db().await;
        let tide = db
            .create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let day = ymd_midnight(2026, 11, 12).unwrap();
        let txn_id = db
            .upsert_transaction(
                tide.id,
                "tl-match",
                day + 3600,
                "ACME",
                1850,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let _off_day = db
            .upsert_transaction(
                tide.id,
                "tl-later",
                day + 4 * 86_400,
                "ACME LATER",
                740,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();

        ingest_parsed(
            &db,
            "photo-match",
            AccountScope::Business,
            &parsed(1850, day, PaymentKind::Account),
            "immich",
            "",
        )
        .await
        .unwrap();
        ingest_parsed(
            &db,
            "photo-penny",
            AccountScope::Business,
            &parsed(1851, day, PaymentKind::Account),
            "immich",
            "",
        )
        .await
        .unwrap();
        ingest_parsed(
            &db,
            "photo-later",
            AccountScope::Business,
            &parsed(740, day, PaymentKind::Account),
            "immich",
            "",
        )
        .await
        .unwrap();

        let match_row = pending_row(&db, "photo-match").await;
        assert_eq!(match_row.status, "matched");
        assert_eq!(match_row.flagged, 0);
        assert_eq!(match_row.linked, Some(txn_id));
        let photo: String = scalar_string(
            &db,
            "SELECT receipt_photo_id FROM transactions WHERE id = ?1",
            txn_id,
        )
        .await;
        assert_eq!(photo, "photo-match");

        let penny = pending_row(&db, "photo-penny").await;
        assert_eq!(penny.status, "unmatched");
        assert_eq!(penny.flagged, 1);
        assert_eq!(penny.linked, None);

        let later = pending_row(&db, "photo-later").await;
        assert_eq!(later.status, "unmatched");
        assert_eq!(later.flagged, 1);
        assert_eq!(later.linked, None);
    }

    struct PendingRow {
        status: String,
        flagged: i64,
        linked: Option<i64>,
        amount: Option<i64>,
    }

    async fn scalar_string(db: &Db, sql: &str, id: i64) -> String {
        let mut rows = db.conn.query(sql, libsql::params![id]).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    async fn pending_row(db: &Db, photo_id: &str) -> PendingRow {
        let mut rows = db
            .conn
            .query(
                "SELECT status, flagged_for_review, linked_transaction_id, extracted_amount
                 FROM pending_receipt WHERE photo_id = ?1",
                libsql::params![photo_id],
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        PendingRow {
            status: row.get(0).unwrap(),
            flagged: row.get(1).unwrap(),
            linked: row.get(2).unwrap(),
            amount: row.get(3).unwrap(),
        }
    }

    #[derive(Clone)]
    struct MockImmich {
        hits: Arc<Mutex<Vec<String>>>,
        bodies: Arc<Mutex<Vec<serde_json::Value>>>,
        files: Arc<Vec<(String, Vec<u8>)>>,
    }

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name),
        )
        .unwrap()
    }

    async fn spawn_mock() -> (String, MockImmich) {
        let matched = "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d".to_string();
        let awaiting = "b1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5e".to_string();
        let cash = "c1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5f".to_string();
        let files = Arc::new(vec![
            (matched, fixture("matched-business.png")),
            (awaiting, fixture("awaiting-personal.png")),
            (cash, fixture("cash-personal.png")),
            ("6e29124b-4e42-4c12-b5fb-bc6c2c50ab12".into(), vec![1, 2, 3]),
            ("51432b4d-652b-446c-b817-4bca17be83e2".into(), vec![4, 5, 6]),
        ]);
        let state = MockImmich {
            hits: Arc::new(Mutex::new(Vec::new())),
            bodies: Arc::new(Mutex::new(Vec::new())),
            files,
        };
        let app = Router::new()
            .route("/api/tags", get(mock_tags))
            .route("/api/search/metadata", post(mock_search))
            .route("/api/assets/{id}/original", get(mock_original))
            .route("/api/assets/{id}", get(mock_asset))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), state)
    }

    fn allow(headers: &HeaderMap, hits: &Mutex<Vec<String>>, what: &str) -> bool {
        let ok = headers.get("x-api-key").and_then(|v| v.to_str().ok()) == Some("test-key");
        if ok {
            hits.lock().unwrap().push(what.to_string());
        } else {
            hits.lock().unwrap().push(format!("UNAUTH {what}"));
        }
        ok
    }

    async fn mock_tags(
        State(state): State<MockImmich>,
        headers: HeaderMap,
    ) -> Result<Json<serde_json::Value>, StatusCode> {
        if !allow(&headers, &state.hits, "GET /api/tags") {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(serde_json::json!([
            {"id": BUSINESS_RECEIPT_TAG_ID, "name": "Business receipt", "value": "Business receipt"},
            {"id": PERSONAL_RECEIPT_TAG_ID, "name": "Personal receipt", "value": "Personal receipt"}
        ])))
    }

    async fn mock_search(
        State(state): State<MockImmich>,
        headers: HeaderMap,
        Json(body): Json<serde_json::Value>,
    ) -> Result<Json<serde_json::Value>, StatusCode> {
        if !allow(&headers, &state.hits, "POST /api/search/metadata") {
            return Err(StatusCode::UNAUTHORIZED);
        }
        state.bodies.lock().unwrap().push(body.clone());
        let tag = body["tagIds"][0].as_str().unwrap_or("");
        let ids: Vec<&str> = if tag == BUSINESS_RECEIPT_TAG_ID {
            vec![
                "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d",
                "6e29124b-4e42-4c12-b5fb-bc6c2c50ab12",
            ]
        } else if tag == PERSONAL_RECEIPT_TAG_ID {
            vec![
                "b1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5e",
                "c1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5f",
                "51432b4d-652b-446c-b817-4bca17be83e2",
            ]
        } else {
            vec![]
        };
        let items: Vec<_> = ids
            .into_iter()
            .map(|id| serde_json::json!({"id": id}))
            .collect();
        Ok(Json(serde_json::json!({
            "assets": {
                "total": items.len(),
                "count": items.len(),
                "items": items,
                "facets": [],
                "nextPage": null,
                "nextCursor": null
            }
        })))
    }

    async fn mock_asset(
        State(state): State<MockImmich>,
        headers: HeaderMap,
        Path(id): Path<String>,
    ) -> Result<Json<serde_json::Value>, StatusCode> {
        if !allow(&headers, &state.hits, "GET /api/assets/{id}") {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Json(serde_json::json!({"id": id})))
    }

    async fn mock_original(
        State(state): State<MockImmich>,
        headers: HeaderMap,
        Path(id): Path<String>,
    ) -> Result<Vec<u8>, StatusCode> {
        if !allow(&headers, &state.hits, "GET /api/assets/{id}/original") {
            return Err(StatusCode::UNAUTHORIZED);
        }
        state
            .files
            .iter()
            .find(|(asset, _)| asset == &id)
            .map(|(_, bytes)| bytes.clone())
            .ok_or(StatusCode::NOT_FOUND)
    }

    #[tokio::test]
    async fn three_tagged_receipts_match_pending_and_cash_within_five_minutes() {
        let db = test_db().await;
        let tide = db
            .create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let personal = db
            .create_manual_account("Barclays Bank Account", "current", None)
            .await
            .unwrap();
        let day = ymd_midnight(2026, 11, 12).unwrap();
        let txn_id = db
            .upsert_transaction(
                tide.id,
                "tl-acme",
                day + 3 * 3600,
                "ACME SUPPLIES",
                1850,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        // Same amount and day as the cash receipt. Cash must not link to it.
        db.upsert_transaction(
            personal.id,
            "barc-cash-decoy",
            ymd_midnight(2026, 6, 2).unwrap() + 3600,
            "MARKET",
            420,
            "GBP",
            false,
            false,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();

        let (base, mock) = spawn_mock().await;
        let dir = std::env::temp_dir().join(format!("tally-receipts-{}", std::process::id()));
        let cfg = ImmichConfig {
            base_url: base,
            api_key: "test-key".into(),
            receipt_dir: dir,
        };
        let started = std::time::Instant::now();
        let first = poll_with(&db, &cfg).await.unwrap();
        assert!(
            started.elapsed().as_secs() < 300,
            "intake took {:?}",
            started.elapsed()
        );
        assert_eq!(first.ingested, 3, "{first:?}");
        assert_eq!(first.skipped_test, 2, "{first:?}");
        assert_eq!(first.errors, 0, "{first:?}");

        let matched = pending_row(&db, "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d").await;
        assert_eq!(matched.status, "matched");
        assert_eq!(matched.flagged, 0);
        assert_eq!(matched.linked, Some(txn_id));
        assert_eq!(matched.amount, Some(1850));
        let mut rows = db
            .conn
            .query(
                "SELECT receipt_photo_id FROM transactions WHERE provider_txn_id = 'tl-acme'",
                (),
            )
            .await
            .unwrap();
        let linked_photo: String = rows.next().await.unwrap().unwrap().get(0).unwrap();
        assert_eq!(linked_photo, "a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d");

        let awaiting = pending_row(&db, "b1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5e").await;
        assert_eq!(awaiting.status, "unmatched");
        assert_eq!(awaiting.flagged, 1);
        assert_eq!(awaiting.linked, None);
        assert_eq!(awaiting.amount, Some(740));

        let cash = pending_row(&db, "c1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5f").await;
        assert_eq!(cash.status, "cash");
        assert_eq!(cash.flagged, 1);
        assert_eq!(cash.linked, None);
        assert_eq!(cash.amount, Some(420));

        let mut leftover = db
            .conn
            .query(
                "SELECT count(*) FROM pending_receipt WHERE photo_id IN (?1, ?2)",
                libsql::params![
                    "6e29124b-4e42-4c12-b5fb-bc6c2c50ab12",
                    "51432b4d-652b-446c-b817-4bca17be83e2"
                ],
            )
            .await
            .unwrap();
        assert_eq!(
            leftover
                .next()
                .await
                .unwrap()
                .unwrap()
                .get::<i64>(0)
                .unwrap(),
            0
        );

        let second = poll_with(&db, &cfg).await.unwrap();
        assert_eq!(second.ingested, 0);
        assert_eq!(second.skipped_seen, 3);
        assert_eq!(second.skipped_test, 2);
        let mut count = db
            .conn
            .query("SELECT count(*) FROM pending_receipt", ())
            .await
            .unwrap();
        assert_eq!(
            count.next().await.unwrap().unwrap().get::<i64>(0).unwrap(),
            3
        );

        let hits = mock.hits.lock().unwrap().clone();
        assert!(hits.iter().any(|h| h == "GET /api/tags"));
        assert!(hits.iter().any(|h| h == "POST /api/search/metadata"));
        assert!(hits.iter().any(|h| h == "GET /api/assets/{id}"));
        assert!(hits.iter().any(|h| h == "GET /api/assets/{id}/original"));
        assert!(hits.iter().all(|h| !h.starts_with("UNAUTH")));
        assert!(hits
            .iter()
            .all(|h| !h.contains("PUT") && !h.contains("DELETE")));
        let bodies = mock.bodies.lock().unwrap().clone();
        assert!(!bodies.is_empty());
        for body in bodies {
            assert!(body.get("updatedAfter").is_none());
            assert!(body["tagIds"].as_array().unwrap().len() == 1);
        }
    }

    fn blank() -> ParsedReceipt {
        ParsedReceipt {
            amount_cents: None,
            date_utc: None,
            supplier: None,
            payment: PaymentKind::Unknown,
        }
    }

    fn manual(
        amount: Option<i64>,
        day: Option<i64>,
        supplier: &str,
        payment: PaymentKind,
        scope: AccountScope,
    ) -> ManualDetails {
        ManualDetails {
            amount_cents: amount,
            date_utc: day,
            supplier: if supplier.is_empty() {
                None
            } else {
                Some(supplier.into())
            },
            payment,
            scope,
        }
    }

    async fn receipt_id(db: &Db, photo_id: &str) -> i64 {
        let mut rows = db
            .conn
            .query(
                "SELECT id FROM pending_receipt WHERE photo_id = ?1",
                libsql::params![photo_id],
            )
            .await
            .unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    async fn stored_ocr(db: &Db, id: i64) -> (Option<String>, String) {
        let mut rows = db
            .conn
            .query(
                "SELECT ocr_text, detail_source FROM pending_receipt WHERE id = ?1",
                libsql::params![id],
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        (row.get(0).unwrap(), row.get(1).unwrap())
    }

    #[test]
    fn manual_amount_and_date_parse_and_empty_needs_details() {
        assert_eq!(parse_manual_amount("").unwrap(), None);
        assert_eq!(parse_manual_amount("18.50").unwrap(), Some(1850));
        assert_eq!(parse_manual_amount("£4.2").unwrap(), Some(420));
        assert!(parse_manual_amount("-1").is_err());
        let day = ymd_midnight(2026, 11, 12).unwrap();
        assert_eq!(parse_manual_date("2026-11-12").unwrap(), Some(day));
        assert_eq!(parse_manual_date("").unwrap(), None);
        assert!(parse_manual_date("12/11/2026").is_err());
        assert!(needs_details(
            None,
            None,
            None,
            Some("unknown"),
            Some("personal")
        ));
        assert!(!needs_details(
            Some(1850),
            Some(day),
            Some("ACME"),
            Some("account"),
            Some("business")
        ));
        assert!(needs_details(
            Some(1850),
            Some(day),
            Some("  "),
            Some("account"),
            Some("business")
        ));
    }

    #[tokio::test]
    async fn manual_save_links_exact_amount_within_three_days() {
        let db = test_db().await;
        let tide = db
            .create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let day = ymd_midnight(2026, 11, 12).unwrap();
        let txn_id = db
            .upsert_transaction(
                tide.id,
                "tl-manual",
                day + 2 * 86_400,
                "ACME",
                1850,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let penny = db
            .upsert_transaction(
                tide.id, "tl-penny", day, "OTHER", 1851, "GBP", false, false, None, None, None,
                None, None, None,
            )
            .await
            .unwrap();
        ingest_parsed(
            &db,
            "photo-blank",
            AccountScope::Business,
            &blank(),
            "immich",
            "unreadable OCR line",
        )
        .await
        .unwrap();
        let id = receipt_id(&db, "photo-blank").await;
        assert!(needs_details(
            None,
            None,
            None,
            Some("unknown"),
            Some("business")
        ));

        let missed = db
            .apply_manual_details(
                id,
                manual(
                    Some(1851),
                    Some(day + 4 * 86_400),
                    "OTHER",
                    PaymentKind::Account,
                    AccountScope::Business,
                ),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(missed.status, "unmatched");
        assert!(missed.flagged_for_review);
        assert_eq!(missed.linked_transaction_id, None);
        assert_eq!(missed.detail_source.as_deref(), Some("manual"));
        let (ocr, source) = stored_ocr(&db, id).await;
        assert_eq!(ocr.as_deref(), Some("unreadable OCR line"));
        assert_eq!(source, "manual");

        let linked = db
            .apply_manual_details(
                id,
                manual(
                    Some(1850),
                    Some(day),
                    "ACME",
                    PaymentKind::Account,
                    AccountScope::Business,
                ),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(linked.status, "matched");
        assert!(!linked.flagged_for_review);
        assert_eq!(linked.linked_transaction_id, Some(txn_id));
        assert!(!needs_details(
            linked.extracted_amount,
            linked.extracted_date,
            linked.extracted_supplier.as_deref(),
            linked.payment_kind.as_deref(),
            linked.account_scope.as_deref(),
        ));
        let photo: String = scalar_string(
            &db,
            "SELECT receipt_photo_id FROM transactions WHERE id = ?1",
            txn_id,
        )
        .await;
        assert_eq!(photo, "photo-blank");
        let (ocr_after, _) = stored_ocr(&db, id).await;
        assert_eq!(ocr_after.as_deref(), Some("unreadable OCR line"));
        let penny_photo: Option<String> = {
            let mut rows = db
                .conn
                .query(
                    "SELECT receipt_photo_id FROM transactions WHERE id = ?1",
                    libsql::params![penny],
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(penny_photo, None);
    }

    #[tokio::test]
    async fn manual_save_records_cash_and_leaves_unmatched_card_flagged() {
        let db = test_db().await;
        let personal = db
            .create_manual_account("Barclays Bank Account", "current", None)
            .await
            .unwrap();
        let day = ymd_midnight(2026, 6, 2).unwrap();
        db.upsert_transaction(
            personal.id,
            "barc-decoy",
            day + 3600,
            "MARKET",
            420,
            "GBP",
            false,
            false,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        ingest_parsed(
            &db,
            "photo-cash",
            AccountScope::Personal,
            &blank(),
            "immich",
            "TOTAL not read",
        )
        .await
        .unwrap();
        let cash_id = receipt_id(&db, "photo-cash").await;
        let cash = db
            .apply_manual_details(
                cash_id,
                manual(
                    Some(420),
                    Some(day),
                    "MARKET STALL",
                    PaymentKind::Cash,
                    AccountScope::Personal,
                ),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cash.status, "cash");
        assert!(!cash.flagged_for_review);
        assert_eq!(cash.linked_transaction_id, None);
        assert_eq!(cash.detail_source.as_deref(), Some("manual"));
        assert_eq!(cash.payment_kind.as_deref(), Some("cash"));
        let (ocr, _) = stored_ocr(&db, cash_id).await;
        assert_eq!(ocr.as_deref(), Some("TOTAL not read"));
        let decoy: Option<String> = {
            let mut rows = db
                .conn
                .query(
                    "SELECT receipt_photo_id FROM transactions WHERE provider_txn_id = 'barc-decoy'",
                    (),
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(decoy, None);

        ingest_parsed(
            &db,
            "photo-card",
            AccountScope::Personal,
            &blank(),
            "immich",
            "card OCR",
        )
        .await
        .unwrap();
        let card_id = receipt_id(&db, "photo-card").await;
        let card = db
            .apply_manual_details(
                card_id,
                manual(
                    Some(740),
                    Some(day),
                    "CORNER SHOP",
                    PaymentKind::Account,
                    AccountScope::Personal,
                ),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card.status, "unmatched");
        assert!(card.flagged_for_review);
        assert_eq!(card.linked_transaction_id, None);
        assert_eq!(card.detail_source.as_deref(), Some("manual"));
        let (card_ocr, _) = stored_ocr(&db, card_id).await;
        assert_eq!(card_ocr.as_deref(), Some("card OCR"));
        assert!(!needs_details(
            card.extracted_amount,
            card.extracted_date,
            card.extracted_supplier.as_deref(),
            card.payment_kind.as_deref(),
            card.account_scope.as_deref(),
        ));
    }

    #[tokio::test]
    async fn manual_unlink_clears_a_wrong_link_and_save_relinks() {
        let db = test_db().await;
        let tide = db
            .create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let day = ymd_midnight(2026, 11, 12).unwrap();
        let first = db
            .upsert_transaction(
                tide.id, "tl-first", day, "FIRST", 1000, "GBP", false, false, None, None, None,
                None, None, None,
            )
            .await
            .unwrap();
        let second = db
            .upsert_transaction(
                tide.id,
                "tl-second",
                day,
                "SECOND",
                2500,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        ingest_parsed(
            &db,
            "photo-relink",
            AccountScope::Business,
            &blank(),
            "immich",
            "keep me",
        )
        .await
        .unwrap();
        let id = receipt_id(&db, "photo-relink").await;
        let linked = db
            .apply_manual_details(
                id,
                manual(
                    Some(1000),
                    Some(day),
                    "FIRST",
                    PaymentKind::Account,
                    AccountScope::Business,
                ),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(linked.linked_transaction_id, Some(first));

        let cleared = db.unlink_receipt(id).await.unwrap().unwrap();
        assert_eq!(cleared.linked_transaction_id, None);
        assert_eq!(cleared.status, "unmatched");
        assert!(cleared.flagged_for_review);
        assert_eq!(cleared.extracted_amount, Some(1000));
        assert_eq!(stored_ocr(&db, id).await.0.as_deref(), Some("keep me"));
        let gone: Option<String> = {
            let mut rows = db
                .conn
                .query(
                    "SELECT receipt_photo_id FROM transactions WHERE id = ?1",
                    libsql::params![first],
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(gone, None);

        let relinked = db
            .apply_manual_details(
                id,
                manual(
                    Some(2500),
                    Some(day),
                    "SECOND",
                    PaymentKind::Account,
                    AccountScope::Business,
                ),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(relinked.linked_transaction_id, Some(second));
        assert_eq!(relinked.status, "matched");
        assert!(!relinked.flagged_for_review);
        let photo: String = scalar_string(
            &db,
            "SELECT receipt_photo_id FROM transactions WHERE id = ?1",
            second,
        )
        .await;
        assert_eq!(photo, "photo-relink");
    }

    #[derive(Clone)]
    struct ImageMock {
        hits: Arc<Mutex<Vec<String>>>,
        original: Option<Vec<u8>>,
        preview: Option<Vec<u8>>,
    }

    fn note_key(headers: &HeaderMap, hits: &Mutex<Vec<String>>, what: &str) -> bool {
        let present = headers.get("x-api-key").and_then(|v| v.to_str().ok()) == Some("test-key");
        hits.lock()
            .unwrap()
            .push(format!("{what} {}", if present { "key-sent" } else { "key-missing" }));
        present
    }

    async fn spawn_image_mock(
        original: Option<Vec<u8>>,
        preview: Option<Vec<u8>>,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let hits = Arc::new(Mutex::new(Vec::new()));
        let state = ImageMock {
            hits: hits.clone(),
            original,
            preview,
        };
        let app = Router::new()
            .route("/api/assets/{id}/original", get(mock_full_original))
            .route("/api/assets/{id}/thumbnail", get(mock_full_preview))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), hits)
    }

    async fn mock_full_original(
        State(state): State<ImageMock>,
        headers: HeaderMap,
        Path(id): Path<String>,
    ) -> Result<axum::response::Response, StatusCode> {
        if !note_key(&headers, &state.hits, &format!("original {id}")) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let Some(bytes) = state.original.clone() else {
            return Err(StatusCode::NOT_FOUND);
        };
        Ok((
            [(axum::http::header::CONTENT_TYPE, "image/jpeg")],
            bytes,
        )
            .into_response())
    }

    async fn mock_full_preview(
        State(state): State<ImageMock>,
        headers: HeaderMap,
        Query(query): Query<std::collections::HashMap<String, String>>,
        Path(id): Path<String>,
    ) -> Result<axum::response::Response, StatusCode> {
        let size = query.get("size").map(String::as_str).unwrap_or("");
        if !note_key(&headers, &state.hits, &format!("preview {id} {size}")) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if size != "preview" {
            return Err(StatusCode::NOT_FOUND);
        }
        let Some(bytes) = state.preview.clone() else {
            return Err(StatusCode::NOT_FOUND);
        };
        Ok((
            [(axum::http::header::CONTENT_TYPE, "image/jpeg")],
            bytes,
        )
            .into_response())
    }

    fn image_cfg(base: String) -> ImmichConfig {
        ImmichConfig {
            base_url: base,
            api_key: "test-key".into(),
            receipt_dir: std::env::temp_dir(),
        }
    }

    #[tokio::test]
    async fn full_image_rejects_a_path_photo_id() {
        let err = receipt_full_image("../not-a-photo").await.unwrap_err();
        assert!(format!("{err:#}").contains("bad photo id"));
    }

    #[tokio::test]
    async fn full_image_uses_original_and_keeps_the_key_off_the_bytes() {
        let photo = "f4e8c1a0-6b2d-4e3a-9c71-2a0b5d7e9f11";
        let original = b"ORIGINAL-JPEG".to_vec();
        let (base, hits) = spawn_image_mock(Some(original.clone()), Some(b"PREVIEW".to_vec())).await;
        let (bytes, content_type) = fetch_immich_full_limited(&image_cfg(base), photo, 1_000_000)
            .await
            .unwrap();
        assert_eq!(bytes, original);
        assert_eq!(content_type, "image/jpeg");
        assert!(!String::from_utf8_lossy(&bytes).contains("test-key"));
        let seen = hits.lock().unwrap().clone();
        assert_eq!(seen, vec![format!("original {photo} key-sent")]);
    }

    #[tokio::test]
    async fn full_image_falls_back_to_preview_when_original_is_missing_or_too_big() {
        let photo = "a4e8c1a0-6b2d-4e3a-9c71-2a0b5d7e9f22";
        let preview = b"PREVIEW-JPEG".to_vec();
        let (base, hits) = spawn_image_mock(None, Some(preview.clone())).await;
        let (bytes, _) = fetch_immich_full_limited(&image_cfg(base), photo, 1_000_000)
            .await
            .unwrap();
        assert_eq!(bytes, preview);
        let seen = hits.lock().unwrap().clone();
        assert!(seen.iter().any(|hit| hit.starts_with("original ") && hit.ends_with("key-sent")));
        assert!(seen.iter().any(|hit| hit.contains("preview ") && hit.ends_with("key-sent")));
        assert!(seen.iter().all(|hit| hit.ends_with("key-sent")));

        let small = b"PREV".to_vec();
        let (base, _) = spawn_image_mock(Some(vec![9; 20]), Some(small.clone())).await;
        let (bytes, _) = fetch_immich_full_limited(&image_cfg(base), photo, 8)
            .await
            .unwrap();
        assert_eq!(bytes, small);
        assert!(!bytes.windows(8).any(|window| window == b"test-key"));
    }

    #[tokio::test]
    async fn signed_in_session_fetches_full_image_and_missing_session_is_401() {
        let db = test_db().await;
        let photo = "b4e8c1a0-6b2d-4e3a-9c71-2a0b5d7e9f33";
        ingest_parsed(&db, photo, AccountScope::Personal, &blank(), "immich", "")
            .await
            .unwrap();
        let id = receipt_id(&db, photo).await;
        let dir = std::env::temp_dir().join(format!(
            "tally-full-image-{}-{}",
            std::process::id(),
            id
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = b"\xff\xd8\xff\xd9tally-full-image".to_vec();
        std::fs::write(dir.join(format!("{photo}.jpg")), &bytes).unwrap();
        let previous = std::env::var("TALLY_RECEIPT_DIR").ok();
        std::env::set_var("TALLY_RECEIPT_DIR", &dir);
        struct Restore(Option<String>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => std::env::set_var("TALLY_RECEIPT_DIR", value),
                    None => std::env::remove_var("TALLY_RECEIPT_DIR"),
                }
            }
        }
        let _restore = Restore(previous);

        let state = std::sync::Arc::new(crate::AppState {
            db: db.clone(),
            tl: crate::clients::truelayer::TrueLayerClient::new(
                "test".into(),
                "test".into(),
                "http://127.0.0.1".into(),
            )
            .unwrap(),
            notifier: crate::notifier::Notifier::from_env(),
            ai: crate::ai::AiClient::new(db.clone()),
            oidc: None,
        });
        let session_store = crate::session_store::LibsqlSessionStore::new(db.conn.clone());
        session_store.migrate().await.unwrap();
        let session_layer = tower_sessions::SessionManagerLayer::new(session_store)
            .with_secure(false)
            .with_same_site(tower_sessions::cookie::SameSite::Lax);
        let auth_layer = axum_login::AuthManagerLayerBuilder::new(
            crate::auth_backend::Backend::new(db.clone()),
            session_layer,
        )
        .build();
        let app = crate::routes::router(state).layer(auth_layer);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = reqwest::Client::new();
        let url = format!("http://{addr}/api/pending-receipts/{id}/full");
        assert!(url.contains("/api/pending-receipts/"));
        assert!(!url.contains("immich"));

        let anonymous = client.get(&url).send().await.unwrap();
        assert_eq!(anonymous.status(), reqwest::StatusCode::UNAUTHORIZED);
        let anonymous_body = anonymous.text().await.unwrap();
        assert!(anonymous_body.contains("not authenticated"));
        assert!(!anonymous_body.contains("test-key"));

        let setup = client
            .post(format!("http://{addr}/auth/setup"))
            .json(&serde_json::json!({
                "username": "viewer",
                "password": "correct-horse"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(setup.status(), reqwest::StatusCode::OK);
        let cookie = setup
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .map(|value| value.split(';').next().unwrap_or("").trim().to_string())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        assert!(!cookie.is_empty());
        assert!(!cookie.to_ascii_lowercase().contains("api-key"));

        let authed = client.get(&url).header(reqwest::header::COOKIE, &cookie).send().await.unwrap();
        assert_eq!(authed.status(), reqwest::StatusCode::OK);
        assert_eq!(
            authed
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("image/jpeg")
        );
        assert!(authed.headers().get("x-api-key").is_none());
        for (name, value) in authed.headers() {
            let name = name.as_str().to_ascii_lowercase();
            let text = value.to_str().unwrap_or("");
            assert!(!name.contains("api-key"), "{name}");
            assert!(!text.to_ascii_lowercase().contains("immich"), "{name}");
            assert!(!text.contains("test-key"), "{name}");
        }
        let body = authed.bytes().await.unwrap();
        assert_eq!(body.as_ref(), bytes.as_slice());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn manual_input(
        amount: i64,
        day: i64,
        merchant: &str,
        payment: PaymentKind,
        scope: AccountScope,
    ) -> ManualExpenseInput {
        ManualExpenseInput {
            date_utc: day,
            merchant: merchant.into(),
            amount_cents: amount,
            currency: "GBP".into(),
            original_amount_cents: None,
            payment,
            scope,
            category_id: None,
            claim_flags: None,
            set_claim_flags: true,
            purpose: None,
            set_purpose: false,
            client_name: None,
            notes: None,
        }
    }

    async fn txn_count(db: &Db) -> i64 {
        let mut rows = db
            .conn
            .query("SELECT count(*) FROM transactions", ())
            .await
            .unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    #[test]
    fn manual_payment_kind_rules_use_live_stored_values() {
        let day = ymd_midnight(2026, 11, 12).unwrap();
        let hit = [candidate(7, 1850, day, AccountScope::Business)];
        let parsed = parsed(1850, day, PaymentKind::Account);
        assert_eq!(
            decide_manual_payment(PaymentKind::Cash, &parsed, AccountScope::Business, &hit),
            MatchDecision::Pending { status: "cash" }
        );
        assert_eq!(
            decide_manual_payment(PaymentKind::Unknown, &parsed, AccountScope::Business, &hit),
            MatchDecision::Pending {
                status: "unmatched"
            }
        );
        assert_eq!(
            decide_manual_payment(PaymentKind::Account, &parsed, AccountScope::Business, &hit),
            MatchDecision::Matched { transaction_id: 7 }
        );
        assert_eq!(
            decide_manual_payment(
                PaymentKind::Account,
                &parsed,
                AccountScope::Business,
                &[candidate(8, 1850, day + 4 * 86_400, AccountScope::Business)]
            ),
            MatchDecision::Pending {
                status: "unmatched"
            }
        );
        assert_eq!(parse_payment_kind("card").unwrap(), PaymentKind::Account);
        assert_eq!(parse_payment_kind("card").unwrap().as_str(), "account");
        assert!(parse_payment_kind("card_off_statement").is_err());
        assert!(parse_payment_kind("other").is_err());
        assert!(!manual_expense_needs_details(
            Some(1850),
            Some(day),
            Some("ACME"),
            Some("unknown"),
            Some("business")
        ));
        assert!(!manual_expense_needs_details(
            Some(1850),
            Some(day),
            Some("ACME"),
            Some("cash"),
            Some("personal")
        ));
    }

    #[tokio::test]
    async fn manual_expense_duplicate_void_pack_and_later_statement() {
        let db = test_db().await;
        let tide = db
            .create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let day = ymd_midnight(2026, 11, 12).unwrap();
        let before = txn_count(&db).await;

        let mut cash = manual_input(900, day, "KIOSK", PaymentKind::Cash, AccountScope::Personal);
        cash.currency = "EUR".into();
        cash.original_amount_cents = Some(1000);
        cash.notes = Some("taxi".into());
        cash.client_name = Some("Northwind".into());
        let category = db.create_category("Travel", None, None, None).await.unwrap();
        cash.category_id = Some(category);
        let saved = db.save_manual_expense(None, &cash).await.unwrap();
        assert_eq!(saved.row.source.as_deref(), Some("manual"));
        assert_eq!(saved.row.detail_source.as_deref(), Some("manual"));
        assert_eq!(saved.row.photo_id, None);
        assert_eq!(saved.row.payment_kind.as_deref(), Some("cash"));
        assert_eq!(saved.row.status, "cash");
        assert!(!saved.row.flagged_for_review);
        assert_eq!(saved.row.currency.as_deref(), Some("EUR"));
        assert_eq!(saved.row.original_amount_cents, Some(1000));
        assert_eq!(saved.row.extracted_amount, Some(900));
        assert!(saved.row.client_id.is_some());
        assert!(!manual_expense_needs_details(
            saved.row.extracted_amount,
            saved.row.extracted_date,
            saved.row.extracted_supplier.as_deref(),
            saved.row.payment_kind.as_deref(),
            saved.row.account_scope.as_deref(),
        ));
        assert_eq!(txn_count(&db).await, before);

        let txn_id = db
            .upsert_transaction(
                tide.id,
                "stmt-1",
                day + 86_400,
                "ACME",
                1850,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let account = manual_input(
            1850,
            day,
            "ACME",
            PaymentKind::Account,
            AccountScope::Business,
        );
        let pending = db.save_manual_expense(None, &account).await.unwrap();
        assert_eq!(pending.row.status, "matched");
        assert_eq!(pending.row.linked_transaction_id, Some(txn_id));
        assert_eq!(pending.row.payment_kind.as_deref(), Some("account"));

        let unknown = manual_input(
            1850,
            day,
            "MILE",
            PaymentKind::Unknown,
            AccountScope::Business,
        );
        let unknown_row = db.save_manual_expense(None, &unknown).await.unwrap();
        assert_eq!(unknown_row.row.status, "unmatched");
        assert_eq!(unknown_row.row.linked_transaction_id, None);
        assert!(unknown_row
            .duplicates
            .iter()
            .any(|dup| dup.id == pending.row.id));
        assert_eq!(
            db.list_manual_expenses(None, None).await.unwrap().len(),
            3
        );

        let later = manual_input(
            2222,
            day,
            "LATER",
            PaymentKind::Account,
            AccountScope::Business,
        );
        let waiting = db.save_manual_expense(None, &later).await.unwrap();
        assert_eq!(waiting.row.status, "unmatched");
        assert!(waiting.row.flagged_for_review);
        assert!(!manual_expense_needs_details(
            waiting.row.extracted_amount,
            waiting.row.extracted_date,
            waiting.row.extracted_supplier.as_deref(),
            waiting.row.payment_kind.as_deref(),
            waiting.row.account_scope.as_deref(),
        ));
        let arrived = db
            .upsert_transaction(
                tide.id,
                "stmt-2",
                day,
                "LATER",
                2222,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let txns_before_link = txn_count(&db).await;
        let linked = db.link_arrived_account_expenses().await.unwrap();
        assert_eq!(linked, 1);
        assert_eq!(txn_count(&db).await, txns_before_link);
        let linked_row = db.get_pending_receipt(waiting.row.id).await.unwrap().unwrap();
        assert_eq!(linked_row.linked_transaction_id, Some(arrived));
        assert_eq!(linked_row.status, "matched");
        let cash_still = db.get_pending_receipt(saved.row.id).await.unwrap().unwrap();
        assert_eq!(cash_still.linked_transaction_id, None);
        let unknown_still = db
            .get_pending_receipt(unknown_row.row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(unknown_still.linked_transaction_id, None);

        let remix = crate::claims::normalize_claim_flags(&[crate::claims::REMIXMIX.into()])
            .unwrap();
        db.update_pending_receipt_claim_flags(linked_row.id, remix.as_deref())
            .await
            .unwrap();
        db.update_transaction_claim_flags(arrived, remix.as_deref())
            .await
            .unwrap();
        let set = crate::claim_packs::generate(&db, day).await.unwrap();
        let lines: Vec<_> = set
            .packs
            .iter()
            .flat_map(|pack| pack.lines.iter())
            .filter(|line| line.amount_cents == 2222)
            .collect();
        assert_eq!(lines.len(), 1);
        assert_eq!(set.source_total_cents(), 2222);

        let manual_pack = manual_input(
            450,
            day,
            "STALL",
            PaymentKind::Cash,
            AccountScope::Personal,
        );
        let packed = db.save_manual_expense(None, &manual_pack).await.unwrap();
        db.update_pending_receipt_claim_flags(packed.row.id, remix.as_deref())
            .await
            .unwrap();
        let packs = crate::claim_packs::generate(&db, day + 1).await.unwrap();
        let stall = packs
            .packs
            .iter()
            .flat_map(|pack| pack.lines.iter())
            .find(|line| line.supplier == "STALL")
            .unwrap();
        assert_eq!(stall.receipt_link, "No receipt (manual entry)");
        assert!(!stall.receipt_link.starts_with("immich:"));

        let blocked = db.save_manual_expense(Some(packed.row.id), &manual_pack).await;
        assert!(matches!(blocked, Err(ManualWriteError::FinalPack)));
        let blocked_void = db.void_manual_expense(packed.row.id, Some("wrong")).await;
        assert!(matches!(blocked_void, Err(ManualWriteError::FinalPack)));
        let still = db.get_pending_receipt(packed.row.id).await.unwrap().unwrap();
        assert!(still.voided_at.is_none());

        let loose = manual_input(333, day, "LOOSE", PaymentKind::Cash, AccountScope::Personal);
        let loose_row = db.save_manual_expense(None, &loose).await.unwrap();
        let voided = db
            .void_manual_expense(loose_row.row.id, Some("entered twice"))
            .await
            .unwrap();
        assert!(voided.voided_at.is_some());
        assert!(db
            .list_manual_expenses(None, None)
            .await
            .unwrap()
            .iter()
            .all(|row| row.id != loose_row.row.id));
        assert!(db
            .list_pending_receipts()
            .await
            .unwrap()
            .iter()
            .all(|row| row.id != loose_row.row.id));
        let kept = db
            .get_pending_receipt(loose_row.row.id)
            .await
            .unwrap()
            .unwrap();
        assert!(kept.voided_at.is_some());
    }

    #[tokio::test]
    async fn pending_receipts_match_across_account_scope() {
        let db = test_db().await;
        let personal = db
            .create_manual_account("Barclays Bank Account", "current", None)
            .await
            .unwrap();
        let business = db
            .create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let day = ymd_midnight(2026, 11, 12).unwrap();
        let debit = |account, external, amount| {
            let db = &db;
            async move {
                db.upsert_transaction(
                    account, external, day, "SHOP", amount, "GBP", false, false, None, None,
                    None, None, None, None,
                )
                .await
                .unwrap()
            }
        };
        let personal_hit = debit(personal.id, "p-hit", 1850).await;
        let business_hit = debit(business.id, "b-hit", 740).await;
        let _personal_tie = debit(personal.id, "p-tie", 500).await;
        let _business_tie = debit(business.id, "b-tie", 500).await;
        let already_txn = debit(business.id, "b-kept", 999).await;
        let fresh_personal = debit(personal.id, "p-fresh", 321).await;
        let fresh_business = debit(business.id, "b-fresh", 654).await;

        ingest_parsed(
            &db,
            "photo-business-on-personal",
            AccountScope::Business,
            &parsed(321, day, PaymentKind::Account),
            "immich",
            "",
        )
        .await
        .unwrap();
        ingest_parsed(
            &db,
            "photo-personal-on-business",
            AccountScope::Personal,
            &parsed(654, day, PaymentKind::Account),
            "immich",
            "",
        )
        .await
        .unwrap();
        let business_photo = pending_row(&db, "photo-business-on-personal").await;
        let personal_photo = pending_row(&db, "photo-personal-on-business").await;
        assert_eq!(business_photo.linked, Some(fresh_personal));
        assert_eq!(personal_photo.linked, Some(fresh_business));

        let now = chrono::Utc::now().timestamp();
        let insert = |source: &'static str,
                      photo: Option<&'static str>,
                      intake: Option<&'static str>,
                      amount: i64,
                      scope: &'static str,
                      status: &'static str,
                      linked: Option<i64>| {
            let db = &db;
            async move {
                db.conn
                    .execute(
                        "INSERT INTO pending_receipt (
                            photo_id, extracted_amount, extracted_date, status,
                            linked_transaction_id, created_at, updated_at,
                            extracted_supplier, flagged_for_review, account_scope,
                            payment_kind, source, detail_source, intake_ref, currency
                         ) VALUES (
                            ?1, ?2, ?3, ?4, ?5, ?6, ?6, 'SHOP', ?7, ?8,
                            'account', ?9, 'ocr', ?10, 'GBP'
                         )",
                        libsql::params![
                            photo,
                            amount,
                            day,
                            status,
                            linked,
                            now,
                            if status == "matched" { 0_i64 } else { 1 },
                            scope,
                            source,
                            intake,
                        ],
                    )
                    .await
                    .unwrap();
                db.conn.last_insert_rowid()
            }
        };
        let email_id = insert(
            "email",
            None,
            Some("IN-SYNTH-EMAIL"),
            1850,
            "business",
            "unmatched",
            None,
        )
        .await;
        let photo_id = insert(
            "immich",
            Some("photo-pending-personal"),
            None,
            740,
            "personal",
            "unmatched",
            None,
        )
        .await;
        let tie_id = insert(
            "email",
            None,
            Some("IN-SYNTH-TIE"),
            500,
            "business",
            "unmatched",
            None,
        )
        .await;
        let kept_id = insert(
            "email",
            None,
            Some("IN-SYNTH-KEPT"),
            999,
            "personal",
            "matched",
            Some(already_txn),
        )
        .await;

        let linked = db.link_arrived_account_expenses().await.unwrap();
        assert_eq!(linked, 2);
        let email = db.get_pending_receipt(email_id).await.unwrap().unwrap();
        assert_eq!(email.status, "matched");
        assert_eq!(email.linked_transaction_id, Some(personal_hit));
        assert_eq!(email.account_scope.as_deref(), Some("business"));
        let photo = db.get_pending_receipt(photo_id).await.unwrap().unwrap();
        assert_eq!(photo.status, "matched");
        assert_eq!(photo.linked_transaction_id, Some(business_hit));
        assert_eq!(photo.account_scope.as_deref(), Some("personal"));
        let on_txn: String = scalar_string(
            &db,
            "SELECT receipt_photo_id FROM transactions WHERE id = ?1",
            business_hit,
        )
        .await;
        assert_eq!(on_txn, "photo-pending-personal");
        let tie = db.get_pending_receipt(tie_id).await.unwrap().unwrap();
        assert_eq!(tie.status, "unmatched");
        assert_eq!(tie.linked_transaction_id, None);
        let kept = db.get_pending_receipt(kept_id).await.unwrap().unwrap();
        assert_eq!(kept.status, "matched");
        assert_eq!(kept.linked_transaction_id, Some(already_txn));
    }

    #[tokio::test]
    async fn unknown_payment_email_matches_one_debit_and_save_keeps_it() {
        let db = test_db().await;
        let smile = db
            .create_manual_account("Smile", "current", None)
            .await
            .unwrap();
        let day = ymd_midnight(2026, 12, 2).unwrap();
        let apple = db
            .upsert_transaction(
                smile.id,
                "paypal-apple",
                day,
                "PAYPAL *APPLE.COM/",
                99,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        db.upsert_transaction(
            smile.id,
            "paypal-apple-credit",
            day,
            "PAYPAL *APPLE.COM/",
            99,
            "GBP",
            true,
            false,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        db.upsert_transaction(
            smile.id,
            "paypal-apple-old",
            day - 40 * 86_400,
            "PAYPAL *APPLE.COM/",
            99,
            "GBP",
            false,
            false,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        db.upsert_transaction(
            smile.id,
            "paypal-apple-signed",
            day,
            "PAYPAL *APPLE.COM/",
            -99,
            "GBP",
            false,
            false,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let _tie_a = db
            .upsert_transaction(
                smile.id,
                "tie-a",
                day,
                "PAYPAL *OTHER/",
                250,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let _tie_b = db
            .upsert_transaction(
                smile.id,
                "tie-b",
                day + 86_400,
                "PAYPAL *OTHER/",
                250,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let kept_txn = db
            .upsert_transaction(
                smile.id,
                "kept",
                day,
                "KEPT",
                999,
                "GBP",
                false,
                false,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        let now = chrono::Utc::now().timestamp();
        let insert = |amount: i64,
                      payment: &'static str,
                      status: &'static str,
                      linked: Option<i64>,
                      intake: &'static str| {
            let db = &db;
            async move {
                db.conn
                    .execute(
                        "INSERT INTO pending_receipt (
                            photo_id, extracted_amount, extracted_date, status,
                            linked_transaction_id, created_at, updated_at,
                            extracted_supplier, flagged_for_review, account_scope,
                            payment_kind, source, detail_source, intake_ref, currency
                         ) VALUES (
                            NULL, ?1, ?2, ?3, ?4, ?5, ?5, 'Apple', ?6, 'business',
                            ?7, 'email', 'ocr', ?8, 'GBP'
                         )",
                        libsql::params![
                            amount,
                            day,
                            status,
                            linked,
                            now,
                            if status == "matched" { 0_i64 } else { 1 },
                            payment,
                            intake,
                        ],
                    )
                    .await
                    .unwrap();
                db.conn.last_insert_rowid()
            }
        };
        let email_id = insert(99, "unknown", "unmatched", None, "IN-SYNTH-APPLE").await;
        let tie_id = insert(250, "unknown", "unmatched", None, "IN-SYNTH-TIE").await;
        let kept_id = insert(999, "account", "matched", Some(kept_txn), "IN-SYNTH-KEPT").await;
        let photo_id = {
            db.conn
                .execute(
                    "INSERT INTO pending_receipt (
                        photo_id, extracted_amount, extracted_date, status,
                        linked_transaction_id, created_at, updated_at,
                        extracted_supplier, flagged_for_review, account_scope,
                        payment_kind, source, detail_source, currency
                     ) VALUES (
                        'photo-left-alone', 740, ?1, 'unmatched', NULL, ?2, ?2, 'SHOP', 1,
                        'personal', 'account', 'immich', 'manual', 'GBP'
                     )",
                    libsql::params![day, now],
                )
                .await
                .unwrap();
            db.conn.last_insert_rowid()
        };

        let linked = db.link_arrived_account_expenses().await.unwrap();
        assert_eq!(linked, 1);
        let email = db.get_pending_receipt(email_id).await.unwrap().unwrap();
        assert_eq!(email.status, "matched");
        assert_eq!(email.linked_transaction_id, Some(apple));
        assert_eq!(email.payment_kind.as_deref(), Some("account"));
        assert!(!email.flagged_for_review);
        assert!(!needs_details(
            email.extracted_amount,
            email.extracted_date,
            email.extracted_supplier.as_deref(),
            email.payment_kind.as_deref(),
            email.account_scope.as_deref(),
        ));
        let tie = db.get_pending_receipt(tie_id).await.unwrap().unwrap();
        assert_eq!(tie.status, "unmatched");
        assert_eq!(tie.linked_transaction_id, None);
        assert_eq!(tie.payment_kind.as_deref(), Some("unknown"));
        let kept = db.get_pending_receipt(kept_id).await.unwrap().unwrap();
        assert_eq!(kept.status, "matched");
        assert_eq!(kept.linked_transaction_id, Some(kept_txn));
        assert_eq!(kept.payment_kind.as_deref(), Some("account"));
        let photo = db.get_pending_receipt(photo_id).await.unwrap().unwrap();
        assert_eq!(photo.status, "unmatched");
        assert_eq!(photo.linked_transaction_id, None);

        let saved = db
            .apply_manual_details(
                email_id,
                manual(
                    Some(99),
                    Some(day),
                    "Apple",
                    PaymentKind::Unknown,
                    AccountScope::Business,
                ),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.status, "matched");
        assert_eq!(saved.linked_transaction_id, Some(apple));
        assert_eq!(saved.payment_kind.as_deref(), Some("account"));

        db.conn
            .execute(
                "UPDATE pending_receipt SET payment_kind = 'unknown' WHERE id = ?1",
                libsql::params![email_id],
            )
            .await
            .unwrap();
        let again = db.link_arrived_account_expenses().await.unwrap();
        assert_eq!(again, 0);
        let filled = db.get_pending_receipt(email_id).await.unwrap().unwrap();
        assert_eq!(filled.status, "matched");
        assert_eq!(filled.linked_transaction_id, Some(apple));
        assert_eq!(filled.payment_kind.as_deref(), Some("account"));
        let tie_after = db.get_pending_receipt(tie_id).await.unwrap().unwrap();
        assert_eq!(tie_after.status, "unmatched");
        assert_eq!(tie_after.payment_kind.as_deref(), Some("unknown"));
        let kept_after = db.get_pending_receipt(kept_id).await.unwrap().unwrap();
        assert_eq!(kept_after.linked_transaction_id, Some(kept_txn));
        let photo_after = db.get_pending_receipt(photo_id).await.unwrap().unwrap();
        assert_eq!(photo_after.status, "unmatched");
        assert_eq!(photo_after.linked_transaction_id, None);
    }
}
