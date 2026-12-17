//! Manual journals, the posting totals, and the Director Loan statement.
//!
//! A journal is proposed, then withdrawn, rejected, or approved. Approval needs
//! the approver's one-time code. Approved journals are not edited: a reversal is
//! a new proposed journal. Category totals read `ledger_posting`. Dividends stay
//! in that category total and on this statement, and stay out of spending, profit,
//! and reserves. Personal-account Director Loan rows are listed and not counted.

use crate::access::{self, Caller};
use crate::audit_chain::{self, NewApproval, NewAudit};
use crate::auth::Role;
use crate::db::Db;
use crate::doc_store;
use axum::http::StatusCode;
use libsql::params;
use serde::{Deserialize, Serialize};

const LINE_CAP: usize = 100;
const TEXT_CAP: usize = 500;

const BUSINESS_ACCOUNTS: &[&str] = &["Tide Current", "Tide Instant Saver", "Capital On Tap"];

pub const STATEMENT_COLUMNS: &str = "\
Date,Description or narration,Source,Linked document,\
Paid to John or charged to him (Dr),Owed to John or paid in by him (Cr),\
Running balance,Who owes whom";

#[derive(Debug)]
pub struct JournalError {
    pub status: StatusCode,
    pub message: &'static str,
}

impl JournalError {
    fn bad(message: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message,
        }
    }
    fn forbidden() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: "forbidden",
        }
    }
    fn not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: "not found",
        }
    }
    fn conflict(message: &'static str) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message,
        }
    }
    fn internal() -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "internal error",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineInput {
    pub category_id: i64,
    pub debit_pence: i64,
    pub credit_pence: i64,
    #[serde(default)]
    pub memo: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposeInput {
    pub journal_date: String,
    pub narration: String,
    #[serde(default)]
    pub document_id: Option<i64>,
    #[serde(default)]
    pub revises_journal_id: Option<i64>,
    /// `manual` (the default) or `backpost`. A back-post stays proposed until John approves it.
    #[serde(default)]
    pub source: Option<String>,
    pub lines: Vec<LineInput>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectInput {
    pub reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveInput {
    pub code: String,
}

#[derive(Debug, Clone)]
struct DraftLine {
    category_id: i64,
    debit_pence: i64,
    credit_pence: i64,
    memo: Option<String>,
}

struct Books {
    parent_id: i64,
    prefix: String,
    director_loan_id: i64,
    dividends_id: i64,
}

#[derive(Debug, Serialize)]
pub struct JournalLine {
    pub line_no: i64,
    pub category_id: i64,
    pub category_name: String,
    pub debit_pence: i64,
    pub credit_pence: i64,
    pub memo: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct JournalSummary {
    pub id: i64,
    pub display_id: String,
    pub journal_date: String,
    pub narration: String,
    pub status: String,
    pub source: String,
    pub prepared_by: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct JournalDetail {
    pub id: i64,
    pub display_id: String,
    pub journal_date: String,
    pub narration: String,
    pub status: String,
    pub source: String,
    pub prepared_by: Option<String>,
    pub prepared_at: String,
    pub prepared_at_london: Option<String>,
    pub reverses_journal_id: Option<i64>,
    pub reverses_display_id: Option<String>,
    pub reversed_by_journal_id: Option<i64>,
    pub revises_journal_id: Option<i64>,
    pub document_id: Option<i64>,
    pub document_display_id: Option<String>,
    pub status_reason: Option<String>,
    pub lines: Vec<JournalLine>,
    pub can_withdraw: bool,
    pub can_reject: bool,
    pub can_approve: bool,
    pub can_reverse: bool,
}

#[derive(Debug, Serialize)]
pub struct CategoryRow {
    pub category_id: i64,
    pub name: String,
    pub amount_pence: i64,
    pub excluded_from_profit: bool,
}

#[derive(Debug, Serialize)]
pub struct CategoryReport {
    pub categories: Vec<CategoryRow>,
    pub spending_pence: i64,
    pub profit_pence: i64,
    pub reserves_pence: i64,
    pub dividends_pence: i64,
    pub dividends_category_id: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatementLine {
    pub date: String,
    pub description: String,
    pub source: String,
    pub linked_document: String,
    pub debit_pence: Option<i64>,
    pub credit_pence: Option<i64>,
    pub running_balance_pence: Option<i64>,
    pub owes: String,
}

#[derive(Debug, Serialize)]
pub struct DirectorLoan {
    pub balance_pence: i64,
    pub owes: String,
    pub lines: Vec<StatementLine>,
    pub exceptions: Vec<StatementLine>,
}

#[derive(Debug, Serialize)]
pub struct CategoryChoice {
    pub id: i64,
    pub name: String,
}

/// Tide and Capital On Tap, using the same names as the personal expenditure filter.
pub fn is_business_account(display_name: &str, custom: Option<&str>) -> bool {
    [Some(display_name), custom]
        .into_iter()
        .flatten()
        .any(|name| {
            let name = name.trim();
            if name.is_empty() {
                return false;
            }
            let folded = name.to_ascii_lowercase();
            BUSINESS_ACCOUNTS.iter().any(|listed| {
                let listed = listed.to_ascii_lowercase();
                folded == listed || folded.starts_with(&format!("{listed} "))
            })
        })
}

pub fn owes_label(balance_pence: i64) -> &'static str {
    if balance_pence < 0 {
        "Overdrawn"
    } else if balance_pence > 0 {
        "Owed to John"
    } else {
        "Nil"
    }
}

fn validate_lines(lines: &[LineInput]) -> Result<Vec<DraftLine>, JournalError> {
    if lines.len() < 2 {
        return Err(JournalError::bad("a journal needs at least two lines"));
    }
    if lines.len() > LINE_CAP {
        return Err(JournalError::bad("too many lines"));
    }
    let mut debit = 0_i64;
    let mut credit = 0_i64;
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        if line.category_id <= 0 {
            return Err(JournalError::bad("each line needs a category"));
        }
        if line.debit_pence < 0 || line.credit_pence < 0 {
            return Err(JournalError::bad("amounts cannot be negative"));
        }
        let debit_side = line.debit_pence > 0;
        let credit_side = line.credit_pence > 0;
        if debit_side == credit_side {
            return Err(JournalError::bad(
                "each line is a debit or a credit, not both",
            ));
        }
        debit = debit
            .checked_add(line.debit_pence)
            .ok_or_else(|| JournalError::bad("amount is too large"))?;
        credit = credit
            .checked_add(line.credit_pence)
            .ok_or_else(|| JournalError::bad("amount is too large"))?;
        let memo = line
            .memo
            .as_deref()
            .map(str::trim)
            .filter(|memo| !memo.is_empty())
            .map(str::to_string);
        if memo.as_deref().is_some_and(|memo| memo.len() > TEXT_CAP) {
            return Err(JournalError::bad("memo is too long"));
        }
        out.push(DraftLine {
            category_id: line.category_id,
            debit_pence: line.debit_pence,
            credit_pence: line.credit_pence,
            memo,
        });
    }
    if debit != credit {
        return Err(JournalError::bad("debits must equal credits"));
    }
    Ok(out)
}

pub async fn list_categories(
    db: &Db,
    caller: &Caller,
) -> Result<Vec<CategoryChoice>, JournalError> {
    ensure_role(caller)?;
    let books = books(db).await?;
    let like = format!("{}%", books.prefix);
    let mut rows = db
        .conn
        .query(
            "SELECT id, name FROM categories \
             WHERE parent_id = ?1 AND name LIKE ?2 \
             ORDER BY name",
            params![books.parent_id, like],
        )
        .await
        .map_err(db_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(db_err)? {
        out.push(CategoryChoice {
            id: row.get(0).map_err(db_err)?,
            name: row.get(1).map_err(db_err)?,
        });
    }
    Ok(out)
}

pub async fn list_journals(
    db: &Db,
    caller: &Caller,
    status: Option<&str>,
) -> Result<Vec<JournalSummary>, JournalError> {
    ensure_role(caller)?;
    if let Some(status) = status {
        if !is_status(status) {
            return Err(JournalError::bad("unknown status"));
        }
    }
    let mut rows = db
        .conn
        .query(
            "SELECT j.id, j.journal_date, j.narration, j.status, j.source, u.username \
             FROM journal j \
             LEFT JOIN users u ON u.id = j.prepared_by \
             WHERE (?1 IS NULL OR j.status = ?1) \
             ORDER BY j.journal_date DESC, j.id DESC",
            params![status],
        )
        .await
        .map_err(db_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().await.map_err(db_err)? {
        let id: i64 = row.get(0).map_err(db_err)?;
        out.push(JournalSummary {
            id,
            display_id: doc_store::journal_display_id(id),
            journal_date: row.get(1).map_err(db_err)?,
            narration: row.get(2).map_err(db_err)?,
            status: row.get(3).map_err(db_err)?,
            source: row.get(4).map_err(db_err)?,
            prepared_by: row.get(5).map_err(db_err)?,
        });
    }
    Ok(out)
}

pub async fn get_journal(db: &Db, caller: &Caller, id: i64) -> Result<JournalDetail, JournalError> {
    ensure_role(caller)?;
    load_journal(db, caller, id).await
}

pub async fn propose(
    db: &Db,
    caller: &Caller,
    input: ProposeInput,
) -> Result<JournalDetail, JournalError> {
    ensure_role(caller)?;
    let lines = validate_lines(&input.lines)?;
    let books = books(db).await?;
    check_categories(db, &books, &lines).await?;
    check_date(&input.journal_date)?;
    let narration = clean_text(
        &input.narration,
        "narration is required",
        "narration is too long",
    )?;
    if let Some(revises) = input.revises_journal_id {
        let status = journal_status(db, revises).await?;
        if status != "rejected" {
            return Err(JournalError::bad(
                "copy from rejected needs a rejected journal",
            ));
        }
    }
    let source = match input.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("manual") => "manual",
        Some("backpost") => "backpost",
        Some(_) => return Err(JournalError::bad("unknown journal source")),
    };
    if let Some(document_id) = input.document_id {
        ensure_document(db, document_id).await?;
    }
    if source == "backpost" {
        let document_id = input
            .document_id
            .ok_or_else(|| JournalError::bad("a back-post links to a document signed outside Tally"))?;
        ensure_signed_outside(db, document_id).await?;
    }
    let at = now_utc();
    begin(&db.conn).await?;
    let inserted = insert_journal(
        db,
        caller,
        &input.journal_date,
        &narration,
        source,
        None,
        input.revises_journal_id,
        None,
        &lines,
        input.document_id,
        "journal_proposed",
        None,
        &format!("{{\"lines\":{}}}", lines.len()),
        &at,
    )
    .await;
    finish_write(db, caller, inserted).await
}

pub async fn withdraw(db: &Db, caller: &Caller, id: i64) -> Result<JournalDetail, JournalError> {
    ensure_role(caller)?;
    transition(db, caller, id, "withdrawn", "journal_withdrawn", None).await
}

pub async fn reject(
    db: &Db,
    caller: &Caller,
    id: i64,
    input: RejectInput,
) -> Result<JournalDetail, JournalError> {
    if caller.user.role != Some(Role::Approver) {
        return Err(JournalError::forbidden());
    }
    let reason = clean_text(&input.reason, "a reason is required", "reason is too long")?;
    transition(db, caller, id, "rejected", "journal_rejected", Some(reason)).await
}

pub async fn approve(
    db: &Db,
    caller: &Caller,
    id: i64,
    input: ApproveInput,
) -> Result<JournalDetail, JournalError> {
    if caller.user.role != Some(Role::Approver) {
        return Err(JournalError::forbidden());
    }
    let current = load_journal(db, caller, id).await?;
    if current.status != "proposed" {
        return Err(JournalError::conflict("that change is not allowed"));
    }
    if !approvable_source(&current.source) {
        return Err(JournalError::conflict(
            "that journal is approved with its document",
        ));
    }
    let code = input.code.trim();
    if code.is_empty() || code.len() > 16 {
        return Err(JournalError::forbidden_step());
    }
    let step = access::step_up(db, caller, code).await.map_err(step_err)?;
    let at = now_utc();
    let name = approver_name(&caller.user.username);
    begin(&db.conn).await?;
    let changed = db
        .conn
        .execute(
            "UPDATE journal SET status = 'approved' WHERE id = ?1 AND status = 'proposed'",
            params![id],
        )
        .await
        .map_err(sql_err);
    let changed = match changed {
        Ok(n) if n == 1 => Ok(()),
        Ok(_) => Err(JournalError::conflict("that change is not allowed")),
        Err(err) => Err(err),
    };
    let written = match changed {
        Ok(()) => audit_chain::write_approval(
            &db.conn,
            NewApproval {
                event_type: "journal_approve".into(),
                document_id: None,
                version_id: None,
                journal_id: Some(id),
                original_sha256: None,
                signed_sha256: None,
                stamped_body_sha256: None,
                void_copy_sha256: None,
                approver_user_id: step.approver_user_id,
                approver_name: name,
                auth_method: step.auth_method.to_string(),
                reason: None,
                approved_at_utc: at,
            },
        )
        .await
        .map_err(|err| {
            tracing::error!("journal approval row failed");
            let _ = err;
            JournalError::internal()
        }),
        Err(err) => Err(err),
    };
    match written {
        Ok(_) => {
            if let Err(err) = db.conn.execute_batch("COMMIT").await {
                let _ = err;
                let _ = db.conn.execute_batch("ROLLBACK").await;
                tracing::error!("journal commit failed");
                return Err(JournalError::internal());
            }
            load_journal(db, caller, id).await
        }
        Err(err) => {
            let _ = db.conn.execute_batch("ROLLBACK").await;
            Err(err)
        }
    }
}

pub async fn reverse(db: &Db, caller: &Caller, id: i64) -> Result<JournalDetail, JournalError> {
    ensure_role(caller)?;
    let current = load_journal(db, caller, id).await?;
    if current.status != "approved" || !approvable_source(&current.source) {
        return Err(JournalError::conflict("that change is not allowed"));
    }
    if current.reversed_by_journal_id.is_some() {
        return Err(JournalError::conflict(
            "that journal already has a reversal",
        ));
    }
    let lines: Vec<DraftLine> = current
        .lines
        .iter()
        .map(|line| DraftLine {
            category_id: line.category_id,
            debit_pence: line.credit_pence,
            credit_pence: line.debit_pence,
            memo: line.memo.clone(),
        })
        .collect();
    let narration = format!("Reversal of {}", current.display_id);
    let at = now_utc();
    begin(&db.conn).await?;
    let inserted = insert_journal(
        db,
        caller,
        &current.journal_date,
        &narration,
        "reversal",
        Some(current.id),
        None,
        None,
        &lines,
        None,
        "journal_reversed",
        None,
        &format!("{{\"reverses\":\"{}\"}}", current.display_id),
        &at,
    )
    .await;
    finish_write(db, caller, inserted).await
}

pub async fn category_report(db: &Db, caller: &Caller) -> Result<CategoryReport, JournalError> {
    ensure_role(caller)?;
    let books = books(db).await?;
    let like = format!("{}%", books.prefix);
    let mut rows = db
        .conn
        .query(
            "SELECT c.id, c.name, c.exclude_from_profit_reserves, \
                    COALESCE(SUM(lp.amount_pence), 0) \
             FROM categories c \
             LEFT JOIN ledger_posting lp ON lp.category_id = c.id \
             WHERE c.parent_id = ?1 AND c.name LIKE ?2 \
             GROUP BY c.id, c.name, c.exclude_from_profit_reserves \
             ORDER BY c.name",
            params![books.parent_id, like.clone()],
        )
        .await
        .map_err(db_err)?;
    let mut categories = Vec::new();
    while let Some(row) = rows.next().await.map_err(db_err)? {
        let excluded: i64 = row.get(2).map_err(db_err)?;
        categories.push(CategoryRow {
            category_id: row.get(0).map_err(db_err)?,
            name: row.get(1).map_err(db_err)?,
            excluded_from_profit: excluded == 1,
            amount_pence: row.get(3).map_err(db_err)?,
        });
    }
    let mut figures = db
        .conn
        .query(
            "SELECT \
                COALESCE(SUM(CASE \
                    WHEN lp.amount_pence < 0 \
                     AND c.exclude_from_profit_reserves = 0 \
                     AND c.id != ?3 \
                    THEN -lp.amount_pence ELSE 0 END), 0), \
                COALESCE(SUM(CASE \
                    WHEN c.exclude_from_profit_reserves = 0 AND c.id != ?3 \
                    THEN lp.amount_pence ELSE 0 END), 0) \
             FROM ledger_posting lp \
             JOIN categories c ON c.id = lp.category_id \
             WHERE c.parent_id = ?1 AND c.name LIKE ?2",
            params![books.parent_id, like, books.director_loan_id],
        )
        .await
        .map_err(db_err)?;
    let figures = figures
        .next()
        .await
        .map_err(db_err)?
        .ok_or_else(JournalError::internal)?;
    let spending_pence: i64 = figures.get(0).map_err(db_err)?;
    let profit_pence: i64 = figures.get(1).map_err(db_err)?;
    let dividends_pence = categories
        .iter()
        .find(|row| row.category_id == books.dividends_id)
        .map(|row| row.amount_pence)
        .unwrap_or(0);
    Ok(CategoryReport {
        categories,
        spending_pence,
        profit_pence,
        reserves_pence: profit_pence,
        dividends_pence,
        dividends_category_id: books.dividends_id,
    })
}

pub async fn director_loan(db: &Db, caller: &Caller) -> Result<DirectorLoan, JournalError> {
    ensure_role(caller)?;
    let books = books(db).await?;
    let mut rows = db
        .conn
        .query(
            "SELECT lp.source, lp.source_id, lp.date, lp.description, lp.amount_pence, \
                    COALESCE( \
                        lp.document_id, \
                        (SELECT dl.from_document_id FROM document_link dl \
                         WHERE dl.to_journal_id = j.id ORDER BY dl.id LIMIT 1) \
                    ), \
                    a.display_name, a.custom_display_name, j.id \
             FROM ledger_posting lp \
             LEFT JOIN transactions t ON lp.source = 'bank' AND t.id = lp.source_id \
             LEFT JOIN accounts a ON a.id = t.account_id \
             LEFT JOIN journal_line jl ON lp.source = 'journal' AND jl.id = lp.source_id \
             LEFT JOIN journal j ON j.id = jl.journal_id \
             WHERE lp.category_id = ?1",
            params![books.director_loan_id],
        )
        .await
        .map_err(db_err)?;
    let mut raw = Vec::new();
    while let Some(row) = rows.next().await.map_err(db_err)? {
        let source: String = row.get(0).map_err(db_err)?;
        let source_id: i64 = row.get(1).map_err(db_err)?;
        let display: Option<String> = row.get(6).map_err(db_err)?;
        let custom: Option<String> = row.get(7).map_err(db_err)?;
        let journal_id: Option<i64> = row.get(8).map_err(db_err)?;
        let counted = if source == "journal" {
            true
        } else {
            is_business_account(display.as_deref().unwrap_or(""), custom.as_deref())
        };
        let document_id: Option<i64> = row.get(5).map_err(db_err)?;
        let amount: i64 = row.get(4).map_err(db_err)?;
        let (debit, credit) = if amount < 0 {
            (Some(-amount), None)
        } else if amount > 0 {
            (None, Some(amount))
        } else {
            (None, None)
        };
        let label = if source == "journal" {
            doc_store::journal_display_id(journal_id.unwrap_or(source_id))
        } else {
            "bank row".to_string()
        };
        raw.push(RawLine {
            date: row.get(2).map_err(db_err)?,
            description: row.get(3).map_err(db_err)?,
            source: label,
            linked_document: document_id.map(doc_store::display_id).unwrap_or_default(),
            debit_pence: debit,
            credit_pence: credit,
            amount,
            counted,
            rank: if source == "bank" { 0 } else { 1 },
            source_id,
        });
    }
    raw.sort_by(|a, b| {
        a.date
            .cmp(&b.date)
            .then(a.rank.cmp(&b.rank))
            .then(a.source_id.cmp(&b.source_id))
    });
    let mut balance = 0_i64;
    let mut lines = Vec::new();
    let mut exceptions = Vec::new();
    for row in raw {
        if row.counted {
            balance = balance
                .checked_add(row.amount)
                .ok_or_else(JournalError::internal)?;
            lines.push(row.into_line(Some(balance), owes_label(balance)));
        } else {
            exceptions.push(row.into_line(None, "Exception"));
        }
    }
    Ok(DirectorLoan {
        balance_pence: balance,
        owes: owes_label(balance).to_string(),
        lines,
        exceptions,
    })
}

impl DirectorLoan {
    pub fn to_csv(&self) -> String {
        let mut out = String::from(STATEMENT_COLUMNS);
        out.push('\n');
        for line in self.lines.iter().chain(self.exceptions.iter()) {
            out.push_str(&csv_field(&line.date));
            out.push(',');
            out.push_str(&csv_field(&line.description));
            out.push(',');
            out.push_str(&csv_field(&line.source));
            out.push(',');
            out.push_str(&csv_field(&line.linked_document));
            out.push(',');
            out.push_str(&opt_pounds(line.debit_pence));
            out.push(',');
            out.push_str(&opt_pounds(line.credit_pence));
            out.push(',');
            out.push_str(&opt_pounds(line.running_balance_pence));
            out.push(',');
            out.push_str(&csv_field(&line.owes));
            out.push('\n');
        }
        out
    }
}

struct RawLine {
    date: String,
    description: String,
    source: String,
    linked_document: String,
    debit_pence: Option<i64>,
    credit_pence: Option<i64>,
    amount: i64,
    counted: bool,
    rank: u8,
    source_id: i64,
}

impl RawLine {
    fn into_line(self, running: Option<i64>, owes: &str) -> StatementLine {
        StatementLine {
            date: self.date,
            description: self.description,
            source: self.source,
            linked_document: self.linked_document,
            debit_pence: self.debit_pence,
            credit_pence: self.credit_pence,
            running_balance_pence: running,
            owes: owes.to_string(),
        }
    }
}

fn approvable_source(source: &str) -> bool {
    matches!(source, "manual" | "reversal" | "backpost")
}

fn follows_document(source: &str) -> bool {
    matches!(source, "document" | "void_reversal")
}

fn ensure_role(caller: &Caller) -> Result<(), JournalError> {
    if matches!(caller.user.role, Some(Role::Approver | Role::Preparer)) {
        Ok(())
    } else {
        Err(JournalError::forbidden())
    }
}

fn check_date(date: &str) -> Result<(), JournalError> {
    if date.len() != 10 || chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_err() {
        return Err(JournalError::bad("date must be YYYY-MM-DD"));
    }
    Ok(())
}

fn clean_text(
    value: &str,
    empty: &'static str,
    long: &'static str,
) -> Result<String, JournalError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(JournalError::bad(empty));
    }
    if value.len() > TEXT_CAP {
        return Err(JournalError::bad(long));
    }
    Ok(value.to_string())
}

fn is_status(status: &str) -> bool {
    matches!(status, "proposed" | "approved" | "withdrawn" | "rejected")
}

fn approver_name(username: &str) -> String {
    if username.eq_ignore_ascii_case("john") {
        "John Lancaster".to_string()
    } else {
        username.to_string()
    }
}

fn now_utc() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn step_err(err: access::StepUpError) -> JournalError {
    match err {
        access::StepUpError::NotApprover => JournalError::forbidden(),
        access::StepUpError::Refused => JournalError::forbidden_step(),
        access::StepUpError::Unavailable => JournalError::internal(),
    }
}

impl JournalError {
    fn forbidden_step() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: "step-up refused",
        }
    }
}

async fn books(db: &Db) -> Result<Books, JournalError> {
    Ok(Books {
        parent_id: setting_i64(db, "journal_category_parent_id", 14).await?,
        prefix: setting_text(db, "journal_category_name_prefix", "Business: ").await?,
        director_loan_id: setting_i64(db, "director_loan_category_id", 125).await?,
        dividends_id: setting_i64(db, "dividends_category_id", 129).await?,
    })
}

async fn setting_text(db: &Db, key: &str, default: &str) -> Result<String, JournalError> {
    match setting_raw(db, key).await? {
        Some(value) if !value.trim().is_empty() => Ok(value),
        _ => Ok(default.to_string()),
    }
}

async fn setting_i64(db: &Db, key: &str, default: i64) -> Result<i64, JournalError> {
    match setting_raw(db, key).await? {
        Some(value) => value.trim().parse().map_err(|_| JournalError::internal()),
        None => Ok(default),
    }
}

async fn setting_raw(db: &Db, key: &str) -> Result<Option<String>, JournalError> {
    let mut rows = db
        .conn
        .query("SELECT value FROM settings WHERE key = ?1", params![key])
        .await
        .map_err(db_err)?;
    match rows.next().await.map_err(db_err)? {
        Some(row) => Ok(Some(row.get(0).map_err(db_err)?)),
        None => Ok(None),
    }
}

async fn check_categories(db: &Db, books: &Books, lines: &[DraftLine]) -> Result<(), JournalError> {
    for line in lines {
        let mut rows = db
            .conn
            .query(
                "SELECT parent_id, name FROM categories WHERE id = ?1",
                params![line.category_id],
            )
            .await
            .map_err(db_err)?;
        let Some(row) = rows.next().await.map_err(db_err)? else {
            return Err(JournalError::bad(
                "journal category must be a RemixMix Business category",
            ));
        };
        let parent: Option<i64> = row.get(0).map_err(db_err)?;
        let name: String = row.get(1).map_err(db_err)?;
        if parent != Some(books.parent_id) || !name.starts_with(&books.prefix) {
            return Err(JournalError::bad(
                "journal category must be a RemixMix Business category",
            ));
        }
    }
    Ok(())
}

async fn journal_status(db: &Db, id: i64) -> Result<String, JournalError> {
    let mut rows = db
        .conn
        .query("SELECT status FROM journal WHERE id = ?1", params![id])
        .await
        .map_err(db_err)?;
    let Some(row) = rows.next().await.map_err(db_err)? else {
        return Err(JournalError::not_found());
    };
    row.get(0).map_err(db_err)
}

async fn ensure_document(db: &Db, id: i64) -> Result<(), JournalError> {
    let mut rows = db
        .conn
        .query("SELECT 1 FROM document WHERE id = ?1", params![id])
        .await
        .map_err(db_err)?;
    if rows.next().await.map_err(db_err)?.is_none() {
        return Err(JournalError::bad("linked document was not found"));
    }
    Ok(())
}

async fn ensure_signed_outside(db: &Db, id: i64) -> Result<(), JournalError> {
    let mut rows = db
        .conn
        .query("SELECT status FROM document WHERE id = ?1", params![id])
        .await
        .map_err(db_err)?;
    let Some(row) = rows.next().await.map_err(db_err)? else {
        return Err(JournalError::bad("linked document was not found"));
    };
    let status: String = row.get(0).map_err(db_err)?;
    if status != "signed_outside" {
        return Err(JournalError::bad(
            "a back-post links to a document signed outside Tally",
        ));
    }
    Ok(())
}

async fn transition(
    db: &Db,
    caller: &Caller,
    id: i64,
    status: &str,
    event_type: &str,
    reason: Option<String>,
) -> Result<JournalDetail, JournalError> {
    let current = load_journal(db, caller, id).await?;
    if follows_document(&current.source) {
        return Err(JournalError::conflict("that journal follows its document"));
    }
    if current.status != "proposed" {
        return Err(JournalError::conflict("that change is not allowed"));
    }
    let at = now_utc();
    let target = current.display_id.clone();
    begin(&db.conn).await?;
    let changed = db
        .conn
        .execute(
            "UPDATE journal SET status = ?1 WHERE id = ?2 AND status = 'proposed'",
            params![status, id],
        )
        .await
        .map_err(sql_err);
    let changed = match changed {
        Ok(1) => Ok(()),
        Ok(_) => Err(JournalError::conflict("that change is not allowed")),
        Err(err) => Err(err),
    };
    let written = match changed {
        Ok(()) => {
            write_audit(
                db,
                caller,
                event_type,
                &target,
                reason.as_deref(),
                None,
                &at,
            )
            .await
        }
        Err(err) => Err(err),
    };
    match written {
        Ok(()) => {
            if db.conn.execute_batch("COMMIT").await.is_err() {
                let _ = db.conn.execute_batch("ROLLBACK").await;
                return Err(JournalError::internal());
            }
            load_journal(db, caller, id).await
        }
        Err(err) => {
            let _ = db.conn.execute_batch("ROLLBACK").await;
            Err(err)
        }
    }
}

/// Proposed journal for a dividend voucher. Runs on the caller's transaction.
pub async fn propose_document_journal(
    db: &Db,
    caller: &Caller,
    document_id: i64,
    version_id: i64,
    document_date: &str,
    description: &str,
    amount_pence: i64,
    at: &str,
) -> Result<i64, JournalError> {
    if amount_pence <= 0 {
        return Err(JournalError::bad("amount is not a number of pounds"));
    }
    let books = books(db).await?;
    let lines = vec![
        DraftLine {
            category_id: books.dividends_id,
            debit_pence: amount_pence,
            credit_pence: 0,
            memo: None,
        },
        DraftLine {
            category_id: books.director_loan_id,
            debit_pence: 0,
            credit_pence: amount_pence,
            memo: None,
        },
    ];
    check_categories(db, &books, &lines).await?;
    let mut narration = format!("Dividend voucher {description}");
    if narration.chars().count() > TEXT_CAP {
        narration = narration.chars().take(TEXT_CAP).collect();
    }
    insert_journal(
        db,
        caller,
        document_date,
        &narration,
        "document",
        None,
        None,
        Some(version_id),
        &lines,
        Some(document_id),
        "journal_proposed",
        None,
        &format!("{{\"version_id\":{version_id}}}"),
        at,
    )
    .await
}

/// Withdraw or reject the proposed journal carried by a document version.
pub async fn close_document_journal(
    db: &Db,
    caller: &Caller,
    version_id: i64,
    status: &str,
    reason: Option<&str>,
    at: &str,
) -> Result<(), JournalError> {
    if status != "withdrawn" && status != "rejected" {
        return Err(JournalError::internal());
    }
    let mut rows = db
        .conn
        .query(
            "SELECT id FROM journal \
             WHERE document_version_id = ?1 AND source = 'document' AND status = 'proposed'",
            params![version_id],
        )
        .await
        .map_err(db_err)?;
    let Some(row) = rows.next().await.map_err(db_err)? else {
        return Ok(());
    };
    let id: i64 = row.get(0).map_err(db_err)?;
    drop(rows);
    let changed = db
        .conn
        .execute(
            "UPDATE journal SET status = ?1 \
             WHERE id = ?2 AND status = 'proposed' AND source = 'document'",
            params![status, id],
        )
        .await
        .map_err(sql_err)?;
    if changed != 1 {
        return Err(JournalError::conflict("that change is not allowed"));
    }
    let event = if status == "withdrawn" {
        "journal_withdrawn"
    } else {
        "journal_rejected"
    };
    write_audit(
        db,
        caller,
        event,
        &doc_store::journal_display_id(id),
        reason,
        None,
        at,
    )
    .await
}

/// Approve the proposed journal carried by this version, on the caller's transaction.
pub async fn approve_carried_journal(
    db: &Db,
    caller: &Caller,
    version_id: i64,
    step: &access::StepUp,
    at: &str,
) -> Result<Option<i64>, JournalError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id FROM journal \
             WHERE document_version_id = ?1 AND source = 'document' AND status = 'proposed'",
            params![version_id],
        )
        .await
        .map_err(db_err)?;
    let Some(row) = rows.next().await.map_err(db_err)? else {
        return Ok(None);
    };
    let id: i64 = row.get(0).map_err(db_err)?;
    drop(rows);
    post_journal(db, caller, id, step, at).await?;
    Ok(Some(id))
}

