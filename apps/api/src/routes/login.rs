//! Auth routes: setup wizard, login, 2FA enrol/verify/recovery, logout.
//!
//! Sessions are owned by axum-login + tower-sessions (see `auth_backend`); we no longer
//! hand-roll a sessions table or cookie. Credentials are verified with Argon2id and TOTP
//! 2FA is a partial-auth step: on first-factor success for a 2FA-enrolled user we stash the
//! user id in the tower-session under `PENDING_2FA_KEY` and only call `AuthSession::login`
//! once the TOTP (or a recovery code) checks out.

use crate::auth;
use crate::auth_backend::{AuthSession, Credentials};
use crate::ratelimit;
use crate::AppState;
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use std::net::SocketAddr;
use axum::Json;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;
use tower_sessions::Session;

/// tower-session key holding the user id of a first-factor-authenticated, awaiting-2FA login.
const PENDING_2FA_KEY: &str = "pending_2fa_uid";

/// Whether a trusted reverse proxy sits in front (TALLY_TRUST_PROXY=true). Only then is
/// X-Forwarded-For honoured; otherwise a direct caller could mint a fresh rate-limit
/// bucket per request by spoofing the header.
static TRUST_PROXY: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    std::env::var("TALLY_TRUST_PROXY")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
});

/// Client IP for rate-limiting keys: the TCP peer address, unless a trusted proxy is
/// declared — then the last X-Forwarded-For entry (the hop the proxy itself appended;
/// earlier entries are client-supplied and forgeable).
pub(crate) fn client_ip(addr: &SocketAddr, headers: &HeaderMap) -> String {
    if *TRUST_PROXY {
        if let Some(ip) = headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next_back())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return ip.to_string();
        }
    }
    addr.ip().to_string()
}

/// Standard 429 response when a rate-limit key is locked out.
fn too_many(wait: std::time::Duration) -> (StatusCode, String) {
    (
        StatusCode::TOO_MANY_REQUESTS,
        format!("too many attempts — retry in {}s", wait.as_secs().max(1)),
    )
}

#[derive(Debug, Deserialize)]
pub struct SetupBody {
    pub username: String,
    pub password: String,
}

async fn load_user(state: &Arc<AppState>, id: i64) -> Result<auth::User, (StatusCode, String)> {
    auth::find_user_by_id(&state.db, id)
        .await
        .map_err(internal)?
        .ok_or((StatusCode::UNAUTHORIZED, "user not found".into()))
}

/// First-run admin registration. Refuses once any user exists.
pub async fn setup(
    State(state): State<Arc<AppState>>,
    mut auth_session: AuthSession,
    Json(body): Json<SetupBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let count = auth::count_users(&state.db).await.map_err(internal)?;
    if count > 0 {
        return Err((StatusCode::FORBIDDEN, "setup already complete".into()));
    }
    if body.username.trim().is_empty() || body.password.len() < 12 {
        return Err((
            StatusCode::BAD_REQUEST,
            "username required, password ≥ 12 chars".into(),
        ));
    }
    let user_id = auth::create_user(&state.db, body.username.trim(), &body.password)
        .await
        .map_err(internal)?;
    let user = load_user(&state, user_id).await?;
    // First admin has no 2FA yet → establish a full session immediately.
    auth_session.login(&user).await.map_err(internal)?;
    let _ = auth::touch_last_login(&state.db, user_id).await;
    Ok(Json(json!({ "ok": true, "user_id": user_id })))
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    session: Session,
    mut auth_session: AuthSession,
    Json(body): Json<auth::LoginInput>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let key = format!("login:{}", client_ip(&addr, &headers));
    if let Err(wait) = ratelimit::check(&key) {
        return Err(too_many(wait));
    }
    let creds = Credentials {
        username: body.username.clone(),
        password: body.password.clone(),
    };
    let user = match auth_session.authenticate(creds).await {
        Ok(Some(u)) => u,
        Ok(None) => {
            ratelimit::record_failure(&key);
            return Err((StatusCode::UNAUTHORIZED, "invalid credentials".into()));
        }
        Err(e) => return Err(internal(e)),
    };
    ratelimit::record_success(&key);

    if user.totp_enrolled == 1 {
        // First factor OK but 2FA required: stash a pending id; do NOT log in yet.
        session
            .insert(PENDING_2FA_KEY, user.id)
            .await
            .map_err(internal)?;
        return Ok(Json(json!({ "ok": true, "requires_2fa": true })));
    }
    auth_session.login(&user).await.map_err(internal)?;
    let _ = auth::touch_last_login(&state.db, user.id).await;
    Ok(Json(json!({ "ok": true, "requires_2fa": false })))
}

