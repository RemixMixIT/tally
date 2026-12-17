//! Trip-date-range client claims.
//!
//! A trip pack is `kind = trip` and holds the client claim (Cencora). Prepare
//! packs leaves those rows alone and does not put the same item on a second
//! Cencora pack. Deleting a draft clears the client pack id, and the client
//! flag only when this trip added it. A stored Client-X flag is left as stored.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Context;
use chrono::{Datelike, NaiveDate, TimeZone};
use serde::Serialize;

use crate::claim_packs::{self, MANUAL_RECEIPT_LABEL};
use crate::claims::{self, CLIENT, REMIXMIX};
use crate::db::Db;
use crate::receipt;

#[derive(Debug)]
pub enum TripError {
    NotFound,
    Conflict(String),
    Invalid(String),
    Locked,
    Db(anyhow::Error),
}

impl From<anyhow::Error> for TripError {
    fn from(err: anyhow::Error) -> Self {
        TripError::Db(err)
    }
}

impl From<libsql::Error> for TripError {
    fn from(err: libsql::Error) -> Self {
        TripError::Db(err.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRef {
    pub kind: String,
    pub id: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClaimClient {
    pub id: i64,
    pub name: String,
    pub short_code: Option<String>,
    pub active: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Evidence {
    pub badge: String,
    pub link: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackRef {
    pub id: String,
    pub name: String,
    pub party: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub kind: String,
    pub id: i64,
    pub date: Option<String>,
    pub merchant: String,
    pub description: String,
    pub amount_cents: i64,
    pub currency: String,
    pub account_id: Option<i64>,
    pub account: String,
    pub evidence: Evidence,
    pub claim_flags: Vec<String>,
    pub purpose: Option<String>,
    pub paying: String,
    pub claim_summary: String,
    pub packs: Vec<PackRef>,
    pub selectable: bool,
    pub reason: Option<String>,
    pub group: String,
    pub outside_window: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CurrencyTotal {
    pub currency: String,
    pub amount_cents: i64,
    pub amount: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CandidateList {
    pub from: String,
    pub to: String,
    pub before_days: i64,
    pub window_start: String,
    pub items: Vec<Candidate>,
    pub totals: Vec<CurrencyTotal>,
}

struct PackInfo {
    id: String,
    party: String,
    kind: String,
    label: Option<String>,
    client_name: Option<String>,
}

struct ItemRow {
    kind: String,
    id: i64,
    amount_cents: i64,
    occurred_on: String,
    supplier: String,
    category: String,
    receipt_link: String,
    flags: Vec<String>,
    purpose: Option<String>,
    paying: claims::PayingSide,
    slot1: Option<String>,
    slot2: Option<String>,
}

pub fn london_date(ts: i64) -> Option<NaiveDate> {
    let shifted = ts + london_offset_secs(ts) as i64;
    chrono::Utc
        .timestamp_opt(shifted, 0)
        .single()
        .map(|dt| dt.date_naive())
}

fn london_offset_secs(ts: i64) -> i32 {
    let Some(year) = chrono::Utc.timestamp_opt(ts, 0).single().map(|dt| dt.year()) else {
        return 0;
    };
    let start = last_sunday(year, 3)
        .and_hms_opt(1, 0, 0)
        .map(|dt| dt.and_utc().timestamp())
        .unwrap_or(0);
    let end = last_sunday(year, 10)
        .and_hms_opt(1, 0, 0)
        .map(|dt| dt.and_utc().timestamp())
        .unwrap_or(0);
    if ts >= start && ts < end {
        3600
    } else {
        0
    }
}

fn last_sunday(year: i32, month: u32) -> NaiveDate {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1).expect("next year")
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1).expect("next month")
    };
    let last = next.pred_opt().expect("last day");
    let back = last.weekday().num_days_from_sunday() as i64;
    last - chrono::TimeDelta::try_days(back).expect("days")
}

fn ymd(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

fn parse_ymd(raw: &str) -> Result<NaiveDate, TripError> {
    let raw = raw.trim();
    if raw.len() != 10 || !raw.as_bytes().iter().enumerate().all(|(i, b)| match i {
        4 | 7 => *b == b'-',
        _ => b.is_ascii_digit(),
    }) {
        return Err(TripError::Invalid("dates must be YYYY-MM-DD".into()));
    }
    NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .map_err(|_| TripError::Invalid("dates must be YYYY-MM-DD".into()))
}

fn clean_label(raw: Option<&str>) -> Result<Option<String>, TripError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if raw.chars().count() > 200 {
        return Err(TripError::Invalid("label is too long".into()));
    }
    Ok(Some(raw.to_string()))
}

fn clean_name(raw: &str) -> Result<String, TripError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(TripError::Invalid("name is required".into()));
    }
    if name.chars().count() > 200 {
        return Err(TripError::Invalid("name is too long".into()));
    }
    Ok(name.to_string())
}

fn clean_code(raw: Option<&str>) -> Result<Option<String>, TripError> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if raw.chars().count() > 32 {
        return Err(TripError::Invalid("short code is too long".into()));
    }
    Ok(Some(raw.to_string()))
}

fn pack_display(pack: &PackInfo) -> String {
    if pack.kind == "trip" {
        if let Some(label) = pack.label.as_ref().filter(|s| !s.trim().is_empty()) {
            return label.clone();
        }
        if let Some(name) = pack.client_name.as_ref().filter(|s| !s.trim().is_empty()) {
            return name.clone();
        }
    }
    if claims::is_client_party(&pack.party) {
        format!("Cencora ({})", pack.id)
    } else {
        pack.party.clone()
    }
}

fn is_client_pack(pack: &PackInfo) -> bool {
    pack.kind == "trip" || (pack.kind == "standard" && claims::is_client_party(&pack.party))
}

async fn load_packs(db: &Db) -> Result<HashMap<String, PackInfo>, TripError> {
    let mut rows = db
        .conn
        .query(
            "SELECT p.id, p.party, p.kind, p.label, c.name
             FROM claim_pack p
             LEFT JOIN claim_client c ON c.id = p.client_id",
            (),
        )
        .await?;
    let mut packs = HashMap::new();
    while let Some(row) = rows.next().await? {
        let id: String = row.get(0)?;
        packs.insert(
            id.clone(),
            PackInfo {
                id,
                party: row.get(1)?,
                kind: row.get(2)?,
                label: row.get(3)?,
                client_name: row.get(4)?,
            },
        );
    }
    Ok(packs)
}

fn pack_refs(
    packs: &HashMap<String, PackInfo>,
    slot1: &Option<String>,
    slot2: &Option<String>,
) -> Vec<PackRef> {
    let mut out = Vec::new();
    for id in [slot1.as_deref(), slot2.as_deref()].into_iter().flatten() {
        if let Some(pack) = packs.get(id) {
            out.push(PackRef {
                id: pack.id.clone(),
                name: pack_display(pack),
                party: pack.party.clone(),
                kind: pack.kind.clone(),
            });
        }
    }
    out
}

fn block_reason(
    packs: &HashMap<String, PackInfo>,
    slot1: &Option<String>,
    slot2: &Option<String>,
    except_pack: Option<&str>,
) -> Option<String> {
    for id in [slot1.as_deref(), slot2.as_deref()].into_iter().flatten() {
        if except_pack.is_some_and(|pack| pack == id) {
            continue;
        }
        if let Some(pack) = packs.get(id) {
            if is_client_pack(pack) {
                return Some(format!("Already on {}", pack_display(pack)));
            }
        }
    }
    None
}

fn photo_ok(photo_id: &str) -> bool {
    !photo_id.is_empty()
        && !photo_id.contains('/')
        && !photo_id.contains('\\')
        && !photo_id.contains("..")
}

pub async fn list_clients(db: &Db) -> Result<Vec<ClaimClient>, TripError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, name, short_code, active, created_at
             FROM claim_client ORDER BY name, id",
            (),
        )
        .await?;
    let mut clients = Vec::new();
    while let Some(row) = rows.next().await? {
        clients.push(ClaimClient {
            id: row.get(0)?,
            name: row.get(1)?,
            short_code: row.get(2)?,
            active: row.get::<i64>(3)? != 0,
            created_at: row.get(4)?,
        });
    }
    Ok(clients)
}

pub async fn create_client(
    db: &Db,
    name: &str,
    short_code: Option<&str>,
    active: bool,
) -> Result<ClaimClient, TripError> {
    let name = clean_name(name)?;
    let short_code = clean_code(short_code)?;
    let now = chrono::Utc::now().timestamp();
    let mut rows = match db
        .conn
        .query(
            "INSERT INTO claim_client (name, short_code, active, created_at)
             VALUES (?1, ?2, ?3, ?4)
             RETURNING id, name, short_code, active, created_at",
            libsql::params![name, short_code, if active { 1_i64 } else { 0 }, now],
        )
        .await
    {
        Ok(rows) => rows,
        Err(err) if unique_name(&err) => {
            return Err(TripError::Conflict("a client with that name already exists".into()));
        }
        Err(err) => return Err(err.into()),
    };
    let row = match rows.next().await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(anyhow::anyhow!("client insert returned no row").into()),
        Err(err) if unique_name(&err) => {
            return Err(TripError::Conflict("a client with that name already exists".into()));
        }
        Err(err) => return Err(err.into()),
    };
    client_from_row(&row)
}

