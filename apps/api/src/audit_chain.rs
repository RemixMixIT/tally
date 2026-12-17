//! Hash chains for `approval_event` and `audit_event`.
//!
//! Each row stores `prev_hash` and `row_hash`. `row_hash` is the SHA-256 of a
//! fixed canonical form of the row's fields, including `prev_hash`. The first
//! row uses 64 zeros. Triggers refuse UPDATE and DELETE; this check is what
//! notices a row that was changed past those triggers.
//!
//! The code, the one-time code, and file bytes are not stored here. `auth_method`
//! is the sign-in phrase recorded at approval.

use anyhow::{Context, Result};
use libsql::{params, Connection};

pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Same predicate as migration 29. Marks the existing Dividends row only.
pub const DIVIDENDS_MARK_SQL: &str = "UPDATE categories \
    SET exclude_from_profit_reserves = 1 \
    WHERE id = 129 AND parent_id = 14 AND name = 'Business: Dividends'";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainStatus {
    pub approval_ok: bool,
    pub audit_ok: bool,
}

impl ChainStatus {
    pub fn intact(self) -> bool {
        self.approval_ok && self.audit_ok
    }
}

pub struct NewApproval {
    pub event_type: String,
    pub document_id: Option<i64>,
    pub version_id: Option<i64>,
    pub journal_id: Option<i64>,
    pub original_sha256: Option<String>,
    pub signed_sha256: Option<String>,
    pub stamped_body_sha256: Option<String>,
    pub void_copy_sha256: Option<String>,
    pub approver_user_id: i64,
    pub approver_name: String,
    pub auth_method: String,
    pub reason: Option<String>,
    pub approved_at_utc: String,
}

pub struct NewAudit {
    pub event_type: String,
    pub actor_user_id: Option<i64>,
    pub actor_name: String,
    pub target: Option<String>,
    pub reason: Option<String>,
    pub detail: Option<String>,
    pub at_utc: String,
}

pub fn chain_hash(canonical: &str) -> String {
    crate::mail_safe::sha256_hex(canonical.as_bytes())
}

pub async fn append_approval(conn: &Connection, event: NewApproval) -> Result<i64> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .await
        .context("begin approval insert")?;
    match write_approval(conn, event).await {
        Ok(id) => {
            conn.execute_batch("COMMIT")
                .await
                .context("commit chain row")?;
            Ok(id)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK").await;
            Err(err)
        }
    }
}

/// Insert one approval row on the caller's transaction. Does not begin or commit.
pub async fn write_approval(conn: &Connection, event: NewApproval) -> Result<i64> {
    let (prev, seq) = next_link(conn, "approval_event").await?;
    let seq_s = seq.to_string();
    let document_id = opt_num(event.document_id);
    let version_id = opt_num(event.version_id);
    let journal_id = opt_num(event.journal_id);
    let approver_id = event.approver_user_id.to_string();
    let canonical = approval_canonical(
        &seq_s,
        &event.event_type,
        document_id.as_deref(),
        version_id.as_deref(),
        journal_id.as_deref(),
        event.original_sha256.as_deref(),
        event.signed_sha256.as_deref(),
        event.stamped_body_sha256.as_deref(),
        event.void_copy_sha256.as_deref(),
        &approver_id,
        &event.approver_name,
        &event.auth_method,
        event.reason.as_deref(),
        &event.approved_at_utc,
        &prev,
    );
    let row_hash = chain_hash(&canonical);
    conn.execute(
        "INSERT INTO approval_event (
            seq, event_type, document_id, version_id, journal_id,
            original_sha256, signed_sha256, stamped_body_sha256, void_copy_sha256,
            approver_user_id, approver_name, auth_method, reason, approved_at_utc,
            prev_hash, row_hash
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            seq,
            event.event_type,
            event.document_id,
            event.version_id,
            event.journal_id,
            event.original_sha256,
            event.signed_sha256,
            event.stamped_body_sha256,
            event.void_copy_sha256,
            event.approver_user_id,
            event.approver_name,
            event.auth_method,
            event.reason,
            event.approved_at_utc,
            prev,
            row_hash,
        ],
    )
    .await
    .context("insert chain row")?;
    let mut rows = conn
        .query("SELECT last_insert_rowid()", ())
        .await
        .context("read inserted chain id")?;
    let id: i64 = rows
        .next()
        .await?
        .context("insert produced no id")?
        .get(0)?;
    Ok(id)
}

