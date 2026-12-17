//! Who may call document and journal routes.
//!
//! A caller must be a named Tally user (session or Red Dwarf login). An OIDC bearer
//! has no `users` row and is refused, including on the waiting count. `is_admin` is
//! not a document or journal right. Step-up re-checks John's one-time code and
//! refuses a code that was already used. The code is not stored.

use crate::auth::{self, Role, User};
use crate::auth_backend::AuthSession;
use crate::db::Db;
use crate::AppState;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use libsql::params;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInRoute {
    TallySession,
    RedDwarf,
}

impl SignInRoute {
    /// How the approver reached this request, plus the step-up fact. Nothing else:
    /// sessions do not record a password check, so the phrase does not claim one.
    pub fn auth_method(self) -> &'static str {
        match self {
            Self::TallySession => "Tally session; one-time code re-entered at approval",
            Self::RedDwarf => "Red Dwarf login; one-time code re-entered at approval",
        }
    }
}

#[derive(Clone)]
pub struct Caller {
    pub user: User,
    pub sign_in: SignInRoute,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepUpError {
    NotApprover,
    /// Wrong code, reused code, or no enrolment. The code itself is not retained.
    Refused,
    Unavailable,
}

#[derive(Debug)]
pub struct StepUp {
    pub approver_user_id: i64,
    pub auth_method: &'static str,
}

/// True only for `GET /api/documents/waiting-count` (and the same path after nest stripping).
pub fn is_waiting_count(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    let path = path.trim_end_matches('/');
    path == "/waiting-count"
        || path == "/documents/waiting-count"
        || path == "/api/documents/waiting-count"
}

/// Named users with no role may read the waiting count. Every other document or journal
/// path needs `approver` or `preparer`. Bearers are not named users.
pub fn gate(named_user: bool, role: Option<Role>, method: &Method, path: &str) -> bool {
    if !named_user {
        return false;
    }
    if method == Method::GET && is_waiting_count(path) {
        return true;
    }
    matches!(role, Some(Role::Approver | Role::Preparer))
}

/// Whether `role` may pass the shared read-only gate (`is_admin = 0`) on `path`.
///
/// The read-only gate runs before this module's role check and refuses every write
/// from a non-admin. Document and journal routes are the exception: `preparer` and
/// `approver` pass that gate, and the role check then decides the action. Every
/// other route stays admin-only for writes. A named user with no role does not pass.
pub fn passes_read_only_gate(role: Option<Role>, path: &str) -> bool {
    if !matches!(role, Some(Role::Approver | Role::Preparer)) {
        return false;
    }
    is_document_or_journal_path(path)
}

/// `preparer` never approves. Approve and void-approve paths stay refused for that
/// role after the read-only gate. Requesting a void is a different path and is not
/// matched here. `approver` is not refused by this check.
pub fn preparer_refused_on_approve(role: Option<Role>, path: &str) -> bool {
    role == Some(Role::Preparer) && is_approve_path(path)
}

fn normalized_path(path: &str) -> &str {
    let path = path.split('?').next().unwrap_or(path);
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        "/"
    } else {
        path
    }
}

fn is_document_or_journal_path(path: &str) -> bool {
    const PREFIXES: &[&str] = &["/api/documents", "/documents", "/api/journals", "/journals"];
    let path = normalized_path(path);
    PREFIXES
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
}

fn is_approve_path(path: &str) -> bool {
    let path = normalized_path(path);
    path.ends_with("/approve") || path.ends_with("/void-approve")
}

pub fn require_document_role(caller: &Caller) -> Result<(), (StatusCode, &'static str)> {
    if matches!(caller.user.role, Some(Role::Approver | Role::Preparer)) {
        Ok(())
    } else {
        Err((StatusCode::FORBIDDEN, "forbidden"))
    }
}