pub async fn update_client(
    db: &Db,
    id: i64,
    name: Option<&str>,
    short_code: Option<Option<&str>>,
    active: Option<bool>,
) -> Result<ClaimClient, TripError> {
    if name.is_none() && short_code.is_none() && active.is_none() {
        return Err(TripError::Invalid("nothing to update".into()));
    }
    let existing = get_client(db, id).await?;
    let name = match name {
        Some(name) => clean_name(name)?,
        None => existing.name,
    };
    let code = match short_code {
        Some(code) => clean_code(code)?,
        None => existing.short_code,
    };
    let active = active.unwrap_or(existing.active);
    let updated = db
        .conn
        .execute(
            "UPDATE claim_client SET name = ?1, short_code = ?2, active = ?3 WHERE id = ?4",
            libsql::params![name, code, if active { 1_i64 } else { 0 }, id],
        )
        .await;
    if let Err(err) = updated {
        if unique_name(&err) {
            return Err(TripError::Conflict("a client with that name already exists".into()));
        }
        return Err(err.into());
    }
    get_client(db, id).await
}

pub(crate) async fn get_client(db: &Db, id: i64) -> Result<ClaimClient, TripError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, name, short_code, active, created_at FROM claim_client WHERE id = ?1",
            libsql::params![id],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(TripError::NotFound);
    };
    client_from_row(&row)
}

fn client_from_row(row: &libsql::Row) -> Result<ClaimClient, TripError> {
    Ok(ClaimClient {
        id: row.get(0)?,
        name: row.get(1)?,
        short_code: row.get(2)?,
        active: row.get::<i64>(3)? != 0,
        created_at: row.get(4)?,
    })
}

fn unique_name(err: &libsql::Error) -> bool {
    let mut text = String::new();
    let mut current: Option<&dyn std::error::Error> = Some(err);
    while let Some(item) = current {
        text.push_str(&item.to_string());
        text.push(' ');
        current = item.source();
    }
    text.contains("UNIQUE") && text.contains("claim_client")
}

pub async fn trip_candidates(
    db: &Db,
    from: &str,
    to: &str,
    before_days: i64,
    query: Option<&str>,
    except_pack: Option<&str>,
) -> Result<CandidateList, TripError> {
    if !(0..=366).contains(&before_days) {
        return Err(TripError::Invalid("days before must be from 0 to 366".into()));
    }
    let from_date = parse_ymd(from)?;
    let to_date = parse_ymd(to)?;
    if from_date > to_date {
        return Err(TripError::Invalid("start date is after the end date".into()));
    }
    let start = from_date
        .checked_sub_signed(chrono::TimeDelta::try_days(before_days).unwrap_or_default())
        .ok_or_else(|| TripError::Invalid("the window is out of range".into()))?;
    let q = query.map(str::trim).filter(|s| !s.is_empty());
    let packs = load_packs(db).await?;
    let linked = linked_receipts(db).await?;
    let mut items = Vec::new();

    let mut txns = db
        .conn
        .query(
            "SELECT t.id, t.timestamp, t.amount_cents, COALESCE(t.currency, 'GBP'),
                    COALESCE(NULLIF(t.merchant_name, ''), NULLIF(t.counterparty_name, ''), t.description, ''),
                    COALESCE(t.description, ''),
                    t.receipt_photo_id, t.claim_flags, t.claim_pack_id, t.claim_pack_id_2,
                    t.account_id, t.purpose, a.account_type, a.display_name, a.custom_display_name,
                    CASE
                        WHEN a.custom_display_name IS NOT NULL AND a.custom_display_name != ''
                        THEN a.custom_display_name
                        ELSE a.display_name
                    END
             FROM transactions t
             JOIN accounts a ON a.id = t.account_id
             WHERE t.is_credit = 0
               AND t.transfer_pair_id IS NULL
               AND t.transfer_await_account_id IS NULL
             ORDER BY t.timestamp, t.id",
            (),
        )
        .await?;
    while let Some(row) = txns.next().await? {
        let id: i64 = row.get(0)?;
        let ts: i64 = row.get(1)?;
        let amount: i64 = row.get(2)?;
        let currency: String = row.get(3)?;
        let merchant: String = row.get(4)?;
        let description: String = row.get(5)?;
        let photo: Option<String> = row.get(6)?;
        let flags = claims::parse_stored(row.get::<Option<String>>(7)?.as_deref());
        let slot1: Option<String> = row.get(8)?;
        let slot2: Option<String> = row.get(9)?;
        let account_id: i64 = row.get(10)?;
        let purpose: Option<String> = row.get(11)?;
        let account_type: Option<String> = row.get(12)?;
        let display_name: String = row.get(13)?;
        let custom: Option<String> = row.get(14)?;
        let account: String = row.get(15)?;
        let paying = claims::paying_side_of_account(
            account_type.as_deref(),
            &display_name,
            custom.as_deref(),
        );
        let summary = claims::derive_claim(claims::parse_purpose(purpose.as_deref()), paying).summary;
        let Some(date) = london_date(ts) else {
            continue;
        };
        let date_s = ymd(date);
        let search_hit = q.is_some_and(|q| {
            matches_query(q, &merchant, &description, Some(&date_s), amount)
        });
        let (group, outside) = if date >= start && date <= to_date {
            (date_s.clone(), false)
        } else if search_hit {
            ("search".to_string(), true)
        } else {
            continue;
        };
        let badge_src = linked.get(&id);
        let (badge, link) = if let Some(src) = badge_src {
            evidence_parts(src.photo.as_deref(), src.file_id, src.manual)
        } else {
            evidence_parts(photo.as_deref(), None, false)
        };
        let refs = pack_refs(&packs, &slot1, &slot2);
        let reason = block_reason(&packs, &slot1, &slot2, except_pack);
        items.push(Candidate {
            kind: "transaction".into(),
            id,
            date: Some(date_s),
            merchant,
            description,
            amount_cents: amount,
            currency,
            account_id: Some(account_id),
            account,
            evidence: Evidence { badge, link },
            claim_flags: flags,
            purpose: purpose_label(purpose.as_deref()),
            paying: paying.as_str().to_string(),
            claim_summary: summary.to_string(),
            packs: refs,
            selectable: reason.is_none(),
            reason,
            group,
            outside_window: outside,
        });
    }

    let mut receipts = db
        .conn
        .query(
            "SELECT p.id, p.extracted_date, COALESCE(p.extracted_amount, 0),
                    COALESCE(NULLIF(p.currency, ''), 'GBP'),
                    COALESCE(p.extracted_supplier, ''),
                    p.photo_id, p.source, p.primary_file_id, p.claim_flags,
                    p.claim_pack_id, p.claim_pack_id_2, p.email_received_at, p.created_at,
                    p.purpose, p.payment_kind, p.account_scope
             FROM pending_receipt p
             WHERE p.voided_at IS NULL
               AND p.linked_transaction_id IS NULL
               AND (p.source IS NULL OR p.source IN ('immich', 'email', 'manual'))
             ORDER BY p.id",
            (),
        )
        .await?;
    while let Some(row) = receipts.next().await? {
        let id: i64 = row.get(0)?;
        let extracted: Option<i64> = row.get(1)?;
        let amount: i64 = row.get(2)?;
        let currency: String = row.get(3)?;
        let merchant: String = row.get(4)?;
        let photo: Option<String> = row.get(5)?;
        if photo.as_deref().is_some_and(receipt::is_test_leftover) {
            continue;
        }
        let source: Option<String> = row.get(6)?;
        let file_id: Option<i64> = row.get(7)?;
        let flags = claims::parse_stored(row.get::<Option<String>>(8)?.as_deref());
        let slot1: Option<String> = row.get(9)?;
        let slot2: Option<String> = row.get(10)?;
        let email_at: Option<i64> = row.get(11)?;
        let created_at: i64 = row.get(12)?;
        let purpose: Option<String> = row.get(13)?;
        let payment_kind: Option<String> = row.get(14)?;
        let account_scope: Option<String> = row.get(15)?;
        let paying = claims::paying_side_of_receipt(
            false,
            None,
            payment_kind.as_deref(),
            account_scope.as_deref(),
        );
        let summary = claims::derive_claim(claims::parse_purpose(purpose.as_deref()), paying).summary;
        let manual = source.as_deref() == Some("manual");
        let (date, undated_anchor) = if let Some(ts) = extracted {
            (london_date(ts), None)
        } else {
            let anchor_ts = email_at.unwrap_or(created_at);
            (None, london_date(anchor_ts))
        };
        let date_s = date.map(ymd);
        let search_hit = q.is_some_and(|q| {
            matches_query(q, &merchant, "", date_s.as_deref(), amount)
        });
        let (group, outside) = if let Some(date) = date {
            if date >= start && date <= to_date {
                (ymd(date), false)
            } else if search_hit {
                ("search".to_string(), true)
            } else {
                continue;
            }
        } else if undated_anchor.is_some_and(|anchor| anchor >= start && anchor <= to_date) {
            ("undated".to_string(), false)
        } else if search_hit {
            ("search".to_string(), true)
        } else {
            continue;
        };
        let (badge, link) = evidence_parts(photo.as_deref(), file_id, manual);
        let refs = pack_refs(&packs, &slot1, &slot2);
        let reason = block_reason(&packs, &slot1, &slot2, except_pack);
        items.push(Candidate {
            kind: "pending_receipt".into(),
            id,
            date: date_s,
            merchant,
            description: String::new(),
            amount_cents: amount,
            currency,
            account_id: None,
            account: String::new(),
            evidence: Evidence { badge, link },
            claim_flags: flags,
            purpose: purpose_label(purpose.as_deref()),
            paying: paying.as_str().to_string(),
            claim_summary: summary.to_string(),
            packs: refs,
            selectable: reason.is_none(),
            reason,
            group,
            outside_window: outside,
        });
    }

    items.sort_by(|a, b| group_rank(&a.group).cmp(&group_rank(&b.group)).then(a.kind.cmp(&b.kind)).then(a.id.cmp(&b.id)));
    let mut totals: BTreeMap<String, i64> = BTreeMap::new();
    for item in &items {
        *totals.entry(item.currency.clone()).or_default() += item.amount_cents;
    }
    Ok(CandidateList {
        from: ymd(from_date),
        to: ymd(to_date),
        before_days,
        window_start: ymd(start),
        items,
        totals: totals
            .into_iter()
            .map(|(currency, amount_cents)| CurrencyTotal {
                amount: claim_packs::format_gbp(amount_cents),
                currency,
                amount_cents,
            })
            .collect(),
    })
}