/// Create and approve the reversing journal for a void, in the caller's transaction.
pub async fn reverse_carried_journal(
    db: &Db,
    caller: &Caller,
    document_id: i64,
    version_id: i64,
    step: &access::StepUp,
    at: &str,
) -> Result<Option<i64>, JournalError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, journal_date FROM journal \
             WHERE document_version_id = ?1 AND source = 'document' AND status = 'approved'",
            params![version_id],
        )
        .await
        .map_err(db_err)?;
    let Some(row) = rows.next().await.map_err(db_err)? else {
        return Ok(None);
    };
    let original_id: i64 = row.get(0).map_err(db_err)?;
    let date: String = row.get(1).map_err(db_err)?;
    drop(rows);
    let lines = load_lines(db, original_id).await?;
    let swapped: Vec<DraftLine> = lines
        .iter()
        .map(|line| DraftLine {
            category_id: line.category_id,
            debit_pence: line.credit_pence,
            credit_pence: line.debit_pence,
            memo: line.memo.clone(),
        })
        .collect();
    let display = doc_store::journal_display_id(original_id);
    let narration = format!("Reversal of {display}");
    let id = insert_journal(
        db,
        caller,
        &date,
        &narration,
        "void_reversal",
        Some(original_id),
        None,
        Some(version_id),
        &swapped,
        Some(document_id),
        "journal_reversed",
        None,
        &format!("{{\"reverses\":\"{display}\"}}"),
        at,
    )
    .await?;
    post_journal(db, caller, id, step, at).await?;
    Ok(Some(id))
}

