pub mod api;
pub mod auth;
pub mod consents;
pub mod dashboard;
pub mod healthz;
pub mod login;
pub mod mcp;
pub mod mcp_render;
pub mod oauth;

use crate::AppState;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, patch, post, put};
use axum::Router;
use std::sync::Arc;
use tower_http::services::ServeDir;

pub fn router(state: Arc<AppState>) -> Router {
    // CSV import accepts a larger body than axum's 2 MB default; cap it explicitly to bound memory.
    let csv_routes = Router::new()
        .route("/csv/preview", post(api::csv_import::preview))
        .route("/csv/commit", post(api::csv_import::commit))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024));

    // Authenticated JSON API.
    let api_routes = Router::new()
        .route("/accounts", get(api::accounts::list).post(api::accounts::create))
        .route("/accounts/{id}", patch(api::accounts::patch))
        .route("/consents/{id}/rename", patch(consents::rename))
        .route("/transactions", get(api::transactions::list))
        .route("/transactions/summary", get(api::transactions::spending_summary))
        .route(
            "/transactions/review",
            get(api::transactions::review),
        )
        .route(
            "/transactions/apply-learned",
            post(api::transactions::apply_learned),
        )
        .route(
            "/transactions/transfers",
            get(api::transactions::transfers),
        )
        .route(
            "/transactions/{id}",
            get(api::transactions::get_one).patch(api::transactions::patch),
        )
        .route(
            "/transactions/{id}/pair-suggestions",
            get(api::transactions::pair_suggestions),
        )
        .route(
            "/transactions/{id}/pair",
            post(api::transactions::pair).delete(api::transactions::unpair),
        )
        .route(
            "/transactions/{id}/unmatchable",
            post(api::transactions::mark_unmatchable).delete(api::transactions::clear_unmatchable),
        )
        .route(
            "/transactions/{id}/await",
            delete(api::transactions::clear_await),
        )
        .route(
            "/categories",
            get(api::categories::list).post(api::categories::create),
        )
        .route(
            "/categories/{id}",
            patch(api::categories::update).delete(api::categories::delete),
        )
        .route("/tags", get(api::tags::list).post(api::tags::create))
        .route("/tags/attach", post(api::tags::attach))
        .route("/tags/{txn_id}/{tag_id}", delete(api::tags::detach))
        .route("/rules", get(api::rules::list).post(api::rules::create))
        .route("/rules/{id}", delete(api::rules::delete))
        .route("/rules/{id}/toggle", post(api::rules::toggle))
        .route("/rules/{id}/test", post(api::rules::test_one))
        .route("/rules/run-all", post(api::rules::run_all))
        .route("/budgets", get(api::budgets::list).post(api::budgets::create))
        .route("/budgets/{id}", delete(api::budgets::delete))
        .route("/budgets/{id}/status", get(api::budgets::status))
        .route("/safe-to-spend", get(api::safe_to_spend::get_status))
        .route(
            "/safe-to-spend/config",
            get(api::safe_to_spend::get_config).put(api::safe_to_spend::put_config),
        )
        // Planning / "Ahead" forecast layer
        .route("/ahead", get(api::ahead::get_ahead))
        .route(
            "/plan/accounts",
            get(api::plan::list_accounts).post(api::plan::create_account),
        )
        .route("/plan/accounts/sync", post(api::plan::sync_accounts))
        .route(
            "/plan/actions",
            get(api::plan::get_actions).put(api::plan::put_actions),
        )
        .route(
            "/plan/accounts/{id}",
            patch(api::plan::patch_account).delete(api::plan::delete_account),
        )
        .route(
            "/plan/events",
            get(api::plan::list_events).post(api::plan::create_event),
        )
        .route(
            "/plan/events/{id}",
            patch(api::plan::patch_event).delete(api::plan::delete_event),
        )
        .route("/goals", get(api::goals::list).post(api::goals::create))
        .route(
            "/goals/{id}",
            patch(api::goals::patch).delete(api::goals::delete),
        )
        .route("/bills", get(api::bills::list).post(api::bills::create))
        .route("/bills/upcoming", get(api::bills::upcoming))
        .route("/bills/amount-exceptions", get(api::bills::amount_exceptions))
        .route("/bills/confirm-match", post(api::bills::confirm_match))
        .route("/bills/funding", get(api::bills::funding))
        .route(
            "/bills/{id}",
            patch(api::bills::update).delete(api::bills::delete),
        )
        .route(
            "/reminders",
            get(api::reminders::list).post(api::reminders::create),
        )
        .route(
            "/reminders/{id}",
            patch(api::reminders::update).delete(api::reminders::delete),
        )
        .route("/reminders/{id}/tick", post(api::reminders::tick))
        .route("/reminders/{id}/untick", post(api::reminders::untick))
        .route(
            "/telegram",
            get(api::telegram::get).put(api::telegram::put),
        )
        .route("/telegram/test", post(api::telegram::test))
        .route(
            "/routine",
            get(api::routine::get).put(api::routine::put),
        )
        .route("/routine/fire", post(api::routine::fire))
        .route("/sync/status", get(consents::api_recent_transactions))
        .route("/sync", post(consents::sync_all))
        .merge(csv_routes)
        .route(
            "/ai/settings",
            get(api::ai::get_settings)
                .put(api::ai::update_settings)
                .post(api::ai::update_settings)
                .patch(api::ai::update_settings),
        )
        .route("/ai/transactions/{id}/suggest", post(api::ai::suggest_one))
        .route("/ai/transactions/bulk", post(api::ai::bulk))
        // Investments
        .route(
            "/brokers",
            get(api::holdings::list_brokers).post(api::holdings::create_broker),
        )
        .route("/brokers/{id}", delete(api::holdings::delete_broker))
        .route(
            "/holdings",
            get(api::holdings::list_holdings).post(api::holdings::create_holding),
        )
        .route("/holdings/{id}", delete(api::holdings::delete_holding))
        .route("/holdings/sync-quotes", post(api::holdings::sync_quotes))
        .route("/holdings/symbol-search", get(api::holdings::symbol_search))
        .route("/holdings/history", get(api::holdings::symbol_history))
        .route(
            "/holdings/portfolio-history",
            get(api::holdings::portfolio_history),
        )
        .route("/holdings/net-worth", get(api::holdings::net_worth))
        .route(
            "/retirement-forecast",
            get(api::retirement::get).put(api::retirement::put),
        )
        .route(
            "/retirement-forecast/notes",
            get(api::retirement::get_notes).put(api::retirement::put_notes),
        )
        .route(
            "/net-worth/daily",
            get(api::retirement::net_worth_history),
        )
        .route(
            "/holdings/{id}/activities",
            get(api::holdings::list_activities),
        )
        .route("/activities", post(api::holdings::create_activity))
        .route(
            "/activities/{id}",
            patch(api::holdings::update_activity).delete(api::holdings::delete_activity),
        )
        // Manual assets/liabilities (0014). Distinct from /holdings (broker/Yahoo).
        .route(
            "/financial-items",
            get(api::finance::list_items).post(api::finance::create_item),
        )
        .route(
            "/financial-items/{id}",
            get(api::finance::get_item)
                .put(api::finance::update_item)
                .delete(api::finance::delete_item),
        )
        .route(
            "/financial-items/{id}/valuations",
            get(api::finance::list_valuations).post(api::finance::create_valuation),
        )
        .route("/valuations/{id}", put(api::finance::update_valuation))
        .route(
            "/financial-items/{id}/holdings",
            get(api::finance::list_item_holdings).post(api::finance::create_item_holding),
        )
        .route(
            "/register-holdings",
            get(api::finance::list_register_holdings),
        )
        .route(
            "/item-holdings/{id}",
            put(api::finance::update_item_holding).delete(api::finance::delete_item_holding),
        )
        .route(
            "/properties/{id}",
            get(api::finance::get_property).put(api::finance::put_property),
        )
        .route(
            "/mortgages/{id}",
            get(api::finance::get_mortgage).put(api::finance::put_mortgage),
        )
        .route("/receivables/{id}", put(api::finance::put_receivable))
        .route(
            "/forecasts",
            get(api::finance::list_forecasts).post(api::finance::create_forecast),
        )
        .route(
            "/forecasts/{id}",
            put(api::finance::update_forecast).delete(api::finance::delete_forecast),
        )
        .route(
            "/director-payments",
            get(api::director::list).put(api::director::set),
        )
        .route(
            "/pending-receipts",
            get(api::claims::list),
        )
        .route(
            "/pending-receipts/{id}",
            patch(api::claims::patch),
        )
        .route(
            "/pending-receipts/{id}/details",
            put(api::receipt_details::save),
        )
        .route(
            "/pending-receipts/{id}/unlink",
            post(api::receipt_details::unlink),
        )
        .route(
            "/pending-receipts/{id}/image",
            get(api::receipt_details::image),
        )
        .route(
            "/pending-receipts/{id}/full",
            get(api::receipt_details::full),
        )
        .route(
            "/pending-receipts/{id}/files/{file_id}",
            get(api::receipt_details::file),
        )
        .route(
            "/pending-receipts/{id}/not-a-receipt",
            post(api::receipt_details::not_a_receipt),
        )
        .route("/email-receipts", get(api::receipt_details::email_health))
        .route(
            "/email-receipts/poll",
            post(api::receipt_details::email_poll),
        )
        .route(
            "/claim-packs",
            get(api::claims::list_packs).post(api::claims::generate),
        )
        .route(
            "/claim-clients",
            get(api::trip_claims::list_clients).post(api::trip_claims::create_client),
        )
        .route(
            "/claim-clients/{id}",
            put(api::trip_claims::update_client),
        )
        .route(
            "/claims/trip-candidates",
            get(api::trip_claims::candidates),
        )
        .route("/claim-packs/trip", post(api::trip_claims::create_trip))
        .route(
            "/claim-packs/{id}",
            get(api::claims::show_pack)
                .put(api::trip_claims::update_trip)
                .delete(api::trip_claims::delete_trip),
        )
        .route(
            "/claim-packs/{id}/finalise",
            post(api::trip_claims::finalise),
        )
        .route(
            "/claim-packs/{id}/evidence.zip",
            get(api::trip_claims::evidence_zip),
        )
        .route(
            "/manual-expenses",
            get(api::manual_expenses::list).post(api::manual_expenses::create),
        )
        .route(
            "/manual-expenses/{id}",
            put(api::manual_expenses::update),
        )
        .route(
            "/manual-expenses/{id}/void",
            post(api::manual_expenses::void),
        )
        .route("/expenditure", get(api::expenditure::summary))
        .route("/family-summary", get(api::family_summary::get))
        .route("/net-worth", get(api::finance::net_worth))
        .route("/net-worth/history", get(api::finance::net_worth_history))
        .route(
            "/net-worth/explanation",
            get(api::finance::net_worth_explanation),
        )
        .route("/retirement", get(api::finance::retirement))
        .route(
            "/stale-holdings",
            get(api::finance::stale_holdings).patch(api::finance::update_stale_holdings),
        )
        .route(
            "/valuation-feed/import",
            post(api::finance::import_valuation_feed),
        )
        .route("/vanquis/import", post(api::vanquis::import))
        .route("/capital-on-tap/import", post(api::capital_on_tap::import))
        .nest("/documents", api::documents::router(state.clone()))
        .nest("/journals", api::journals::router(state.clone()))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::require_auth,
        ));

    // Public auth endpoints (no established session required).
    let public_auth = Router::new()
        .route("/me", get(login::me))
        .route("/setup", post(login::setup))
        .route("/login", post(login::login))
        .route("/verify-2fa", post(login::verify_2fa))
        .route("/recovery", post(login::recovery));
    // Auth endpoints that require a full (post-2FA) session: enrolling/replacing the
    // authenticator and logout. Gating enrol/confirm here is what prevents a password-only
    // (awaiting-2fa) caller from overwriting the victim's TOTP secret.
    let guarded_auth = Router::new()
        .route("/logout", post(login::logout))
        .route("/2fa/enrol", post(login::enrol_2fa))
        .route("/2fa/confirm", post(login::confirm_2fa))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::require_auth,
        ));
    let auth_routes = public_auth.merge(guarded_auth);

    // The React SPA lives at /app/web. Serve it as fallback so deep links work
    // (/transactions, /budgets etc all serve index.html → SPA routes resolve client-side).
    let spa_serve = ServeDir::new("/app/web")
        .append_index_html_on_directories(true)
        .fallback(tower_http::services::ServeFile::new("/app/web/index.html"));

    // Embedded admin / OAuth-linking pages. These expose linked-bank info and allow
    // destructive consent mutations, so they MUST sit behind the same auth gate as /api
    // (a valid non-awaiting-2fa session) — never publicly reachable.
    let admin_routes = Router::new()
        .route("/consents", get(consents::list).post(consents::create))
        .route("/consents/{id}/sync", post(consents::sync_one))
        .route("/consents/{id}/disable", post(consents::disable))
        .route("/consents/{id}/enable", post(consents::enable))
        .route("/consents/{id}", delete(consents::delete))
        .route("/admin", get(dashboard::index))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::require_auth,
        ));

    Router::new()
        .merge(admin_routes)
        // TrueLayer redirects the browser here after consent — must stay public.
        // The auth binding is carried in the single-use `state` token, not the session.
        .route("/auth/callback", get(auth::callback))
        // MCP server (Streamable HTTP) — addable as a Claude/ChatGPT connector.
        .route("/mcp", get(mcp::get_handler).post(mcp::post_handler))
        // RFC 9728 Protected Resource Metadata — points MCP clients at the external IdP
        // that issues tokens. tally is a resource server, not an authorization server.
        .route(
            "/.well-known/oauth-protected-resource",
            get(oauth::protected_resource_metadata),
        )
        .route("/healthz", get(healthz::healthz))
        .route("/internal/vanquis/import", post(api::vanquis::import_loopback))
        .route(
            "/internal/capital-on-tap/import",
            post(api::capital_on_tap::import_loopback),
        )
        .route(
            "/internal/apply-learned",
            post(api::transactions::apply_learned_loopback),
        )
        .nest("/auth", auth_routes)
        .nest("/api", api_routes)
        .nest_service("/static", ServeDir::new("static"))
        .fallback_service(spa_serve)
        .with_state(state)
}
