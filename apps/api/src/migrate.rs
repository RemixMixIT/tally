//! Schema migrations for the libsql backend, replacing `sqlx::migrate!`.
//!
//! Version-presence only: a migration is applied iff its version is absent from the
//! `_sqlx_migrations` ledger with `success = 1`. Checksums are intentionally NEVER compared —
//! that structurally eliminates the historical "migration N was previously applied but has
//! been modified" crash class. The ledger keeps a schema compatible with sqlx's, so a database
//! already migrated by the old sqlx path (e.g. the production Pi) reports every
//! version applied and re-runs nothing.

use anyhow::{Context, Result};
use libsql::Connection;

struct Migration {
    version: i64,
    name: &'static str,
    sql: &'static str,
}

/// All migrations, embedded in the binary so the container needs no migrations directory.
const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "init",
        sql: include_str!("../migrations/0001_init.sql"),
    },
    Migration {
        version: 2,
        name: "full_features",
        sql: include_str!("../migrations/0002_full_features.sql"),
    },
    Migration {
        version: 3,
        name: "auth",
        sql: include_str!("../migrations/0003_auth.sql"),
    },
    Migration {
        version: 4,
        name: "ai_settings",
        sql: include_str!("../migrations/0004_ai_settings.sql"),
    },
    Migration {
        version: 5,
        name: "holdings",
        sql: include_str!("../migrations/0005_holdings.sql"),
    },
    Migration {
        version: 6,
        name: "balances_renames",
        sql: include_str!("../migrations/0006_balances_renames.sql"),
    },
    Migration {
        version: 7,
        name: "oauth",
        sql: include_str!("../migrations/0007_oauth.sql"),
    },
    Migration {
        version: 8,
        name: "drop_legacy_auth",
        sql: include_str!("../migrations/0008_drop_legacy_auth.sql"),
    },
    Migration {
        version: 9,
        name: "drop_api_tokens",
        sql: include_str!("../migrations/0009_drop_api_tokens.sql"),
    },
    Migration {
        version: 10,
        name: "reminders",
        sql: include_str!("../migrations/0010_reminders.sql"),
    },
    Migration {
        version: 11,
        name: "watchlist",
        sql: include_str!("../migrations/0011_watchlist.sql"),
    },
    Migration {
        version: 12,
        name: "drop_watchlist",
        sql: include_str!("../migrations/0012_drop_watchlist.sql"),
    },
    Migration {
        version: 13,
        name: "manual_accounts",
        sql: include_str!("../migrations/0013_manual_accounts.sql"),
    },
    Migration {
        version: 14,
        name: "financial_items",
        sql: include_str!("../migrations/0014_financial_items.sql"),
    },
    Migration {
        version: 15,
        name: "mortgage_property_index",
        sql: include_str!("../migrations/0015_mortgage_property_index.sql"),
    },
    Migration {
        version: 16,
        name: "transfer_pairs",
        sql: include_str!("../migrations/0016_transfer_pairs.sql"),
    },
    Migration {
        version: 17,
        name: "transfer_unmatchable",
        sql: include_str!("../migrations/0017_transfer_unmatchable.sql"),
    },
    Migration {
        version: 18,
        name: "transfer_await",
        sql: include_str!("../migrations/0018_transfer_await.sql"),
    },
    Migration {
        version: 19,
        name: "bill_account_funding",
        sql: include_str!("../migrations/0019_bill_account_funding.sql"),
    },
    Migration {
        version: 20,
        name: "package_b",
        sql: include_str!("../migrations/0020_package_b.sql"),
    },
    Migration {
        version: 21,
        name: "claim_flags",
        sql: include_str!("../migrations/0021_claim_flags.sql"),
    },
    Migration {
        version: 22,
        name: "package_c",
        sql: include_str!("../migrations/0022_package_c.sql"),
    },
    Migration {
        version: 23,
        name: "claim_packs",
        sql: include_str!("../migrations/0023_claim_packs.sql"),
    },
    Migration {
        version: 24,
        name: "manual_receipt_details",
        sql: include_str!("../migrations/0024_manual_receipt_details.sql"),
    },
    Migration {
        version: 25,
        name: "pre_v1_data_model",
        sql: include_str!("../migrations/0025_pre_v1_data_model.sql"),
    },
    Migration {
        version: 26,
        name: "claim_choice",
        sql: include_str!("../migrations/0026_claim_choice.sql"),
    },
    Migration {
        version: 27,
        name: "purpose",
        sql: include_str!("../migrations/0027_purpose.sql"),
    },
    Migration {
        version: 28,
        name: "user_role",
        sql: include_str!("../migrations/0028_user_role.sql"),
    },
    Migration {
        version: 29,
        name: "document_model",
        sql: include_str!("../migrations/0029_document_model.sql"),
    },
    Migration {
        version: 30,
        name: "document_carried",
        sql: include_str!("../migrations/0030_document_carried.sql"),
    },    Migration {
        version: 31,
        name: "planning",
        sql: include_str!("../migrations/0031_planning.sql"),
    },
    Migration {
        version: 32,
        name: "balance_snapshots",
        sql: include_str!("../migrations/0032_balance_snapshots.sql"),
    },
    Migration {
        version: 33,
        name: "floor_overflow",
        sql: include_str!("../migrations/0033_floor_overflow.sql"),
    },
    Migration {
        version: 34,
        name: "mcp_views",
        sql: include_str!("../migrations/0034_mcp_views.sql"),
    },
    Migration {
        version: 35,
        name: "fx_holdings_view",
        sql: include_str!("../migrations/0035_fx_holdings_view.sql"),
    },
    Migration {
        version: 36,
        name: "retirement_plan",
        sql: include_str!("../migrations/0036_retirement.sql"),
    },
    Migration {
        version: 37,
        name: "net_worth_history",
        sql: include_str!("../migrations/0037_net_worth_history.sql"),
    },
];

