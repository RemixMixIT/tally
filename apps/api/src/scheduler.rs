//! Background scheduler that periodically iterates enabled consents and runs the importer.
//!
//! Default schedule: four times a day at minute 7 (00:07, 06:07, 12:07, 18:07).
//! UK Open Banking caps unattended AIS at about 4 calls/day per endpoint unless
//! the user's IP is sent as `X-PSU-IP`. The old hourly cron exhausted Tide's
//! quota by mid-morning, after which transaction fetches 429'd and were stored
//! as a successful empty sync.
//! Configurable via `TALLY_SYNC_CRON` env var (5- or 6-field cron expression).

use crate::importer::Importer;
use crate::AppState;
use anyhow::Result;
use chrono::{TimeZone, Utc};
use std::sync::Arc;
use tokio_cron_scheduler::{Job, JobScheduler};
use tracing::{error, info, warn};

pub async fn start_scheduler(state: Arc<AppState>) -> Result<JobScheduler> {
    let sched = JobScheduler::new().await?;

    let cron_expr =
        std::env::var("TALLY_SYNC_CRON").unwrap_or_else(|_| "0 7 0,6,12,18 * * *".to_string()); // 4× daily at :07

    let state_clone = state.clone();
    let job = Job::new_async(cron_expr.as_str(), move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            run_all_consents(state).await;
        })
    })?;

    sched.add(job).await?;

    // Reminders: hourly check for due/unticked reminders + period rollover.
    let state_clone = state.clone();
    let reminders_job = Job::new_async("0 15 * * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            check_reminders(state).await;
        })
    })?;
    sched.add(reminders_job).await?;

    // Direct debits due soon: daily Telegram digest at 08:00.
    let state_clone = state.clone();
    let bills_job = Job::new_async("0 0 8 * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            notify_due_bills(state).await;
        })
    })?;
    sched.add(bills_job).await?;

    // Batty valuation CSV (rclone-copied onto /app/inbound). Cadence is twice daily
    // on Batty; poll every 15 minutes so a 06:45 / 14:20 copy is picked up quickly.
    let state_clone = state.clone();
    let feed_job = Job::new_async("0 5,20,35,50 * * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            crate::valuation_feed::run_scheduled(&state.db).await;
        })
    })?;
    sched.add(feed_job).await?;

    // Vanquis PDFs copied onto /app/inbound/vanquis by host rclone
    // (Dropbox drop folder; OneDrive archive after import).
    let state_clone = state.clone();
    let vanquis_job = Job::new_async("0 8,23,38,53 * * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            crate::vanquis::run_scheduled(&state.db).await;
        })
    })?;
    sched.add(vanquis_job).await?;

    // Capital on Tap PDFs copied onto /app/inbound/capital-on-tap by host rclone
    // (Dropbox drop folder; OneDrive archive after import).
    let state_clone = state.clone();
    let cot_job = Job::new_async("0 9,24,39,54 * * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            crate::capital_on_tap::run_scheduled(&state.db).await;
        })
    })?;
    sched.add(cot_job).await?;

    // Receipt intake stays off unless TALLY_IMMICH_RECEIPTS=1. Every 2 minutes is inside
    // the five-minute REQ-001 window. The job is not registered while the adapter is off.
    if crate::receipt::immich_receipts_enabled() {
        let state_clone = state.clone();
        let receipt_cron = std::env::var("TALLY_RECEIPT_POLL_CRON")
            .unwrap_or_else(|_| "0 */2 * * * *".to_string());
        let receipt_job = Job::new_async(receipt_cron.as_str(), move |_uuid, _l| {
            let state = state_clone.clone();
            Box::pin(async move {
                if let Err(e) = crate::receipt::poll_immich(&state.db).await {
                    error!("immich receipt poll failed: {e:#}");
                }
            })
        })?;
        sched.add(receipt_job).await?;
        info!(cron = %receipt_cron, "immich receipt poller enabled");
    } else {
        info!("immich receipt poller off (TALLY_IMMICH_RECEIPTS is not 1)");
    }

    // Business Outlook intake ships off until B17 turns the flags on.
    if crate::outlook_adapter::adapter_enabled() {
        let adapter_cron =
            std::env::var("TALLY_OUTLOOK_POLL_CRON").unwrap_or_else(|_| "0 */5 * * * *".to_string());
        let state_clone = state.clone();
        let adapter_job = Job::new_async(adapter_cron.as_str(), move |_uuid, _l| {
            let state = state_clone.clone();
            Box::pin(async move {
                let report = crate::outlook_adapter::poll_once().await;
                crate::intake_consumer::record_adapter_status(&state.db, &report).await;
                if report.failed {
                    warn!(skipped = report.skipped, failed = report.failed, reason = %report.reason, submitted = report.submitted, "outlook adapter poll failed");
                } else {
                    info!(skipped = report.skipped, reason = %report.reason, submitted = report.submitted, "outlook adapter poll");
                }
            })
        })?;
        sched.add(adapter_job).await?;
        info!(cron = %adapter_cron, "outlook intake adapter enabled");
    } else {
        info!("outlook intake adapter off (TALLY_OUTLOOK_ADAPTER is not 1)");
    }
    if crate::intake_consumer::consumer_enabled() {
        let state_clone = state.clone();
        let intake_cron = crate::intake_consumer::poll_cron();
        let intake_job = Job::new_async(intake_cron.as_str(), move |_uuid, _l| {
            let state = state_clone.clone();
            Box::pin(async move {
                let report = crate::intake_consumer::poll_once(&state.db).await;
                crate::intake_consumer::record_consumer_status(&state.db, &report).await;
                if report.failed {
                    warn!(skipped = report.skipped, failed = report.failed, reason = %report.reason, "tally intake consumer poll failed");
                } else {
                    info!(skipped = report.skipped, reason = %report.reason, "tally intake consumer poll");
                }
            })
        })?;
        sched.add(intake_job).await?;
        info!(cron = %intake_cron, "tally intake consumer enabled");
    } else {
        info!("tally intake consumer off (TALLY_INTAKE_CONSUMER is not 1)");
    }

    // Link a pending photo, email, or manual account receipt when the debit
    // is already in Tally. This does not insert a transaction and does not
    // change the importers. Already matched receipts are left as they are.
    let state_clone = state.clone();
    let manual_match_job = Job::new_async("0 */2 * * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            if let Err(e) = state.db.link_arrived_account_expenses().await {
                error!("pending receipt match failed: {e:#}");
            }
        })
    })?;
    sched.add(manual_match_job).await?;

    // Nightly hash-chain check. UTC, after the 03:20 volume backup. A break is
    // recorded on settings and logged; the chain itself is not extended.
    let state_clone = state.clone();
    let chain_job = Job::new_async("0 40 3 * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            if let Err(e) = crate::audit_chain::check_and_record(&state.db.conn).await {
                error!("audit chain check failed: {e:#}");
            }
        })
    })?;
    sched.add(chain_job).await?;

    // Filing results land in the outbox. Read them within a minute.
    let state_clone = state.clone();
    let filing_job = Job::new_async("0 * * * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            crate::filing::poll(&state.db).await;
        })
    })?;
    sched.add(filing_job).await?;

    // Net worth: record the daily history row at 08:10 (after the morning quote refresh
    // traffic; upsert-by-day so timing is not critical).
    let state_clone = state.clone();
    let networth_job = Job::new_async("0 10 8 * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            crate::networth::record_daily_snapshot(state).await;
        })
    })?;
    sched.add(networth_job).await?;

    // Bank consents: daily 08:20 check for links about to hit the PSD2 90-day wall. Re-linking
    // has to happen before they lapse — afterwards there is a gap in the transaction history
    // no sync can backfill.
    let state_clone = state.clone();
    let consent_expiry_job = Job::new_async("0 20 8 * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            warn_expiring_consents(state).await;
        })
    })?;
    sched.add(consent_expiry_job).await?;

    // Safe-to-spend: daily morning Telegram ping at 07:00 (only once the user has configured it).
    let state_clone = state.clone();
    let sts_job = Job::new_async("0 0 7 * * *", move |_uuid, _l| {
        let state = state_clone.clone();
        Box::pin(async move {
            notify_safe_to_spend(state).await;
        })
    })?;
    sched.add(sts_job).await?;

    sched.start().await?;
    info!(cron = %cron_expr, "scheduler started");

    let startup_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(8)).await;
        crate::valuation_feed::run_scheduled(&startup_state.db).await;
        crate::vanquis::run_scheduled(&startup_state.db).await;
        crate::capital_on_tap::run_scheduled(&startup_state.db).await;
        if crate::receipt::immich_receipts_enabled() {
            if let Err(e) = crate::receipt::poll_immich(&startup_state.db).await {
                error!("startup immich receipt poll failed: {e:#}");
            }
        }
        if crate::outlook_adapter::adapter_enabled() {
            let report = crate::outlook_adapter::poll_once().await;
            crate::intake_consumer::record_adapter_status(&startup_state.db, &report).await;
            if report.failed {
                warn!(skipped = report.skipped, failed = report.failed, reason = %report.reason, submitted = report.submitted, "startup outlook adapter poll failed");
            } else {
                info!(skipped = report.skipped, reason = %report.reason, submitted = report.submitted, "startup outlook adapter poll");
            }
        }
        if crate::intake_consumer::consumer_enabled() {
            let report = crate::intake_consumer::poll_once(&startup_state.db).await;
            crate::intake_consumer::record_consumer_status(&startup_state.db, &report).await;
            if report.failed {
                warn!(skipped = report.skipped, failed = report.failed, reason = %report.reason, "startup tally intake consumer poll failed");
            } else {
                info!(skipped = report.skipped, reason = %report.reason, "startup tally intake consumer poll");
            }
        }
        if let Err(e) = startup_state.db.link_arrived_account_expenses().await {
            error!("startup pending receipt match failed: {e:#}");
        }
        crate::filing::poll(&startup_state.db).await;
    });
    Ok(sched)
}