pub async fn append_audit(conn: &Connection, event: NewAudit) -> Result<i64> {
    conn.execute_batch("BEGIN IMMEDIATE")
        .await
        .context("begin audit insert")?;
    match write_audit(conn, event).await {
        Ok(id) => {
            conn.execute_batch("COMMIT")
                .await
                .context("commit chain row")?;
            Ok(id)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK").await;
            Err(err)
        }
    }
}

/// Insert one audit row on the caller's transaction. Does not begin or commit.
pub async fn write_audit(conn: &Connection, event: NewAudit) -> Result<i64> {
    let (prev, seq) = next_link(conn, "audit_event").await?;
    let seq_s = seq.to_string();
    let actor_id = opt_num(event.actor_user_id);
    let canonical = audit_canonical(
        &seq_s,
        &event.event_type,
        actor_id.as_deref(),
        &event.actor_name,
        event.target.as_deref(),
        event.reason.as_deref(),
        event.detail.as_deref(),
        &event.at_utc,
        &prev,
    );
    let row_hash = chain_hash(&canonical);
    conn.execute(
        "INSERT INTO audit_event (
            seq, event_type, actor_user_id, actor_name, target, reason, detail,
            at_utc, prev_hash, row_hash
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            seq,
            event.event_type,
            event.actor_user_id,
            event.actor_name,
            event.target,
            event.reason,
            event.detail,
            event.at_utc,
            prev,
            row_hash,
        ],
    )
    .await
    .context("insert chain row")?;
    let mut rows = conn
        .query("SELECT last_insert_rowid()", ())
        .await
        .context("read inserted chain id")?;
    let id: i64 = rows
        .next()
        .await?
        .context("insert produced no id")?
        .get(0)?;
    Ok(id)
}

pub async fn check(conn: &Connection) -> Result<ChainStatus> {
    let approval_ok = approval_chain_ok(conn).await?;
    let audit_ok = audit_chain_ok(conn).await?;
    Ok(ChainStatus {
        approval_ok,
        audit_ok,
    })
}

/// Walk both chains. A break is logged as "Audit chain broken" and stored on
/// settings so a later screen can show it. The chain itself is not extended.
pub async fn check_and_record(conn: &Connection) -> Result<ChainStatus> {
    let status = check(conn).await?;
    let word = if status.intact() { "ok" } else { "broken" };
    if !status.intact() {
        tracing::error!("Audit chain broken");
    }
    let at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('audit_chain_status', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![word],
    )
    .await
    .context("record audit chain status")?;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('audit_chain_checked_at', ?1) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![at],
    )
    .await
    .context("record audit chain time")?;
    Ok(status)
}

fn approval_canonical(
    seq: &str,
    event_type: &str,
    document_id: Option<&str>,
    version_id: Option<&str>,
    journal_id: Option<&str>,
    original_sha256: Option<&str>,
    signed_sha256: Option<&str>,
    stamped_body_sha256: Option<&str>,
    void_copy_sha256: Option<&str>,
    approver_user_id: &str,
    approver_name: &str,
    auth_method: &str,
    reason: Option<&str>,
    approved_at_utc: &str,
    prev_hash: &str,
) -> String {
    canonical(
        "approval-v1",
        &[
            ("seq", Some(seq)),
            ("event_type", Some(event_type)),
            ("document_id", document_id),
            ("version_id", version_id),
            ("journal_id", journal_id),
            ("original_sha256", original_sha256),
            ("signed_sha256", signed_sha256),
            ("stamped_body_sha256", stamped_body_sha256),
            ("void_copy_sha256", void_copy_sha256),
            ("approver_user_id", Some(approver_user_id)),
            ("approver_name", Some(approver_name)),
            ("auth_method", Some(auth_method)),
            ("reason", reason),
            ("approved_at_utc", Some(approved_at_utc)),
            ("prev_hash", Some(prev_hash)),
        ],
    )
}

fn audit_canonical(
    seq: &str,
    event_type: &str,
    actor_user_id: Option<&str>,
    actor_name: &str,
    target: Option<&str>,
    reason: Option<&str>,
    detail: Option<&str>,
    at_utc: &str,
    prev_hash: &str,
) -> String {
    canonical(
        "audit-v1",
        &[
            ("seq", Some(seq)),
            ("event_type", Some(event_type)),
            ("actor_user_id", actor_user_id),
            ("actor_name", Some(actor_name)),
            ("target", target),
            ("reason", reason),
            ("detail", detail),
            ("at_utc", Some(at_utc)),
            ("prev_hash", Some(prev_hash)),
        ],
    )
}