fn purpose_label(raw: Option<&str>) -> Option<String> {
    claims::parse_purpose(raw).map(|item| {
        match item {
            claims::Purpose::Personal => claims::PURPOSE_PERSONAL,
            claims::Purpose::RemixMix => claims::PURPOSE_REMIX,
            claims::Purpose::Cencora => claims::PURPOSE_CENCORA,
        }
        .to_string()
    })
}

fn group_rank(group: &str) -> (u8, &str) {
    match group {
        "undated" => (1, ""),
        "search" => (2, ""),
        other => (0, other),
    }
}

fn matches_query(q: &str, merchant: &str, description: &str, date: Option<&str>, amount: i64) -> bool {
    let q_trim = q.trim();
    let needle = q_trim.to_lowercase();
    if merchant.to_lowercase().contains(&needle) || description.to_lowercase().contains(&needle) {
        return true;
    }
    if date.is_some_and(|date| date.contains(q_trim)) {
        return true;
    }
    amount_needles(q_trim).contains(&amount)
}

fn amount_needles(raw: &str) -> Vec<i64> {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
        .collect();
    if cleaned.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if cleaned.contains('.') || cleaned.contains(',') {
        let normalised = cleaned.replace(',', ".");
        if let Ok(major) = normalised.parse::<f64>() {
            out.push((major * 100.0).round() as i64);
        }
    } else if let Ok(n) = cleaned.parse::<i64>() {
        out.push(n);
        if (0..1_000_000).contains(&n) {
            out.push(n.saturating_mul(100));
        }
    }
    out
}

struct LinkedReceipt {
    photo: Option<String>,
    file_id: Option<i64>,
    manual: bool,
}

async fn linked_receipts(db: &Db) -> Result<HashMap<i64, LinkedReceipt>, TripError> {
    let mut rows = db
        .conn
        .query(
            "SELECT linked_transaction_id, photo_id, source, primary_file_id
             FROM pending_receipt
             WHERE voided_at IS NULL AND linked_transaction_id IS NOT NULL
             ORDER BY id",
            (),
        )
        .await?;
    let mut map = HashMap::new();
    while let Some(row) = rows.next().await? {
        let txn: i64 = row.get(0)?;
        map.entry(txn).or_insert(LinkedReceipt {
            photo: row.get(1)?,
            manual: row.get::<Option<String>>(2)?.as_deref() == Some("manual"),
            file_id: row.get(3)?,
        });
    }
    Ok(map)
}

fn evidence_parts(photo: Option<&str>, file_id: Option<i64>, manual: bool) -> (String, String) {
    let link = claim_packs::pack_receipt_link(photo, file_id, manual);
    let badge = if link == MANUAL_RECEIPT_LABEL {
        "Manual"
    } else if link.is_empty() {
        "None"
    } else {
        "Receipt"
    };
    (badge.to_string(), link)
}

pub struct NewTrip {
    pub client_id: i64,
    pub trip_start: String,
    pub trip_end: String,
    pub label: Option<String>,
    pub items: Vec<ItemRef>,
}

pub async fn create_trip(db: &Db, new: NewTrip) -> Result<claim_packs::ClaimPack, TripError> {
    let client = get_client(db, new.client_id).await?;
    if !client.active {
        return Err(TripError::Invalid("that client is not active".into()));
    }
    let start = parse_ymd(&new.trip_start)?;
    let end = parse_ymd(&new.trip_end)?;
    if start > end {
        return Err(TripError::Invalid("start date is after the end date".into()));
    }
    let label = clean_label(new.label.as_deref())?;
    let items = dedupe_items(new.items)?;
    if items.is_empty() {
        return Err(TripError::Invalid("tick at least one item".into()));
    }
    let packs = load_packs(db).await?;
    let mut rows = Vec::new();
    for item in &items {
        rows.push(load_item(db, &packs, item, None).await?);
    }
    ensure_grants(db).await?;
    let created_at = chrono::Utc::now().timestamp();
    let pack_id = new_pack_id(db, created_at).await?;
    let remix_ids = remix_pack_ids(&packs);
    let tx = db.conn.transaction().await.context("begin trip pack")?;
    tx.execute(
        "INSERT INTO claim_pack (
            id, party, created_at, kind, client_id, trip_start, trip_end, label, status
         ) VALUES (?1, ?2, ?3, 'trip', ?4, ?5, ?6, ?7, 'draft')",
        libsql::params![
            pack_id.clone(),
            CLIENT.to_string(),
            created_at,
            client.id,
            ymd(start),
            ymd(end),
            label.clone()
        ],
    )
    .await?;
    for row in &rows {
        attach_item(&tx, &pack_id, row, &remix_ids).await?;
    }
    tx.commit().await.context("commit trip pack")?;
    saved_pack(db, &pack_id).await
}

pub struct TripUpdate {
    pub label: Option<Option<String>>,
    pub items: Option<Vec<ItemRef>>,
}

pub async fn update_trip(
    db: &Db,
    pack_id: &str,
    update: TripUpdate,
) -> Result<claim_packs::ClaimPack, TripError> {
    if update.label.is_none() && update.items.is_none() {
        return Err(TripError::Invalid("nothing to update".into()));
    }
    let label = match &update.label {
        Some(label) => Some(clean_label(label.as_deref())?),
        None => None,
    };
    let items = match update.items {
        Some(items) => Some(dedupe_items(items)?),
        None => None,
    };
    guard_draft(db, pack_id).await?;
    ensure_grants(db).await?;
    let packs = load_packs(db).await?;
    let remix_ids = remix_pack_ids(&packs);
    let existing = pack_lines(db, pack_id).await?;
    let tx = db.conn.transaction().await.context("begin trip edit")?;
    if let Some(label) = label {
        tx.execute(
            "UPDATE claim_pack SET label = ?1 WHERE id = ?2 AND kind = 'trip' AND status = 'draft'",
            libsql::params![label, pack_id.to_string()],
        )
        .await?;
    }
    if let Some(items) = items {
        let want: HashSet<(String, i64)> = items.iter().map(|item| (item.kind.clone(), item.id)).collect();
        let have: HashSet<(String, i64)> = existing.iter().map(|item| (item.kind.clone(), item.id)).collect();
        for old in &existing {
            if !want.contains(&(old.kind.clone(), old.id)) {
                release_item(&tx, pack_id, &old.kind, old.id).await?;
            }
        }
        for item in &items {
            if have.contains(&(item.kind.clone(), item.id)) {
                continue;
            }
            let row = load_item(db, &packs, item, Some(pack_id)).await?;
            attach_item(&tx, pack_id, &row, &remix_ids).await?;
        }
    }
    tx.commit().await.context("commit trip edit")?;
    saved_pack(db, pack_id).await
}

pub async fn finalise_trip(db: &Db, pack_id: &str) -> Result<claim_packs::ClaimPack, TripError> {
    guard_draft(db, pack_id).await?;
    let n = db
        .conn
        .execute(
            "UPDATE claim_pack SET status = 'final'
             WHERE id = ?1 AND kind = 'trip' AND status = 'draft'",
            libsql::params![pack_id.to_string()],
        )
        .await?;
    if n == 0 {
        return Err(TripError::NotFound);
    }
    saved_pack(db, pack_id).await
}