/// Hourly: ping reminders that are due-and-unticked, then roll elapsed periods forward.
pub async fn check_reminders(state: Arc<AppState>) {
    let now = Utc::now().timestamp();

    match state.db.reminders_to_notify(now).await {
        Ok(rs) => {
            for r in rs {
                let text = format!("⏰ *Reminder:* {} — due {}", r.title, fmt_day(r.due_at));
                state.notifier.send_telegram_text(&text, false).await;
                let _ = state.db.mark_reminder_notified(r.id, now).await;
            }
        }
        Err(e) => error!("reminders_to_notify failed: {e:#}"),
    }

    match state.db.reminders_to_roll(now).await {
        Ok(rs) => {
            for r in rs {
                // Advance the deadline until it's in the future (handles long-dormant reminders).
                let mut due =
                    crate::recurrence::next_occurrence(&r.freq, r.every_n, r.anchor_day, r.due_at);
                while due <= now {
                    due = crate::recurrence::next_occurrence(&r.freq, r.every_n, r.anchor_day, due);
                }
                let _ = state.db.roll_reminder(r.id, due).await;
            }
        }
        Err(e) => error!("reminders_to_roll failed: {e:#}"),
    }
}

fn fmt_day(ts: i64) -> String {
    Utc.timestamp_opt(ts, 0)
        .single()
        .map(|d| d.format("%a %e %b").to_string())
        .unwrap_or_default()
}

