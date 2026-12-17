//! One-off Tide transaction-history CSV import.
//!
//! A command, not a page or a route. The CLI is a dry run unless `--commit` is passed.
//! A dry run never opens the database path you pass: it applies the import to a discarded
//! copy so transfer pairs can be counted, then checks the source file is unchanged.
//! Bill auto-link is not called. Tide's category name is stored only in `raw_json`.

use crate::crypto::Crypto;
use crate::db::Db;
use crate::learn::LearnEngine;
use crate::migrate;
use crate::models::Transaction;
use crate::rules::{self, CompiledRules};
use anyhow::{bail, Context, Result};
use base64::Engine;
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const BATCH_PREFIX: &str = "tidehist:";
const HEADER: [&str; 12] = [
    "Date",
    "Transaction ID",
    "Transaction description",
    "Reference",
    "From",
    "To",
    "Paid in",
    "Paid out",
    "Category name",
    "Transaction type",
    "Status",
    "Initiated by",
];

pub struct RunOptions {
    pub account_name: String,
    pub commit: bool,
    pub dry_run: bool,
    pub review_out: Option<PathBuf>,
    pub report_out: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRow {
    pub line: u64,
    pub date: String,
    pub status: String,
    pub reason: &'static str,
}

#[derive(Debug, Clone)]
pub struct AccountBefore {
    pub label: String,
    pub currency: String,
    pub rows: i64,
    pub earliest: String,
    pub latest: String,
    pub pending: i64,
    pub categorised: i64,
    pub paired: i64,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub dry_run: bool,
    pub committed: bool,
    pub rows_read: u64,
    pub status_counts: BTreeMap<String, u64>,
    pub target_account: String,
    pub id_format_match: bool,
    pub csv_id_lengths: BTreeMap<usize, u64>,
    pub csv_id_charset: String,
    pub would_add: u64,
    pub skipped_open_banking: u64,
    pub skipped_already_imported: u64,
    pub review: Vec<ReviewRow>,
    pub file_earliest: String,
    pub file_latest: String,
    pub add_earliest: String,
    pub add_latest: String,
    pub june_rows: u64,
    pub june_matched_open_banking: u64,
    pub pairs_created: u64,
    pub pair_errors: u64,
    pub categories_all: BTreeMap<String, u64>,
    pub categories_added: BTreeMap<String, u64>,
    pub before: Vec<AccountBefore>,
    pub june_rows_before_utc: i64,
    pub june_rows_before_london: i64,
    pub director_classification: i64,
    pub bill_payments: i64,
    pub migration_version: i64,
}

struct Parsed {
    line: u64,
    tide_id: String,
    description: String,
    paid_in: String,
    paid_out: String,
    category: String,
    status: String,
    london: Option<NaiveDate>,
    timestamp: Option<i64>,
}

struct ExistingRow {
    id: i64,
    london: NaiveDate,
    utc: NaiveDate,
    amount_cents: i64,
    is_credit: i64,
    description: String,
}

enum Money {
    Blank,
    Cents(i64),
    Invalid,
}

enum RowPlan {
    Add {
        timestamp: i64,
        london: NaiveDate,
        amount_cents: i64,
        is_credit: bool,
        description: String,
        provider_id: String,
        category: String,
    },
    SkipOb,
    SkipSeen,
    Review(&'static str),
}

pub async fn cli() -> Result<()> {
    let mut file: Option<String> = None;
    let mut account: Option<String> = None;
    let mut database: Option<String> = None;
    let mut review_out: Option<String> = None;
    let mut report_out: Option<String> = None;
    let mut commit = false;
    let mut args = std::env::args().skip(2);
    while let Some(arg) = args.next() {
        let mut next = || args.next().context(format!("missing value after {arg}"));
        match arg.as_str() {
            "--commit" => commit = true,
            "--file" => file = Some(next()?),
            "--account" => account = Some(next()?),
            "--database" => database = Some(next()?),
            "--review-out" => review_out = Some(next()?),
            "--report-out" => report_out = Some(next()?),
            "--help" => {
                println!(
                    "tide-csv-import --file PATH --account NAME --database PATH [--review-out PATH] [--report-out PATH] [--commit]"
                );
                println!("Dry run is the default. --commit writes the database you pass.");
                return Ok(());
            }
            _ => bail!("unrecognised argument"),
        }
    }
    let file = file.context("--file is required")?;
    let account = account.context("--account is required")?;
    let database = database.context("--database is required")?;
    let src = PathBuf::from(&database);
    let before = file_sha256(&src).context("could not read the database file")?;

    let (work, cleanup): (PathBuf, Option<PathBuf>) = if commit {
        (src.clone(), None)
    } else {
        let dir = snapshot_sqlite(&src)?;
        let name = src.file_name().context("database path has no file name")?;
        (dir.join(name), Some(dir))
    };
    if !commit && work == src {
        bail!("dry run refused to use the source database path");
    }

    let db = open_db(&work).await?;
    let opts = RunOptions {
        account_name: account,
        commit: true,
        dry_run: !commit,
        review_out: review_out.map(PathBuf::from),
        report_out: report_out.map(PathBuf::from),
    };
    let result = run(&db, Path::new(&file), &opts).await;
    drop(db);
    if let Some(dir) = &cleanup {
        let _ = fs::remove_dir_all(dir);
    }
    let after = file_sha256(&src).context("could not re-read the database file")?;
    if !commit && before != after {
        bail!("dry run changed the source database file");
    }
    if commit && cleanup.is_some() {
        bail!("internal: commit used a discarded copy");
    }
    let report = result?;
    let text = render_report(&report);
    println!("{text}");
    if !commit {
        println!("source_database_modified: no");
    }
    Ok(())
}

pub async fn open_db(path: &Path) -> Result<Db> {
    let crypto = Crypto::from_b64(&base64::engine::general_purpose::STANDARD.encode([7u8; 32]))?;
    let database = libsql::Builder::new_local(path.to_string_lossy().as_ref())
        .build()
        .await
        .with_context(|| format!("opening database at {}", path.display()))?;
    let conn = database.connect().context("opening database connection")?;
    conn.execute_batch("PRAGMA foreign_keys=ON;")
        .await
        .ok();
    migrate::run(&conn).await.context("checking migrations")?;
    Ok(Db {
        conn: std::sync::Arc::new(conn),
        crypto,
    })
}

fn snapshot_sqlite(src: &Path) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "tally-tide-csv-{}-{}",
        std::process::id(),
        Utc::now().timestamp_millis()
    ));
    fs::create_dir_all(&dir)?;
    let name = src.file_name().context("database path has no file name")?;
    fs::copy(src, dir.join(name)).context("copying database")?;
    for suffix in ["-wal", "-shm"] {
        let extra = sibling(src, suffix);
        if extra.is_file() {
            let mut dest_name = name.to_os_string();
            dest_name.push(suffix);
            fs::copy(&extra, dir.join(dest_name))?;
        }
    }
    Ok(dir)
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