async fn post_journal(
    db: &Db,
    caller: &Caller,
    id: i64,
    step: &access::StepUp,
    at: &str,
) -> Result<(), JournalError> {
    let changed = db
        .conn
        .execute(
            "UPDATE journal SET status = 'approved' WHERE id = ?1 AND status = 'proposed'",
            params![id],
        )
        .await
        .map_err(sql_err)?;
    if changed != 1 {
        return Err(JournalError::conflict("that change is not allowed"));
    }
    audit_chain::write_approval(
        &db.conn,
        NewApproval {
            event_type: "journal_approve".into(),
            document_id: None,
            version_id: None,
            journal_id: Some(id),
            original_sha256: None,
            signed_sha256: None,
            stamped_body_sha256: None,
            void_copy_sha256: None,
            approver_user_id: step.approver_user_id,
            approver_name: approver_name(&caller.user.username),
            auth_method: step.auth_method.to_string(),
            reason: None,
            approved_at_utc: at.to_string(),
        },
    )
    .await
    .map_err(|_| JournalError::internal())?;
    Ok(())
}

async fn insert_journal(
    db: &Db,
    caller: &Caller,
    date: &str,
    narration: &str,
    source: &str,
    reverses: Option<i64>,
    revises: Option<i64>,
    version_id: Option<i64>,
    lines: &[DraftLine],
    document_id: Option<i64>,
    event_type: &str,
    reason: Option<&str>,
    detail: &str,
    at: &str,
) -> Result<i64, JournalError> {
    db.conn
        .execute(
            "INSERT INTO journal ( \
                journal_date, narration, status, source, prepared_by, prepared_at, \
                document_version_id, reverses_journal_id, revises_journal_id \
             ) VALUES (?1, ?2, 'proposed', ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                date,
                narration,
                source,
                caller.user.id,
                at,
                version_id,
                reverses,
                revises
            ],
        )
        .await
        .map_err(sql_err)?;
    let id = last_id(&db.conn).await?;
    for (index, line) in lines.iter().enumerate() {
        let line_no = (index + 1) as i64;
        db.conn
            .execute(
                "INSERT INTO journal_line ( \
                    journal_id, line_no, category_id, debit_pence, credit_pence, memo \
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    id,
                    line_no,
                    line.category_id,
                    line.debit_pence,
                    line.credit_pence,
                    line.memo.clone()
                ],
            )
            .await
            .map_err(sql_err)?;
    }
    if let Some(document_id) = document_id {
        db.conn
            .execute(
                "INSERT INTO document_link ( \
                    from_document_id, to_journal_id, created_by, created_at \
                 ) VALUES (?1, ?2, ?3, ?4)",
                params![document_id, id, caller.user.id, at],
            )
            .await
            .map_err(sql_err)?;
    }
    let target = doc_store::journal_display_id(id);
    write_audit(db, caller, event_type, &target, reason, Some(detail), at).await?;
    Ok(id)
}