fn canonical(kind: &str, fields: &[(&str, Option<&str>)]) -> String {
    let mut out = String::new();
    out.push_str(kind);
    out.push('\n');
    for (name, value) in fields {
        out.push_str(name);
        out.push(' ');
        match value {
            None => out.push_str("null\n"),
            Some(s) => {
                out.push_str(&s.len().to_string());
                out.push(':');
                out.push_str(s);
                out.push('\n');
            }
        }
    }
    out
}

fn opt_num(value: Option<i64>) -> Option<String> {
    value.map(|n| n.to_string())
}

async fn next_link(conn: &Connection, table: &str) -> Result<(String, i64)> {
    let sql = format!("SELECT seq, row_hash FROM {table} ORDER BY seq DESC LIMIT 1");
    let mut rows = conn.query(&sql, ()).await.context("read chain head")?;
    match rows.next().await? {
        Some(row) => {
            let seq: i64 = row.get(0)?;
            let hash: String = row.get(1)?;
            Ok((hash, seq + 1))
        }
        None => Ok((GENESIS.to_string(), 1)),
    }
}

async fn approval_chain_ok(conn: &Connection) -> Result<bool> {
    let mut rows = conn
        .query(
            "SELECT seq, event_type, document_id, version_id, journal_id,
                    original_sha256, signed_sha256, stamped_body_sha256, void_copy_sha256,
                    approver_user_id, approver_name, auth_method, reason, approved_at_utc,
                    prev_hash, row_hash
             FROM approval_event ORDER BY seq",
            (),
        )
        .await
        .context("read approval chain")?;
    let mut expected_prev = GENESIS.to_string();
    let mut expected_seq = 1_i64;
    while let Some(row) = rows.next().await? {
        let seq: i64 = row.get(0)?;
        let event_type: String = row.get(1)?;
        let document_id: Option<i64> = row.get(2)?;
        let version_id: Option<i64> = row.get(3)?;
        let journal_id: Option<i64> = row.get(4)?;
        let original_sha256: Option<String> = row.get(5)?;
        let signed_sha256: Option<String> = row.get(6)?;
        let stamped_body_sha256: Option<String> = row.get(7)?;
        let void_copy_sha256: Option<String> = row.get(8)?;
        let approver_user_id: i64 = row.get(9)?;
        let approver_name: String = row.get(10)?;
        let auth_method: String = row.get(11)?;
        let reason: Option<String> = row.get(12)?;
        let approved_at_utc: String = row.get(13)?;
        let prev_hash: String = row.get(14)?;
        let row_hash: String = row.get(15)?;
        if seq != expected_seq || prev_hash != expected_prev {
            return Ok(false);
        }
        let document_id = opt_num(document_id);
        let version_id = opt_num(version_id);
        let journal_id = opt_num(journal_id);
        let approver_id = approver_user_id.to_string();
        let seq_s = seq.to_string();
        let canonical = approval_canonical(
            &seq_s,
            &event_type,
            document_id.as_deref(),
            version_id.as_deref(),
            journal_id.as_deref(),
            original_sha256.as_deref(),
            signed_sha256.as_deref(),
            stamped_body_sha256.as_deref(),
            void_copy_sha256.as_deref(),
            &approver_id,
            &approver_name,
            &auth_method,
            reason.as_deref(),
            &approved_at_utc,
            &prev_hash,
        );
        if chain_hash(&canonical) != row_hash {
            return Ok(false);
        }
        expected_prev = row_hash;
        expected_seq += 1;
    }
    Ok(true)
}