fn file_sha256(path: &Path) -> Result<[u8; 32]> {
    let bytes = fs::read(path)?;
    let digest = Sha256::digest(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok(out)
}

pub async fn run(db: &Db, csv_path: &Path, opts: &RunOptions) -> Result<Report> {
    let parsed = parse_file(csv_path)?;
    let id_format_match = ob_format_match(&parsed);
    let (csv_id_lengths, csv_id_charset) = id_format_summary(&parsed);
    let target = resolve_account(db, &opts.account_name).await?;
    let migration_version = migration_version(db).await?;
    let (before, june_rows_before_utc, june_rows_before_london, director_classification, bill_payments) =
        before_figures(db, target.consent_id, target.id).await?;

    let existing = load_existing(db, target.id).await?;
    let mut full_hits: Vec<Vec<i64>> = Vec::with_capacity(parsed.len());
    let mut partial_flags: Vec<bool> = Vec::with_capacity(parsed.len());
    let mut early: Vec<Option<&'static str>> = Vec::with_capacity(parsed.len());

    for row in &parsed {
        let (reason, hits, partial) = classify_pre(row, id_format_match, &existing);
        early.push(reason);
        full_hits.push(hits);
        partial_flags.push(partial);
    }

    let mut claim: HashMap<i64, usize> = HashMap::new();
    for hits in &full_hits {
        if hits.len() == 1 {
            *claim.entry(hits[0]).or_insert(0) += 1;
        }
    }

    let mut plans: Vec<RowPlan> = Vec::with_capacity(parsed.len());
    for (idx, row) in parsed.iter().enumerate() {
        if let Some(reason) = early[idx] {
            plans.push(RowPlan::Review(reason));
            continue;
        }
        let provider_id = format!("{BATCH_PREFIX}{}", row.tide_id);
        if existing.provider_ids.contains(&provider_id) || existing.seen_ids.contains(&provider_id) {
            plans.push(RowPlan::SkipSeen);
            continue;
        }
        if id_format_match
            && (existing.provider_ids.contains(&row.tide_id) || existing.seen_ids.contains(&row.tide_id))
        {
            plans.push(RowPlan::SkipOb);
            continue;
        }
        if !id_format_match && row.london.is_some_and(in_june_2026) {
            let hits = &full_hits[idx];
            if hits.len() > 1 {
                plans.push(RowPlan::Review("ambiguous_match"));
                continue;
            }
            if hits.len() == 1 && claim.get(&hits[0]).copied().unwrap_or(0) > 1 {
                plans.push(RowPlan::Review("shared_candidate"));
                continue;
            }
            if hits.len() == 1 {
                plans.push(RowPlan::SkipOb);
                continue;
            }
            if partial_flags[idx] {
                plans.push(RowPlan::Review("partial_match"));
                continue;
            }
        }
        plans.push(RowPlan::Add {
            timestamp: row.timestamp.expect("date checked"),
            london: row.london.expect("date checked"),
            amount_cents: match signed_amount(&row.paid_in, &row.paid_out) {
                Ok((cents, _)) => cents,
                Err(_) => unreachable!("amount checked"),
            },
            is_credit: match signed_amount(&row.paid_in, &row.paid_out) {
                Ok((_, credit)) => credit,
                Err(_) => unreachable!("amount checked"),
            },
            description: row.description.clone(),
            provider_id,
            category: row.category.clone(),
        });
    }

    let rules = CompiledRules::compile(db.list_rules(true).await?);
    let mut learned = LearnEngine::from_db(db).await?;
    let mut pairs_created = 0u64;
    let mut pair_errors = 0u64;
    if opts.commit {
        for plan in &plans {
            let RowPlan::Add {
                timestamp,
                amount_cents,
                is_credit,
                description,
                provider_id,
                category,
                ..
            } = plan
            else {
                continue;
            };
            let raw_json = serde_json::json!({
                "source": "tide_csv",
                "tide_category": category,
            })
            .to_string();
            let pseudo = pseudo_txn(
                target.id,
                provider_id,
                *timestamp,
                description,
                *amount_cents,
                &target.currency,
                *is_credit,
            );
            let (category_id, _) = learned.category_for_new(&pseudo, &rules);
            let eff = rules::apply(&pseudo, &rules);
            let new_id = db
                .upsert_transaction(
                    target.id,
                    provider_id,
                    *timestamp,
                    description,
                    *amount_cents,
                    &target.currency,
                    *is_credit,
                    false,
                    None,
                    None,
                    None,
                    category_id,
                    eff.set_notes.as_deref(),
                    Some(&raw_json),
                )
                .await
                .context("writing a row failed")?;
            if let Some(cid) = category_id {
                learned.observe(None, description, cid);
            }
            for tid in &eff.add_tag_ids {
                db.tag_transaction(new_id, *tid).await.ok();
            }
            for rid in &eff.rules_fired {
                db.bump_rule_applied(*rid).await.ok();
            }
            match crate::pairs::on_new_transaction(db, new_id).await {
                Ok(Some(_)) => pairs_created += 1,
                Ok(None) => {}
                Err(_) => pair_errors += 1,
            }
            db.record_txn_imported(target.id, provider_id, Some(new_id), false, None)
                .await
                .context("recording the import key failed")?;
        }
    }

    let mut report = summarise(
        opts,
        &parsed,
        &plans,
        id_format_match,
        csv_id_lengths,
        csv_id_charset,
        pairs_created,
        pair_errors,
        before,
        june_rows_before_utc,
        june_rows_before_london,
        director_classification,
        bill_payments,
        migration_version,
    );
    if let Some(path) = &opts.review_out {
        write_review(path, &report.review)?;
    }
    if let Some(path) = &opts.report_out {
        write_private(path, render_report(&report).as_bytes())?;
    }
    // The committed flag records whether this call wrote. A CLI dry run sets dry_run
    // and writes only a discarded copy; `committed` is still true for that copy.
    report.committed = opts.commit;
    report.dry_run = opts.dry_run;
    Ok(report)
}

fn summarise(
    opts: &RunOptions,
    parsed: &[Parsed],
    plans: &[RowPlan],
    id_format_match: bool,
    csv_id_lengths: BTreeMap<usize, u64>,
    csv_id_charset: String,
    pairs_created: u64,
    pair_errors: u64,
    before: Vec<AccountBefore>,
    june_rows_before_utc: i64,
    june_rows_before_london: i64,
    director_classification: i64,
    bill_payments: i64,
    migration_version: i64,
) -> Report {
    let mut status_counts = BTreeMap::new();
    let mut categories_all = BTreeMap::new();
    let mut categories_added = BTreeMap::new();
    let mut review = Vec::new();
    let mut would_add = 0u64;
    let mut skipped_open_banking = 0u64;
    let mut skipped_already_imported = 0u64;
    let mut june_rows = 0u64;
    let mut june_matched_open_banking = 0u64;
    let mut file_dates: Vec<NaiveDate> = Vec::new();
    let mut add_dates: Vec<NaiveDate> = Vec::new();

    for (row, plan) in parsed.iter().zip(plans) {
        let status = if row.status.is_empty() {
            "(blank)".to_string()
        } else {
            row.status.clone()
        };
        *status_counts.entry(status).or_insert(0) += 1;
        let cat = if row.category.is_empty() {
            "(blank)".to_string()
        } else {
            row.category.clone()
        };
        *categories_all.entry(cat.clone()).or_insert(0) += 1;
        if let Some(date) = row.london {
            file_dates.push(date);
            if in_june_2026(date) {
                june_rows += 1;
            }
        }
        match plan {
            RowPlan::Add { london, .. } => {
                would_add += 1;
                add_dates.push(*london);
                *categories_added.entry(cat).or_insert(0) += 1;
            }
            RowPlan::SkipOb => {
                skipped_open_banking += 1;
                if row.london.is_some_and(in_june_2026) {
                    june_matched_open_banking += 1;
                }
            }
            RowPlan::SkipSeen => skipped_already_imported += 1,
            RowPlan::Review(reason) => review.push(ReviewRow {
                line: row.line,
                date: row.london.map(|d| d.to_string()).unwrap_or_default(),
                status: row.status.clone(),
                reason,
            }),
        }
    }

    Report {
        dry_run: opts.dry_run,
        committed: opts.commit,
        rows_read: parsed.len() as u64,
        status_counts,
        target_account: opts.account_name.clone(),
        id_format_match,
        csv_id_lengths,
        csv_id_charset,
        would_add,
        skipped_open_banking,
        skipped_already_imported,
        review,
        file_earliest: date_bound(&file_dates, true),
        file_latest: date_bound(&file_dates, false),
        add_earliest: date_bound(&add_dates, true),
        add_latest: date_bound(&add_dates, false),
        june_rows,
        june_matched_open_banking,
        pairs_created,
        pair_errors,
        categories_all,
        categories_added,
        before,
        june_rows_before_utc,
        june_rows_before_london,
        director_classification,
        bill_payments,
        migration_version,
    }
}

fn date_bound(dates: &[NaiveDate], earliest: bool) -> String {
    let pick = if earliest {
        dates.iter().min()
    } else {
        dates.iter().max()
    };
    pick.map(|d| d.to_string()).unwrap_or_default()
}

pub fn render_report(report: &Report) -> String {
    let mut out = String::new();
    let mode = if report.dry_run { "dry-run" } else { "commit" };
    push(&mut out, &format!("mode: {mode}"));
    push(&mut out, &format!("rows_read: {}", report.rows_read));
    push(&mut out, "rows_by_status:");
    for (status, n) in &report.status_counts {
        push(&mut out, &format!("  {status}: {n}"));
    }
    push(
        &mut out,
        &format!(
            "rows_by_account: {} {}",
            report.target_account, report.rows_read
        ),
    );
    push(
        &mut out,
        "id_format_open_banking: length 32, charset lowercase hexadecimal",
    );
    let lengths: Vec<String> = report
        .csv_id_lengths
        .iter()
        .map(|(len, n)| format!("{len}x{n}"))
        .collect();
    push(
        &mut out,
        &format!("id_format_csv_lengths: {}", lengths.join(" ")),
    );
    push(
        &mut out,
        &format!("id_format_csv_charset: {}", report.csv_id_charset),
    );
    push(
        &mut out,
        &format!(
            "id_format_match: {}",
            if report.id_format_match { "yes" } else { "no" }
        ),
    );
    push(
        &mut out,
        &format!(
            "matched_open_banking: {}",
            report.skipped_open_banking
        ),
    );
    push(
        &mut out,
        &format!(
            "matched_already_imported: {}",
            report.skipped_already_imported
        ),
    );
    push(&mut out, &format!("would_add: {}", report.would_add));
    push(
        &mut out,
        &format!(
            "skipped: {}",
            report.skipped_open_banking + report.skipped_already_imported
        ),
    );
    push(&mut out, "rejected: 0");
    push(&mut out, &format!("review: {}", report.review.len()));
    let mut reasons: BTreeMap<&str, u64> = BTreeMap::new();
    for row in &report.review {
        *reasons.entry(row.reason).or_insert(0) += 1;
    }
    push(&mut out, "review_by_reason:");
    for (reason, n) in reasons {
        push(&mut out, &format!("  {reason}: {n}"));
    }
    push(
        &mut out,
        &format!(
            "file_dates: {} .. {}",
            empty_dash(&report.file_earliest),
            empty_dash(&report.file_latest)
        ),
    );
    push(
        &mut out,
        &format!(
            "would_add_dates: {} .. {}",
            empty_dash(&report.add_earliest),
            empty_dash(&report.add_latest)
        ),
    );
    push(&mut out, &format!("june_2026_rows_in_file: {}", report.june_rows));
    push(
        &mut out,
        &format!(
            "june_2026_matched_open_banking: {}",
            report.june_matched_open_banking
        ),
    );
    push(
        &mut out,
        &format!("transfer_pairs_would_create: {}", report.pairs_created),
    );
    push(
        &mut out,
        &format!("transfer_pair_errors: {}", report.pair_errors),
    );
    push(&mut out, "tide_category_names:");
    for (name, n) in &report.categories_all {
        push(&mut out, &format!("  {n} {name}"));
    }
    push(&mut out, "before:");
    for acct in &report.before {
        push(
            &mut out,
            &format!(
                "  {} {} rows={} earliest={} latest={} pending={} categorised={} paired={}",
                acct.label,
                acct.currency,
                acct.rows,
                empty_dash(&acct.earliest),
                empty_dash(&acct.latest),
                acct.pending,
                acct.categorised,
                acct.paired
            ),
        );
    }
    push(
        &mut out,
        &format!("before_june_2026_utc: {}", report.june_rows_before_utc),
    );
    push(
        &mut out,
        &format!(
            "before_june_2026_london: {}",
            report.june_rows_before_london
        ),
    );
    push(
        &mut out,
        &format!(
            "before_director_classification: {}",
            report.director_classification
        ),
    );
    push(
        &mut out,
        &format!("before_bill_payments: {}", report.bill_payments),
    );
    push(
        &mut out,
        &format!("migration_version: {}", report.migration_version),
    );
    push(
        &mut out,
        "status_settled_words: Cleared, Settled (Tide exports a completed row as Cleared)",
    );
    push(&mut out, "bill_auto_link: off");
    push(
        &mut out,
        "dates: slash dates are UK day-first; year-first dates are calendar dates; clock time is Europe/London",
    );
    out
}

fn push(out: &mut String, line: &str) {
    out.push_str(line);
    out.push('\n');
}

fn empty_dash(value: &str) -> &str {
    if value.is_empty() {
        "-"
    } else {
        value
    }
}

fn write_review(path: &Path, rows: &[ReviewRow]) -> Result<()> {
    let mut buf = Vec::new();
    {
        let mut w = csv::Writer::from_writer(&mut buf);
        w.write_record(["row_number", "date", "status", "reason_code"])?;
        for row in rows {
            w.write_record([
                row.line.to_string(),
                row.date.clone(),
                row.status.clone(),
                row.reason.to_string(),
            ])?;
        }
        w.flush()?;
    }
    write_private(path, &buf)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    Ok(())
}

fn parse_csv_line(line: &str) -> Option<csv::StringRecord> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(line.as_bytes());
    reader.records().next()?.ok()
}