pub async fn delete_trip(db: &Db, pack_id: &str) -> Result<(), TripError> {
    guard_draft(db, pack_id).await?;
    ensure_grants(db).await?;
    let lines = pack_lines(db, pack_id).await?;
    let tx = db.conn.transaction().await.context("begin trip delete")?;
    for line in &lines {
        release_item(&tx, pack_id, &line.kind, line.id).await?;
    }
    tx.execute("DELETE FROM trip_flag_grant WHERE pack_id = ?1", libsql::params![pack_id.to_string()])
        .await?;
    let n = tx
        .execute(
            "DELETE FROM claim_pack WHERE id = ?1 AND kind = 'trip' AND status = 'draft'",
            libsql::params![pack_id.to_string()],
        )
        .await?;
    if n == 0 {
        return Err(TripError::NotFound);
    }
    tx.commit().await.context("commit trip delete")?;
    Ok(())
}

async fn pack_status(db: &Db, pack_id: &str) -> Result<(String, String), TripError> {
    let mut rows = db
        .conn
        .query(
            "SELECT kind, status FROM claim_pack WHERE id = ?1",
            libsql::params![pack_id.to_string()],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(TripError::NotFound);
    };
    Ok((row.get(0)?, row.get(1)?))
}

fn require_draft_status(kind: &str, status: &str) -> Result<(), TripError> {
    if kind != "trip" {
        return Err(TripError::Invalid("only a trip pack can be changed here".into()));
    }
    if status != "draft" {
        return Err(TripError::Locked);
    }
    Ok(())
}

fn dedupe_items(items: Vec<ItemRef>) -> Result<Vec<ItemRef>, TripError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        if item.kind != "transaction" && item.kind != "pending_receipt" {
            return Err(TripError::Invalid("item kind must be transaction or pending_receipt".into()));
        }
        if seen.insert((item.kind.clone(), item.id)) {
            out.push(item);
        }
    }
    Ok(out)
}

async fn load_item(
    db: &Db,
    packs: &HashMap<String, PackInfo>,
    item: &ItemRef,
    except_pack: Option<&str>,
) -> Result<ItemRow, TripError> {
    if item.kind == "transaction" {
        let mut rows = db
            .conn
            .query(
                "SELECT t.amount_cents, t.timestamp,
                        COALESCE(NULLIF(t.merchant_name, ''), NULLIF(t.counterparty_name, ''), t.description, ''),
                        COALESCE(c.name, ''), t.receipt_photo_id, t.claim_flags,
                        t.claim_pack_id, t.claim_pack_id_2, t.is_credit,
                        t.transfer_pair_id, t.transfer_await_account_id,
                        t.purpose, a.account_type, a.display_name, a.custom_display_name
                 FROM transactions t
                 LEFT JOIN categories c ON c.id = t.category_id
                 JOIN accounts a ON a.id = t.account_id
                 WHERE t.id = ?1",
                libsql::params![item.id],
            )
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(TripError::Invalid(format!("transaction {} was not found", item.id)));
        };
        let is_credit: i64 = row.get(8)?;
        let pair: Option<i64> = row.get(9)?;
        let awaiting: Option<i64> = row.get(10)?;
        if is_credit != 0 || pair.is_some() || awaiting.is_some() {
            return Err(TripError::Invalid(format!(
                "transaction {} is not a selectable debit",
                item.id
            )));
        }
        let ts: i64 = row.get(1)?;
        let photo: Option<String> = row.get(4)?;
        let flags = claims::parse_stored(row.get::<Option<String>>(5)?.as_deref());
        let slot1: Option<String> = row.get(6)?;
        let slot2: Option<String> = row.get(7)?;
        if let Some(reason) = block_reason(packs, &slot1, &slot2, except_pack) {
            return Err(TripError::Invalid(reason));
        }
        let linked = linked_receipt_one(db, item.id).await?;
        let link = if let Some(src) = linked {
            claim_packs::pack_receipt_link(src.photo.as_deref(), src.file_id, src.manual)
        } else {
            claim_packs::pack_receipt_link(photo.as_deref(), None, false)
        };
        let purpose: Option<String> = row.get(11)?;
        let account_type: Option<String> = row.get(12)?;
        let display_name: String = row.get(13)?;
        let custom: Option<String> = row.get(14)?;
        return Ok(ItemRow {
            kind: item.kind.clone(),
            id: item.id,
            amount_cents: row.get(0)?,
            occurred_on: london_date(ts).map(ymd).unwrap_or_default(),
            supplier: row.get(2)?,
            category: row.get(3)?,
            receipt_link: link,
            flags,
            purpose,
            paying: claims::paying_side_of_account(
                account_type.as_deref(),
                &display_name,
                custom.as_deref(),
            ),
            slot1,
            slot2,
        });
    }
    let mut rows = db
        .conn
        .query(
            "SELECT COALESCE(extracted_amount, 0), extracted_date,
                    COALESCE(extracted_supplier, ''), COALESCE(c.name, ''),
                    photo_id, source, primary_file_id, claim_flags,
                    claim_pack_id, claim_pack_id_2, linked_transaction_id, voided_at,
                    p.purpose, p.payment_kind, p.account_scope
             FROM pending_receipt p
             LEFT JOIN categories c ON c.id = p.category_id
             WHERE p.id = ?1",
            libsql::params![item.id],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Err(TripError::Invalid(format!("receipt {} was not found", item.id)));
    };
    let voided: Option<i64> = row.get(11)?;
    let linked: Option<i64> = row.get(10)?;
    let photo: Option<String> = row.get(4)?;
    if voided.is_some() || photo.as_deref().is_some_and(receipt::is_test_leftover) {
        return Err(TripError::Invalid(format!("receipt {} is not selectable", item.id)));
    }
    if linked.is_some() {
        return Err(TripError::Invalid(format!(
            "receipt {} is already on its transaction",
            item.id
        )));
    }
    let flags = claims::parse_stored(row.get::<Option<String>>(7)?.as_deref());
    let slot1: Option<String> = row.get(8)?;
    let slot2: Option<String> = row.get(9)?;
    if let Some(reason) = block_reason(packs, &slot1, &slot2, except_pack) {
        return Err(TripError::Invalid(reason));
    }
    let source: Option<String> = row.get(5)?;
    let file_id: Option<i64> = row.get(6)?;
    let extracted: Option<i64> = row.get(1)?;
    let purpose: Option<String> = row.get(12)?;
    let payment_kind: Option<String> = row.get(13)?;
    let account_scope: Option<String> = row.get(14)?;
    Ok(ItemRow {
        kind: item.kind.clone(),
        id: item.id,
        amount_cents: row.get(0)?,
        occurred_on: extracted
            .and_then(london_date)
            .map(ymd)
            .unwrap_or_default(),
        supplier: row.get(2)?,
        category: row.get(3)?,
        receipt_link: claim_packs::pack_receipt_link(
            photo.as_deref(),
            file_id,
            source.as_deref() == Some("manual"),
        ),
        flags,
        purpose,
        paying: claims::paying_side_of_receipt(
            false,
            None,
            payment_kind.as_deref(),
            account_scope.as_deref(),
        ),
        slot1,
        slot2,
    })
}

async fn linked_receipt_one(db: &Db, transaction_id: i64) -> Result<Option<LinkedReceipt>, TripError> {
    let mut rows = db
        .conn
        .query(
            "SELECT photo_id, source, primary_file_id
             FROM pending_receipt
             WHERE linked_transaction_id = ?1 AND voided_at IS NULL
             ORDER BY id LIMIT 1",
            libsql::params![transaction_id],
        )
        .await?;
    let Some(row) = rows.next().await? else {
        return Ok(None);
    };
    Ok(Some(LinkedReceipt {
        photo: row.get(0)?,
        manual: row.get::<Option<String>>(1)?.as_deref() == Some("manual"),
        file_id: row.get(2)?,
    }))
}

fn remix_pack_ids(packs: &HashMap<String, PackInfo>) -> HashSet<String> {
    packs
        .values()
        .filter(|pack| pack.party == REMIXMIX)
        .map(|pack| pack.id.clone())
        .collect()
}