async fn write_audit(
    db: &Db,
    caller: &Caller,
    event_type: &str,
    target: &str,
    reason: Option<&str>,
    detail: Option<&str>,
    at: &str,
) -> Result<(), JournalError> {
    audit_chain::write_audit(
        &db.conn,
        NewAudit {
            event_type: event_type.to_string(),
            actor_user_id: Some(caller.user.id),
            actor_name: caller.user.username.clone(),
            target: Some(target.to_string()),
            reason: reason.map(str::to_string),
            detail: detail.map(str::to_string),
            at_utc: at.to_string(),
        },
    )
    .await
    .map(|_| ())
    .map_err(|err| {
        let _ = err;
        tracing::error!("journal audit row failed");
        JournalError::internal()
    })
}

async fn finish_write(
    db: &Db,
    caller: &Caller,
    inserted: Result<i64, JournalError>,
) -> Result<JournalDetail, JournalError> {
    match inserted {
        Ok(id) => {
            if db.conn.execute_batch("COMMIT").await.is_err() {
                let _ = db.conn.execute_batch("ROLLBACK").await;
                return Err(JournalError::internal());
            }
            load_journal(db, caller, id).await
        }
        Err(err) => {
            let _ = db.conn.execute_batch("ROLLBACK").await;
            Err(err)
        }
    }
}