fn blank_parsed(line: u64) -> Parsed {
    Parsed {
        line,
        tide_id: String::new(),
        description: String::new(),
        paid_in: String::new(),
        paid_out: String::new(),
        category: String::new(),
        status: String::new(),
        london: None,
        timestamp: None,
    }
}

fn parse_file(path: &Path) -> Result<Vec<Parsed>> {
    let mut bytes = fs::read(path).context("reading the csv")?;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes.drain(..3);
    }
    let text = String::from_utf8(bytes).context("csv is not utf-8")?;
    // Tide's export is one record per physical line. The line number is that line in the file.
    let mut lines = text.lines();
    let header_line = lines.next().context("rejected: header does not match the Tide export")?;
    let header = parse_csv_line(header_line).context("rejected: header does not match the Tide export")?;
    let headers: Vec<String> = header.iter().map(|h| h.trim().to_string()).collect();
    if headers != HEADER {
        bail!("rejected: header does not match the Tide export");
    }
    let mut rows = Vec::new();
    let mut seen_ids: HashMap<String, u64> = HashMap::new();
    let mut duplicate_ids = 0u64;
    for (offset, line_text) in lines.enumerate() {
        let line = (offset as u64) + 2;
        if line_text.is_empty() {
            continue;
        }
        let Some(rec) = parse_csv_line(line_text) else {
            rows.push(blank_parsed(line));
            continue;
        };
        if rec.len() != HEADER.len() {
            rows.push(blank_parsed(line));
            continue;
        }
        let cell = |i: usize| rec.get(i).unwrap_or("").trim().to_string();
        let tide_id = cell(1);
        if !tide_id.is_empty() {
            let n = seen_ids.entry(tide_id.clone()).or_insert(0);
            *n += 1;
            if *n == 2 {
                duplicate_ids += 1;
            }
        }
        let (london, timestamp) = match parse_london(&cell(0)) {
            Some((london, _utc_date, timestamp)) => (Some(london), Some(timestamp)),
            None => (None, None),
        };
        rows.push(Parsed {
            line,
            tide_id,
            description: cell(2),
            paid_in: cell(6),
            paid_out: cell(7),
            category: cell(8),
            status: cell(10),
            london,
            timestamp,
        });
    }
    if duplicate_ids > 0 {
        bail!("rejected: duplicate Transaction IDs in the file ({duplicate_ids} repeated)");
    }
    Ok(rows)
}