async fn audit_chain_ok(conn: &Connection) -> Result<bool> {
    let mut rows = conn
        .query(
            "SELECT seq, event_type, actor_user_id, actor_name, target, reason, detail,
                    at_utc, prev_hash, row_hash
             FROM audit_event ORDER BY seq",
            (),
        )
        .await
        .context("read audit chain")?;
    let mut expected_prev = GENESIS.to_string();
    let mut expected_seq = 1_i64;
    while let Some(row) = rows.next().await? {
        let seq: i64 = row.get(0)?;
        let event_type: String = row.get(1)?;
        let actor_user_id: Option<i64> = row.get(2)?;
        let actor_name: String = row.get(3)?;
        let target: Option<String> = row.get(4)?;
        let reason: Option<String> = row.get(5)?;
        let detail: Option<String> = row.get(6)?;
        let at_utc: String = row.get(7)?;
        let prev_hash: String = row.get(8)?;
        let row_hash: String = row.get(9)?;
        if seq != expected_seq || prev_hash != expected_prev {
            return Ok(false);
        }
        let actor_id = opt_num(actor_user_id);
        let seq_s = seq.to_string();
        let canonical = audit_canonical(
            &seq_s,
            &event_type,
            actor_id.as_deref(),
            &actor_name,
            target.as_deref(),
            reason.as_deref(),
            detail.as_deref(),
            &at_utc,
            &prev_hash,
        );
        if chain_hash(&canonical) != row_hash {
            return Ok(false);
        }
        expected_prev = row_hash;
        expected_seq += 1;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsql::Builder;

    const CARRIED_DOWN_SQL: &str = include_str!("../migrations/down/0030_document_carried.sql");
    const DOWN_SQL: &str = include_str!("../migrations/down/0029_document_model.sql");
    const FILE_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    async fn migrated() -> Connection {
        let db = Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        crate::migrate::run(&conn).await.unwrap();
        conn
    }

    async fn count(conn: &Connection, sql: &str) -> i64 {
        let mut rows = conn.query(sql, ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    async fn setting(conn: &Connection, key: &str) -> String {
        let mut rows = conn
            .query(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
            )
            .await
            .unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    fn is_refused(err: &impl ToString) -> bool {
        let text = err.to_string().to_ascii_lowercase();
        text.contains("refused") || text.contains("abort")
    }

    async fn sample_audit(conn: &Connection, target: &str) {
        append_audit(
            conn,
            NewAudit {
                event_type: "type_added".into(),
                actor_user_id: None,
                actor_name: "Synthetic test record".into(),
                target: Some(target.into()),
                reason: None,
                detail: Some(r#"{"kind":"synthetic test record"}"#.into()),
                at_utc: "2026-12-16T00:00:00Z".into(),
            },
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn migration_seeds_five_types_and_settings_without_new_categories() {
        let conn = migrated().await;
        let codes: Vec<(String, String, i64)> = {
            let mut rows = conn
                .query(
                    "SELECT code, folder_rule, proposes_journal FROM document_type ORDER BY id",
                    (),
                )
                .await
                .unwrap();
            let mut out = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                out.push((row.get(0).unwrap(), row.get(1).unwrap(), row.get(2).unwrap()));
            }
            out
        };
        assert_eq!(
            codes,
            vec![
                ("board_minutes".into(), "Board Minutes/<YYYY>/".into(), 0),
                (
                    "written_resolution".into(),
                    "Board Minutes/<YYYY>/".into(),
                    0
                ),
                (
                    "dividend_voucher".into(),
                    "Dividends/<YYYY-MM-DD> <short description>/".into(),
                    1
                ),
                (
                    "management_accounts".into(),
                    "Management Accounts/<YYYY-MM>/".into(),
                    0
                ),
                (
                    "directors_loan_statement".into(),
                    "Director Loan/<YYYY>/".into(),
                    0
                ),
            ]
        );
        let template: String = {
            let mut rows = conn
                .query(
                    "SELECT journal_template FROM document_type WHERE code = 'dividend_voucher'",
                    (),
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert!(template.contains("dividends_category_id"));
        assert!(template.contains("director_loan_category_id"));
        assert!(template.contains("dividend_amount_pence"));
        assert_eq!(setting(&conn, "director_loan_category_id").await, "125");
        assert_eq!(setting(&conn, "dividends_category_id").await, "129");
        assert_eq!(setting(&conn, "journal_category_parent_id").await, "14");
        assert_eq!(
            setting(&conn, "journal_category_name_prefix").await,
            "Business: "
        );
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM categories WHERE id IN (125, 129)"
            )
            .await,
            0,
            "the migration must not create a category"
        );
        assert_eq!(
            count(&conn, "SELECT count(*) FROM ledger_posting").await,
            0
        );
        let view: i64 = count(
            &conn,
            "SELECT count(*) FROM sqlite_master WHERE type = 'view' AND name = 'ledger_posting'",
        )
        .await;
        assert_eq!(view, 1);
    }

    #[tokio::test]
    async fn existing_dividends_row_is_marked_and_down_removes_the_model() {
        let conn = migrated().await;
        let before = count(&conn, "SELECT count(*) FROM categories").await;
        for (id, name, parent) in [
            (14_i64, "RemixMix", None),
            (125, "Business: Director Loan", Some(14)),
            (129, "Business: Dividends", Some(14)),
        ] {
            conn.execute(
                "INSERT INTO categories (id, name, parent_id, created_at) VALUES (?1, ?2, ?3, 1)",
                params![id, name, parent],
            )
            .await
            .unwrap();
        }
        conn.execute(DIVIDENDS_MARK_SQL, ()).await.unwrap();
        let flag: i64 = {
            let mut rows = conn
                .query(
                    "SELECT exclude_from_profit_reserves FROM categories WHERE id = 129",
                    (),
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(flag, 1);
        let loan_flag: i64 = {
            let mut rows = conn
                .query(
                    "SELECT exclude_from_profit_reserves FROM categories WHERE id = 125",
                    (),
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(loan_flag, 0);
        assert_eq!(
            count(&conn, "SELECT count(*) FROM categories").await,
            before + 3
        );

        conn.execute_batch(CARRIED_DOWN_SQL).await.unwrap();
        conn.execute_batch(DOWN_SQL).await.unwrap();
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'document'"
            )
            .await,
            0
        );
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM pragma_table_info('categories') WHERE name = 'exclude_from_profit_reserves'"
            )
            .await,
            0
        );
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM settings WHERE key = 'dividends_category_id'"
            )
            .await,
            0
        );
        assert_eq!(
            count(&conn, "SELECT count(*) FROM categories").await,
            before + 3,
            "down must not delete categories"
        );

        crate::migrate::run(&conn).await.unwrap();
        let flag: i64 = {
            let mut rows = conn
                .query(
                    "SELECT exclude_from_profit_reserves FROM categories WHERE id = 129",
                    (),
                )
                .await
                .unwrap();
            rows.next().await.unwrap().unwrap().get(0).unwrap()
        };
        assert_eq!(flag, 1, "re-applying marks the existing Dividends row");
        assert_eq!(
            count(&conn, "SELECT count(*) FROM categories").await,
            before + 3
        );
        assert_eq!(
            count(&conn, "SELECT count(*) FROM document_type").await,
            5
        );
    }

    #[tokio::test]
    async fn add_only_tables_refuse_update_and_delete() {
        let conn = migrated().await;
        conn.execute(
            "INSERT INTO users (username, password_hash, created_at, is_admin) \
             VALUES ('john', 'test-hash', 1, 1)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO categories (id, name, parent_id, created_at) VALUES (14, 'RemixMix', NULL, 1)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO categories (id, name, parent_id, created_at) \
             VALUES (125, 'Business: Director Loan', 14, 1)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO categories (id, name, parent_id, created_at) VALUES (31, 'Dividend', NULL, 1)",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO document (created_at, status) VALUES ('2026-12-16T00:00:00Z', 'pending')",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO document_version (
                document_id, version_no, type_id, description, document_date,
                original_filename, sha256, size_bytes, storage_path, uploaded_at
             ) VALUES (1, 1, 1, 'Synthetic test record', '2026-12-16',
                       'synthetic.pdf', ?1, 1, '/app/data/documents/synthetic.pdf',
                       '2026-12-16T00:00:00Z')",
            params![FILE_HASH],
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO signed_file (document_id, version_id, kind, sha256, storage_path, created_at) \
             VALUES (1, 1, 'signed', ?1, '/app/data/documents/synthetic-signed.pdf', '2026-12-16T00:00:00Z')",
            params![FILE_HASH],
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO journal (journal_date, narration, status, source, prepared_at) \
             VALUES ('2026-12-16', 'Synthetic test record', 'proposed', 'manual', '2026-12-16T00:00:00Z')",
            (),
        )
        .await
        .unwrap();
        conn.execute(
            "INSERT INTO journal_line (journal_id, line_no, category_id, debit_pence, credit_pence) \
             VALUES (1, 1, 125, 1, 0)",
            (),
        )
        .await
        .unwrap();
        let personal = conn
            .execute(
                "INSERT INTO journal_line (journal_id, line_no, category_id, debit_pence, credit_pence) \
                 VALUES (1, 2, 31, 1, 0)",
                (),
            )
            .await
            .unwrap_err();
        assert!(
            is_refused(&personal),
            "personal category refused, got {personal}"
        );
        append_approval(
            &conn,
            NewApproval {
                event_type: "approve".into(),
                document_id: Some(1),
                version_id: Some(1),
                journal_id: None,
                original_sha256: Some(FILE_HASH.into()),
                signed_sha256: Some(FILE_HASH.into()),
                stamped_body_sha256: Some(FILE_HASH.into()),
                void_copy_sha256: None,
                approver_user_id: 1,
                approver_name: "John Lancaster".into(),
                auth_method: "Tally session; one-time code re-entered at approval".into(),
                reason: None,
                approved_at_utc: "2026-12-16T00:00:00Z".into(),
            },
        )
        .await
        .unwrap();
        sample_audit(&conn, "document_type:1").await;

        for (sql, label) in [
            ("UPDATE approval_event SET reason = 'x' WHERE seq = 1", "approval update"),
            ("DELETE FROM approval_event WHERE seq = 1", "approval delete"),
            ("UPDATE audit_event SET target = 'x' WHERE seq = 1", "audit update"),
            ("DELETE FROM audit_event WHERE seq = 1", "audit delete"),
            ("UPDATE document_version SET description = 'x' WHERE id = 1", "version update"),
            ("DELETE FROM document_version WHERE id = 1", "version delete"),
            ("UPDATE journal_line SET memo = 'x' WHERE id = 1", "line update"),
            ("DELETE FROM journal_line WHERE id = 1", "line delete"),
            ("UPDATE signed_file SET storage_path = 'x' WHERE id = 1", "signed update"),
            ("DELETE FROM signed_file WHERE id = 1", "signed delete"),
            ("DELETE FROM document WHERE id = 1", "document delete"),
            ("DELETE FROM journal WHERE id = 1", "journal delete"),
        ] {
            let err = conn.execute(sql, ()).await.unwrap_err();
            assert!(is_refused(&err), "{label} should fail, got {err}");
        }

        conn.execute(
            "UPDATE document SET status = 'approved' WHERE id = 1",
            (),
        )
        .await
        .unwrap();
        let stuck = conn
            .execute(
                "UPDATE document SET status = 'pending' WHERE id = 1",
                (),
            )
            .await
            .unwrap_err();
        assert!(is_refused(&stuck), "approved document stays, got {stuck}");

        conn.execute(
            "UPDATE journal SET status = 'approved' WHERE id = 1",
            (),
        )
        .await
        .unwrap();
        let edited = conn
            .execute(
                "UPDATE journal SET narration = 'changed' WHERE id = 1",
                (),
            )
            .await
            .unwrap_err();
        assert!(is_refused(&edited), "approved journal stays, got {edited}");
    }

    #[tokio::test]
    async fn a_hand_edited_row_breaks_the_chain_check() {
        let conn = migrated().await;
        sample_audit(&conn, "document_type:1").await;
        sample_audit(&conn, "document_type:2").await;
        let intact = check(&conn).await.unwrap();
        assert!(intact.intact());

        conn.execute_batch("DROP TRIGGER audit_event_no_update")
            .await
            .unwrap();
        conn.execute(
            "UPDATE audit_event SET target = 'tampered' WHERE seq = 1",
            (),
        )
        .await
        .unwrap();
        let broken = check(&conn).await.unwrap();
        assert!(!broken.audit_ok);
        assert!(broken.approval_ok);

        let recorded = check_and_record(&conn).await.unwrap();
        assert!(!recorded.intact());
        assert_eq!(setting(&conn, "audit_chain_status").await, "broken");
    }

    #[tokio::test]
    async fn approval_phrase_is_stored_and_chains_from_genesis() {
        let conn = migrated().await;
        conn.execute(
            "INSERT INTO users (username, password_hash, created_at, is_admin) \
             VALUES ('john', 'test-hash', 1, 1)",
            (),
        )
        .await
        .unwrap();
        let phrase = "Red Dwarf login; one-time code re-entered at approval";
        append_approval(
            &conn,
            NewApproval {
                event_type: "journal_approve".into(),
                document_id: None,
                version_id: None,
                journal_id: None,
                original_sha256: None,
                signed_sha256: None,
                stamped_body_sha256: None,
                void_copy_sha256: None,
                approver_user_id: 1,
                approver_name: "John Lancaster".into(),
                auth_method: phrase.into(),
                reason: None,
                approved_at_utc: "2026-12-16T00:00:00Z".into(),
            },
        )
        .await
        .unwrap();
        let stored: String = {
            let mut rows = conn
                .query(
                    "SELECT prev_hash, auth_method FROM approval_event WHERE seq = 1",
                    (),
                )
                .await
                .unwrap();
            let row = rows.next().await.unwrap().unwrap();
            let prev: String = row.get(0).unwrap();
            let method: String = row.get(1).unwrap();
            assert_eq!(prev, GENESIS);
            method
        };
        assert_eq!(stored, phrase);
        assert!(!stored.contains("000000"));
        assert!(check(&conn).await.unwrap().intact());
    }
}