async fn attach_item(
    tx: &libsql::Transaction,
    pack_id: &str,
    row: &ItemRow,
    remix_ids: &HashSet<String>,
) -> Result<(), TripError> {
    let now = chrono::Utc::now().timestamp();
    let (added, _slot1, _slot2) = if row.purpose.is_some() {
        let derived = claims::purpose_pack_flags(row.purpose.as_deref(), row.paying);
        let has_remix = derived
            .as_ref()
            .is_some_and(|flags| flags.iter().any(|flag| flag == REMIXMIX))
            || row.flags.iter().any(|flag| flag == REMIXMIX)
            || row.slot1.as_ref().is_some_and(|id| remix_ids.contains(id));
        let (slot1, slot2) =
            place_client_slot(&row.slot1, &row.slot2, has_remix, remix_ids, pack_id);
        let sql = if row.kind == "pending_receipt" {
            "UPDATE pending_receipt
             SET claim_pack_id = ?1, claim_pack_id_2 = ?2, updated_at = ?3
             WHERE id = ?4"
        } else {
            "UPDATE transactions
             SET claim_pack_id = ?1, claim_pack_id_2 = ?2, updated_at = ?3
             WHERE id = ?4"
        };
        tx.execute(sql, libsql::params![slot1.clone(), slot2.clone(), now, row.id])
            .await?;
        (0_i64, slot1, slot2)
    } else {
        let had_client = row.flags.iter().any(|flag| claims::is_client_flag(flag));
        let mut flags = row.flags.clone();
        flags.retain(|flag| flag != claims::NOT_CLAIMING);
        if !had_client {
            flags.push(CLIENT.to_string());
        }
        let stored = claims::normalize_claim_flags(&flags).map_err(TripError::Invalid)?;
        let has_remix = row.flags.iter().any(|flag| flag == REMIXMIX)
            || row.slot1.as_ref().is_some_and(|id| remix_ids.contains(id));
        let (slot1, slot2) =
            place_client_slot(&row.slot1, &row.slot2, has_remix, remix_ids, pack_id);
        let flag_sql = if row.kind == "pending_receipt" {
            "UPDATE pending_receipt
             SET claim_flags = ?1, claim_pack_id = ?2, claim_pack_id_2 = ?3, updated_at = ?4
             WHERE id = ?5"
        } else {
            "UPDATE transactions
             SET claim_flags = ?1, claim_pack_id = ?2, claim_pack_id_2 = ?3, updated_at = ?4
             WHERE id = ?5"
        };
        tx.execute(
            flag_sql,
            libsql::params![stored, slot1.clone(), slot2.clone(), now, row.id],
        )
        .await?;
        (if had_client { 0_i64 } else { 1 }, slot1, slot2)
    };
    tx.execute(
        "INSERT INTO claim_pack_line (
            pack_id, source_kind, source_id, amount_cents, occurred_on, supplier, category, receipt_link
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        libsql::params![
            pack_id.to_string(),
            row.kind.clone(),
            row.id,
            row.amount_cents,
            row.occurred_on.clone(),
            row.supplier.clone(),
            row.category.clone(),
            row.receipt_link.clone(),
        ],
    )
    .await?;
    tx.execute(
        "INSERT INTO trip_flag_grant (pack_id, source_kind, source_id, added_client_flag)
         VALUES (?1, ?2, ?3, ?4)",
        libsql::params![
            pack_id.to_string(),
            row.kind.clone(),
            row.id,
            added
        ],
    )
    .await?;
    Ok(())
}

fn place_client_slot(
    slot1: &Option<String>,
    slot2: &Option<String>,
    has_remix: bool,
    remix_ids: &HashSet<String>,
    trip_id: &str,
) -> (Option<String>, Option<String>) {
    let slot1_is_remix = slot1.as_ref().is_some_and(|id| remix_ids.contains(id));
    if slot1_is_remix || (has_remix && slot1.is_none()) {
        (slot1.clone(), Some(trip_id.to_string()))
    } else if slot1.is_none() {
        (Some(trip_id.to_string()), slot2.clone())
    } else {
        (slot1.clone(), Some(trip_id.to_string()))
    }
}

async fn release_item(
    tx: &libsql::Transaction,
    pack_id: &str,
    kind: &str,
    id: i64,
) -> Result<(), TripError> {
    let mut rows = tx
        .query(
            "SELECT added_client_flag FROM trip_flag_grant
             WHERE pack_id = ?1 AND source_kind = ?2 AND source_id = ?3",
            libsql::params![pack_id.to_string(), kind.to_string(), id],
        )
        .await?;
    let added = rows
        .next()
        .await?
        .and_then(|row| row.get::<i64>(0).ok())
        .unwrap_or(0)
        == 1;
    let read_sql = if kind == "pending_receipt" {
        "SELECT claim_flags FROM pending_receipt WHERE id = ?1"
    } else {
        "SELECT claim_flags FROM transactions WHERE id = ?1"
    };
    let mut flag_rows = tx.query(read_sql, libsql::params![id]).await?;
    let current = flag_rows
        .next()
        .await?
        .and_then(|row| row.get::<Option<String>>(0).ok())
        .flatten();
    let mut flags = claims::parse_stored(current.as_deref());
    if added {
        flags.retain(|flag| !claims::is_client_flag(flag));
    }
    let stored = claims::normalize_claim_flags(&flags).unwrap_or(None);
    let now = chrono::Utc::now().timestamp();
    let sql = if kind == "pending_receipt" {
        "UPDATE pending_receipt SET
            claim_flags = ?1,
            claim_pack_id = CASE WHEN claim_pack_id = ?2 THEN NULL ELSE claim_pack_id END,
            claim_pack_id_2 = CASE WHEN claim_pack_id_2 = ?2 THEN NULL ELSE claim_pack_id_2 END,
            updated_at = ?3
         WHERE id = ?4"
    } else {
        "UPDATE transactions SET
            claim_flags = ?1,
            claim_pack_id = CASE WHEN claim_pack_id = ?2 THEN NULL ELSE claim_pack_id END,
            claim_pack_id_2 = CASE WHEN claim_pack_id_2 = ?2 THEN NULL ELSE claim_pack_id_2 END,
            updated_at = ?3
         WHERE id = ?4"
    };
    tx.execute(sql, libsql::params![stored, pack_id.to_string(), now, id])
        .await?;
    tx.execute(
        "DELETE FROM claim_pack_line WHERE pack_id = ?1 AND source_kind = ?2 AND source_id = ?3",
        libsql::params![pack_id.to_string(), kind.to_string(), id],
    )
    .await?;
    tx.execute(
        "DELETE FROM trip_flag_grant WHERE pack_id = ?1 AND source_kind = ?2 AND source_id = ?3",
        libsql::params![pack_id.to_string(), kind.to_string(), id],
    )
    .await?;
    Ok(())
}

struct LineRef {
    kind: String,
    id: i64,
}

async fn pack_lines(db: &Db, pack_id: &str) -> Result<Vec<LineRef>, TripError> {
    let mut rows = db
        .conn
        .query(
            "SELECT source_kind, source_id FROM claim_pack_line WHERE pack_id = ?1 ORDER BY id",
            libsql::params![pack_id.to_string()],
        )
        .await?;
    let mut lines = Vec::new();
    while let Some(row) = rows.next().await? {
        lines.push(LineRef {
            kind: row.get(0)?,
            id: row.get(1)?,
        });
    }
    Ok(lines)
}

async fn ensure_grants(db: &Db) -> Result<(), TripError> {
    db.conn
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS trip_flag_grant (
                pack_id TEXT NOT NULL,
                source_kind TEXT NOT NULL,
                source_id INTEGER NOT NULL,
                added_client_flag INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (pack_id, source_kind, source_id)
            );",
        )
        .await?;
    Ok(())
}

async fn new_pack_id(db: &Db, created_at: i64) -> Result<String, TripError> {
    let mut id = format!("trip-{created_at}");
    let mut n = 2_i64;
    loop {
        let mut rows = db
            .conn
            .query(
                "SELECT 1 FROM claim_pack WHERE id = ?1",
                libsql::params![id.clone()],
            )
            .await?;
        if rows.next().await?.is_none() {
            return Ok(id);
        }
        id = format!("trip-{created_at}-{n}");
        n += 1;
        if n > 50 {
            return Err(TripError::Invalid("could not allocate a pack id".into()));
        }
    }
}

async fn saved_pack(db: &Db, pack_id: &str) -> Result<claim_packs::ClaimPack, TripError> {
    let packs = claim_packs::list_saved_packs(db).await?;
    packs
        .into_iter()
        .find(|pack| pack.id == pack_id)
        .ok_or(TripError::NotFound)
}

pub async fn evidence_zip(db: &Db, pack_id: &str) -> Result<Vec<u8>, TripError> {
    let mut rows = db
        .conn
        .query(
            "SELECT source_kind, source_id, receipt_link
             FROM claim_pack_line WHERE pack_id = ?1 ORDER BY id",
            libsql::params![pack_id.to_string()],
        )
        .await?;
    let mut found = false;
    let mut files = Vec::new();
    let mut used = HashSet::new();
    while let Some(row) = rows.next().await? {
        found = true;
        let kind: String = row.get(0)?;
        let id: i64 = row.get(1)?;
        let link: String = row.get(2)?;
        let mut added = false;
        if kind == "pending_receipt" {
            added |= push_receipt_files(db, id, &mut files, &mut used).await?;
        } else if let Some(receipt_id) = linked_receipt_id(db, id).await? {
            added |= push_receipt_files(db, receipt_id, &mut files, &mut used).await?;
        }
        if let Some(photo) = photo_from_link(&link) {
            if let Some((name, bytes)) = local_photo(photo) {
                push_named(&mut files, &mut used, &name, bytes);
                added = true;
            }
        }
        if !added {
            let note = if link == MANUAL_RECEIPT_LABEL || link.is_empty() {
                format!("{MANUAL_RECEIPT_LABEL}\n")
            } else {
                format!("{link}\n")
            };
            push_named(
                &mut files,
                &mut used,
                &format!("{kind}-{id}.txt"),
                note.into_bytes(),
            );
        }
    }
    if !found {
        let mut exists = db
            .conn
            .query(
                "SELECT 1 FROM claim_pack WHERE id = ?1",
                libsql::params![pack_id.to_string()],
            )
            .await?;
        if exists.next().await?.is_none() {
            return Err(TripError::NotFound);
        }
    }
    Ok(zip_store(&files))
}