fn classify_pre(
    row: &Parsed,
    id_format_match: bool,
    existing: &Existing,
) -> (Option<&'static str>, Vec<i64>, bool) {
    let _ = (id_format_match, existing);
    if row.tide_id.is_empty() && row.timestamp.is_none() && row.status.is_empty() {
        return (Some("row_malformed"), Vec::new(), false);
    }
    if row.timestamp.is_none() {
        return (Some("date_invalid"), Vec::new(), false);
    }
    if row.tide_id.is_empty() {
        return (Some("id_missing"), Vec::new(), false);
    }
    match status_reason(&row.status) {
        Some(reason) => return (Some(reason), Vec::new(), false),
        None => {}
    }
    if signed_amount(&row.paid_in, &row.paid_out).is_err() {
        let reason = match (money(&row.paid_in), money(&row.paid_out)) {
            (Money::Blank, Money::Blank) => "amount_neither",
            (Money::Cents(_), Money::Cents(_)) => "amount_both",
            _ => "amount_invalid",
        };
        return (Some(reason), Vec::new(), false);
    }
    let london = row.london.expect("timestamp present");
    if id_format_match || !in_june_2026(london) {
        return (None, Vec::new(), false);
    }
    let (amount_cents, is_credit) = match signed_amount(&row.paid_in, &row.paid_out) {
        Ok(v) => v,
        Err(_) => return (Some("amount_invalid"), Vec::new(), false),
    };
    let mut hits = Vec::new();
    let mut partial = false;
    for cand in &existing.rows {
        match match_kind(london, amount_cents, is_credit, &row.description, cand) {
            MatchKind::Full => hits.push(cand.id),
            MatchKind::Partial => partial = true,
            MatchKind::None => {}
        }
    }
    (None, hits, partial)
}

enum MatchKind {
    Full,
    Partial,
    None,
}

fn match_kind(
    london: NaiveDate,
    amount_cents: i64,
    is_credit: bool,
    description: &str,
    cand: &ExistingRow,
) -> MatchKind {
    if !date_hit(london, cand) {
        return MatchKind::None;
    }
    let amount_dir = cand.amount_cents == amount_cents && cand.is_credit == if is_credit { 1 } else { 0 };
    let desc = description_match(description, &cand.description);
    if amount_dir && desc {
        MatchKind::Full
    } else if amount_dir || desc {
        MatchKind::Partial
    } else {
        MatchKind::None
    }
}

fn date_hit(london: NaiveDate, cand: &ExistingRow) -> bool {
    within_one_day(london, cand.london) || within_one_day(london, cand.utc)
}

fn within_one_day(a: NaiveDate, b: NaiveDate) -> bool {
    (a - b).num_days().abs() <= 1
}

fn description_match(a: &str, b: &str) -> bool {
    let a = desc_key(a);
    let b = desc_key(b);
    if a.is_empty() || b.is_empty() {
        return a == b;
    }
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() {
        (a.as_str(), b.as_str())
    } else {
        (b.as_str(), a.as_str())
    };
    long.starts_with(short) && long.as_bytes().get(short.len()) == Some(&b' ')
}

fn desc_key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn status_reason(status: &str) -> Option<&'static str> {
    match status.trim().to_ascii_lowercase().as_str() {
        "settled" | "cleared" => None,
        "pending" => Some("status_pending"),
        "declined" => Some("status_declined"),
        "cancelled" | "canceled" => Some("status_cancelled"),
        _ => Some("status_unknown"),
    }
}

fn signed_amount(paid_in: &str, paid_out: &str) -> Result<(i64, bool), ()> {
    match (money(paid_in), money(paid_out)) {
        (Money::Cents(cents), Money::Blank) => Ok((cents, true)),
        (Money::Blank, Money::Cents(cents)) => Ok((cents, false)),
        _ => Err(()),
    }
}

