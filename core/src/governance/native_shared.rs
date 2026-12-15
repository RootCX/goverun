use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use super::cross_app_operations::{self, OperationContext};
use super::enforcement::{ContextState, InvocationContext};
use super::native_ingress::{Selector, route};
use crate::api_error::ApiError;
use crate::routes::SharedRuntime;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListRequest {
    login: String,
    provider: String,
    entity: String,
}

pub(super) async fn list(
    State(rt): State<SharedRuntime>,
    headers: HeaderMap,
    Json(body): Json<ListRequest>,
) -> Result<Json<Value>, ApiError> {
    let key = std::env::var("ROOTCX_NATIVE_RELAY_KEY")
        .map_err(|_| ApiError::Unavailable("certificate relay unavailable".into()))?;
    let supplied = headers
        .get("x-rootcx-native-relay")
        .map(|h| h.as_bytes())
        .unwrap_or_default();
    if key.len() < 32 || !bool::from(key.as_bytes().ct_eq(supplied)) {
        return Err(ApiError::Forbidden("workload certificate required".into()));
    }
    let selector = Selector::Certificate(&body.login);
    let binding = route(&rt, selector).await?;
    if binding.app == body.provider {
        return Err(ApiError::BadRequest("expected another provider".into()));
    }
    let state = ContextState {
        user_id: Some(binding.principal),
        audit_actor_id: Some(binding.principal),
        ..ContextState::default()
    };
    let context = OperationContext::collection(Some(state), &InvocationContext::default(), None);
    let page = cross_app_operations::execute(
        rt.pool(),
        &binding.app,
        &body.provider,
        "findPage",
        &body.entity,
        json!({"limit": 50}),
        context,
    )
    .await
    .map_err(|_| ApiError::Forbidden("shared collection unavailable".into()))?;
    if binding != route(&rt, selector).await? {
        return Err(ApiError::Forbidden(
            "execution changed during request".into(),
        ));
    }
    Ok(Json(page))
}