/// Daily: Telegram digest of direct debits / bills due in the next few days.
pub async fn notify_due_bills(state: Arc<AppState>) {
    let days = 5;
    let bills = match state.db.list_bills_due_within(days).await {
        Ok(b) => b,
        Err(e) => {
            error!("notify_due_bills: {e:#}");
            return;
        }
    };
    if bills.is_empty() {
        return;
    }
    let mut lines = vec![format!("💸 *Direct debits due in {days} days:*")];
    for b in bills {
        let when = b.next_expected_date.map(fmt_day).unwrap_or_default();
        let amt = if b.expected_amount_max_cents > 0 {
            format!(" ~£{:.2}", b.expected_amount_max_cents as f64 / 100.0)
        } else {
            String::new()
        };
        lines.push(format!("• {}{} ({})", b.name, amt, when));
    }
    state
        .notifier
        .send_telegram_text(&lines.join("\n"), false)
        .await;
}

/// Daily: a one-line "how much is safe to spend today" Telegram ping. Silent if not configured.
pub async fn notify_safe_to_spend(state: Arc<AppState>) {
    let snapshot = match crate::routes::api::safe_to_spend::compute(&state).await {
        Ok(v) => v,
        Err(e) => {
            error!("notify_safe_to_spend: {e:#}");
            return;
        }
    };
    // Don't nag until the user has set payday/floors.
    if !snapshot.get("configured").and_then(|b| b.as_bool()).unwrap_or(false) {
        return;
    }
    let cents = |k: &str| snapshot.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
    let days = snapshot.get("daysLeft").and_then(|v| v.as_i64()).unwrap_or(0);
    let money = |c: i64| {
        format!(
            "{}£{:.2}",
            if c < 0 { "−" } else { "" },
            (c.abs() as f64) / 100.0
        )
    };
    let text = format!(
        "☀️ *Safe to spend today:* {}\n{}/day · {} day{} to payday",
        money(cents("safeTodayCents")),
        money(cents("safePerDayCents")),
        days,
        if days == 1 { "" } else { "s" }
    );
    state.notifier.send_telegram_text(&text, false).await;
}