fn money(raw: &str) -> Money {
    let trimmed = raw.trim().trim_start_matches('£').trim();
    if trimmed.is_empty() {
        return Money::Blank;
    }
    let cleaned: String = trimmed.chars().filter(|c| *c != ',' && *c != ' ').collect();
    if cleaned.starts_with('+') || cleaned.starts_with('-') {
        return Money::Invalid;
    }
    let (whole, frac) = match cleaned.split_once('.') {
        Some((whole, frac)) => (whole, frac),
        None => (cleaned.as_str(), ""),
    };
    if whole.is_empty() || !whole.chars().all(|c| c.is_ascii_digit()) {
        return Money::Invalid;
    }
    if frac.len() > 2 || !frac.chars().all(|c| c.is_ascii_digit()) {
        return Money::Invalid;
    }
    let Some(pounds) = whole.parse::<i64>().ok() else {
        return Money::Invalid;
    };
    let mut pence: i64 = if frac.is_empty() {
        0
    } else {
        match frac.parse::<i64>() {
            Ok(v) => v,
            Err(_) => return Money::Invalid,
        }
    };
    if frac.len() == 1 {
        pence *= 10;
    }
    match pounds.checked_mul(100).and_then(|v| v.checked_add(pence)) {
        Some(cents) => Money::Cents(cents),
        None => Money::Invalid,
    }
}

fn ob_format_match(rows: &[Parsed]) -> bool {
    let ids: Vec<&str> = rows.iter().map(|r| r.tide_id.as_str()).filter(|s| !s.is_empty()).collect();
    !ids.is_empty() && ids.iter().all(|id| is_ob_id(id))
}

fn is_ob_id(id: &str) -> bool {
    id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn id_format_summary(rows: &[Parsed]) -> (BTreeMap<usize, u64>, String) {
    let mut lengths = BTreeMap::new();
    let mut digit = false;
    let mut hex_lower = false;
    let mut hex_upper = false;
    let mut hyphen = false;
    let mut other = false;
    for row in rows {
        if row.tide_id.is_empty() {
            continue;
        }
        *lengths.entry(row.tide_id.len()).or_insert(0) += 1;
        for c in row.tide_id.chars() {
            if c.is_ascii_digit() {
                digit = true;
            } else if matches!(c, 'a'..='f') {
                hex_lower = true;
            } else if matches!(c, 'A'..='F') {
                hex_upper = true;
            } else if c == '-' {
                hyphen = true;
            } else if c.is_ascii_alphabetic() {
                other = true;
            } else {
                other = true;
            }
        }
    }
    let mut parts = Vec::new();
    if digit {
        parts.push("digit");
    }
    if hex_lower {
        parts.push("hex-lower");
    }
    if hex_upper {
        parts.push("hex-upper");
    }
    if hyphen {
        parts.push("hyphen");
    }
    if other {
        parts.push("other");
    }
    if parts.is_empty() {
        parts.push("none");
    }
    (lengths, parts.join(", "))
}

fn in_june_2026(date: NaiveDate) -> bool {
    let start = NaiveDate::from_ymd_opt(2026, 6, 1).expect("date");
    let end = NaiveDate::from_ymd_opt(2026, 6, 30).expect("date");
    date >= start && date <= end
}

fn parse_london(raw: &str) -> Option<(NaiveDate, NaiveDate, i64)> {
    let local = parse_naive(raw.trim())?;
    let utc = london_local_to_utc(local)?;
    Some((local.date(), utc.date_naive(), utc.timestamp()))
}

fn parse_naive(raw: &str) -> Option<NaiveDateTime> {
    const WITH_TIME: &[&str] = &[
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%d/%m/%Y %H:%M:%S",
        "%d/%m/%Y %H:%M",
    ];
    for fmt in WITH_TIME {
        if let Ok(dt) = NaiveDateTime::parse_from_str(raw, fmt) {
            return Some(dt);
        }
    }
    for fmt in ["%Y-%m-%d", "%d/%m/%Y"] {
        if let Ok(date) = NaiveDate::parse_from_str(raw, fmt) {
            return Some(date.and_hms_opt(0, 0, 0)?);
        }
    }
    None
}

fn london_local_to_utc(local: NaiveDateTime) -> Option<DateTime<Utc>> {
    let date = local.date();
    let start = last_sunday(date.year(), 3)?;
    let end = last_sunday(date.year(), 10)?;
    let tod = local.time();
    let one = NaiveTime::from_hms_opt(1, 0, 0)?;
    let two = NaiveTime::from_hms_opt(2, 0, 0)?;
    let offset = if date < start || date > end {
        0
    } else if date > start && date < end {
        3600
    } else if date == start {
        if tod < one {
            0
        } else if tod < two {
            return None;
        } else {
            3600
        }
    } else if tod < two {
        3600
    } else {
        0
    };
    let utc_naive = local - Duration::seconds(offset);
    Some(Utc.from_utc_datetime(&utc_naive))
}

fn last_sunday(year: i32, month: u32) -> Option<NaiveDate> {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)?
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)?
    };
    let last = next.pred_opt()?;
    let back = last.weekday().num_days_from_sunday() as i64;
    Some(last - Duration::days(back))
}

fn dates_of(ts: i64) -> (NaiveDate, NaiveDate) {
    let utc = Utc.timestamp_opt(ts, 0).single().expect("timestamp");
    let utc_date = utc.date_naive();
    let offset = if is_bst(utc) { 3600 } else { 0 };
    let london = (utc + Duration::seconds(offset)).date_naive();
    (london, utc_date)
}

fn is_bst(utc: DateTime<Utc>) -> bool {
    let year = utc.year();
    let Some(start_date) = last_sunday(year, 3) else {
        return false;
    };
    let Some(end_date) = last_sunday(year, 10) else {
        return false;
    };
    let start = Utc.from_utc_datetime(&start_date.and_hms_opt(1, 0, 0).expect("time"));
    let end = Utc.from_utc_datetime(&end_date.and_hms_opt(1, 0, 0).expect("time"));
    utc >= start && utc < end
}

struct Target {
    id: i64,
    currency: String,
    consent_id: Option<i64>,
}

async fn resolve_account(db: &Db, name: &str) -> Result<Target> {
    let mut rows = db
        .conn
        .query(
            "SELECT id, display_name, custom_display_name, currency, consent_id FROM accounts",
            (),
        )
        .await
        .context("reading accounts")?;
    let mut found: Vec<Target> = Vec::new();
    while let Some(row) = rows.next().await? {
        let id: i64 = row.get(0)?;
        let display: String = row.get(1)?;
        let custom: Option<String> = row.get(2)?;
        let currency: String = row.get(3)?;
        let consent_id: Option<i64> = row.get(4)?;
        let custom_match = custom.as_deref().filter(|s| !s.is_empty()) == Some(name);
        if display == name || custom_match {
            found.push(Target {
                id,
                currency,
                consent_id,
            });
        }
    }
    if found.len() != 1 {
        bail!("rejected: account name matched {} accounts", found.len());
    }
    Ok(found.pop().expect("one account"))
}

async fn migration_version(db: &Db) -> Result<i64> {
    let mut rows = db
        .conn
        .query(
            "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success = 1",
            (),
        )
        .await?;
    let row = rows.next().await?.context("migration ledger empty")?;
    Ok(row.get::<i64>(0)?)
}