#[cfg(test)]
const PACKAGE_B_DOWN_SQL: &str = include_str!("../migrations/down/0020_package_b.sql");
#[cfg(test)]
const CLAIM_FLAGS_DOWN_SQL: &str = include_str!("../migrations/down/0021_claim_flags.sql");
#[cfg(test)]
const PACKAGE_C_DOWN_SQL: &str = include_str!("../migrations/down/0022_package_c.sql");
#[cfg(test)]
const CLAIM_PACKS_DOWN_SQL: &str = include_str!("../migrations/down/0023_claim_packs.sql");
#[cfg(test)]
const MANUAL_DETAILS_DOWN_SQL: &str =
    include_str!("../migrations/down/0024_manual_receipt_details.sql");
#[cfg(test)]
const PRE_V1_DOWN_SQL: &str = include_str!("../migrations/down/0025_pre_v1_data_model.sql");
#[cfg(test)]
const CLAIM_CHOICE_DOWN_SQL: &str = include_str!("../migrations/down/0026_claim_choice.sql");
#[cfg(test)]
const PURPOSE_DOWN_SQL: &str = include_str!("../migrations/down/0027_purpose.sql");
#[cfg(test)]
const USER_ROLE_DOWN_SQL: &str = include_str!("../migrations/down/0028_user_role.sql");
#[cfg(test)]
const DOCUMENT_MODEL_DOWN_SQL: &str = include_str!("../migrations/down/0029_document_model.sql");
#[cfg(test)]
const DOCUMENT_CARRIED_DOWN_SQL: &str = include_str!("../migrations/down/0030_document_carried.sql");
#[cfg(test)]
const PLANNING_DOWN_SQL: &str = include_str!("../migrations/down/0031_planning.sql");
#[cfg(test)]
const BALANCE_SNAPSHOTS_DOWN_SQL: &str = include_str!("../migrations/down/0032_balance_snapshots.sql");
#[cfg(test)]
const FLOOR_OVERFLOW_DOWN_SQL: &str = include_str!("../migrations/down/0033_floor_overflow.sql");
#[cfg(test)]
const MCP_VIEWS_DOWN_SQL: &str = include_str!("../migrations/down/0034_mcp_views.sql");
#[cfg(test)]
const FX_HOLDINGS_DOWN_SQL: &str = include_str!("../migrations/down/0035_fx_holdings_view.sql");
#[cfg(test)]
const RETIREMENT_PLAN_DOWN_SQL: &str = include_str!("../migrations/down/0036_retirement.sql");
#[cfg(test)]
const NET_WORTH_DOWN_SQL: &str = include_str!("../migrations/down/0037_net_worth_history.sql");

const LEDGER_DDL: &str = "CREATE TABLE IF NOT EXISTS _sqlx_migrations (
    version BIGINT PRIMARY KEY,
    description TEXT NOT NULL,
    installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    success BOOLEAN NOT NULL,
    checksum BLOB NOT NULL,
    execution_time BIGINT NOT NULL
);";