/// Days before a consent lapses that we nudge. Under PSD2 a bank consent lasts 90 days and
/// then simply stops working; the only cure is the user re-authenticating at the bank, so the
/// warning has to arrive while there is still time to act on it.
const CONSENT_WARN_DAYS: [i64; 4] = [7, 3, 1, 0];

pub async fn warn_expiring_consents(state: Arc<AppState>) {
    let consents = match state.db.list_enabled_consents().await {
        Ok(c) => c,
        Err(e) => {
            error!("consent expiry check: failed to list consents: {e:#}");
            return;
        }
    };
    let now = Utc::now().timestamp();
    for c in consents {
        let Some(expires_at) = c.consent_expires_at else {
            continue;
        };
        // Already lapsed — the importer flags those as `reauth` and nags separately.
        if expires_at <= now {
            continue;
        }
        let days_left = (expires_at - now) / 86_400;
        if !CONSENT_WARN_DAYS.contains(&days_left) {
            continue;
        }
        let when = if days_left == 0 {
            "today".to_string()
        } else if days_left == 1 {
            "tomorrow".to_string()
        } else {
            format!("in {days_left} days")
        };
        let text = format!(
            "🔗 *Bank link expiring* — {} lapses {}\n\nRe-link it on the Banks page before then to avoid a gap in your transactions.",
            c.nickname, when
        );
        state.notifier.send_telegram_text(&text, false).await;
        info!(consent = %c.nickname, days_left, "consent expiry warning sent");
    }
}

pub async fn run_all_consents(state: Arc<AppState>) {
    let consents = match state.db.list_enabled_consents().await {
        Ok(c) => c,
        Err(e) => {
            error!("scheduler: failed to list consents: {e:#}");
            return;
        }
    };
    info!("scheduled tick — syncing {} consent(s)", consents.len());

    let importer = Importer {
        db: state.db.clone(),
        tl: state.tl.clone(),
        notifier: state.notifier.clone(),
        ai: state.ai.clone(),
    };

    for consent in consents {
        // A consent flagged `reauth` has a dead grant: TrueLayer answers invalid_grant to
        // every call until the user re-links. Retrying it hourly only burns requests, so the
        // scheduler leaves it alone — the "Sync now" button still forces an attempt.
        if consent.last_sync_status.as_deref() == Some("reauth") {
            info!(consent = %consent.nickname, "skipping — needs re-linking");
            continue;
        }
        match importer.sync_consent(&consent).await {
            Ok(r) => info!(
                consent = %consent.nickname,
                imported = r.transactions_imported,
                "consent sync ok"
            ),
            Err(e) => error!(consent = %consent.nickname, "consent sync failed: {e:#}"),
        }
    }
    if let Err(e) = state.db.link_arrived_account_expenses().await {
        error!("pending receipt match after sync failed: {e:#}");
    }
}