async fn before_figures(
    db: &Db,
    consent_id: Option<i64>,
    account_id: i64,
) -> Result<(Vec<AccountBefore>, i64, i64, i64, i64)> {
    let mut accounts: Vec<(i64, String, String)> = Vec::new();
    if let Some(cid) = consent_id {
        let mut rows = db
            .conn
            .query(
                "SELECT id, display_name, custom_display_name, currency FROM accounts WHERE consent_id = ?1 ORDER BY id",
                libsql::params![cid],
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let id: i64 = row.get(0)?;
            let display: String = row.get(1)?;
            let custom: Option<String> = row.get(2)?;
            let currency: String = row.get(3)?;
            let label = custom.filter(|s| !s.is_empty()).unwrap_or(display);
            accounts.push((id, label, currency));
        }
    }
    if accounts.is_empty() {
        let mut rows = db
            .conn
            .query(
                "SELECT display_name, custom_display_name, currency FROM accounts WHERE id = ?1",
                libsql::params![account_id],
            )
            .await?;
        let row = rows.next().await?.context("account missing")?;
        let display: String = row.get(0)?;
        let custom: Option<String> = row.get(1)?;
        let currency: String = row.get(2)?;
        let label = custom.filter(|s| !s.is_empty()).unwrap_or(display);
        accounts.push((account_id, label, currency));
    }

    let mut before = Vec::new();
    let mut june_utc = 0i64;
    let mut june_london = 0i64;
    let mut director = 0i64;
    let mut bills = 0i64;
    for (id, label, currency) in accounts {
        let mut rows = db
            .conn
            .query(
                "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN is_pending != 0 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN category_id IS NOT NULL THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN transfer_pair_id IS NOT NULL THEN 1 ELSE 0 END), 0),
                    MIN(timestamp), MAX(timestamp)
                 FROM transactions WHERE account_id = ?1",
                libsql::params![id],
            )
            .await?;
        let row = rows.next().await?.context("account count")?;
        let n: i64 = row.get(0)?;
        let pending: i64 = row.get(1)?;
        let categorised: i64 = row.get(2)?;
        let paired: i64 = row.get(3)?;
        let min_ts: Option<i64> = row.get(4)?;
        let max_ts: Option<i64> = row.get(5)?;
        let earliest = min_ts.map(|ts| dates_of(ts).0.to_string()).unwrap_or_default();
        let latest = max_ts.map(|ts| dates_of(ts).0.to_string()).unwrap_or_default();
        before.push(AccountBefore {
            label,
            currency,
            rows: n,
            earliest,
            latest,
            pending,
            categorised,
            paired,
        });

        let mut ts_rows = db
            .conn
            .query(
                "SELECT timestamp FROM transactions WHERE account_id = ?1",
                libsql::params![id],
            )
            .await?;
        while let Some(ts_row) = ts_rows.next().await? {
            let ts: i64 = ts_row.get(0)?;
            let (london, utc) = dates_of(ts);
            if in_june_2026(utc) {
                june_utc += 1;
            }
            if in_june_2026(london) {
                june_london += 1;
            }
        }

        director += count_where(
            db,
            "SELECT COUNT(*) FROM director_classification WHERE account_id = ?1",
            id,
        )
        .await?;
        bills += count_where(
            db,
            "SELECT COUNT(*) FROM bill_payments WHERE transaction_id IN (SELECT id FROM transactions WHERE account_id = ?1)",
            id,
        )
        .await?;
    }
    Ok((before, june_utc, june_london, director, bills))
}

async fn count_where(db: &Db, sql: &str, account_id: i64) -> Result<i64> {
    let mut rows = db.conn.query(sql, libsql::params![account_id]).await?;
    let row = rows.next().await?.context("count")?;
    Ok(row.get::<i64>(0)?)
}

struct Existing {
    provider_ids: HashSet<String>,
    seen_ids: HashSet<String>,
    rows: Vec<ExistingRow>,
}

async fn load_existing(db: &Db, account_id: i64) -> Result<Existing> {
    let mut provider_ids = HashSet::new();
    let mut rows_out = Vec::new();
    let mut rows = db
        .conn
        .query(
            "SELECT id, provider_txn_id, timestamp, description, amount_cents, is_credit
             FROM transactions WHERE account_id = ?1",
            libsql::params![account_id],
        )
        .await?;
    while let Some(row) = rows.next().await? {
        let id: i64 = row.get(0)?;
        let provider: String = row.get(1)?;
        let ts: i64 = row.get(2)?;
        let description: String = row.get(3)?;
        let amount_cents: i64 = row.get(4)?;
        let is_credit: i64 = row.get(5)?;
        provider_ids.insert(provider);
        let (london, utc) = dates_of(ts);
        rows_out.push(ExistingRow {
            id,
            london,
            utc,
            amount_cents,
            is_credit,
            description,
        });
    }
    let mut seen_ids = HashSet::new();
    let mut seen = db
        .conn
        .query(
            "SELECT truelayer_txn_id FROM transactions_seen WHERE account_id = ?1",
            libsql::params![account_id],
        )
        .await?;
    while let Some(row) = seen.next().await? {
        let id: String = row.get(0)?;
        seen_ids.insert(id);
    }
    Ok(Existing {
        provider_ids,
        seen_ids,
        rows: rows_out,
    })
}