async fn linked_receipt_id(db: &Db, transaction_id: i64) -> Result<Option<i64>, TripError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id FROM pending_receipt
             WHERE linked_transaction_id = ?1 AND voided_at IS NULL
             ORDER BY id LIMIT 1",
            libsql::params![transaction_id],
        )
        .await?;
    Ok(rows.next().await?.and_then(|row| row.get::<i64>(0).ok()))
}

async fn push_receipt_files(
    db: &Db,
    receipt_id: i64,
    files: &mut Vec<(String, Vec<u8>)>,
    used: &mut HashSet<String>,
) -> Result<bool, TripError> {
    let mut rows = db
        .conn
        .query(
            "SELECT filename, storage_path FROM receipt_file
             WHERE pending_receipt_id = ?1 ORDER BY id",
            libsql::params![receipt_id],
        )
        .await?;
    let mut added = false;
    while let Some(row) = rows.next().await? {
        let filename: Option<String> = row.get(0)?;
        let storage: String = row.get(1)?;
        let Some(bytes) = read_allowed(Path::new(&storage)) else {
            continue;
        };
        let name = filename.unwrap_or_else(|| format!("receipt-{receipt_id}"));
        push_named(files, used, &format!("receipt-{receipt_id}-{name}"), bytes);
        added = true;
    }
    Ok(added)
}

fn photo_from_link(link: &str) -> Option<&str> {
    link.strip_prefix("immich:").filter(|id| photo_ok(id))
}

fn local_photo(photo_id: &str) -> Option<(String, Vec<u8>)> {
    if !photo_ok(photo_id) {
        return None;
    }
    let dir = std::env::var("TALLY_RECEIPT_DIR").unwrap_or_else(|_| "/app/data/receipts".to_string());
    for ext in ["jpg", "jpeg", "png", "bin"] {
        let path = Path::new(&dir).join(format!("{photo_id}.{ext}"));
        if let Some(bytes) = read_allowed(&path) {
            return Some((format!("{photo_id}.{ext}"), bytes));
        }
    }
    None
}

fn read_allowed(path: &Path) -> Option<Vec<u8>> {
    let canon = path.canonicalize().ok()?;
    let ok = allowed_roots().into_iter().any(|root| {
        root.canonicalize()
            .ok()
            .is_some_and(|root| canon.starts_with(root))
    });
    if !ok {
        return None;
    }
    let bytes = std::fs::read(&canon).ok()?;
    if bytes.is_empty() || bytes.len() > 32 * 1024 * 1024 {
        return None;
    }
    Some(bytes)
}

fn allowed_roots() -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from("/app/data")];
    if let Ok(dir) = std::env::var("TALLY_RECEIPT_DIR") {
        if !dir.is_empty() {
            roots.push(PathBuf::from(dir));
        }
    }
    if let Ok(dir) = std::env::var("TALLY_DATA_DIR") {
        if !dir.is_empty() {
            roots.push(PathBuf::from(dir));
        }
    }
    roots
}

fn push_named(files: &mut Vec<(String, Vec<u8>)>, used: &mut HashSet<String>, name: &str, bytes: Vec<u8>) {
    let mut safe: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '-' })
        .take(120)
        .collect();
    if safe.is_empty() {
        safe = "evidence".into();
    }
    let mut candidate = safe.clone();
    let mut n = 2;
    while !used.insert(candidate.clone()) {
        candidate = format!("{safe}-{n}");
        n += 1;
    }
    files.push((candidate, bytes));
}

