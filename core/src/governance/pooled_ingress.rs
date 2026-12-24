//! Request-bound entry to an operator-registered shared application.
use axum::{
    Json,
    body::Bytes,
    extract::{OriginalUri, Path, State},
    http::{Method, StatusCode},
};
use serde_json::Value;
use uuid::Uuid;

use super::native_ingress;
use crate::{
    api_error::ApiError,
    auth::{identity::ExpiringIdentity, secure_tokens},
    routes::SharedRuntime,
};

pub(crate) async fn forward(
    State(rt): State<SharedRuntime>,
    caller: ExpiringIdentity,
    method: Method,
    OriginalUri(uri): OriginalUri,
    axum::Extension(audit): axum::Extension<super::request_audit::RequestAudit>,
    Path((app, path)): Path<(String, String)>,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if crate::mcp_agents::reserved(&app) {
        return Err(ApiError::Forbidden("agent requires a delegated task".into()));
    }
    if path.len() > 256
        || path.split('/').any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        })
    {
        return Err(ApiError::BadRequest("invalid application path".into()));
    }
    let payload: Option<Value> = if body.is_empty() {
        None
    } else {
        Some(
            serde_json::from_slice(&body)
                .map_err(|_| ApiError::BadRequest("expected JSON".into()))?,
        )
    };
    let _admission = native_ingress::admit().await?;
    if chrono::Utc::now().timestamp() >= caller.expires_at {
        return Err(ApiError::Forbidden("application access expired".into()));
    }
    let token = secure_tokens::generate();
    let trace = audit.trace;
    let subject = caller.identity.user_id;
    let route: Option<(Uuid, String)> = sqlx::query_as(
        "WITH issued AS (
          INSERT INTO pooled.requests (digest,installation,subject,trace,expires)
          SELECT $1,w.installation,$2,$3,least(clock_timestamp()+interval '8 seconds',to_timestamp($4))
          FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation
          WHERE i.app_id=$5 AND i.active AND NOT w.agent_only AND rootcx_system.has_permission($2,'app:'||i.app_id||':invoke')
          RETURNING installation),
          attached AS (UPDATE pooled.http_audit a SET actor=$2,issuer=$6,source_app=i.app_id,
            installation=i.id,access_allowed=EXISTS(SELECT FROM issued)
            FROM rootcx_system.app_installations i
            WHERE i.app_id=$5 AND i.active AND a.trace=$3 AND a.finished_at IS NULL
            RETURNING a.installation,a.access_allowed)
         SELECT w.installation,host(w.address) FROM attached JOIN pooled.workloads w USING(installation)
         WHERE access_allowed")
        .bind(secure_tokens::hash(&token).as_slice()).bind(subject).bind(trace)
        .bind(caller.expires_at as f64).bind(&app).bind(crate::replica::issuer()?).fetch_optional(rt.pool()).await?;
    let (generation, address) =
        route.ok_or_else(|| ApiError::Forbidden("application unavailable to caller".into()))?;
    let (client, host) = native_ingress::client(&format!("pool_{app}"), &address)?;
    let mut url = reqwest::Url::parse(&format!("https://{host}:8443/{path}"))
        .map_err(|_| ApiError::Internal("invalid workload route".into()))?;
    url.set_query(uri.query());
    let delegation = super::direct::issue(rt.pool(),generation,subject,&app,
        &format!("{method} {path}"),trace,payload.as_ref(),caller.expires_at).await?;
    let mut request = client.request(method, url).header("x-rootcx-ticket", token);
    if let Some(lease) = &delegation {
        request = request.header("x-rootcx-delegation", &lease.token);
    }
    if let Some(value) = payload {
        request = request.json(&value);
    }
    let unavailable = || ApiError::Unavailable("application unavailable".into());
    let response = request.send().await.map_err(|_| unavailable())?;
    let (status, value) = native_ingress::read_json(response).await?;
    if let Some(lease) = delegation { lease.finish().await?; }
    let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM pooled.workloads w
        JOIN rootcx_system.app_installations i ON i.id=w.installation JOIN rootcx_system.users u ON u.id=$2
        WHERE w.installation=$1 AND host(w.address)=$3 AND i.active AND NOT w.agent_only AND u.disabled_at IS NULL
          AND rootcx_system.has_permission(u.id,'app:'||i.app_id||':invoke'))")
        .bind(generation).bind(subject).bind(address).fetch_one(rt.pool()).await?;
    if !live || chrono::Utc::now().timestamp() >= caller.expires_at {
        return Err(ApiError::Forbidden("application access withdrawn".into()));
    }
    Ok((status, Json(value)))
}