fn pseudo_txn(
    account_id: i64,
    provider_id: &str,
    timestamp: i64,
    description: &str,
    amount_cents: i64,
    currency: &str,
    is_credit: bool,
) -> Transaction {
    Transaction {
        id: 0,
        account_id,
        provider_txn_id: provider_id.to_string(),
        timestamp,
        description: description.to_string(),
        amount_cents,
        currency: currency.to_string(),
        is_credit: if is_credit { 1 } else { 0 },
        is_pending: 0,
        merchant_name: None,
        counterparty_iban: None,
        counterparty_name: None,
        category_id: None,
        notes: None,
        raw_json: None,
        transfer_pair_id: None,
        transfer_unmatchable: 0,
        transfer_await_account_id: None,
        claim_flags: Vec::new(),
        purpose: None,
        created_at: 0,
        updated_at: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Crypto;
    use base64::engine::general_purpose::STANDARD as B64STD;
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    async fn test_db() -> Db {
        let crypto = Crypto::from_b64(&B64STD.encode([9u8; 32])).unwrap();
        let database = libsql::Builder::new_local(":memory:").build().await.unwrap();
        let conn = database.connect().unwrap();
        crate::migrate::run(&conn).await.unwrap();
        Db {
            conn: std::sync::Arc::new(conn),
            crypto,
        }
    }

    fn write_temp(body: &str) -> PathBuf {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("tide-csv-test-{}-{n}.csv", std::process::id()));
        fs::write(&path, body).unwrap();
        path
    }

    fn header_line() -> String {
        HEADER.join(",")
    }

    fn opts(account: &str, commit: bool, review: Option<PathBuf>) -> RunOptions {
        RunOptions {
            account_name: account.to_string(),
            commit,
            dry_run: !commit,
            review_out: review,
            report_out: None,
        }
    }

    async fn seed_transfer_leaves(db: &Db) {
        let cats = db.list_categories().await.unwrap();
        let transfer = cats
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case("Transfer") && c.parent_id.is_none())
            .map(|c| c.id)
            .expect("seeded Transfer parent");
        if !cats.iter().any(|c| c.name == "Between accounts") {
            db.create_category("Between accounts", Some(transfer), None, None)
                .await
                .unwrap();
        }
    }

    fn row(date: &str, id: &str, desc: &str, paid_in: &str, paid_out: &str, category: &str, status: &str) -> String {
        format!(
            "{date},{id},{desc},,,,{paid_in},{paid_out},{category},FasterPaymentOut,{status},",
        )
    }

    #[test]
    fn uk_day_first_and_london_summer_time() {
        let (london, _utc, _) = parse_london("05/06/2026").unwrap();
        assert_eq!(london, NaiveDate::from_ymd_opt(2026, 6, 5).unwrap());
        assert!(parse_london("06/15/2026").is_none());
        let (london, utc, ts) = parse_london("2026-07-01 00:30:00").unwrap();
        assert_eq!(london, NaiveDate::from_ymd_opt(2026, 7, 1).unwrap());
        assert_eq!(utc, NaiveDate::from_ymd_opt(2026, 6, 30).unwrap());
        let (back_london, back_utc) = dates_of(ts);
        assert_eq!(back_london, london);
        assert_eq!(back_utc, utc);
        let (winter, winter_utc, _) = parse_london("2026-01-15 12:00:00").unwrap();
        assert_eq!(winter, winter_utc);
    }

    #[test]
    fn signed_amounts_and_ob_format() {
        assert_eq!(signed_amount("1,234.50", "").unwrap(), (123_450, true));
        assert_eq!(signed_amount("", "2.00").unwrap(), (200, false));
        assert!(signed_amount("1.00", "2.00").is_err());
        assert!(signed_amount("", "").is_err());
        assert!(is_ob_id("0123456789abcdef0123456789abcdef"));
        assert!(!is_ob_id("0123456789abcdef0123456789abcde"));
        assert!(!is_ob_id("0123456789ABCDEF0123456789ABCDEF"));
    }

    #[tokio::test]
    async fn review_row_number_is_the_file_line() {
        let db = test_db().await;
        db.create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let body = format!(
            "{}\r\n{}\r\n",
            header_line(),
            row(
                "19/01/2025 09:00:00",
                "t-pend",
                "Epsilon Payee",
                "",
                "3.00",
                "Fees",
                "Pending"
            ),
        );
        let path = write_temp(&body);
        let report = run(&db, &path, &opts("Tide Current Account", false, None))
            .await
            .unwrap();
        assert_eq!(report.review.len(), 1);
        assert_eq!(report.review[0].line, 2);
        assert_eq!(report.review[0].reason, "status_pending");
    }

    #[tokio::test]
    async fn header_must_match() {
        let db = test_db().await;
        db.create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let path = write_temp("Date,Amount\n01/01/2026,1\n");
        let err = run(&db, &path, &opts("Tide Current Account", true, None))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("header"));
        let n = db
            .list_transactions(None, None, None, None, None, None, None, None, 10, 0)
            .await
            .unwrap();
        assert!(n.is_empty());
    }

    #[tokio::test]
    async fn amounts_status_review_list_and_idempotent_rerun() {
        let db = test_db().await;
        db.create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let body = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            header_line(),
            row("15/01/2025 09:00:00", "t-in", "Alpha Payee", "12.34", "", "Office", "Cleared"),
            row("16/01/2025 09:00:00", "t-out", "Beta Payee", "", "2.00", "Fees", "Settled"),
            row("17/01/2025 09:00:00", "t-both", "Gamma Payee", "1.00", "1.00", "Fees", "Cleared"),
            row("18/01/2025 09:00:00", "t-none", "Delta Payee", "", "", "Fees", "Cleared"),
            row("19/01/2025 09:00:00", "t-pend", "Epsilon Payee", "", "3.00", "Fees", "Pending"),
            row("20/01/2025 09:00:00", "t-dec", "Zeta Payee", "", "4.00", "Fees", "Declined"),
            row("21/01/2025 09:00:00", "t-can", "Eta Payee", "", "5.00", "Fees", "Cancelled"),
            row("22/01/2025 09:00:00", "t-odd", "Theta Payee", "", "6.00", "Fees", "Unknown"),
        );
        let path = write_temp(&body);
        let review_path = std::env::temp_dir().join(format!(
            "tide-review-{}-{}.csv",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let report = run(
            &db,
            &path,
            &opts("Tide Current Account", true, Some(review_path.clone())),
        )
        .await
        .unwrap();
        assert_eq!(report.would_add, 2);
        assert_eq!(report.review.len(), 6);
        let reasons: Vec<_> = report.review.iter().map(|r| r.reason).collect();
        assert!(reasons.contains(&"amount_both"));
        assert!(reasons.contains(&"amount_neither"));
        assert!(reasons.contains(&"status_pending"));
        assert!(reasons.contains(&"status_declined"));
        assert!(reasons.contains(&"status_cancelled"));
        assert!(reasons.contains(&"status_unknown"));
        let review_body = fs::read_to_string(&review_path).unwrap();
        assert!(!review_body.contains("12.34"));
        assert!(!review_body.contains("Alpha"));
        assert!(!review_body.contains("Gamma"));
        assert!(review_body.contains("amount_both"));
        let stored = db
            .list_transactions(None, None, None, None, None, None, None, None, 10, 0)
            .await
            .unwrap();
        assert_eq!(stored.len(), 2);
        let credit = stored.iter().find(|t| t.is_credit == 1).unwrap();
        let debit = stored.iter().find(|t| t.is_credit == 0).unwrap();
        assert_eq!(credit.amount_cents, 1234);
        assert_eq!(debit.amount_cents, 200);
        assert!(credit.provider_txn_id.starts_with(BATCH_PREFIX));
        assert!(!credit.provider_txn_id.starts_with("csv:"));
        assert!(!is_ob_id(&credit.provider_txn_id));
        let raw = credit.raw_json.as_deref().unwrap();
        assert!(raw.contains("Office"));
        assert!(credit.notes.is_none());
        assert!(credit.category_id.is_none());
        assert_eq!(credit.currency, "GBP");

        let again = run(&db, &path, &opts("Tide Current Account", true, None))
            .await
            .unwrap();
        assert_eq!(again.would_add, 0);
        assert_eq!(again.skipped_already_imported, 2);
        let stored_again = db
            .list_transactions(None, None, None, None, None, None, None, None, 10, 0)
            .await
            .unwrap();
        assert_eq!(stored_again.len(), 2);
    }

    #[tokio::test]
    async fn june_overlap_same_day_pair_and_bill_untouched() {
        let db = test_db().await;
        let tide = db
            .create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let smile = db
            .create_manual_account("Smile", "current", None)
            .await
            .unwrap();
        let (london, _, ts) = parse_london("2026-06-15 12:00:00").unwrap();
        assert!(in_june_2026(london));
        db.upsert_transaction(
            tide.id,
            "0123456789abcdef0123456789abcdef",
            ts,
            "Alpha Ltd",
            1000,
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
            tide.id,
            "11111111111111111111111111111111",
            ts,
            "Beta Ltd",
            2000,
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
            tide.id,
            "22222222222222222222222222222222",
            ts,
            "Beta Ltd",
            2000,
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
        let outside = parse_london("2026-07-15 12:00:00").unwrap().2;
        db.upsert_transaction(
            tide.id,
            "aaaaaaaabbbbbbbbccccccccdddddddd",
            outside,
            "Alpha Ltd",
            1000,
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
        let smile_ts = parse_london("2025-03-01 12:00:00").unwrap().2;
        db.upsert_transaction(
            smile.id,
            "smile-leg",
            smile_ts,
            "Move",
            5000,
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
        seed_transfer_leaves(&db).await;
        let next = parse_london("2026-06-20 12:00:00").unwrap().2;
        let bill_id = db
            .create_bill(
                "Rent",
                1000,
                1000,
                "GBP",
                "monthly",
                Some(next),
                Some("Alpha Ltd"),
                None,
                Some(tide.id),
                false,
            )
            .await
            .unwrap();
        db.conn
            .execute(
                "UPDATE bills SET last_paid_date = ?1 WHERE id = ?2",
                libsql::params![next, bill_id],
            )
            .await
            .unwrap();

        let ob = "0123456789abcdef0123456789abcde0";
        assert!(is_ob_id(ob));
        let body = format!(
            "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
            header_line(),
            row("15/06/2026 12:00:00", "tide-1", "Alpha Ltd", "", "10.00", "Office", "Cleared"),
            row("15/06/2026 12:00:00", "tide-2", "Alpha Ltd", "", "10.00", "Office", "Cleared"),
            row("15/06/2026 12:00:00", "tide-3", "Other Shop", "", "10.00", "Office", "Cleared"),
            row("15/06/2026 12:00:00", "tide-7", "Beta Ltd", "", "20.00", "Office", "Cleared"),
            row("10/06/2026 12:00:00", "tide-4", "Brand New", "", "8.00", "Income", "Cleared"),
            row("15/07/2026 12:00:00", "tide-5", "Alpha Ltd", "", "10.00", "Office", "Cleared"),
            row("01/03/2025 12:00:00", "tide-6", "Move", "", "50.00", "Transfers", "Cleared"),
        );
        let path = write_temp(&body);
        let report = run(&db, &path, &opts("Tide Current Account", false, None))
            .await
            .unwrap();
        assert!(!report.id_format_match);
        assert!(!report.committed);
        assert_eq!(report.skipped_open_banking, 0);
        let unchanged = db
            .list_transactions(Some(&[tide.id]), None, None, None, None, None, None, None, 20, 0)
            .await
            .unwrap();
        assert_eq!(unchanged.len(), 4);

        let report = run(&db, &path, &opts("Tide Current Account", true, None))
            .await
            .unwrap();
        assert_eq!(report.june_rows, 5);
        assert_eq!(report.skipped_open_banking, 0);
        let reasons: Vec<_> = report.review.iter().map(|r| r.reason).collect();
        assert_eq!(reasons.iter().filter(|r| **r == "shared_candidate").count(), 2);
        assert!(reasons.contains(&"partial_match"));
        assert!(reasons.contains(&"ambiguous_match"));
        assert_eq!(report.would_add, 3);
        let added = db
            .list_transactions(Some(&[tide.id]), None, None, None, None, None, None, None, 20, 0)
            .await
            .unwrap();
        let new_rows: Vec<_> = added
            .iter()
            .filter(|t| t.provider_txn_id.starts_with(BATCH_PREFIX))
            .collect();
        assert!(new_rows.iter().any(|t| t.description == "Brand New"));
        assert!(new_rows.iter().any(|t| t.description == "Alpha Ltd" && !in_june_2026(dates_of(t.timestamp).0)));
        assert_eq!(
            new_rows.iter().filter(|t| t.description == "Alpha Ltd" && in_june_2026(dates_of(t.timestamp).0)).count(),
            0
        );
        let move_row = new_rows.iter().find(|t| t.description == "Move").unwrap();
        assert!(move_row.transfer_pair_id.is_some());
        assert_eq!(report.pairs_created, 1);
        let mut bill_rows = db
            .conn
            .query(
                "SELECT last_paid_date, next_expected_date FROM bills WHERE id = ?1",
                libsql::params![bill_id],
            )
            .await
            .unwrap();
        let bill = bill_rows.next().await.unwrap().unwrap();
        let last_paid: Option<i64> = bill.get(0).unwrap();
        let next_expected: Option<i64> = bill.get(1).unwrap();
        assert_eq!(last_paid, Some(next));
        assert_eq!(next_expected, Some(next));

        let same_day = format!(
            "{}\n{}\n{}\n",
            header_line(),
            row("02/02/2025 10:00:00", "dup-a", "Same Shop", "", "7.00", "Office", "Cleared"),
            row("02/02/2025 10:00:00", "dup-b", "Same Shop", "", "7.00", "Office", "Cleared"),
        );
        let path = write_temp(&same_day);
        let report = run(&db, &path, &opts("Tide Current Account", true, None))
            .await
            .unwrap();
        assert_eq!(report.would_add, 2);
        assert!(report.review.is_empty());
    }

    #[tokio::test]
    async fn open_banking_id_match_skips_and_duplicate_ids_reject() {
        let db = test_db().await;
        let tide = db
            .create_manual_account("Tide Current Account", "business_current", None)
            .await
            .unwrap();
        let ob = "0123456789abcdef0123456789abcdef";
        let ts = parse_london("2025-02-02 10:00:00").unwrap().2;
        db.upsert_transaction(
            tide.id,
            ob,
            ts,
            "Kept",
            100,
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
        let body = format!(
            "{}\n{}\n",
            header_line(),
            row("02/02/2025 10:00:00", ob, "Kept", "", "1.00", "Office", "Cleared"),
        );
        let path = write_temp(&body);
        let report = run(&db, &path, &opts("Tide Current Account", true, None))
            .await
            .unwrap();
        assert!(report.id_format_match);
        assert_eq!(report.skipped_open_banking, 1);
        assert_eq!(report.would_add, 0);
        let dup = format!(
            "{}\n{}\n{}\n",
            header_line(),
            row("02/02/2025 10:00:00", "same-id", "One", "", "1.00", "Office", "Cleared"),
            row("03/02/2025 10:00:00", "same-id", "Two", "", "2.00", "Office", "Cleared"),
        );
        let path = write_temp(&dup);
        let err = run(&db, &path, &opts("Tide Current Account", true, None))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("duplicate"));
    }
}