async fn begin(conn: &libsql::Connection) -> Result<(), JournalError> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .await
        .map_err(db_err)?;
    Ok(())
}

async fn last_id(conn: &libsql::Connection) -> Result<i64, JournalError> {
    let mut rows = conn
        .query("SELECT last_insert_rowid()", ())
        .await
        .map_err(db_err)?;
    let row = rows
        .next()
        .await
        .map_err(db_err)?
        .ok_or_else(JournalError::internal)?;
    row.get(0).map_err(db_err)
}

async fn load_journal(db: &Db, caller: &Caller, id: i64) -> Result<JournalDetail, JournalError> {
    let mut rows = db
        .conn
        .query(
            "SELECT j.journal_date, j.narration, j.status, j.source, u.username, \
                    j.prepared_at, j.reverses_journal_id, j.revises_journal_id \
             FROM journal j \
             LEFT JOIN users u ON u.id = j.prepared_by \
             WHERE j.id = ?1",
            params![id],
        )
        .await
        .map_err(db_err)?;
    let Some(row) = rows.next().await.map_err(db_err)? else {
        return Err(JournalError::not_found());
    };
    let journal_date: String = row.get(0).map_err(db_err)?;
    let narration: String = row.get(1).map_err(db_err)?;
    let status: String = row.get(2).map_err(db_err)?;
    let source: String = row.get(3).map_err(db_err)?;
    let prepared_by: Option<String> = row.get(4).map_err(db_err)?;
    let prepared_at: String = row.get(5).map_err(db_err)?;
    let reverses_journal_id: Option<i64> = row.get(6).map_err(db_err)?;
    let revises_journal_id: Option<i64> = row.get(7).map_err(db_err)?;
    let lines = load_lines(db, id).await?;
    let document_id = linked_document(db, id).await?;
    let reversed_by = reversal_of(db, id).await?;
    let status_reason = if status == "rejected" {
        reject_reason(db, &doc_store::journal_display_id(id)).await?
    } else {
        None
    };
    let open = status == "proposed" && !follows_document(&source);
    let staff = matches!(caller.user.role, Some(Role::Approver | Role::Preparer));
    let approver = caller.user.role == Some(Role::Approver);
    let manualish = approvable_source(&source);
    Ok(JournalDetail {
        id,
        display_id: doc_store::journal_display_id(id),
        journal_date,
        narration,
        can_withdraw: open && staff,
        can_reject: open && approver,
        can_approve: open && approver && manualish,
        can_reverse: status == "approved" && staff && manualish && reversed_by.is_none(),
        status,
        source,
        prepared_by,
        prepared_at_london: doc_store::london_display(&prepared_at),
        prepared_at,
        reverses_journal_id,
        reverses_display_id: reverses_journal_id.map(doc_store::journal_display_id),
        reversed_by_journal_id: reversed_by,
        revises_journal_id,
        document_display_id: document_id.map(doc_store::display_id),
        document_id,
        status_reason,
        lines,
    })
}

async fn load_lines(db: &Db, id: i64) -> Result<Vec<JournalLine>, JournalError> {
    let mut rows = db
        .conn
        .query(
            "SELECT jl.line_no, jl.category_id, c.name, jl.debit_pence, jl.credit_pence, jl.memo \
             FROM journal_line jl \
             JOIN categories c ON c.id = jl.category_id \
             WHERE jl.journal_id = ?1 \
             ORDER BY jl.line_no",
            params![id],
        )
        .await
        .map_err(db_err)?;
    let mut lines = Vec::new();
    while let Some(row) = rows.next().await.map_err(db_err)? {
        lines.push(JournalLine {
            line_no: row.get(0).map_err(db_err)?,
            category_id: row.get(1).map_err(db_err)?,
            category_name: row.get(2).map_err(db_err)?,
            debit_pence: row.get(3).map_err(db_err)?,
            credit_pence: row.get(4).map_err(db_err)?,
            memo: row.get(5).map_err(db_err)?,
        });
    }
    Ok(lines)
}

async fn linked_document(db: &Db, journal_id: i64) -> Result<Option<i64>, JournalError> {
    let mut rows = db
        .conn
        .query(
            "SELECT from_document_id FROM document_link \
             WHERE to_journal_id = ?1 ORDER BY id LIMIT 1",
            params![journal_id],
        )
        .await
        .map_err(db_err)?;
    match rows.next().await.map_err(db_err)? {
        Some(row) => Ok(Some(row.get(0).map_err(db_err)?)),
        None => Ok(None),
    }
}

async fn reversal_of(db: &Db, journal_id: i64) -> Result<Option<i64>, JournalError> {
    let mut rows = db
        .conn
        .query(
            "SELECT id FROM journal WHERE reverses_journal_id = ?1",
            params![journal_id],
        )
        .await
        .map_err(db_err)?;
    match rows.next().await.map_err(db_err)? {
        Some(row) => Ok(Some(row.get(0).map_err(db_err)?)),
        None => Ok(None),
    }
}