pub async fn require_named_tally_user(
    State(state): State<Arc<AppState>>,
    auth_session: AuthSession,
    mut req: Request,
    next: Next,
) -> Result<Response, (StatusCode, &'static str)> {
    let (user, sign_in) = if let Some(user) = auth_session.user {
        (user, SignInRoute::TallySession)
    } else if let Some(user) =
        crate::queeg_sso::user_from_headers(state.as_ref(), req.headers()).await
    {
        (user, SignInRoute::RedDwarf)
    } else {
        // Valid OIDC bearers reach here with no users row. Refuse them.
        return Err((StatusCode::FORBIDDEN, "forbidden"));
    };
    if !gate(true, user.role, req.method(), req.uri().path()) {
        return Err((StatusCode::FORBIDDEN, "forbidden"));
    }
    req.extensions_mut().insert(Caller { user, sign_in });
    Ok(next.run(req).await)
}

/// Check the approver's current one-time code. Reloads the user so a code already
/// consumed (including at login) cannot be replayed from a stale session copy.
/// On success the returned phrase is what an approval row records. The code is not.
pub async fn step_up(db: &Db, caller: &Caller, code: &str) -> Result<StepUp, StepUpError> {
    if caller.user.role != Some(Role::Approver) {
        return Err(StepUpError::NotApprover);
    }
    let user = match auth::find_user_by_id(db, caller.user.id).await {
        Ok(Some(user)) => user,
        Ok(None) => return Err(StepUpError::Unavailable),
        Err(_) => return Err(StepUpError::Unavailable),
    };
    if user.role != Some(Role::Approver) {
        return Err(StepUpError::NotApprover);
    }
    match auth::verify_totp_fresh(db, &user, code).await {
        Ok(true) => Ok(StepUp {
            approver_user_id: user.id,
            auth_method: caller.sign_in.auth_method(),
        }),
        Ok(false) => Err(StepUpError::Refused),
        Err(_) => Err(StepUpError::Unavailable),
    }
}

/// Documents in `pending` and journals in `proposed`. Both are zero until those tables exist.
pub async fn waiting_counts(db: &Db) -> anyhow::Result<(i64, i64)> {
    let documents = count_status(db, "document", "pending").await?;
    let journals = count_status(db, "journal", "proposed").await?;
    Ok((documents, journals))
}

async fn count_status(db: &Db, table: &str, status: &str) -> anyhow::Result<i64> {
    if !table_exists(db, table).await? {
        return Ok(0);
    }
    let sql = format!("SELECT COUNT(*) FROM {table} WHERE status = ?1");
    let mut rows = db.conn.query(&sql, params![status]).await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("count produced no row"))?;
    Ok(row.get(0)?)
}