pub async fn verify_2fa(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    session: Session,
    mut auth_session: AuthSession,
    Json(body): Json<auth::VerifyTotpInput>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let key = format!("2fa:{}", client_ip(&addr, &headers));
    if let Err(wait) = ratelimit::check(&key) {
        return Err(too_many(wait));
    }
    let Some(uid) = session
        .get::<i64>(PENDING_2FA_KEY)
        .await
        .map_err(internal)?
    else {
        return Err((StatusCode::UNAUTHORIZED, "no pending 2FA".into()));
    };
    let user = load_user(&state, uid).await?;
    let ok = auth::verify_totp_fresh(&state.db, &user, &body.code)
        .await
        .map_err(internal)?;
    if !ok {
        ratelimit::record_failure(&key);
        return Err((StatusCode::UNAUTHORIZED, "invalid code".into()));
    }
    ratelimit::record_success(&key);
    let _ = session.remove::<i64>(PENDING_2FA_KEY).await;
    auth_session.login(&user).await.map_err(internal)?;
    let _ = auth::touch_last_login(&state.db, user.id).await;
    Ok(Json(json!({ "ok": true })))
}

/// Signed-in Tally user for enrol and confirm.
///
/// A full axum-login session (past 2FA) wins. Otherwise the Queeg hub cookie,
/// the same two routes `require_auth` and `require_named_tally_user` accept.
/// A password-only awaiting-2FA session has neither, and an OIDC bearer has no
/// Tally user, so both stay unauthenticated. The read-only gate still runs in
/// `require_auth` before this handler.
async fn authenticated_user(
    state: &AppState,
    auth_session: &AuthSession,
    headers: &HeaderMap,
) -> Result<auth::User, (StatusCode, String)> {
    if let Some(user) = auth_session.user.clone() {
        return Ok(user);
    }
    if let Some(user) = crate::queeg_sso::user_from_headers(state, headers).await {
        return Ok(user);
    }
    Err((StatusCode::UNAUTHORIZED, "not authenticated".into()))
}

pub async fn enrol_2fa(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    auth_session: AuthSession,
) -> Result<Json<Value>, (StatusCode, String)> {
    let user = authenticated_user(state.as_ref(), &auth_session, &headers).await?;
    let secret = auth::fresh_totp_secret();
    let totp = auth::make_totp(&secret, &user.username).map_err(internal)?;
    let qr_png_b64 = totp.get_qr_base64().map_err(internal_str)?;
    let provisioning = totp.get_url();
    // The secret is NOT saved until confirm with a valid code.
    let secret_b64 = base64::engine::general_purpose::STANDARD.encode(&secret);
    Ok(Json(json!({
        "secret_b64": secret_b64,
        "qr_png_base64": qr_png_b64,
        "provisioning_uri": provisioning,
    })))
}

#[derive(Debug, Deserialize)]
pub struct ConfirmTotpBody {
    pub secret_b64: String,
    pub code: String,
}

#[derive(Debug, Serialize)]
pub struct ConfirmTotpReply {
    pub ok: bool,
    pub recovery_codes: Vec<String>,
}

pub async fn confirm_2fa(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    auth_session: AuthSession,
    Json(b): Json<ConfirmTotpBody>,
) -> Result<Json<ConfirmTotpReply>, (StatusCode, String)> {
    let user = authenticated_user(state.as_ref(), &auth_session, &headers).await?;
    let secret = base64::engine::general_purpose::STANDARD
        .decode(&b.secret_b64)
        .map_err(|e| (StatusCode::BAD_REQUEST, format!("bad secret_b64: {e}")))?;
    if !auth::verify_totp(&secret, &b.code, &user.username) {
        return Err((StatusCode::UNAUTHORIZED, "code didn't match".into()));
    }
    let codes = auth::new_recovery_codes(10);
    auth::save_totp_secret(&state.db, user.id, &secret, &codes)
        .await
        .map_err(internal)?;
    Ok(Json(ConfirmTotpReply {
        ok: true,
        recovery_codes: codes,
    }))
}