/// Apply every embedded migration whose version is not yet recorded as successful.
pub async fn run(conn: &Connection) -> Result<()> {
    conn.execute_batch(LEDGER_DDL)
        .await
        .context("create _sqlx_migrations ledger")?;

    let mut applied = std::collections::HashSet::new();
    let mut rows = conn
        .query("SELECT version FROM _sqlx_migrations WHERE success = 1", ())
        .await
        .context("read migration ledger")?;
    while let Some(row) = rows.next().await? {
        applied.insert(row.get::<i64>(0)?);
    }

    let pending: Vec<&Migration> = MIGRATIONS
        .iter()
        .filter(|m| !applied.contains(&m.version))
        .collect();
    if pending.is_empty() {
        tracing::info!("migrations: up to date ({} applied)", applied.len());
        return Ok(());
    }

    // PRAGMA foreign_keys is a no-op inside a transaction, so toggle it here in autocommit.
    // Migrations that rebuild tables can transiently violate FKs; the app connection runs FK-on.
    conn.execute_batch("PRAGMA foreign_keys=OFF;").await.ok();

    for m in pending {
        tracing::info!("migrations: applying {} ({})", m.version, m.name);
        let tx = conn.transaction().await.context("begin migration tx")?;
        tx.execute_batch(m.sql)
            .await
            .with_context(|| format!("migration {} ({}) failed", m.version, m.name))?;
        tx.execute(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
             VALUES (?1, ?2, 1, ?3, 0)",
            libsql::params![m.version, m.name, Vec::<u8>::new()],
        )
        .await
        .context("record migration in ledger")?;
        tx.commit().await.context("commit migration tx")?;
    }

    conn.execute_batch("PRAGMA foreign_keys=ON;").await.ok();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsql::Builder;

    async fn mem() -> Connection {
        let db = Builder::new_local(":memory:").build().await.unwrap();
        db.connect().unwrap()
    }

    async fn applied_versions(conn: &Connection) -> Vec<i64> {
        let mut rows = conn
            .query(
                "SELECT version FROM _sqlx_migrations WHERE success=1 ORDER BY version",
                (),
            )
            .await
            .unwrap();
        let mut v = Vec::new();
        while let Some(r) = rows.next().await.unwrap() {
            v.push(r.get::<i64>(0).unwrap());
        }
        v
    }

    async fn table_exists(conn: &Connection, name: &str) -> bool {
        let mut rows = conn
            .query(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name = ?1",
                libsql::params![name],
            )
            .await
            .unwrap();
        rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap() == 1
    }

    async fn column_exists(conn: &Connection, table: &str, column: &str) -> bool {
        let mut rows = conn
            .query(&format!("PRAGMA table_info({table})"), ())
            .await
            .unwrap();
        while let Some(row) = rows.next().await.unwrap() {
            let name: String = row.get(1).unwrap();
            if name == column {
                return true;
            }
        }
        false
    }

    async fn app_table_count(conn: &Connection) -> i64 {
        let mut rows = conn
            .query(
                "SELECT count(*) FROM sqlite_master WHERE type='table' \
                 AND name NOT LIKE 'sqlite_%' AND name != '_sqlx_migrations'",
                (),
            )
            .await
            .unwrap();
        rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap()
    }

    async fn down_later_features(conn: &Connection) {
        // GitHub main's planning, views, retirement forecast and net-worth history
        // are versions 31–37, after Speed's document migrations. Roll those off
        // before a down-script walks back through versions 30 and below.
        conn.execute_batch(NET_WORTH_DOWN_SQL).await.unwrap();
        conn.execute_batch(RETIREMENT_PLAN_DOWN_SQL).await.unwrap();
        conn.execute_batch(FX_HOLDINGS_DOWN_SQL).await.unwrap();
        conn.execute_batch(MCP_VIEWS_DOWN_SQL).await.unwrap();
        conn.execute_batch(FLOOR_OVERFLOW_DOWN_SQL).await.unwrap();
        conn.execute_batch(BALANCE_SNAPSHOTS_DOWN_SQL).await.unwrap();
        conn.execute_batch(PLANNING_DOWN_SQL).await.unwrap();
    }

    #[tokio::test]
    async fn fresh_db_applies_all_migrations() {
        let conn = mem().await;
        run(&conn).await.unwrap();
        assert_eq!(applied_versions(&conn).await, (1..=37).collect::<Vec<_>>());
        // The real migration SQL produced real tables under libsql (dialect smoke check).
        assert!(app_table_count(&conn).await > 0);
        assert!(table_exists(&conn, "pending_receipt").await);
        assert!(table_exists(&conn, "director_classification").await);
        assert!(table_exists(&conn, "receipt_asset_seen").await);
        assert!(table_exists(&conn, "claim_pack").await);
        assert!(table_exists(&conn, "claim_pack_line").await);
        for col in [
            "receipt_photo_id",
            "claim_flags",
            "claim_pack_id",
            "claim_pack_id_2",
        ] {
            assert!(column_exists(&conn, "transactions", col).await, "{col}");
        }
        assert!(column_exists(&conn, "pending_receipt", "claim_flags").await);
        assert!(column_exists(&conn, "pending_receipt", "extracted_supplier").await);
        assert!(column_exists(&conn, "pending_receipt", "flagged_for_review").await);
        assert!(column_exists(&conn, "pending_receipt", "claim_pack_id").await);
        assert!(column_exists(&conn, "pending_receipt", "claim_pack_id_2").await);
        assert!(column_exists(&conn, "pending_receipt", "ocr_text").await);
        assert!(column_exists(&conn, "pending_receipt", "detail_source").await);
        assert!(column_exists(&conn, "pending_receipt", "intake_ref").await);
        assert!(column_exists(&conn, "pending_receipt", "notes").await);
        assert!(column_exists(&conn, "pending_receipt", "currency").await);
        assert!(table_exists(&conn, "claim_client").await);
        assert!(table_exists(&conn, "receipt_file").await);
        assert!(column_exists(&conn, "claim_pack", "kind").await);
        assert!(column_exists(&conn, "claim_pack", "status").await);
        assert!(!column_exists(&conn, "pending_receipt", "intake_source").await);
        assert!(column_exists(&conn, "pending_receipt", "purpose").await);
        assert!(column_exists(&conn, "transactions", "purpose").await);
        assert!(column_exists(&conn, "transactions", "claim_flags").await);
        assert!(table_exists(&conn, "plan_accounts").await);
        assert!(table_exists(&conn, "plan_events").await);
        assert!(table_exists(&conn, "goals").await);
        assert!(table_exists(&conn, "balance_snapshots").await);
        assert!(table_exists(&conn, "retirement_plan").await);
        assert!(table_exists(&conn, "net_worth_history").await);
    }

    #[tokio::test]
    async fn rerun_is_idempotent() {
        let conn = mem().await;
        run(&conn).await.unwrap();
        run(&conn).await.unwrap(); // second run must be a no-op, not an error
        assert_eq!(applied_versions(&conn).await, (1..=37).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn package_b_down_script_removes_only_package_b_objects() {
        let conn = mem().await;
        run(&conn).await.unwrap();
        let before = app_table_count(&conn).await;
        // 0027 adds purpose. 0025 adds claim_client and receipt_file. Take those off
        // first, then 0024, 0023, 0022, and 0021, which sit on pending_receipt, before Package B.
        down_later_features(&conn).await;
        conn.execute_batch(DOCUMENT_CARRIED_DOWN_SQL).await.unwrap();
        conn.execute_batch(DOCUMENT_MODEL_DOWN_SQL).await.unwrap();
        conn.execute_batch(USER_ROLE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PURPOSE_DOWN_SQL).await.unwrap();
        conn.execute_batch(CLAIM_CHOICE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PRE_V1_DOWN_SQL).await.unwrap();
        conn.execute_batch(MANUAL_DETAILS_DOWN_SQL).await.unwrap();
        conn.execute_batch(CLAIM_PACKS_DOWN_SQL).await.unwrap();
        conn.execute_batch(PACKAGE_C_DOWN_SQL).await.unwrap();
        conn.execute_batch(CLAIM_FLAGS_DOWN_SQL).await.unwrap();
        conn.execute_batch(PACKAGE_B_DOWN_SQL).await.unwrap();
        assert!(!table_exists(&conn, "pending_receipt").await);
        assert!(!table_exists(&conn, "director_classification").await);
        for col in [
            "receipt_photo_id",
            "claim_flags",
            "claim_pack_id",
            "claim_pack_id_2",
        ] {
            assert!(!column_exists(&conn, "transactions", col).await, "{col}");
        }
        assert!(table_exists(&conn, "transactions").await);
        assert!(table_exists(&conn, "accounts").await);
        assert!(!table_exists(&conn, "receipt_asset_seen").await);
        assert!(!table_exists(&conn, "claim_pack").await);
        assert!(!table_exists(&conn, "claim_pack_line").await);
        // 12 document/journal tables from 0029, plus the 7 tables the later downs remove.
        assert_eq!(app_table_count(&conn).await, before - 25);
        assert_eq!(applied_versions(&conn).await, (1..=19).collect::<Vec<_>>());
        run(&conn).await.unwrap();
        assert!(table_exists(&conn, "director_classification").await);
        assert!(column_exists(&conn, "pending_receipt", "claim_flags").await);
        assert!(table_exists(&conn, "receipt_asset_seen").await);
        assert!(table_exists(&conn, "claim_pack").await);
        assert_eq!(applied_versions(&conn).await, (1..=37).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn claim_flags_down_removes_only_the_pending_column() {
        let conn = mem().await;
        run(&conn).await.unwrap();
        // 0027, 0025, 0024, 0023 and 0022 also alter pending_receipt; take them off first so version 21 can re-apply alone.
        down_later_features(&conn).await;
        conn.execute_batch(DOCUMENT_CARRIED_DOWN_SQL).await.unwrap();
        conn.execute_batch(DOCUMENT_MODEL_DOWN_SQL).await.unwrap();
        conn.execute_batch(USER_ROLE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PURPOSE_DOWN_SQL).await.unwrap();
        conn.execute_batch(CLAIM_CHOICE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PRE_V1_DOWN_SQL).await.unwrap();
        conn.execute_batch(MANUAL_DETAILS_DOWN_SQL).await.unwrap();
        conn.execute_batch(CLAIM_PACKS_DOWN_SQL).await.unwrap();
        conn.execute_batch(PACKAGE_C_DOWN_SQL).await.unwrap();
        conn.execute_batch(CLAIM_FLAGS_DOWN_SQL).await.unwrap();
        assert!(!column_exists(&conn, "pending_receipt", "claim_flags").await);
        assert!(column_exists(&conn, "transactions", "claim_flags").await);
        assert!(table_exists(&conn, "pending_receipt").await);
        assert!(table_exists(&conn, "director_classification").await);
        assert_eq!(applied_versions(&conn).await, (1..=20).collect::<Vec<_>>());
        run(&conn).await.unwrap();
        assert!(column_exists(&conn, "pending_receipt", "claim_flags").await);
        assert_eq!(applied_versions(&conn).await, (1..=37).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn package_c_down_removes_seen_set_and_keeps_pending_receipt() {
        let conn = mem().await;
        run(&conn).await.unwrap();
        down_later_features(&conn).await;
        conn.execute_batch(DOCUMENT_CARRIED_DOWN_SQL).await.unwrap();
        conn.execute_batch(DOCUMENT_MODEL_DOWN_SQL).await.unwrap();
        conn.execute_batch(USER_ROLE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PURPOSE_DOWN_SQL).await.unwrap();
        conn.execute_batch(CLAIM_CHOICE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PRE_V1_DOWN_SQL).await.unwrap();
        conn.execute_batch(MANUAL_DETAILS_DOWN_SQL).await.unwrap();
        conn.execute_batch(CLAIM_PACKS_DOWN_SQL).await.unwrap();
        conn.execute_batch(PACKAGE_C_DOWN_SQL).await.unwrap();
        assert!(!table_exists(&conn, "receipt_asset_seen").await);
        assert!(!column_exists(&conn, "pending_receipt", "extracted_supplier").await);
        assert!(!column_exists(&conn, "pending_receipt", "flagged_for_review").await);
        assert!(table_exists(&conn, "pending_receipt").await);
        assert!(column_exists(&conn, "pending_receipt", "claim_flags").await);
        assert_eq!(applied_versions(&conn).await, (1..=21).collect::<Vec<_>>());
        run(&conn).await.unwrap();
        assert!(table_exists(&conn, "receipt_asset_seen").await);
        assert!(column_exists(&conn, "pending_receipt", "extracted_supplier").await);
        assert!(table_exists(&conn, "claim_pack").await);
        assert_eq!(applied_versions(&conn).await, (1..=37).collect::<Vec<_>>());
    }


    #[tokio::test]
    async fn mcp_views_are_selectable() {
        // Preparing a SELECT against each reporting view fails if any referenced column
        // drifts from the real schema — cheap guard for the MCP `query` tool surface.
        let conn = mem().await;
        run(&conn).await.unwrap();
        for v in [
            "v_accounts", "v_transactions", "v_plan_accounts", "v_plan_events", "v_bills",
            "v_goals", "v_holdings", "v_categories", "v_net_worth_history",
        ] {
            conn.query(&format!("SELECT * FROM {v} LIMIT 1"), ())
                .await
                .unwrap_or_else(|e| panic!("view {v} broken: {e}"));
        }
        // The MCP `query` tool wraps user SQL as `SELECT * FROM (<sql>) LIMIT n` — make sure
        // the wrapper also accepts a WITH…SELECT inside the subquery.
        conn.query(
            "SELECT * FROM (WITH m AS (SELECT 1 AS x) SELECT * FROM m) LIMIT 201",
            (),
        )
        .await
        .unwrap();
    }


    #[tokio::test]
    async fn preseeded_ledger_runs_nothing() {
        // Ledger records every known version as applied (checksums are never read).
        // Tables are absent. A version-presence runner must skip them all.
        let conn = mem().await;
        conn.execute_batch(LEDGER_DDL).await.unwrap();
        for m in MIGRATIONS {
            conn.execute(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
                 VALUES (?1, 'x', 1, ?2, 0)",
                libsql::params![m.version, vec![0xde_u8, 0xad]],
            )
            .await
            .unwrap();
        }
        run(&conn).await.unwrap();
        assert_eq!(
            app_table_count(&conn).await,
            0,
            "no migration should have run"
        );
    }

    #[tokio::test]
    async fn manual_details_down_removes_only_the_new_columns() {
        let conn = mem().await;
        run(&conn).await.unwrap();
        down_later_features(&conn).await;
        conn.execute_batch(DOCUMENT_CARRIED_DOWN_SQL).await.unwrap();
        conn.execute_batch(DOCUMENT_MODEL_DOWN_SQL).await.unwrap();
        conn.execute_batch(USER_ROLE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PURPOSE_DOWN_SQL).await.unwrap();
        conn.execute_batch(CLAIM_CHOICE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PRE_V1_DOWN_SQL).await.unwrap();
        conn.execute_batch(MANUAL_DETAILS_DOWN_SQL).await.unwrap();
        assert!(!column_exists(&conn, "pending_receipt", "ocr_text").await);
        assert!(!column_exists(&conn, "pending_receipt", "detail_source").await);
        assert!(column_exists(&conn, "pending_receipt", "extracted_supplier").await);
        assert!(table_exists(&conn, "claim_pack").await);
        assert_eq!(applied_versions(&conn).await, (1..=23).collect::<Vec<_>>());
        run(&conn).await.unwrap();
        assert!(column_exists(&conn, "pending_receipt", "ocr_text").await);
        assert!(column_exists(&conn, "pending_receipt", "detail_source").await);
        assert_eq!(applied_versions(&conn).await, (1..=37).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn pre_v1_checks_and_down_round_trip() {
        let conn = mem().await;
        run(&conn).await.unwrap();

        conn.execute(
            "INSERT INTO pending_receipt (
                photo_id, status, created_at, updated_at, source, payment_kind, detail_source
             ) VALUES (NULL, 'unmatched', 1, 1, 'manual', 'account', 'manual')",
            (),
        )
        .await
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO pending_receipt (
                    photo_id, status, created_at, updated_at, source
                 ) VALUES (NULL, 'unmatched', 1, 1, 'email')",
                (),
            )
            .await
            .is_err(),
            "email without intake_ref must fail"
        );
        assert!(
            conn.execute(
                "INSERT INTO pending_receipt (
                    photo_id, status, created_at, updated_at, source
                 ) VALUES (NULL, 'unmatched', 1, 1, 'immich')",
                (),
            )
            .await
            .is_err(),
            "immich without photo_id must fail"
        );
        conn.execute(
            "INSERT INTO pending_receipt (
                photo_id, status, created_at, updated_at, source, intake_ref
             ) VALUES (NULL, 'unmatched', 1, 1, 'email', 'IN-TALLY-12')",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO claim_pack (id, party, created_at) VALUES ('pack-1', 'Client-X', 1)",
            (),
        )
        .await
        .unwrap();
        let (kind, status) = {
            let mut rows = conn
                .query(
                    "SELECT kind, status FROM claim_pack WHERE id = 'pack-1'",
                    (),
                )
                .await
                .unwrap();
            let row = rows.next().await.unwrap().unwrap();
            let kind: String = row.get(0).unwrap();
            let status: String = row.get(1).unwrap();
            (kind, status)
        };
        assert_eq!(kind, "standard");
        assert_eq!(status, "final");

        down_later_features(&conn).await;
        conn.execute_batch(DOCUMENT_CARRIED_DOWN_SQL).await.unwrap();
        conn.execute_batch(DOCUMENT_MODEL_DOWN_SQL).await.unwrap();
        conn.execute_batch(USER_ROLE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PURPOSE_DOWN_SQL).await.unwrap();
        conn.execute_batch(CLAIM_CHOICE_DOWN_SQL).await.unwrap();
        assert!(
            conn.execute_batch(PRE_V1_DOWN_SQL).await.is_err(),
            "down must refuse a photo-less row"
        );
        conn.execute("DELETE FROM pending_receipt", ())
            .await
            .unwrap();
        conn.execute_batch(CLAIM_CHOICE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PRE_V1_DOWN_SQL).await.unwrap();
        assert!(!table_exists(&conn, "claim_client").await);
        assert!(!table_exists(&conn, "receipt_file").await);
        assert!(!column_exists(&conn, "claim_pack", "kind").await);
        assert!(!column_exists(&conn, "pending_receipt", "intake_ref").await);
        assert!(column_exists(&conn, "pending_receipt", "detail_source").await);
        assert_eq!(applied_versions(&conn).await, (1..=24).collect::<Vec<_>>());
        assert!(
            conn.execute(
                "INSERT INTO pending_receipt (
                    photo_id, status, created_at, updated_at
                 ) VALUES (NULL, 'unmatched', 1, 1)",
                (),
            )
            .await
            .is_err(),
            "photo_id is NOT NULL again"
        );
    }

    #[tokio::test]
    async fn cencora_party_is_allowed_and_down_keeps_client_x() {
        let conn = mem().await;
        run(&conn).await.unwrap();
        conn.execute(
            "INSERT INTO claim_pack (id, party, created_at) VALUES ('pack-old', 'Client-X', 1)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO claim_pack (id, party, created_at) VALUES ('pack-new', 'Cencora', 2)",
            (),
        )
        .await
        .unwrap();
        let party = {
            let mut rows = conn
                .query("SELECT party FROM claim_pack WHERE id = 'pack-old'", ())
                .await
                .unwrap();
            rows.next()
                .await
                .unwrap()
                .unwrap()
                .get::<String>(0)
                .unwrap()
        };
        assert_eq!(party, "Client-X");
        down_later_features(&conn).await;
        conn.execute_batch(DOCUMENT_CARRIED_DOWN_SQL).await.unwrap();
        conn.execute_batch(DOCUMENT_MODEL_DOWN_SQL).await.unwrap();
        conn.execute_batch(USER_ROLE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PURPOSE_DOWN_SQL).await.unwrap();
        assert!(
            conn.execute_batch(CLAIM_CHOICE_DOWN_SQL).await.is_err(),
            "down must refuse while a Cencora pack exists"
        );
        conn.execute("DELETE FROM claim_pack WHERE id = 'pack-new'", ())
            .await
            .unwrap();
        conn.execute_batch(CLAIM_CHOICE_DOWN_SQL).await.unwrap();
        let still = {
            let mut rows = conn
                .query("SELECT party FROM claim_pack WHERE id = 'pack-old'", ())
                .await
                .unwrap();
            rows.next()
                .await
                .unwrap()
                .unwrap()
                .get::<String>(0)
                .unwrap()
        };
        assert_eq!(still, "Client-X");
        assert!(
            conn.execute(
                "INSERT INTO claim_pack (id, party, created_at) VALUES ('pack-no', 'Cencora', 3)",
                (),
            )
            .await
            .is_err(),
            "Cencora is not a party after the down script"
        );
        assert_eq!(applied_versions(&conn).await, (1..=25).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn purpose_migration_maps_ticks_and_keeps_them() {
        let conn = mem().await;
        conn.execute_batch(LEDGER_DDL).await.unwrap();
        conn.execute(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
             VALUES (27, 'purpose', 1, ?1, 0)",
            libsql::params![Vec::<u8>::new()],
        )
        .await
        .unwrap();
        run(&conn).await.unwrap();
        conn.execute("DELETE FROM _sqlx_migrations WHERE version = 27", ())
            .await
            .unwrap();
        conn.execute(
            "INSERT INTO accounts (
                consent_id, truelayer_id, kind, display_name, currency, enabled, created_at, updated_at
             ) VALUES (NULL, 'manual:purpose', 'account', 'Smile', 'GBP', 1, 1, 1)",
            (),
        )
        .await
        .unwrap();
        for (pid, flags) in [
            ("t-not", "[\"Not claiming\"]"),
            ("t-remix", "[\"RemixMix\"]"),
            ("t-both", "[\"RemixMix\",\"Cencora\"]"),
            ("t-legacy", "[\"Client-X\"]"),
            ("t-empty", "[]"),
        ] {
            conn.execute(
                "INSERT INTO transactions (
                    account_id, provider_txn_id, timestamp, description, amount_cents, currency,
                    is_credit, is_pending, created_at, updated_at, claim_flags
                 ) VALUES (1, ?1, 1, 'SHOP', 100, 'GBP', 0, 0, 1, 1, ?2)",
                libsql::params![pid, flags],
            )
            .await
            .unwrap();
        }
        for (photo, flags) in [
            ("r-not", "[\"Not claiming\"]"),
            ("r-remix", "[\"RemixMix\"]"),
            ("r-client", "[\"Cencora\"]"),
        ] {
            conn.execute(
                "INSERT INTO pending_receipt (
                    photo_id, status, created_at, updated_at, claim_flags
                 ) VALUES (?1, 'unmatched', 1, 1, ?2)",
                libsql::params![photo, flags],
            )
            .await
            .unwrap();
        }
        let receipts_before: i64 = {
            let mut rows = conn
                .query("SELECT count(*) FROM pending_receipt", ())
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        let txns_before: i64 = {
            let mut rows = conn
                .query("SELECT count(*) FROM transactions", ())
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        let accounts_before: i64 = {
            let mut rows = conn
                .query("SELECT count(*) FROM accounts", ())
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        run(&conn).await.unwrap();
        assert!(column_exists(&conn, "transactions", "claim_flags").await);
        assert!(column_exists(&conn, "pending_receipt", "claim_flags").await);

        async fn purpose_of(conn: &Connection, sql: &str, key: &str) -> (Option<String>, String) {
            let mut rows = conn.query(sql, libsql::params![key]).await.unwrap();
            let row = rows.next().await.unwrap().unwrap();
            (row.get(0).unwrap(), row.get(1).unwrap())
        }
        let cases = [
            (
                "SELECT purpose, claim_flags FROM transactions WHERE provider_txn_id = ?1",
                "t-not",
                Some("Personal"),
                "[\"Not claiming\"]",
            ),
            (
                "SELECT purpose, claim_flags FROM transactions WHERE provider_txn_id = ?1",
                "t-remix",
                Some("RemixMix"),
                "[\"RemixMix\"]",
            ),
            (
                "SELECT purpose, claim_flags FROM transactions WHERE provider_txn_id = ?1",
                "t-both",
                Some("Cencora"),
                "[\"RemixMix\",\"Cencora\"]",
            ),
            (
                "SELECT purpose, claim_flags FROM transactions WHERE provider_txn_id = ?1",
                "t-legacy",
                Some("Cencora"),
                "[\"Client-X\"]",
            ),
            (
                "SELECT purpose, claim_flags FROM transactions WHERE provider_txn_id = ?1",
                "t-empty",
                None,
                "[]",
            ),
            (
                "SELECT purpose, claim_flags FROM pending_receipt WHERE photo_id = ?1",
                "r-not",
                Some("Personal"),
                "[\"Not claiming\"]",
            ),
            (
                "SELECT purpose, claim_flags FROM pending_receipt WHERE photo_id = ?1",
                "r-remix",
                Some("RemixMix"),
                "[\"RemixMix\"]",
            ),
            (
                "SELECT purpose, claim_flags FROM pending_receipt WHERE photo_id = ?1",
                "r-client",
                Some("Cencora"),
                "[\"Cencora\"]",
            ),
        ];
        for (sql, key, want_purpose, want_flags) in cases {
            let (purpose, flags) = purpose_of(&conn, sql, key).await;
            assert_eq!(purpose.as_deref(), want_purpose, "{key}");
            assert_eq!(flags, want_flags, "{key}");
        }
        let receipts_after: i64 = {
            let mut rows = conn
                .query("SELECT count(*) FROM pending_receipt", ())
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        let txns_after: i64 = {
            let mut rows = conn
                .query("SELECT count(*) FROM transactions", ())
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        let accounts_after: i64 = {
            let mut rows = conn
                .query("SELECT count(*) FROM accounts", ())
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(receipts_before, receipts_after);
        assert_eq!(txns_before, txns_after);
        assert_eq!(accounts_before, accounts_after);
        down_later_features(&conn).await;
        conn.execute_batch(DOCUMENT_CARRIED_DOWN_SQL).await.unwrap();
        conn.execute_batch(DOCUMENT_MODEL_DOWN_SQL).await.unwrap();
        conn.execute_batch(USER_ROLE_DOWN_SQL).await.unwrap();
        conn.execute_batch(PURPOSE_DOWN_SQL).await.unwrap();
        assert!(!column_exists(&conn, "pending_receipt", "purpose").await);
        assert!(!column_exists(&conn, "transactions", "purpose").await);
        assert!(column_exists(&conn, "transactions", "claim_flags").await);
        assert!(column_exists(&conn, "pending_receipt", "claim_flags").await);
    }

    #[tokio::test]
    async fn user_role_assigns_john_only_and_down_removes_the_column() {
        let conn = mem().await;
        conn.execute_batch(LEDGER_DDL).await.unwrap();
        conn.execute_batch("PRAGMA foreign_keys=OFF;").await.ok();
        for m in MIGRATIONS.iter().filter(|m| m.version < 28) {
            let tx = conn.transaction().await.unwrap();
            tx.execute_batch(m.sql).await.unwrap();
            tx.execute(
                "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
                 VALUES (?1, ?2, 1, ?3, 0)",
                libsql::params![m.version, m.name, Vec::<u8>::new()],
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        conn.execute_batch("PRAGMA foreign_keys=ON;").await.ok();
        for (name, admin) in [
            ("John", 1_i64),
            ("finance-ro", 0),
            ("finance-categorise", 1),
            ("Johnny", 1),
        ] {
            conn.execute(
                "INSERT INTO users (username, password_hash, created_at, is_admin) \
                 VALUES (?1, 'test-hash', 1, ?2)",
                libsql::params![name, admin],
            )
            .await
            .unwrap();
        }

        run(&conn).await.unwrap();
        assert!(column_exists(&conn, "users", "role").await);

        async fn role_of(conn: &Connection, name: &str) -> Option<String> {
            let mut rows = conn
                .query(
                    "SELECT role FROM users WHERE username = ?1",
                    libsql::params![name],
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        }

        assert_eq!(role_of(&conn, "John").await.as_deref(), Some("approver"));
        assert_eq!(role_of(&conn, "finance-ro").await, None);
        assert_eq!(role_of(&conn, "finance-categorise").await, None);
        assert_eq!(role_of(&conn, "Johnny").await, None);
        {
            let mut rows = conn
                .query(
                    "SELECT count(*) FROM sqlite_master WHERE type = 'index' AND name = 'users_one_approver'",
                    (),
                )
                .await
                .unwrap();
            let indexes: i64 = rows.next().await.unwrap().unwrap().get(0).unwrap();
            assert_eq!(indexes, 1);
        }
        let second = conn
            .execute(
                "UPDATE users SET role = 'approver' WHERE username = 'finance-categorise'",
                (),
            )
            .await
            .unwrap_err();
        let second = second.to_string().to_ascii_lowercase();
        assert!(
            second.contains("unique") || second.contains("constraint"),
            "a second approver is refused, got {second}"
        );
        let unknown = conn
            .execute(
                "UPDATE users SET role = 'admin' WHERE username = 'finance-ro'",
                (),
            )
            .await
            .unwrap_err();
        let unknown = unknown.to_string().to_ascii_lowercase();
        assert!(
            unknown.contains("check") || unknown.contains("constraint"),
            "an unknown role is refused, got {unknown}"
        );

        down_later_features(&conn).await;
        conn.execute_batch(DOCUMENT_CARRIED_DOWN_SQL).await.unwrap();
        conn.execute_batch(DOCUMENT_MODEL_DOWN_SQL).await.unwrap();
        conn.execute_batch(USER_ROLE_DOWN_SQL).await.unwrap();
        assert!(!column_exists(&conn, "users", "role").await);
        assert_eq!(applied_versions(&conn).await, (1..=27).collect::<Vec<_>>());
        let n: i64 = {
            let mut rows = conn.query("SELECT count(*) FROM users", ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(n, 4);

        run(&conn).await.unwrap();
        assert_eq!(role_of(&conn, "John").await.as_deref(), Some("approver"));
        assert_eq!(role_of(&conn, "finance-ro").await, None);
        assert_eq!(applied_versions(&conn).await, (1..=37).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn document_carried_migration_keeps_rows_and_down_reverses() {
        let conn = mem().await;
        run(&conn).await.unwrap();
        assert!(column_exists(&conn, "document_version", "amount_unmatched").await);
        conn.execute(
            "INSERT INTO document (created_at, status) VALUES ('2026-12-17T00:00:00Z', 'pending')",
            (),
        )
        .await
        .unwrap();
        let kept: i64 = {
            let mut rows = conn.query("SELECT id FROM document", ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        conn.execute(
            "INSERT INTO document (created_at, status) VALUES ('2026-12-17T00:00:00Z', 'signed_outside')",
            (),
        )
        .await
        .unwrap();
        conn.execute_batch("BEGIN").await.unwrap();
        let blocked = conn.execute_batch(DOCUMENT_CARRIED_DOWN_SQL).await;
        assert!(blocked.is_err(), "down must refuse while signed_outside rows exist");
        conn.execute_batch("ROLLBACK").await.unwrap();
        conn.execute_batch("DROP TRIGGER document_no_delete")
            .await
            .unwrap();
        conn.execute("DELETE FROM document WHERE status = 'signed_outside'", ())
            .await
            .unwrap();
        down_later_features(&conn).await;
        conn.execute_batch(DOCUMENT_CARRIED_DOWN_SQL).await.unwrap();
        assert!(!column_exists(&conn, "document_version", "amount_unmatched").await);
        let refused = conn
            .execute(
                "INSERT INTO document (created_at, status) VALUES ('2026-12-17T00:00:00Z', 'signed_outside')",
                (),
            )
            .await;
        assert!(refused.is_err());
        let still: i64 = {
            let mut rows = conn
                .query("SELECT id FROM document WHERE status = 'pending'", ())
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(still, kept);
        run(&conn).await.unwrap();
        assert!(column_exists(&conn, "document_version", "amount_unmatched").await);
        let next: i64 = {
            conn.execute(
                "INSERT INTO document (created_at, status) VALUES ('2026-12-17T00:00:00Z', 'pending')",
                (),
            )
            .await
            .unwrap();
            let mut rows = conn.query("SELECT last_insert_rowid()", ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert!(next > kept);
        let check: String = {
            let mut rows = conn
                .query("PRAGMA foreign_key_check", ())
                .await
                .unwrap();
            match rows.next().await.unwrap() {
                Some(row) => row.get::<String>(0).unwrap_or_default(),
                None => String::new(),
            }
        };
        assert!(check.is_empty(), "{check}");
    }
}