async fn table_exists(db: &Db, name: &str) -> anyhow::Result<bool> {
    let mut rows = db
        .conn
        .query(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![name],
        )
        .await?;
    Ok(rows.next().await?.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{self, Role};
    use crate::crypto::Crypto;
    use crate::db::Db;
    use base64::engine::general_purpose::STANDARD as B64STD;
    use base64::Engine;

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

    async fn user_with_role(db: &Db, username: &str, role: Option<&str>) -> User {
        let id = auth::create_user(db, username, "a-strong-password")
            .await
            .unwrap();
        if let Some(role) = role {
            db.conn
                .execute(
                    "UPDATE users SET role = ?1 WHERE id = ?2",
                    params![role, id],
                )
                .await
                .unwrap();
        }
        auth::find_user_by_id(db, id).await.unwrap().unwrap()
    }

    fn caller(user: User, sign_in: SignInRoute) -> Caller {
        Caller { user, sign_in }
    }

    #[test]
    fn waiting_count_is_open_only_to_a_named_user() {
        let get = Method::GET;
        let post = Method::POST;
        let none = None;
        let approver = Some(Role::Approver);
        for path in [
            "/waiting-count",
            "/documents/waiting-count",
            "/api/documents/waiting-count",
            "/api/documents/waiting-count/",
        ] {
            assert!(gate(true, none, &get, path), "{path}");
            assert!(gate(true, approver, &get, path), "{path}");
            assert!(!gate(false, approver, &get, path), "{path}");
            assert!(!gate(true, none, &post, path), "{path}");
        }
    }

    #[test]
    fn document_and_journal_routes_need_a_role_and_refuse_bearers() {
        let get = Method::GET;
        let post = Method::POST;
        let paths = [
            "/api/documents",
            "/documents",
            "/",
            "/api/documents/12",
            "/api/journals",
            "/journals",
            "/api/journals/3/approve",
            "/journals/step-up",
            "/api/documents/step-up",
            "/api/documents/verify",
            "/api/documents/packs/1/approve",
        ];
        for path in paths {
            assert!(!gate(true, None, &get, path), "no role {path}");
            assert!(!gate(true, None, &post, path), "no role post {path}");
            assert!(
                !gate(false, Some(Role::Approver), &get, path),
                "bearer {path}"
            );
            assert!(
                gate(true, Some(Role::Approver), &get, path),
                "approver {path}"
            );
            assert!(
                gate(true, Some(Role::Preparer), &post, path),
                "preparer {path}"
            );
        }
    }

    #[test]
    fn read_only_gate_lets_preparer_and_approver_onto_document_and_journal_routes_only() {
        let preparer = Some(Role::Preparer);
        let approver = Some(Role::Approver);
        let none = None;
        for path in [
            "/documents",
            "/documents/",
            "/documents/12",
            "/api/documents",
            "/api/documents/12?x=1",
            "/journals",
            "/api/journals",
            "/api/journals/3/approve",
            "/journals/4/void-approve",
            "/api/documents/step-up",
            "/api/documents/verify",
            "/api/documents/packs/1/approve",
        ] {
            assert!(passes_read_only_gate(preparer, path), "preparer {path}");
            assert!(passes_read_only_gate(approver, path), "approver {path}");
            assert!(!passes_read_only_gate(none, path), "no role {path}");
        }
        for path in [
            "/api/accounts",
            "/accounts",
            "/admin",
            "/documentation",
            "/api/documents-other",
            "/api/journal",
            "/api/journals-extra",
            "/auth/logout",
            "/api/csv/commit",
        ] {
            assert!(!passes_read_only_gate(preparer, path), "preparer {path}");
            assert!(!passes_read_only_gate(approver, path), "approver {path}");
        }
    }

    #[test]
    fn preparer_is_refused_on_approve_paths_and_approver_is_not() {
        let preparer = Some(Role::Preparer);
        let approver = Some(Role::Approver);
        for path in [
            "/api/journals/3/approve",
            "/journals/3/approve/",
            "/api/documents/9/approve",
            "/3/approve",
            "/api/documents/9/void-approve",
            "/journals/2/void-approve",
        ] {
            assert!(preparer_refused_on_approve(preparer, path), "{path}");
            assert!(!preparer_refused_on_approve(approver, path), "{path}");
            assert!(!preparer_refused_on_approve(None, path), "{path}");
        }
        for path in [
            "/api/documents",
            "/api/journals",
            "/api/documents/9/void",
            "/api/journals/2/withdraw",
            "/api/documents/step-up",
            "/api/journals/step-up",
            "/api/documents/verify",
            "/api/documents/1/signed",
        ] {
            assert!(!preparer_refused_on_approve(preparer, path), "{path}");
        }
    }

    #[test]
    fn auth_method_records_the_route_and_the_step_up_only() {
        for phrase in [
            SignInRoute::TallySession.auth_method(),
            SignInRoute::RedDwarf.auth_method(),
        ] {
            assert!(phrase.contains("one-time code re-entered at approval"));
            assert!(!phrase.to_ascii_lowercase().contains("password"));
            assert!(!phrase.contains("000000"));
        }
        assert_eq!(
            SignInRoute::TallySession.auth_method(),
            "Tally session; one-time code re-entered at approval"
        );
        assert_eq!(
            SignInRoute::RedDwarf.auth_method(),
            "Red Dwarf login; one-time code re-entered at approval"
        );
    }

    #[tokio::test]
    async fn waiting_counts_are_zero_on_empty_tables_then_count_open_rows() {
        let db = test_db().await;
        assert_eq!(waiting_counts(&db).await.unwrap(), (0, 0));
        db.conn
            .execute_batch(
                "INSERT INTO document (created_at, status) VALUES
                    ('2026-12-16T00:00:00Z', 'pending'),
                    ('2026-12-16T00:00:00Z', 'approved');
                 INSERT INTO journal (journal_date, narration, status, source, prepared_at) VALUES
                    ('2026-12-16', 'Synthetic test record', 'proposed', 'manual', '2026-12-16T00:00:00Z'),
                    ('2026-12-16', 'Synthetic test record', 'withdrawn', 'manual', '2026-12-16T00:00:00Z');",
            )
            .await
            .unwrap();
        assert_eq!(waiting_counts(&db).await.unwrap(), (1, 1));
    }

    #[tokio::test]
    async fn step_up_refuses_a_wrong_code_a_reused_code_and_anyone_but_the_approver() {
        let db = test_db().await;
        let approver = user_with_role(&db, "ada", Some("approver")).await;
        let secret = auth::fresh_totp_secret();
        auth::save_totp_secret(&db, approver.id, &secret, &auth::new_recovery_codes(2))
            .await
            .unwrap();
        let approver = auth::find_user_by_id(&db, approver.id)
            .await
            .unwrap()
            .unwrap();
        let totp = auth::make_totp(&secret, &approver.username).unwrap();
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        let code = totp.generate((now / 30) * 30);
        let ada = caller(approver.clone(), SignInRoute::TallySession);

        let refused = step_up(&db, &ada, "000000").await.unwrap_err();
        assert_eq!(refused, StepUpError::Refused);
        let still = auth::find_user_by_id(&db, approver.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            still.last_totp_step, 0,
            "a wrong code must not consume a step"
        );

        let ok = step_up(&db, &ada, &code).await.unwrap();
        assert_eq!(ok.approver_user_id, approver.id);
        assert_eq!(ok.auth_method, SignInRoute::TallySession.auth_method());
        assert!(!ok.auth_method.contains(&code));

        let again = step_up(&db, &ada, &code).await.unwrap_err();
        assert_eq!(again, StepUpError::Refused);

        let preparer = user_with_role(&db, "prep", Some("preparer")).await;
        let preparer_secret = auth::fresh_totp_secret();
        auth::save_totp_secret(
            &db,
            preparer.id,
            &preparer_secret,
            &auth::new_recovery_codes(1),
        )
        .await
        .unwrap();
        let preparer = auth::find_user_by_id(&db, preparer.id)
            .await
            .unwrap()
            .unwrap();
        let preparer_code = auth::make_totp(&preparer_secret, &preparer.username)
            .unwrap()
            .generate((now / 30) * 30);
        let err = step_up(
            &db,
            &caller(preparer.clone(), SignInRoute::RedDwarf),
            &preparer_code,
        )
        .await
        .unwrap_err();
        assert_eq!(err, StepUpError::NotApprover);
        let preparer = auth::find_user_by_id(&db, preparer.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(preparer.last_totp_step, 0);

        let plain = user_with_role(&db, "fin", None).await;
        let err = step_up(&db, &caller(plain, SignInRoute::TallySession), &code)
            .await
            .unwrap_err();
        assert_eq!(err, StepUpError::NotApprover);
    }

    #[tokio::test]
    async fn step_up_uses_the_stored_step_not_a_stale_session_copy() {
        let db = test_db().await;
        let approver = user_with_role(&db, "ada", Some("approver")).await;
        let secret = auth::fresh_totp_secret();
        auth::save_totp_secret(&db, approver.id, &secret, &auth::new_recovery_codes(1))
            .await
            .unwrap();
        let approver = auth::find_user_by_id(&db, approver.id)
            .await
            .unwrap()
            .unwrap();
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        let step = (now / 30) as i64;
        let code = auth::make_totp(&secret, &approver.username)
            .unwrap()
            .generate((now / 30) * 30);
        db.conn
            .execute(
                "UPDATE users SET last_totp_step = ?1 WHERE id = ?2",
                params![step, approver.id],
            )
            .await
            .unwrap();
        let mut stale = approver.clone();
        stale.last_totp_step = 0;
        let err = step_up(&db, &caller(stale, SignInRoute::RedDwarf), &code)
            .await
            .unwrap_err();
        assert_eq!(err, StepUpError::Refused);
    }

    #[tokio::test]
    async fn an_approver_with_no_enrolment_is_refused() {
        let db = test_db().await;
        let approver = user_with_role(&db, "ada", Some("approver")).await;
        let err = step_up(&db, &caller(approver, SignInRoute::TallySession), "123456")
            .await
            .unwrap_err();
        assert_eq!(err, StepUpError::Refused);
    }
}