async fn reject_reason(db: &Db, target: &str) -> Result<Option<String>, JournalError> {
    let mut rows = db
        .conn
        .query(
            "SELECT reason FROM audit_event \
             WHERE event_type = 'journal_rejected' AND target = ?1 \
             ORDER BY seq DESC LIMIT 1",
            params![target],
        )
        .await
        .map_err(db_err)?;
    match rows.next().await.map_err(db_err)? {
        Some(row) => Ok(row.get(0).map_err(db_err)?),
        None => Ok(None),
    }
}

fn db_err(err: libsql::Error) -> JournalError {
    let _ = err;
    tracing::error!("journal query failed");
    JournalError::internal()
}

fn sql_err(err: libsql::Error) -> JournalError {
    let text = err.to_string();
    if text.contains("refused: journal category") {
        JournalError::bad("journal category must be a RemixMix Business category")
    } else if text.contains("refused:") {
        JournalError::conflict("that change is not allowed")
    } else if text.contains("UNIQUE") {
        JournalError::conflict("that journal already has a reversal")
    } else {
        tracing::error!("journal write failed");
        JournalError::internal()
    }
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

fn opt_pounds(pence: Option<i64>) -> String {
    pence.map(pounds).unwrap_or_default()
}

fn pounds(pence: i64) -> String {
    let neg = pence < 0;
    let value = pence.unsigned_abs();
    let body = format!("{}.{:02}", value / 100, value % 100);
    if neg {
        format!("-{body}")
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::SignInRoute;
    use crate::auth::{self, Role};
    use crate::crypto::Crypto;
    use crate::middleware;
    use axum::http::Method;
    use base64::engine::general_purpose::STANDARD as B64STD;
    use base64::Engine;

    const LINE: i64 = 2;
    const BANK: i64 = 5;
    const PERSONAL: i64 = 7;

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

    async fn seed(db: &Db) {
        db.conn
            .execute_batch(
                "INSERT INTO categories (id, name, parent_id, created_at) VALUES \
                    (14, 'RemixMix', NULL, 1), \
                    (125, 'Business: Director Loan', 14, 1), \
                    (129, 'Business: Dividends', 14, 1), \
                    (130, 'Business: Stationery', 14, 1), \
                    (31, 'Dividend', NULL, 1);",
            )
            .await
            .unwrap();
        db.conn
            .execute(audit_chain::DIVIDENDS_MARK_SQL, ())
            .await
            .unwrap();
    }

    async fn people(db: &Db) -> (Caller, Caller, Caller, Caller) {
        let john = caller(user_with_role(db, "john", Some("approver"), 1).await);
        let preparer = caller(user_with_role(db, "finance-preparer", Some("preparer"), 0).await);
        let reader = caller(user_with_role(db, "finance-ro", None, 0).await);
        let plain = caller(user_with_role(db, "named-no-role", None, 1).await);
        (john, preparer, reader, plain)
    }

    fn pair(left: i64, right: i64, amount: i64) -> ProposeInput {
        ProposeInput {
            journal_date: "2026-12-16".into(),
            narration: "Synthetic test record".into(),
            document_id: None,
            revises_journal_id: None,
            source: None,
            lines: vec![
                LineInput {
                    category_id: left,
                    debit_pence: amount,
                    credit_pence: 0,
                    memo: None,
                },
                LineInput {
                    category_id: right,
                    debit_pence: 0,
                    credit_pence: amount,
                    memo: Some("Synthetic test record".into()),
                },
            ],
        }
    }

    async fn enrol(db: &Db, user: &crate::auth::User) -> Vec<u8> {
        let secret = auth::fresh_totp_secret();
        auth::save_totp_secret(db, user.id, &secret, &auth::new_recovery_codes(1))
            .await
            .unwrap();
        secret
    }

    fn fresh_code(secret: &[u8], username: &str) -> String {
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        auth::make_totp(secret, username)
            .unwrap()
            .generate((now / 30) * 30)
    }

    async fn next_step(db: &Db, user_id: i64) {
        db.conn
            .execute(
                "UPDATE users SET last_totp_step = 0 WHERE id = ?1",
                params![user_id],
            )
            .await
            .unwrap();
    }

    async fn category_amount(db: &Db, caller: &Caller, id: i64) -> i64 {
        category_report(db, caller)
            .await
            .unwrap()
            .categories
            .into_iter()
            .find(|row| row.category_id == id)
            .map(|row| row.amount_pence)
            .unwrap_or(0)
    }

    async fn account(db: &Db, name: &str, key: &str) -> i64 {
        db.conn
            .execute(
                "INSERT INTO accounts ( \
                    truelayer_id, kind, display_name, currency, enabled, created_at, updated_at \
                 ) VALUES (?1, 'account', ?2, 'GBP', 1, 1, 1)",
                params![key, name],
            )
            .await
            .unwrap();
        let mut rows = db
            .conn
            .query("SELECT last_insert_rowid()", ())
            .await
            .unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    async fn bank_row(
        db: &Db,
        account_id: i64,
        key: &str,
        description: &str,
        amount: i64,
        credit: i64,
        category_id: i64,
    ) {
        db.conn
            .execute(
                "INSERT INTO transactions ( \
                    account_id, provider_txn_id, timestamp, description, amount_cents, currency, \
                    is_credit, is_pending, category_id, created_at, updated_at \
                 ) VALUES (?1, ?2, 1797379200, ?3, ?4, 'GBP', ?5, 0, ?6, 1, 1)",
                params![account_id, key, description, amount, credit, category_id],
            )
            .await
            .unwrap();
    }

    #[test]
    fn mj06_lines_must_balance_and_each_line_has_one_side() {
        let balanced = validate_lines(&[
            LineInput {
                category_id: 130,
                debit_pence: LINE,
                credit_pence: 0,
                memo: None,
            },
            LineInput {
                category_id: 125,
                debit_pence: 0,
                credit_pence: LINE,
                memo: Some("  ".into()),
            },
        ])
        .unwrap();
        assert_eq!(balanced.len(), 2);
        assert!(balanced[1].memo.is_none());

        let one = validate_lines(&[LineInput {
            category_id: 130,
            debit_pence: LINE,
            credit_pence: 0,
            memo: None,
        }]);
        assert_eq!(
            one.unwrap_err().message,
            "a journal needs at least two lines"
        );
        let both = validate_lines(&[
            LineInput {
                category_id: 130,
                debit_pence: LINE,
                credit_pence: LINE,
                memo: None,
            },
            LineInput {
                category_id: 125,
                debit_pence: 0,
                credit_pence: LINE,
                memo: None,
            },
        ]);
        assert_eq!(
            both.unwrap_err().message,
            "each line is a debit or a credit, not both"
        );
        let uneven = validate_lines(&[
            LineInput {
                category_id: 130,
                debit_pence: LINE,
                credit_pence: 0,
                memo: None,
            },
            LineInput {
                category_id: 125,
                debit_pence: 0,
                credit_pence: LINE + 1,
                memo: None,
            },
        ]);
        assert_eq!(uneven.unwrap_err().message, "debits must equal credits");
    }

    #[test]
    fn business_accounts_are_tide_and_capital_on_tap() {
        assert!(is_business_account("Tide Current", None));
        assert!(is_business_account("tide instant saver", None));
        assert!(is_business_account("Other", Some("Capital On Tap card")));
        assert!(!is_business_account("Smile", None));
        assert!(!is_business_account("TSB Main Account", None));
    }

    #[test]
    fn a_negative_director_loan_balance_is_overdrawn() {
        assert_eq!(owes_label(-1), "Overdrawn");
        assert_eq!(owes_label(1), "Owed to John");
        assert_eq!(owes_label(0), "Nil");
    }

    #[test]
    fn preparer_passes_the_read_only_gate_on_journal_writes_and_not_on_approve() {
        let preparer = Some(Role::Preparer);
        let post = Method::POST;
        for path in [
            "/journals",
            "/api/journals",
            "/journals/1/withdraw",
            "/api/journals/4/reverse",
            "/api/journals/4/reject",
            "/api/journals/4/approve",
        ] {
            assert!(
                !middleware::read_only_refuses(0, preparer, &post, path),
                "{path}"
            );
        }
        assert!(access::preparer_refused_on_approve(
            preparer,
            "/api/journals/4/approve"
        ));
        assert!(!access::preparer_refused_on_approve(
            preparer,
            "/api/journals/4/withdraw"
        ));
        assert!(middleware::read_only_refuses(
            0,
            None,
            &post,
            "/api/journals"
        ));
        assert!(middleware::read_only_refuses(
            0,
            None,
            &post,
            "/journals/1/withdraw"
        ));
        assert!(!access::gate(false, preparer, &post, "/api/journals"));
        assert!(!access::gate(
            false,
            preparer,
            &post,
            "/api/journals/1/approve"
        ));
        assert!(!access::gate(true, None, &post, "/api/journals"));
        assert!(!access::gate(
            true,
            None,
            &Method::GET,
            "/api/journals/director-loan"
        ));
    }

    #[tokio::test]
    async fn mj05_and_mj07_personal_categories_are_refused() {
        let db = test_db().await;
        seed(&db).await;
        let (_, preparer, _, _) = people(&db).await;
        let personal = propose(&db, &preparer, pair(130, 31, LINE))
            .await
            .unwrap_err();
        assert_eq!(
            personal.message,
            "journal category must be a RemixMix Business category"
        );
        let missing = propose(&db, &preparer, pair(130, 999, LINE))
            .await
            .unwrap_err();
        assert_eq!(
            missing.message,
            "journal category must be a RemixMix Business category"
        );
        let count: i64 = {
            let mut rows = db
                .conn
                .query("SELECT COUNT(*) FROM journal", ())
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(count, 0);
        let choices = list_categories(&db, &preparer).await.unwrap();
        assert!(choices.iter().any(|row| row.id == 129));
        assert!(choices.iter().all(|row| row.id != 31));
    }

    #[tokio::test]
    async fn mj01_mj02_and_preparer_gate() {
        let db = test_db().await;
        seed(&db).await;
        let (john, preparer, reader, plain) = people(&db).await;
        let secret = enrol(&db, &john.user).await;
        let before = category_amount(&db, &preparer, 130).await;

        assert!(propose(&db, &reader, pair(130, 125, LINE)).await.is_err());
        assert!(propose(&db, &plain, pair(130, 125, LINE)).await.is_err());
        assert!(list_journals(&db, &reader, None).await.is_err());

        let proposed = propose(&db, &preparer, pair(130, 125, LINE)).await.unwrap();
        assert_eq!(proposed.status, "proposed");
        assert_eq!(proposed.narration, "Synthetic test record");
        assert!(proposed.display_id.starts_with("J-"));
        assert!(proposed.can_withdraw);
        assert!(!proposed.can_approve);
        assert_eq!(proposed.prepared_by.as_deref(), Some("finance-preparer"));
        assert!(
            proposed
                .prepared_at_london
                .as_deref()
                .unwrap()
                .contains("GMT")
                || proposed
                    .prepared_at_london
                    .as_deref()
                    .unwrap()
                    .contains("BST")
        );
        assert_eq!(category_amount(&db, &john, 130).await, before);

        let refused = approve(
            &db,
            &preparer,
            proposed.id,
            ApproveInput {
                code: fresh_code(&secret, "john"),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(refused.message, "forbidden");
        assert_eq!(category_amount(&db, &john, 130).await, before);

        let wrong = approve(
            &db,
            &john,
            proposed.id,
            ApproveInput {
                code: "000000".into(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(wrong.message, "step-up refused");
        assert_eq!(category_amount(&db, &john, 130).await, before);

        let code = fresh_code(&secret, "john");
        let approved = approve(&db, &john, proposed.id, ApproveInput { code: code.clone() })
            .await
            .unwrap();
        assert_eq!(approved.status, "approved");
        assert!(!approved.can_withdraw);
        assert!(approved.can_reverse);
        assert_eq!(category_amount(&db, &john, 130).await - before, -LINE);
        assert_eq!(category_amount(&db, &john, 125).await, LINE);

        let mut rows = db
            .conn
            .query(
                "SELECT approver_name, auth_method, reason FROM approval_event \
                 WHERE event_type = 'journal_approve'",
                (),
            )
            .await
            .unwrap();
        let row = rows.next().await.unwrap().unwrap();
        let name: String = row.get(0).unwrap();
        let method: String = row.get(1).unwrap();
        let reason: Option<String> = row.get(2).unwrap();
        assert_eq!(name, "John Lancaster");
        assert!(method.contains("one-time code re-entered at approval"));
        assert!(!method.contains(&code));
        assert!(reason.is_none());
        assert!(audit_chain::check(&db.conn).await.unwrap().intact());

        let again = approve(
            &db,
            &john,
            proposed.id,
            ApproveInput {
                code: fresh_code(&secret, "john"),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(again.message, "that change is not allowed");
    }

    #[tokio::test]
    async fn mj03_an_approved_journal_cannot_be_changed() {
        let db = test_db().await;
        seed(&db).await;
        let (john, preparer, _, _) = people(&db).await;
        let secret = enrol(&db, &john.user).await;
        let proposed = propose(&db, &preparer, pair(130, 125, LINE)).await.unwrap();
        approve(
            &db,
            &john,
            proposed.id,
            ApproveInput {
                code: fresh_code(&secret, "john"),
            },
        )
        .await
        .unwrap();
        let edit = db
            .conn
            .execute(
                "UPDATE journal SET narration = 'changed' WHERE id = ?1",
                params![proposed.id],
            )
            .await
            .unwrap_err();
        assert!(edit.to_string().contains("refused:"));
        let line_edit = db
            .conn
            .execute(
                "UPDATE journal_line SET memo = 'changed' WHERE journal_id = ?1",
                params![proposed.id],
            )
            .await
            .unwrap_err();
        assert!(line_edit.to_string().contains("refused:"));
        let still = get_journal(&db, &john, proposed.id).await.unwrap();
        assert_eq!(still.narration, "Synthetic test record");
        assert_eq!(still.status, "approved");
    }

    #[tokio::test]
    async fn mj04_reverse_swaps_the_lines_and_one_reversal_is_enough() {
        let db = test_db().await;
        seed(&db).await;
        let (john, preparer, _, _) = people(&db).await;
        let secret = enrol(&db, &john.user).await;
        let proposed = propose(&db, &preparer, pair(130, 125, LINE)).await.unwrap();
        approve(
            &db,
            &john,
            proposed.id,
            ApproveInput {
                code: fresh_code(&secret, "john"),
            },
        )
        .await
        .unwrap();
        let after = category_amount(&db, &john, 130).await;
        let reversal = reverse(&db, &preparer, proposed.id).await.unwrap();
        assert_eq!(reversal.status, "proposed");
        assert_eq!(reversal.source, "reversal");
        assert_eq!(reversal.reverses_journal_id, Some(proposed.id));
        assert_eq!(reversal.lines[0].category_id, 130);
        assert_eq!(reversal.lines[0].credit_pence, LINE);
        assert_eq!(reversal.lines[0].debit_pence, 0);
        assert_eq!(reversal.lines[1].debit_pence, LINE);
        assert_eq!(category_amount(&db, &john, 130).await, after);
        let second = reverse(&db, &john, proposed.id).await.unwrap_err();
        assert_eq!(second.message, "that journal already has a reversal");
        next_step(&db, john.user.id).await;
        approve(
            &db,
            &john,
            reversal.id,
            ApproveInput {
                code: fresh_code(&secret, "john"),
            },
        )
        .await
        .unwrap();
        assert_eq!(category_amount(&db, &john, 130).await, after + LINE);
    }

    #[tokio::test]
    async fn mj14_withdraw_and_reject() {
        let db = test_db().await;
        seed(&db).await;
        let (john, preparer, _, _) = people(&db).await;
        let first = propose(&db, &preparer, pair(130, 125, LINE)).await.unwrap();
        let withdrawn = withdraw(&db, &preparer, first.id).await.unwrap();
        assert_eq!(withdrawn.status, "withdrawn");
        assert!(withdraw(&db, &john, first.id).await.is_err());

        let second = propose(&db, &preparer, pair(130, 125, LINE)).await.unwrap();
        let no_reason = reject(
            &db,
            &john,
            second.id,
            RejectInput {
                reason: "  ".into(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(no_reason.message, "a reason is required");
        let preparer_reject = reject(
            &db,
            &preparer,
            second.id,
            RejectInput {
                reason: "Synthetic test record".into(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(preparer_reject.message, "forbidden");
        let rejected = reject(
            &db,
            &john,
            second.id,
            RejectInput {
                reason: "Synthetic test record".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(rejected.status, "rejected");
        assert_eq!(
            rejected.status_reason.as_deref(),
            Some("Synthetic test record")
        );
        let mut copy = pair(130, 125, LINE);
        copy.revises_journal_id = Some(second.id);
        let copied = propose(&db, &preparer, copy).await.unwrap();
        assert_eq!(copied.revises_journal_id, Some(second.id));
        assert_eq!(copied.status, "proposed");
        let mut not_rejected = pair(130, 125, LINE);
        not_rejected.revises_journal_id = Some(copied.id);
        assert!(propose(&db, &preparer, not_rejected).await.is_err());
    }

    #[tokio::test]
    async fn mj08_statement_columns_overdrawn_and_personal_exception() {
        let db = test_db().await;
        seed(&db).await;
        let (john, preparer, _, _) = people(&db).await;
        let tide = account(&db, "Tide Current", "tide").await;
        let smile = account(&db, "Smile", "smile").await;
        bank_row(
            &db,
            tide,
            "biz",
            "Synthetic test record business",
            BANK,
            0,
            125,
        )
        .await;
        bank_row(
            &db,
            smile,
            "per",
            "Synthetic test record personal",
            PERSONAL,
            1,
            125,
        )
        .await;
        let secret = enrol(&db, &john.user).await;
        let proposed = propose(&db, &preparer, pair(130, 125, LINE)).await.unwrap();
        approve(
            &db,
            &john,
            proposed.id,
            ApproveInput {
                code: fresh_code(&secret, "john"),
            },
        )
        .await
        .unwrap();

        let statement = director_loan(&db, &preparer).await.unwrap();
        assert_eq!(statement.owes, "Overdrawn");
        assert!(statement.balance_pence < 0);
        assert_eq!(statement.lines.len(), 2);
        assert_eq!(statement.lines[0].source, "bank row");
        assert_eq!(
            statement.lines[0].description,
            "Synthetic test record business"
        );
        assert!(statement.lines[0].debit_pence.is_some());
        assert!(statement.lines[0].credit_pence.is_none());
        assert!(statement.lines[1].source.starts_with("J-"));
        assert_eq!(statement.lines[1].date, statement.lines[0].date);
        assert!(statement.lines[1].credit_pence.is_some());
        assert_eq!(statement.exceptions.len(), 1);
        assert_eq!(
            statement.exceptions[0].description,
            "Synthetic test record personal"
        );
        assert_eq!(statement.exceptions[0].owes, "Exception");
        assert!(statement.exceptions[0].running_balance_pence.is_none());
        assert!(statement
            .lines
            .iter()
            .all(|line| line.description != "Synthetic test record personal"));
        assert_eq!(
            statement.balance_pence,
            statement.lines[1].running_balance_pence.unwrap()
        );

        let csv = statement.to_csv();
        let header = csv.lines().next().unwrap();
        for column in [
            "Date",
            "Description or narration",
            "Source",
            "Linked document",
            "Paid to John or charged to him (Dr)",
            "Owed to John or paid in by him (Cr)",
            "Running balance",
            "Who owes whom",
        ] {
            assert!(header.contains(column), "{column}");
        }
        assert!(csv.contains("Overdrawn"));
        assert!(csv.contains("Exception"));
        assert!(csv.contains("Synthetic test record personal"));
        assert!(!csv.contains("000000"));
    }

    #[tokio::test]
    async fn mj09_totals_follow_the_lines_and_dividends_stay_out_of_profit() {
        let db = test_db().await;
        seed(&db).await;
        let (john, preparer, _, _) = people(&db).await;
        let tide = account(&db, "Tide Current", "tide").await;
        bank_row(&db, tide, "stat", "Synthetic test record", BANK, 0, 130).await;
        let secret = enrol(&db, &john.user).await;

        let before = category_report(&db, &john).await.unwrap();
        let stationery_before = category_amount(&db, &john, 130).await;
        let loan_before = category_amount(&db, &john, 125).await;
        let expense = propose(&db, &preparer, pair(130, 125, LINE)).await.unwrap();
        assert_eq!(category_amount(&db, &john, 130).await, stationery_before);
        approve(
            &db,
            &john,
            expense.id,
            ApproveInput {
                code: fresh_code(&secret, "john"),
            },
        )
        .await
        .unwrap();
        let after_expense = category_report(&db, &john).await.unwrap();
        assert_eq!(
            category_amount(&db, &john, 130).await - stationery_before,
            -LINE
        );
        assert_eq!(category_amount(&db, &john, 125).await - loan_before, LINE);
        assert_eq!(after_expense.spending_pence - before.spending_pence, LINE);

        let profit = after_expense.profit_pence;
        let reserves = after_expense.reserves_pence;
        let spending = after_expense.spending_pence;
        let dividends_before = after_expense.dividends_pence;
        assert!(
            after_expense
                .categories
                .iter()
                .find(|row| row.category_id == 129)
                .unwrap()
                .excluded_from_profit
        );

        let dividend = propose(&db, &preparer, pair(129, 125, LINE)).await.unwrap();
        next_step(&db, john.user.id).await;
        approve(
            &db,
            &john,
            dividend.id,
            ApproveInput {
                code: fresh_code(&secret, "john"),
            },
        )
        .await
        .unwrap();
        let after_dividend = category_report(&db, &john).await.unwrap();
        assert_eq!(after_dividend.dividends_pence - dividends_before, -LINE);
        assert_eq!(after_dividend.profit_pence, profit);
        assert_eq!(after_dividend.reserves_pence, reserves);
        assert_eq!(after_dividend.spending_pence, spending);
        assert_ne!(after_dividend.dividends_pence, dividends_before);
    }

    #[tokio::test]
    async fn nfr02_journal_actions_are_on_the_audit_chain() {
        let db = test_db().await;
        seed(&db).await;
        let (john, preparer, _, _) = people(&db).await;
        let proposed = propose(&db, &preparer, pair(130, 125, LINE)).await.unwrap();
        withdraw(&db, &preparer, proposed.id).await.unwrap();
        let mut rows = db
            .conn
            .query("SELECT event_type FROM audit_event ORDER BY seq", ())
            .await
            .unwrap();
        let mut types = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            types.push(row.get::<String>(0).unwrap());
        }
        assert!(types.contains(&"journal_proposed".to_string()));
        assert!(types.contains(&"journal_withdrawn".to_string()));
        assert!(audit_chain::check(&db.conn).await.unwrap().intact());
        let _ = john;
    }

    #[tokio::test]
    async fn a_document_journal_follows_the_document_and_a_backpost_stays_proposed() {
        let db = test_db().await;
        seed(&db).await;
        let (john, preparer, _, _) = people(&db).await;
        db.conn
            .execute(
                "INSERT INTO document (created_by, created_at, status) \
                 VALUES (?1, '2026-12-17T00:00:00Z', 'signed_outside')",
                params![preparer.user.id],
            )
            .await
            .unwrap();
        let mut rows = db.conn.query("SELECT last_insert_rowid()", ()).await.unwrap();
        let signed_id: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
        drop(rows);
        db.conn
            .execute(
                "INSERT INTO document (created_by, created_at, status) \
                 VALUES (?1, '2026-12-17T00:00:00Z', 'pending')",
                params![preparer.user.id],
            )
            .await
            .unwrap();
        let mut rows = db.conn.query("SELECT last_insert_rowid()", ()).await.unwrap();
        let pending_id: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
        drop(rows);

        let mut input = pair(129, 125, LINE);
        input.document_id = Some(signed_id);
        input.source = Some("backpost".into());
        let backpost = propose(&db, &preparer, input).await.unwrap();
        assert_eq!(backpost.status, "proposed");
        assert_eq!(backpost.source, "backpost");
        assert_eq!(backpost.document_id, Some(signed_id));
        let seen = get_journal(&db, &john, backpost.id).await.unwrap();
        assert!(seen.can_approve);
        assert_eq!(seen.status, "proposed");

        let mut wrong = pair(129, 125, LINE);
        wrong.document_id = Some(pending_id);
        wrong.source = Some("backpost".into());
        assert_eq!(
            propose(&db, &preparer, wrong).await.unwrap_err().message,
            "a back-post links to a document signed outside Tally"
        );

        db.conn
            .execute(
                "INSERT INTO journal ( \
                    journal_date, narration, status, source, prepared_by, prepared_at \
                 ) VALUES ('2026-12-16', 'Synthetic test record', 'proposed', 'document', ?1, '2026-12-17T00:00:00Z')",
                params![preparer.user.id],
            )
            .await
            .unwrap();
        let mut rows = db.conn.query("SELECT last_insert_rowid()", ()).await.unwrap();
        let carried: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
        let refused = withdraw(&db, &preparer, carried).await.unwrap_err();
        assert_eq!(refused.message, "that journal follows its document");
        let still = get_journal(&db, &john, carried).await.unwrap();
        assert_eq!(still.status, "proposed");
        assert!(!still.can_withdraw);
        assert!(!still.can_approve);
    }
}