#[derive(Debug, Deserialize)]
pub struct RecoveryBody {
    pub code: String,
}

pub async fn recovery(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    session: Session,
    mut auth_session: AuthSession,
    Json(b): Json<RecoveryBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let key = format!("recovery:{}", client_ip(&addr, &headers));
    if let Err(wait) = ratelimit::check(&key) {
        return Err(too_many(wait));
    }
    let Some(uid) = session
        .get::<i64>(PENDING_2FA_KEY)
        .await
        .map_err(internal)?
    else {
        return Err((StatusCode::UNAUTHORIZED, "no pending 2FA".into()));
    };
    let user = load_user(&state, uid).await?;
    let ok = auth::consume_recovery_code(&state.db, &user, &b.code)
        .await
        .map_err(internal)?;
    if !ok {
        ratelimit::record_failure(&key);
        return Err((StatusCode::UNAUTHORIZED, "invalid recovery code".into()));
    }
    ratelimit::record_success(&key);
    let _ = session.remove::<i64>(PENDING_2FA_KEY).await;
    auth_session.login(&user).await.map_err(internal)?;
    let _ = auth::touch_last_login(&state.db, user.id).await;
    Ok(Json(json!({ "ok": true })))
}

pub async fn logout(mut auth_session: AuthSession) -> Result<impl IntoResponse, (StatusCode, String)> {
    auth_session.logout().await.map_err(internal)?;
    let mut res = Json(json!({ "ok": true })).into_response();
    // Hub cookie is shared across *.remixmix.co.uk; clear it so one sign-out covers all apps.
    if let Ok(value) = "queeg_session=deleted; Domain=.remixmix.co.uk; Path=/; Max-Age=0; HttpOnly; SameSite=Lax"
        .parse()
    {
        res.headers_mut().append(header::SET_COOKIE, value);
    }
    Ok(res)
}

pub async fn me(
    State(state): State<Arc<AppState>>,
    session: Session,
    auth_session: AuthSession,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, String)> {
    let setup_required = auth::count_users(&state.db).await.unwrap_or(0) == 0;
    if setup_required {
        return Ok(Json(json!({
            "setup_required": true,
            "authenticated": false,
        })));
    }
    match auth_session.user {
        Some(user) => Ok(Json(json!({
            "authenticated": true,
            "awaiting_2fa": false,
            "totp_enrolled": user.totp_enrolled == 1,
            "username": user.username,
            "setup_required": false,
        }))),
        None => {
            if let Some(user) = crate::queeg_sso::user_from_headers(state.as_ref(), &headers).await {
                return Ok(Json(json!({
                    "authenticated": true,
                    "awaiting_2fa": false,
                    "totp_enrolled": user.totp_enrolled == 1,
                    "username": user.username,
                    "setup_required": false,
                })));
            }
            let pending: Option<i64> = session.get(PENDING_2FA_KEY).await.unwrap_or(None);
            Ok(Json(json!({
                "authenticated": false,
                "awaiting_2fa": pending.is_some(),
                "setup_required": false,
            })))
        }
    }
}

