//! GET /api/family-summary — totals only, for a signed-in Tally login.

use crate::family_summary;
use crate::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use chrono::Utc;
use serde_json::{json, Value};
use std::sync::Arc;

pub async fn get(State(state): State<Arc<AppState>>) -> Result<Json<Value>, (StatusCode, String)> {
    let world = state.db.load_finance_world().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("family summary failed: {e}"),
        )
    })?;
    let as_of = Utc::now().to_rfc3339();
    let summary = family_summary::summarise(&world, as_of);
    Ok(Json(json!(summary)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Crypto;
    use crate::db::Db;
    use axum::http::StatusCode;
    use base64::{engine::general_purpose::STANDARD as B64STD, Engine};
    use libsql::params;
    use serde_json::Value;
    use std::sync::Arc;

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

    fn cookie_header(res: &reqwest::Response) -> String {
        res.headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .map(|value| value.split(';').next().unwrap_or("").trim().to_string())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>()
            .join("; ")
    }

    #[tokio::test]
    async fn family_summary_is_read_only_for_non_admin() {
        let db = test_db().await;
        let uid = crate::auth::create_user(&db, "tally-loader", "a-strong-password")
            .await
            .unwrap();
        db.conn
            .execute("UPDATE users SET is_admin = 0 WHERE id = ?1", params![uid])
            .await
            .unwrap();
        let base = spawn(db).await;
        let client = reqwest::Client::new();

        let unauth = client
            .get(format!("{base}/api/family-summary"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let login = client
            .post(format!("{base}/auth/login"))
            .json(&serde_json::json!({
                "username": "tally-loader",
                "password": "a-strong-password"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        let cookie = cookie_header(&login);

        let get = client
            .get(format!("{base}/api/family-summary"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(get.status(), StatusCode::OK);
        let body: Value = get.json().await.unwrap();
        assert_eq!(body["source"], "Tally");
        assert!(body["as_of"].as_str().unwrap().len() > 10);
        assert!(body["john_personal"]["net_worth_gbp"].is_number());
        assert!(body["remixmix_limited"]["net_worth_gbp"].is_number());
        assert_eq!(body["john_personal"]["vat_reserve"]["available"], false);
        assert_eq!(
            body["remixmix_limited"]["corporation_tax_reserve"]["status"],
            "not_available"
        );
        assert!(body.get("accounts").is_none());

        let post = client
            .post(format!("{base}/api/family-summary"))
            .header(reqwest::header::COOKIE, &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(post.status(), StatusCode::FORBIDDEN);
    }
}

