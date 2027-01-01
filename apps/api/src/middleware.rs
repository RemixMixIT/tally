//! Middleware: gate protected routes behind a valid axum-login session (fully authenticated,
//! i.e. past 2FA), a Queeg hub SSO cookie, OR a valid OIDC access token issued by the
//! configured IdP.
//!
//! There is no legacy hashed-API-token path. Programmatic clients (Home Assistant, scripts)
//! authenticate with an OIDC bearer token from the same provider that powers `/mcp`.
//!
//! A user with `is_admin = 0` is read-only. That is the Finance login: GET and HEAD of
//! ordinary data, and nothing else, except document and journal routes when the user
//! holds `preparer` or `approver`. Those routes then go through the role check.
//! Existing admin users (`is_admin = 1`) are unchanged.
//! API tokens were removed; this flag is the least-privilege route the user table has.

use crate::auth::User;
use crate::auth_backend::AuthSession;
use crate::oidc;
use crate::AppState;
use axum::extract::{Request, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use std::sync::Arc;

pub async fn require_auth(
    State(state): State<Arc<AppState>>,
    auth_session: AuthSession,
    req: Request,
    next: Next,
) -> Result<Response, (StatusCode, &'static str)> {
    // 1) Web-UI session (axum-login) — present only after a full, post-2FA login.
    if let Some(user) = auth_session.user.as_ref() {
        return allow(user, req, next).await;
    }
    // 2) Queeg hub SSO cookie (same username as a Tally user). nginx already checked the grant.
    if let Some(user) = crate::queeg_sso::user_from_headers(state.as_ref(), req.headers()).await {
        return allow(&user, req, next).await;
    }
    // 3) OIDC access token from the configured IdP, for programmatic clients.
    if let Some(cfg) = &state.oidc {
        if let Some(raw) = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
        {
            if let Some(claims) = oidc::validate(cfg, raw.trim()).await {
                // Same scope model as /mcp: any valid token may read, but mutating requests
                // need the `write` scope (or the TALLY_MCP_WRITE self-host escape hatch).
                // Without this a "read-only" token could bypass the MCP gate by calling the
                // REST mutations directly.
                let is_read = matches!(*req.method(), Method::GET | Method::HEAD);
                if is_read || claims.has_scope("write") || oidc::write_allowed_by_env() {
                    return Ok(next.run(req).await);
                }
                return Err((StatusCode::FORBIDDEN, "token lacks write scope"));
            }
        }
    }
    Err((StatusCode::UNAUTHORIZED, "not authenticated"))
}

async fn allow(
    user: &User,
    req: Request,
    next: Next,
) -> Result<Response, (StatusCode, &'static str)> {
    if read_only_refuses(user.is_admin, user.role, req.method(), req.uri().path()) {
        return Err((StatusCode::FORBIDDEN, "read-only"));
    }
    Ok(next.run(req).await)
}

/// Shared read-only decision, including the document and journal exception.
///
/// Admins pass. A non-admin may GET or HEAD ordinary data, may log out, and may
/// call document and journal routes when `passes_read_only_gate` says so. The role
/// check still runs on those routes. Every other write stays refused.
pub(crate) fn read_only_refuses(
    is_admin: i64,
    role: Option<crate::auth::Role>,
    method: &Method,
    path: &str,
) -> bool {
    read_only_forbidden(is_admin, method, path) && !crate::access::passes_read_only_gate(role, path)
}

/// True when a non-admin user must be refused.
///
/// Admins pass through. A read-only user may GET or HEAD ordinary data, and may
/// log out. Writes, imports, deletes, admin pages, and settings are refused.
pub(crate) fn read_only_forbidden(is_admin: i64, method: &Method, path: &str) -> bool {
    if is_admin != 0 {
        return false;
    }
    if method == Method::POST && path == "/auth/logout" {
        return false;
    }
    if method != Method::GET && method != Method::HEAD {
        return true;
    }
    // The /api router middleware sees the path with the /api prefix already stripped.
    const BLOCKED: &[&str] = &[
        "/admin",
        "/consents",
        "/auth/2fa",
        "/api/ai/settings",
        "/ai/settings",
        "/api/telegram",
        "/telegram",
        "/api/routine",
        "/routine",
    ];
    BLOCKED
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_is_not_restricted() {
        assert!(!read_only_forbidden(1, &Method::POST, "/api/accounts"));
        assert!(!read_only_forbidden(
            1,
            &Method::DELETE,
            "/api/transactions/1"
        ));
        assert!(!read_only_forbidden(1, &Method::GET, "/admin"));
        assert!(!read_only_forbidden(1, &Method::GET, "/api/ai/settings"));
        assert!(!read_only_forbidden(1, &Method::PUT, "/api/telegram"));
    }

    #[test]
    fn read_only_may_list_and_may_not_write() {
        assert!(!read_only_forbidden(0, &Method::GET, "/api/accounts"));
        assert!(!read_only_forbidden(0, &Method::GET, "/api/family-summary"));
        assert!(!read_only_forbidden(0, &Method::GET, "/api/transactions"));
        assert!(read_only_forbidden(0, &Method::POST, "/api/family-summary"));
        assert!(!read_only_forbidden(0, &Method::HEAD, "/api/bills"));
        assert!(!read_only_forbidden(0, &Method::POST, "/auth/logout"));

        assert!(read_only_forbidden(0, &Method::POST, "/api/accounts"));
        assert!(read_only_forbidden(
            0,
            &Method::PATCH,
            "/api/transactions/4"
        ));
        assert!(read_only_forbidden(
            0,
            &Method::PUT,
            "/api/financial-items/1"
        ));
        assert!(read_only_forbidden(0, &Method::DELETE, "/api/bills/2"));
        assert!(read_only_forbidden(0, &Method::POST, "/api/csv/commit"));
        assert!(read_only_forbidden(0, &Method::POST, "/api/vanquis/import"));
        assert!(read_only_forbidden(0, &Method::POST, "/api/sync"));
        assert!(read_only_forbidden(0, &Method::POST, "/consents"));
        assert!(read_only_forbidden(0, &Method::POST, "/auth/2fa/enrol"));

        assert!(read_only_forbidden(0, &Method::GET, "/admin"));
        assert!(read_only_forbidden(0, &Method::GET, "/consents"));
        assert!(read_only_forbidden(0, &Method::GET, "/consents/3"));
        assert!(read_only_forbidden(0, &Method::GET, "/api/ai/settings"));
        assert!(read_only_forbidden(0, &Method::GET, "/ai/settings"));
        assert!(read_only_forbidden(0, &Method::GET, "/api/telegram"));
        assert!(read_only_forbidden(0, &Method::GET, "/telegram"));
        assert!(read_only_forbidden(0, &Method::GET, "/api/telegram/test"));
        assert!(read_only_forbidden(0, &Method::GET, "/telegram/test"));
        assert!(read_only_forbidden(0, &Method::GET, "/api/routine"));
        assert!(read_only_forbidden(0, &Method::GET, "/routine"));
        assert!(read_only_forbidden(0, &Method::GET, "/api/routine/fire"));
        assert!(read_only_forbidden(0, &Method::GET, "/routine/fire"));
    }

    #[test]
    fn preparer_passes_read_only_only_on_document_and_journal_writes() {
        use crate::auth::Role;
        let preparer = Some(Role::Preparer);
        let approver = Some(Role::Approver);
        let none = None;
        for path in [
            "/documents",
            "/documents/",
            "/api/documents",
            "/api/documents/12",
            "/journals",
            "/api/journals",
            "/api/journals/3/approve",
            "/journals/step-up",
            "/api/documents/step-up",
            "/api/documents/verify",
            "/api/documents/1/approve",
            "/api/documents/packs/1/approve",
        ] {
            assert!(
                !read_only_refuses(0, preparer, &Method::POST, path),
                "preparer post {path}"
            );
            assert!(
                !read_only_refuses(0, approver, &Method::POST, path),
                "approver post {path}"
            );
            assert!(
                read_only_refuses(0, none, &Method::POST, path),
                "no role post {path}"
            );
        }
        for (method, path) in [
            (Method::POST, "/api/accounts"),
            (Method::POST, "/accounts"),
            (Method::PUT, "/api/financial-items/1"),
            (Method::PATCH, "/api/transactions/4"),
            (Method::DELETE, "/api/bills/2"),
            (Method::POST, "/api/csv/commit"),
            (Method::POST, "/auth/2fa/enrol"),
            (Method::GET, "/admin"),
        ] {
            assert!(
                read_only_refuses(0, preparer, &method, path),
                "preparer still refused {path}"
            );
        }
        assert!(!read_only_refuses(0, none, &Method::POST, "/auth/logout"));
        assert!(!read_only_refuses(
            0,
            preparer,
            &Method::GET,
            "/api/accounts"
        ));
        assert!(!read_only_refuses(1, none, &Method::POST, "/api/accounts"));
    }
}