// Log the real error server-side; never echo internals to an (unauthenticated) caller.
fn internal<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    tracing::error!("auth route internal error: {e}");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
}
fn internal_str(e: impl std::fmt::Display) -> (StatusCode, String) {
    internal(e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Crypto;
    use crate::db::Db;
    use base64::engine::general_purpose::STANDARD as B64STD;
    use libsql::params;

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

    async fn spawn(db: Db) -> String {
        let state = Arc::new(crate::AppState {
            db: db.clone(),
            tl: crate::clients::truelayer::TrueLayerClient::new(
                "test".into(),
                "test".into(),
                "http://127.0.0.1".into(),
            )
            .unwrap(),
            notifier: crate::notifier::Notifier::from_env(),
            ai: crate::ai::AiClient::new(db),
            oidc: None,
        });
        let session_store = crate::session_store::LibsqlSessionStore::new(state.db.conn.clone());
        session_store.migrate().await.unwrap();
        let session_layer = tower_sessions::SessionManagerLayer::new(session_store)
            .with_secure(false)
            .with_same_site(tower_sessions::cookie::SameSite::Lax);
        let auth_layer = axum_login::AuthManagerLayerBuilder::new(
            crate::auth_backend::Backend::new(state.db.clone()),
            session_layer,
        )
        .build();
        let app = crate::routes::router(state).layer(auth_layer);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        format!("http://{addr}")
    }

    fn set_cookie(res: &reqwest::Response) -> String {
        res.headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .map(|value| value.split(';').next().unwrap_or("").trim().to_string())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn sso_cookie(username: &str) -> String {
        let secret = std::env::var("QUEEG_SSO_SECRET").expect("QUEEG_SSO_SECRET");
        assert!(!secret.trim().is_empty(), "QUEEG_SSO_SECRET is empty");
        #[derive(serde::Serialize)]
        struct Claims {
            sub: String,
            exp: i64,
        }
        let token = jsonwebtoken::encode(
            &jsonwebtoken::Header::default(),
            &Claims {
                sub: username.to_string(),
                exp: chrono::Utc::now().timestamp() + 3600,
            },
            &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
        )
        .unwrap();
        format!("queeg_session={token}")
    }

    async fn body_of(res: reqwest::Response) -> (StatusCode, String) {
        let status = res.status();
        let text = res.text().await.unwrap();
        (StatusCode::from_u16(status.as_u16()).unwrap(), text)
    }

    /// Parse an enrol body without putting the secret into an assertion message.
    fn enrol_secret(text: &str, username: &str) -> Vec<u8> {
        let body: Value = serde_json::from_str(text).unwrap();
        let secret_b64 = body
            .get("secret_b64")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let secret = base64::engine::general_purpose::STANDARD
            .decode(secret_b64)
            .unwrap_or_default();
        let qr = body
            .get("qr_png_base64")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let uri = body
            .get("provisioning_uri")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        assert!(!secret.is_empty(), "enrol secret missing for {username}");
        assert!(qr.len() > 20, "enrol qr missing for {username}");
        assert!(
            uri.starts_with("otpauth://"),
            "enrol uri missing for {username}"
        );
        secret
    }

    fn current_code(secret: &[u8], username: &str) -> String {
        let totp = auth::make_totp(secret, username).unwrap();
        let now = chrono::Utc::now().timestamp() as u64;
        totp.generate((now / 30) * 30)
    }

    async fn post_enrol(
        client: &reqwest::Client,
        base: &str,
        cookie: Option<&str>,
        bearer: bool,
    ) -> (StatusCode, String) {
        let mut req = client.post(format!("{base}/auth/2fa/enrol"));
        if let Some(cookie) = cookie {
            req = req.header(reqwest::header::COOKIE, cookie);
        }
        if bearer {
            req = req.header(
                reqwest::header::AUTHORIZATION,
                "Bearer not-a-tally-user",
            );
        }
        body_of(req.send().await.unwrap()).await
    }

    #[tokio::test]
    async fn hub_sso_admin_enrols_2fa_session_still_works_pending_and_readonly_refused() {
        let db = test_db().await;
        let base = spawn(db.clone()).await;
        let client = reqwest::Client::new();

        let (status, text) = post_enrol(&client, &base, None, false).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "anonymous enrol: {text}");
        assert!(text.contains("not authenticated"));

        let (status, text) = post_enrol(&client, &base, None, true).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "bearer enrol: {text}");

        let setup = client
            .post(format!("{base}/auth/setup"))
            .json(&json!({
                "username": "ada",
                "password": "correct-horse-battery"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(setup.status(), reqwest::StatusCode::OK);
        let ada_cookie = set_cookie(&setup);
        assert!(!ada_cookie.is_empty());

        let (status, text) = post_enrol(&client, &base, Some(&ada_cookie), false).await;
        assert_eq!(status, StatusCode::OK, "session enrol: {text}");
        let ada_secret = enrol_secret(&text, "ada");
        let ada_code = current_code(&ada_secret, "ada");
        let confirm = client
            .post(format!("{base}/auth/2fa/confirm"))
            .header(reqwest::header::COOKIE, &ada_cookie)
            .json(&json!({
                "secret_b64": B64STD.encode(&ada_secret),
                "code": ada_code,
            }))
            .send()
            .await
            .unwrap();
        let (status, text) = body_of(confirm).await;
        assert_eq!(status, StatusCode::OK, "session confirm: {text}");
        let confirmed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(confirmed.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            confirmed
                .get("recovery_codes")
                .and_then(|v| v.as_array())
                .map(|codes| codes.len()),
            Some(10)
        );
        let ada = auth::find_user_by_username(&db, "ada")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ada.totp_enrolled, 1);

        let pending_login = client
            .post(format!("{base}/auth/login"))
            .json(&json!({
                "username": "ada",
                "password": "correct-horse-battery"
            }))
            .send()
            .await
            .unwrap();
        let pending_cookie = set_cookie(&pending_login);
        let pending_body: Value = pending_login.json().await.unwrap();
        assert_eq!(pending_body.get("requires_2fa").and_then(|v| v.as_bool()), Some(true));
        assert!(!pending_cookie.is_empty());
        let (status, text) = post_enrol(&client, &base, Some(&pending_cookie), false).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "awaiting-2fa enrol: {text}");
        assert!(text.contains("not authenticated"));

        let hub_id = auth::create_user(&db, "hub", "a-strong-password")
            .await
            .unwrap();
        db.conn
            .execute(
                "UPDATE users SET is_admin = 1 WHERE id = ?1",
                params![hub_id],
            )
            .await
            .unwrap();
        let hub_cookie = sso_cookie("hub");
        let (status, text) = post_enrol(&client, &base, Some(&hub_cookie), false).await;
        assert_eq!(status, StatusCode::OK, "hub enrol: {text}");
        let hub_secret = enrol_secret(&text, "hub");
        let hub_code = current_code(&hub_secret, "hub");
        let hub_confirm = client
            .post(format!("{base}/auth/2fa/confirm"))
            .header(reqwest::header::COOKIE, &hub_cookie)
            .json(&json!({
                "secret_b64": B64STD.encode(&hub_secret),
                "code": hub_code,
            }))
            .send()
            .await
            .unwrap();
        let (status, text) = body_of(hub_confirm).await;
        assert_eq!(status, StatusCode::OK, "hub confirm: {text}");
        let hub_body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(hub_body.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            hub_body
                .get("recovery_codes")
                .and_then(|v| v.as_array())
                .map(|codes| codes.len()),
            Some(10)
        );
        let hub = auth::find_user_by_username(&db, "hub")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hub.totp_enrolled, 1);

        let reader_id = auth::create_user(&db, "reader", "a-strong-password")
            .await
            .unwrap();
        db.conn
            .execute(
                "UPDATE users SET is_admin = 0 WHERE id = ?1",
                params![reader_id],
            )
            .await
            .unwrap();
        let reader_login = client
            .post(format!("{base}/auth/login"))
            .json(&json!({
                "username": "reader",
                "password": "a-strong-password"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(reader_login.status(), reqwest::StatusCode::OK);
        let reader_cookie = set_cookie(&reader_login);
        assert!(!reader_cookie.is_empty());
        let (status, text) = post_enrol(&client, &base, Some(&reader_cookie), false).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "read-only enrol: {text}");
        assert!(text.contains("read-only"));
        let reader_confirm = client
            .post(format!("{base}/auth/2fa/confirm"))
            .header(reqwest::header::COOKIE, &reader_cookie)
            .json(&json!({
                "secret_b64": B64STD.encode(&hub_secret),
                "code": "000000",
            }))
            .send()
            .await
            .unwrap();
        let (status, text) = body_of(reader_confirm).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "read-only confirm: {text}");
        assert!(text.contains("read-only"));
    }
}
