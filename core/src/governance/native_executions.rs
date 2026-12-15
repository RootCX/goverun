use axum::extract::{Path, State};
use axum::{Json, Router, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::api_error::ApiError;
use crate::auth::{
    identity::{ExpiringIdentity, Identity},
    secure_tokens,
};
use crate::governance::authority::require_perm;
use crate::routes::SharedRuntime;

pub(crate) fn enabled() -> bool {
    std::env::var("ROOTCX_NATIVE_EXECUTIONS").as_deref() == Ok("1")
}

pub(crate) fn require_legacy_backend() -> Result<(), ApiError> {
    if enabled() {
        return Err(ApiError::Forbidden("deploy application code as an isolated OCI workload".into()));
    }
    Ok(())
}

pub(crate) fn routes() -> Router<SharedRuntime> {
    Router::new()
        .merge(if super::pooled::ingress_enabled() {
            Router::new().route("/api/v1/native/pooled/{app}/{*path}",
                axum::routing::get(super::pooled_ingress::forward).post(super::pooled_ingress::forward)
                    .put(super::pooled_ingress::forward).patch(super::pooled_ingress::forward).delete(super::pooled_ingress::forward)
                    .layer(axum::extract::DefaultBodyLimit::max(64 * 1024)))
        } else { Router::new() })
        .route("/api/v1/native/shared", post(super::native_shared::list))
        .route(
            "/api/v1/native/apps/{app}/{*path}",
            axum::routing::get(super::native_ingress::forward)
                .post(super::native_ingress::forward)
                .layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
        )
        .route("/api/v1/apps/{app}/native-executions/tickets", post(ticket))
        .route("/api/v1/apps/{app}/native-executions", post(redeem))
}

async fn ticket(
    State(rt): State<SharedRuntime>,
    Path(app): Path<String>,
    caller: ExpiringIdentity,
) -> Result<Json<Value>, ApiError> {
    let raw = secure_tokens::generate();
    // One outstanding launch per installation and human. A superseded or expired
    // ticket cannot be redeemed, and a relay only stores the opaque response in memory.
    let admitted = sqlx::query(
        "INSERT INTO rootcx_system.native_launch_tickets
             (digest, principal, installation, redeem_by, execution_until)
         SELECT $1, $2, id, least(now() + interval '90 seconds', to_timestamp($4)), to_timestamp($4)
         FROM rootcx_system.app_installations WHERE app_id = $3 AND active
             AND to_timestamp($4) > now()
             AND rootcx_system.has_permission($2, 'app:' || app_id || ':invoke')
         ON CONFLICT (principal, installation) DO UPDATE SET
             digest = EXCLUDED.digest, redeem_by = EXCLUDED.redeem_by, execution_until = EXCLUDED.execution_until"
    ).bind(secure_tokens::hash(&raw).as_slice()).bind(caller.identity.user_id)
        .bind(app).bind(caller.expires_at as f64).execute(rt.pool()).await?;
    if admitted.rows_affected() != 1 {
        return Err(ApiError::Forbidden("native launch unavailable".into()));
    }
    Ok(Json(json!({"ticket": raw})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Workload {
    ticket: String,
    expected_principal: Uuid,
    app_login: String,
}

async fn redeem(
    State(rt): State<SharedRuntime>,
    Path(app): Path<String>,
    controller: Identity,
    Json(workload): Json<Workload>,
) -> Result<Json<Value>, ApiError> {
    require_perm(rt.pool(), controller.user_id, "admin:native.provision").await?;
    // The operator owns the front login and its workload certificate. Never accept
    // PostgreSQL special names, truncated names, or a connection reserved for Core.
    if !workload.app_login.starts_with("nx_")
        || workload.app_login.len() > 63
        || !workload
            .app_login
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        || !secure_tokens::is_well_formed(&workload.ticket)
    {
        return Err(ApiError::BadRequest("invalid native workload".into()));
    }
    let login = format!("rx_{}", Uuid::new_v4().simple());
    // Deletion and admission are one statement. The authenticated issuer, active
    // installation and operator reservation must still match at redemption.
    let binding = sqlx::query_scalar::<_, String>(
        "WITH used AS (
             DELETE FROM rootcx_system.native_launch_tickets t
             USING rootcx_system.app_installations i, rootcx_system.users u
             WHERE t.digest = $1 AND t.principal = $2 AND u.id = t.principal AND u.disabled_at IS NULL
               AND t.installation = i.id AND i.active AND i.app_id = $3
               AND t.redeem_by > clock_timestamp()
               AND rootcx_system.has_permission(t.principal, 'app:' || i.app_id || ':invoke')
             RETURNING t.principal, t.installation, t.execution_until)
         INSERT INTO rootcx_system.native_executions (login, app_login, principal, installation, expires_at)
         SELECT $4::text::name, $5::text::name, principal, installation, execution_until FROM used
         RETURNING login::text"
    ).bind(secure_tokens::hash(&workload.ticket).as_slice()).bind(workload.expected_principal)
        .bind(app).bind(&login).bind(&workload.app_login).fetch_optional(rt.pool()).await?
        .ok_or_else(|| ApiError::Forbidden("native launch unavailable".into()))?;
    Ok(Json(json!({"execution": binding})))
}
