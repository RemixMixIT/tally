//! One-time code check for an approver. The code is read once and not stored,
//! not logged, and not written into the response.

use crate::access::{self, Caller};
use crate::AppState;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepUpBody {
    pub code: String,
}

pub async fn post(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(body): Json<StepUpBody>,
) -> Result<Json<Value>, (StatusCode, &'static str)> {
    match access::step_up(&state.db, &caller, &body.code).await {
        Ok(done) => Ok(Json(json!({
            "verified": true,
            "approver_user_id": done.approver_user_id,
            "auth_method": done.auth_method,
        }))),
        Err(access::StepUpError::NotApprover) => Err((StatusCode::FORBIDDEN, "forbidden")),
        Err(access::StepUpError::Refused) => Err((StatusCode::FORBIDDEN, "step-up refused")),
        Err(access::StepUpError::Unavailable) => {
            tracing::error!("step-up check failed");
            Err((StatusCode::INTERNAL_SERVER_ERROR, "internal error"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::StepUpBody;

    #[test]
    fn step_up_body_has_the_code_and_no_role() {
        assert!(
            serde_json::from_str::<StepUpBody>(r#"{"code":"123456","role":"approver"}"#).is_err()
        );
        let ok: StepUpBody = serde_json::from_str(r#"{"code":"123456"}"#).unwrap();
        assert_eq!(ok.code, "123456");
    }
}