fn zip_store(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let offset = body.len() as u32;
        let size = data.len() as u32;
        let name_len = name_bytes.len() as u16;
        body.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        body.extend_from_slice(&20u16.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&crc.to_le_bytes());
        body.extend_from_slice(&size.to_le_bytes());
        body.extend_from_slice(&size.to_le_bytes());
        body.extend_from_slice(&name_len.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(name_bytes);
        body.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let count = files.len() as u16;
    let dir_offset = body.len() as u32;
    let dir_size = central.len() as u32;
    body.extend_from_slice(&central);
    body.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    body.extend_from_slice(&count.to_le_bytes());
    body.extend_from_slice(&count.to_le_bytes());
    body.extend_from_slice(&dir_size.to_le_bytes());
    body.extend_from_slice(&dir_offset.to_le_bytes());
    body.extend_from_slice(&0u16.to_le_bytes());
    body
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

async fn guard_draft(db: &Db, pack_id: &str) -> Result<(), TripError> {
    let (kind, status) = pack_status(db, pack_id).await?;
    require_draft_status(&kind, &status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Crypto;
    use crate::receipt::{AccountScope, ManualExpenseInput, PaymentKind};
    use base64::engine::general_purpose::STANDARD as B64STD;
    use base64::Engine;

    async fn test_db() -> Db {
        let crypto = Crypto::from_b64(&B64STD.encode([7u8; 32])).unwrap();
        let database = libsql::Builder::new_local(":memory:").build().await.unwrap();
        let conn = database.connect().unwrap();
        crate::migrate::run(&conn).await.unwrap();
        Db {
            conn: std::sync::Arc::new(conn),
            crypto,
        }
    }

    fn midnight(year: i32, month: u32, day: u32) -> i64 {
        NaiveDate::from_ymd_opt(year, month, day)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp()
    }

    fn manual(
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
            set_claim_flags: false,
            purpose: None,
            set_purpose: false,
            client_name: None,
            notes: None,
        }
    }

    async fn slots(db: &Db, table: &str, id: i64) -> (Option<String>, Option<String>, Option<String>) {
        let mut rows = db
            .conn
            .query(
                &format!("SELECT claim_flags, claim_pack_id, claim_pack_id_2 FROM {table} WHERE id = ?1"),
                libsql::params![id],
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        (row.get(0).unwrap(), row.get(1).unwrap(), row.get(2).unwrap())
    }

    #[test]
    fn london_dates_follow_gmt_and_bst() {
        let winter = NaiveDate::from_ymd_opt(2026, 1, 15)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        assert_eq!(london_date(winter), NaiveDate::from_ymd_opt(2026, 1, 15));
        let summer = NaiveDate::from_ymd_opt(2026, 7, 1)
            .unwrap()
            .and_hms_opt(23, 30, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        assert_eq!(london_date(summer), NaiveDate::from_ymd_opt(2026, 7, 2));
    }

    #[tokio::test]
    async fn client_names_are_unique_and_can_be_retired() {
        let db = test_db().await;
        let created = create_client(&db, " Northwind ", Some("NW"), true)
            .await
            .unwrap();
        assert_eq!(created.name, "Northwind");
        assert_eq!(created.short_code.as_deref(), Some("NW"));
        let duplicate = create_client(&db, "Northwind", None, true).await;
        assert!(
            matches!(duplicate, Err(TripError::Conflict(_))),
            "duplicate client: {duplicate:?}"
        );
        let retired = update_client(&db, created.id, None, None, Some(false))
            .await
            .unwrap();
        assert!(!retired.active);
        assert_eq!(retired.short_code.as_deref(), Some("NW"));
    }

    #[tokio::test]
    async fn candidates_count_a_matched_pair_once_and_split_the_window() {
        let db = test_db().await;
        let account = db
            .create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let day = midnight(2026, 1, 15);
        let in_window = db
            .upsert_transaction(
                account.id, "in", day, "HOTEL", 1500, "GBP", false, false,
                Some("Hotel"), None, None, None, None, None,
            )
            .await
            .unwrap();
        let early = db
            .upsert_transaction(
                account.id, "early", midnight(2026, 1, 10), "FLIGHT", 9000, "GBP", false, false,
                Some("Airline"), None, None, None, None, None,
            )
            .await
            .unwrap();
        let outside = db
            .upsert_transaction(
                account.id, "out", midnight(2026, 1, 1), "FARAWAY", 400, "EUR", false, false,
                Some("Far Shop"), None, None, None, None, None,
            )
            .await
            .unwrap();
        let credit = db
            .upsert_transaction(
                account.id, "credit", day, "REFUND", 1500, "GBP", true, false,
                Some("Hotel"), None, None, None, None, None,
            )
            .await
            .unwrap();
        let transfer = db
            .upsert_transaction(
                account.id, "xfer", day, "MOVE", 1500, "GBP", false, false,
                Some("Move"), None, None, None, None, None,
            )
            .await
            .unwrap();
        db.conn
            .execute(
                "UPDATE transactions SET transfer_pair_id = ?1 WHERE id = ?1",
                libsql::params![transfer],
            )
            .await
            .unwrap();
        let receipt = db
            .insert_pending_receipt("photo-hotel", Some(1500), Some(day), "matched")
            .await
            .unwrap();
        db.conn
            .execute(
                "UPDATE pending_receipt
                 SET linked_transaction_id = ?1, extracted_supplier = 'Hotel', source = 'immich'
                 WHERE id = ?2",
                libsql::params![in_window, receipt],
            )
            .await
            .unwrap();
        db.conn
            .execute(
                "UPDATE transactions SET receipt_photo_id = 'photo-hotel' WHERE id = ?1",
                libsql::params![in_window],
            )
            .await
            .unwrap();
        db.conn
            .execute(
                "INSERT INTO pending_receipt (
                    photo_id, status, created_at, updated_at, source, intake_ref,
                    email_received_at, extracted_supplier, extracted_amount, currency
                 ) VALUES (NULL, 'unmatched', ?1, ?1, 'email', 'mail-1', ?2, 'Inbox hotel', 2500, 'GBP')",
                libsql::params![day, day],
            )
            .await
            .unwrap();

        let list = trip_candidates(&db, "2026-01-12", "2026-01-16", 3, None, None)
            .await
            .unwrap();
        assert_eq!(list.window_start, "2026-01-09");
        let ids: Vec<_> = list.items.iter().map(|item| (item.kind.as_str(), item.id)).collect();
        assert!(ids.contains(&("transaction", in_window)));
        assert!(ids.contains(&("transaction", early)));
        assert!(!ids.contains(&("transaction", outside)));
        assert!(!ids.contains(&("transaction", credit)));
        assert!(!ids.contains(&("transaction", transfer)));
        assert!(!ids.iter().any(|(kind, id)| *kind == "pending_receipt" && *id == receipt));
        let hotel = list.items.iter().find(|item| item.id == in_window).unwrap();
        assert_eq!(hotel.evidence.badge, "Receipt");
        assert_eq!(hotel.evidence.link, "immich:photo-hotel");
        assert!(hotel.selectable);
        let undated = list
            .items
            .iter()
            .find(|item| item.group == "undated")
            .unwrap();
        assert_eq!(undated.merchant, "Inbox hotel");
        let gbp = list.totals.iter().find(|total| total.currency == "GBP").unwrap();
        let gbp_sum: i64 = list
            .items
            .iter()
            .filter(|item| item.currency == "GBP")
            .map(|item| item.amount_cents)
            .sum();
        assert_eq!(gbp.amount_cents, gbp_sum);
        assert_eq!(
            list.items.iter().filter(|item| item.id == in_window).count(),
            1
        );

        let search = trip_candidates(&db, "2026-01-12", "2026-01-16", 0, Some("Far Shop"), None)
            .await
            .unwrap();
        let found = search.items.iter().find(|item| item.id == outside).unwrap();
        assert!(found.outside_window);
        assert_eq!(found.group, "search");
        assert_eq!(found.currency, "EUR");
    }

    #[tokio::test]
    async fn prepare_packs_skips_items_already_on_a_trip() {
        let db = test_db().await;
        let client = create_client(&db, "Acme", None, true).await.unwrap();
        let day = midnight(2026, 3, 2);
        let trip_receipt = db
            .insert_pending_receipt("photo-trip", Some(2100), Some(day), "unmatched")
            .await
            .unwrap();
        let loose = db
            .insert_pending_receipt("photo-loose", Some(800), Some(day), "unmatched")
            .await
            .unwrap();
        let both = db
            .insert_pending_receipt("photo-both", Some(500), Some(day), "unmatched")
            .await
            .unwrap();
        let client_flag = claims::normalize_claim_flags(&[CLIENT.into()]).unwrap();
        let dual = claims::normalize_claim_flags(&[REMIXMIX.into(), CLIENT.into()]).unwrap();
        db.update_pending_receipt_claim_flags(loose, client_flag.as_deref())
            .await
            .unwrap();
        db.update_pending_receipt_claim_flags(both, dual.as_deref())
            .await
            .unwrap();
        let pack = create_trip(
            &db,
            NewTrip {
                client_id: client.id,
                trip_start: "2026-03-01".into(),
                trip_end: "2026-03-04".into(),
                label: Some("Lisbon".into()),
                items: vec![
                    ItemRef { kind: "pending_receipt".into(), id: trip_receipt },
                    ItemRef { kind: "pending_receipt".into(), id: both },
                ],
            },
        )
        .await
        .unwrap();
        assert_eq!(pack.kind, "trip");
        assert_eq!(pack.status, "draft");
        assert_eq!(pack.client_name.as_deref(), Some("Acme"));
        assert_eq!(pack.lines.len(), 2);

        let set = claim_packs::generate(&db, day).await.unwrap();
        let standard_client: Vec<_> = set
            .packs
            .iter()
            .filter(|pack| pack.party == CLIENT)
            .flat_map(|pack| pack.lines.iter())
            .map(|line| line.source_id)
            .collect();
        assert_eq!(standard_client, vec![loose]);
        let remix_ids: Vec<_> = set
            .packs
            .iter()
            .filter(|pack| pack.party == REMIXMIX)
            .flat_map(|pack| pack.lines.iter())
            .map(|line| line.source_id)
            .collect();
        assert_eq!(remix_ids, vec![both]);
        let saved = claim_packs::list_saved_packs(&db).await.unwrap();
        let trip = saved.iter().find(|row| row.id == pack.id).unwrap();
        assert_eq!(trip.lines.len(), 2);
        assert!(saved.iter().filter(|row| row.kind == "standard" && row.party == CLIENT).all(|row| {
            row.lines.iter().all(|line| line.source_id != trip_receipt && line.source_id != both)
        }));
    }

    #[tokio::test]
    async fn deleting_a_draft_releases_only_the_flag_the_trip_added() {
        let db = test_db().await;
        let client = create_client(&db, "Acme", None, true).await.unwrap();
        let day = midnight(2026, 4, 2);
        let plain = db
            .insert_pending_receipt("photo-plain", Some(100), Some(day), "unmatched")
            .await
            .unwrap();
        let already = db
            .insert_pending_receipt("photo-already", Some(200), Some(day), "unmatched")
            .await
            .unwrap();
        let remix = db
            .insert_pending_receipt("photo-remix", Some(300), Some(day), "unmatched")
            .await
            .unwrap();
        db.update_pending_receipt_claim_flags(
            already,
            claims::normalize_claim_flags(&[CLIENT.into()]).unwrap().as_deref(),
        )
        .await
        .unwrap();
        db.conn
            .execute(
                "INSERT INTO claim_pack (id, party, created_at) VALUES ('RemixMix-1', 'RemixMix', 1)",
                (),
            )
            .await
            .unwrap();
        db.conn
            .execute(
                "UPDATE pending_receipt
                 SET claim_flags = ?1, claim_pack_id = 'RemixMix-1'
                 WHERE id = ?2",
                libsql::params![
                    claims::normalize_claim_flags(&[REMIXMIX.into()]).unwrap(),
                    remix
                ],
            )
            .await
            .unwrap();
        let pack = create_trip(
            &db,
            NewTrip {
                client_id: client.id,
                trip_start: "2026-04-01".into(),
                trip_end: "2026-04-03".into(),
                label: Some("York".into()),
                items: vec![
                    ItemRef { kind: "pending_receipt".into(), id: plain },
                    ItemRef { kind: "pending_receipt".into(), id: already },
                    ItemRef { kind: "pending_receipt".into(), id: remix },
                ],
            },
        )
        .await
        .unwrap();
        let remix_slots = slots(&db, "pending_receipt", remix).await;
        assert_eq!(remix_slots.1.as_deref(), Some("RemixMix-1"));
        assert_eq!(remix_slots.2.as_deref(), Some(pack.id.as_str()));
        assert!(remix_slots.0.as_deref().unwrap().contains("RemixMix"));
        assert!(remix_slots.0.as_deref().unwrap().contains("Cencora"));

        let edited = update_trip(
            &db,
            &pack.id,
            TripUpdate {
                label: Some(Some("York rail".into())),
                items: Some(vec![
                    ItemRef { kind: "pending_receipt".into(), id: already },
                    ItemRef { kind: "pending_receipt".into(), id: remix },
                ]),
            },
        )
        .await
        .unwrap();
        assert_eq!(edited.label.as_deref(), Some("York rail"));
        assert_eq!(edited.lines.len(), 2);
        let released = slots(&db, "pending_receipt", plain).await;
        assert!(released.0.is_none());
        assert!(released.1.is_none());
        assert!(released.2.is_none());

        delete_trip(&db, &pack.id).await.unwrap();
        let already_slots = slots(&db, "pending_receipt", already).await;
        assert_eq!(
            already_slots.0.as_deref(),
            Some("[\"Cencora\"]")
        );
        assert!(already_slots.1.is_none());
        let remix_after = slots(&db, "pending_receipt", remix).await;
        assert_eq!(remix_after.0.as_deref(), Some("[\"RemixMix\"]"));
        assert_eq!(remix_after.1.as_deref(), Some("RemixMix-1"));
        assert!(remix_after.2.is_none());

        let again = create_trip(
            &db,
            NewTrip {
                client_id: client.id,
                trip_start: "2026-04-01".into(),
                trip_end: "2026-04-03".into(),
                label: None,
                items: vec![ItemRef { kind: "pending_receipt".into(), id: plain }],
            },
        )
        .await
        .unwrap();
        finalise_trip(&db, &again.id).await.unwrap();
        assert!(matches!(
            delete_trip(&db, &again.id).await,
            Err(TripError::Locked)
        ));
        assert!(matches!(
            update_trip(&db, &again.id, TripUpdate { label: Some(Some("no".into())), items: None }).await,
            Err(TripError::Locked)
        ));
    }

    #[tokio::test]
    async fn a_packed_receipt_matched_later_is_not_offered_again() {
        let db = test_db().await;
        let tide = db
            .create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let client = create_client(&db, "Acme", None, true).await.unwrap();
        let day = midnight(2026, 5, 6);
        let saved = db
            .save_manual_expense(
                None,
                &manual(3333, day, "Cafe", PaymentKind::Account, AccountScope::Business),
            )
            .await
            .unwrap();
        assert!(saved.row.linked_transaction_id.is_none());
        let pack = create_trip(
            &db,
            NewTrip {
                client_id: client.id,
                trip_start: "2026-05-06".into(),
                trip_end: "2026-05-06".into(),
                label: Some("Day trip".into()),
                items: vec![ItemRef {
                    kind: "pending_receipt".into(),
                    id: saved.row.id,
                }],
            },
        )
        .await
        .unwrap();
        let before = pack.total_cents;
        let txn = db
            .upsert_transaction(
                tide.id, "stmt-cafe", day, "CAFE", 3333, "GBP", false, false,
                Some("Cafe"), None, None, None, None, None,
            )
            .await
            .unwrap();
        let linked = db.link_arrived_account_expenses().await.unwrap();
        assert_eq!(linked, 1);
        let row = db.get_pending_receipt(saved.row.id).await.unwrap().unwrap();
        assert_eq!(row.linked_transaction_id, Some(txn));
        let saved_pack = claim_packs::list_saved_packs(&db).await.unwrap();
        let trip = saved_pack.iter().find(|row| row.id == pack.id).unwrap();
        assert_eq!(trip.total_cents, before);
        assert_eq!(trip.lines.len(), 1);
        assert_eq!(trip.lines[0].source_kind, "pending_receipt");
        assert_eq!(trip.lines[0].source_id, saved.row.id);
        let txn_slots = slots(&db, "transactions", txn).await;
        assert!(txn_slots.0.as_deref().unwrap().contains("Cencora"));
        assert!(
            txn_slots.1.as_deref() == Some(pack.id.as_str())
                || txn_slots.2.as_deref() == Some(pack.id.as_str())
        );

        let list = trip_candidates(&db, "2026-05-06", "2026-05-06", 0, None, None)
            .await
            .unwrap();
        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].kind, "transaction");
        assert_eq!(list.items[0].id, txn);
        assert!(!list.items[0].selectable);
        assert!(list.items[0].reason.as_deref().unwrap().contains("Day trip"));
        assert_eq!(list.totals.len(), 1);
        assert_eq!(list.totals[0].amount_cents, 3333);

        let generated = claim_packs::generate(&db, day).await.unwrap();
        assert!(generated.packs.iter().flat_map(|pack| pack.lines.iter()).all(|line| {
            !(line.source_kind == "transaction" && line.source_id == txn)
                && !(line.source_kind == "pending_receipt" && line.source_id == saved.row.id)
        }));
        let csv = claim_packs::render_csv(trip);
        assert!(csv.starts_with("client,Acme\n"));
        assert!(csv.contains("dates,2026-05-06 to 2026-05-06"));
        assert!(csv.contains("label,Day trip"));
        let markdown = claim_packs::render_markdown(trip);
        assert!(markdown.contains("Client: Acme"));
        assert!(markdown.contains("Dates: 2026-05-06 to 2026-05-06"));
        assert!(markdown.contains("Label: Day trip"));
        assert!(markdown.contains("No receipt (manual entry)"));
    }

    #[tokio::test]
    async fn evidence_zip_contains_a_stored_file_and_the_manual_note() {
        let db = test_db().await;
        let client = create_client(&db, "Acme", None, true).await.unwrap();
        let day = midnight(2026, 6, 2);
        let photo = db
            .insert_pending_receipt("photo-zip", Some(100), Some(day), "unmatched")
            .await
            .unwrap();
        let dir = std::env::temp_dir().join(format!("tally-b16-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ticket.txt");
        std::fs::write(&path, b"ticket-bytes").unwrap();
        let previous = std::env::var("TALLY_DATA_DIR").ok();
        std::env::set_var("TALLY_DATA_DIR", &dir);
        db.conn
            .execute(
                "INSERT INTO receipt_file (
                    pending_receipt_id, kind, filename, content_type, size_bytes, sha256,
                    storage_path, is_primary, created_at
                 ) VALUES (?1, 'attachment', 'ticket.txt', 'text/plain', 12, ?2, ?3, 1, 1)",
                libsql::params![photo, "abc123", path.to_string_lossy().to_string()],
            )
            .await
            .unwrap();
        let manual_row = db
            .save_manual_expense(
                None,
                &manual(50, day, "Cash fare", PaymentKind::Cash, AccountScope::Personal),
            )
            .await
            .unwrap();
        let pack = create_trip(
            &db,
            NewTrip {
                client_id: client.id,
                trip_start: "2026-06-01".into(),
                trip_end: "2026-06-03".into(),
                label: Some("Zip".into()),
                items: vec![
                    ItemRef { kind: "pending_receipt".into(), id: photo },
                    ItemRef { kind: "pending_receipt".into(), id: manual_row.row.id },
                ],
            },
        )
        .await
        .unwrap();
        let bytes = evidence_zip(&db, &pack.id).await.unwrap();
        if let Some(value) = previous {
            std::env::set_var("TALLY_DATA_DIR", value);
        } else {
            std::env::remove_var("TALLY_DATA_DIR");
        }
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("ticket-bytes"));
        assert!(text.contains("No receipt (manual entry)"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_cencora_trip_includes_personal_and_business_payments() {
        let db = test_db().await;
        let client = create_client(&db, "Acme", None, true).await.unwrap();
        let personal = db
            .create_manual_account("Smile", "current", None)
            .await
            .unwrap();
        let business = db
            .create_manual_account("Tide", "business_current", None)
            .await
            .unwrap();
        let day = midnight(2026, 7, 2);
        let personal_id = db
            .upsert_transaction(
                personal.id, "trip-personal", day, "TAXI", 1500, "GBP", false, false, None, None,
                None, None, None, None,
            )
            .await
            .unwrap();
        let business_id = db
            .upsert_transaction(
                business.id, "trip-business", day, "HOTEL", 4000, "GBP", false, false, None, None,
                None, None, None, None,
            )
            .await
            .unwrap();
        for id in [personal_id, business_id] {
            db.conn
                .execute(
                    "UPDATE transactions SET purpose = 'Cencora' WHERE id = ?1",
                    libsql::params![id],
                )
                .await
                .unwrap();
        }
        let pack = create_trip(
            &db,
            NewTrip {
                client_id: client.id,
                trip_start: "2026-07-01".into(),
                trip_end: "2026-07-03".into(),
                label: Some("Client trip".into()),
                items: vec![
                    ItemRef { kind: "transaction".into(), id: personal_id },
                    ItemRef { kind: "transaction".into(), id: business_id },
                ],
            },
        )
        .await
        .unwrap();
        let line_ids: Vec<i64> = pack.lines.iter().map(|line| line.source_id).collect();
        assert_eq!(line_ids, vec![personal_id, business_id]);
        assert_eq!(pack.party, CLIENT);
        let flags: String = {
            let mut rows = db
                .conn
                .query(
                    "SELECT COALESCE(claim_flags, '') FROM transactions WHERE id = ?1",
                    libsql::params![personal_id],
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert!(flags.is_empty(), "a purpose save does not rewrite the stored ticks");
        let set = claim_packs::generate(&db, day).await.unwrap();
        let remix: Vec<i64> = set
            .packs
            .iter()
            .filter(|row| row.party == REMIXMIX)
            .flat_map(|row| row.lines.iter().map(|line| line.source_id))
            .collect();
        let standard_client: Vec<i64> = set
            .packs
            .iter()
            .filter(|row| row.party == CLIENT)
            .flat_map(|row| row.lines.iter().map(|line| line.source_id))
            .collect();
        assert_eq!(remix, vec![personal_id]);
        assert!(standard_client.is_empty());
    }
}
