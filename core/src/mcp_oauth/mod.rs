//! An operator-registered client receives opaque credentials for /mcp only.
//! Authority stays in PostgreSQL and is checked again by each governed effect.
mod browser;
mod config;
mod grant;
mod page;
#[cfg(test)]
mod tests;
mod token;

use crate::{RuntimeError, auth::secure_tokens as tokens, routes::SharedRuntime};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use config::{Client, Config, config};
use serde_json::json;
use sqlx::PgPool;
use std::collections::HashMap;
use uuid::Uuid;

pub(crate) use browser::{bind_oidc, oidc_return, verify_oidc};
pub(crate) use grant::{
    Grant, authenticate, human_permissions, locked_permissions, revalidate, revalidate_in,
};
#[cfg(test)]
pub(crate) use tests::test_grant;

pub(crate) async fn install(pool: &PgPool) -> Result<(), RuntimeError> {
    let conf = config().map_err(|s| RuntimeError::Config(s.into()))?;
    grant::install(pool, conf.map(|c| c.revision.as_str()))
        .await
        .map_err(RuntimeError::Schema)
}

pub(crate) fn issuer() -> Option<String> {
    config().ok().flatten().map(|c| c.origin.clone())
}

pub(crate) fn can_request_write(grant: &Grant) -> bool {
    !grant.scopes.contains("mcp:write")
        && config()
            .ok()
            .flatten()
            .and_then(|c| c.client(&grant.client_id))
            .is_some_and(|c| c.scopes.iter().any(|s| s == "mcp:write"))
}

pub(crate) fn router() -> Router<SharedRuntime> {
    let Some(conf) = config().ok().flatten() else {
        return Router::new();
    };
    Router::new()
        .route("/.well-known/oauth-authorization-server", get(metadata))
        .route("/oauth/authorize", get(browser::authorize))
        .route("/oauth/login", post(browser::login))
        .route("/oauth/consent", post(browser::consent))
        .route("/oauth/token", post(token::exchange))
        .route("/oauth/revoke", post(token::revoke))
        .route("/api/v1/mcp/grants", get(grant::list))
        .route("/api/v1/mcp/admin/grants", get(grant::inventory))
        .route("/api/v1/mcp/admin/grants/revoke", post(grant::intervene))
        .route(
            "/api/v1/mcp/grants/{id}",
            axum::routing::delete(grant::disconnect),
        )
        .layer(axum::Extension(conf))
        .layer(DefaultBodyLimit::max(32 * 1024))
        .layer(middleware::from_fn(private))
}

async fn private(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert(HeaderValue::from_static("no-referrer"));
    res
}

type Settings = axum::Extension<&'static Config>;

async fn metadata(axum::Extension(conf): Settings) -> Json<serde_json::Value> {
    let origin = &conf.origin;
    let methods = ["none", "client_secret_basic", "client_secret_post"];
    let mut scopes = vec!["mcp:read"];
    if conf
        .clients
        .iter()
        .any(|c| c.scopes.iter().any(|s| s == "mcp:write"))
    {
        scopes.push("mcp:write");
    }
    Json(json!({
        "issuer": origin,
        "authorization_endpoint": format!("{origin}/oauth/authorize"),
        "token_endpoint": format!("{origin}/oauth/token"),
        "revocation_endpoint": format!("{origin}/oauth/revoke"),
        "authorization_response_iss_parameter_supported": true,
        // draft-ietf-oauth-client-id-metadata-document-03 §9.2 permits
        // pre-registration. Resolve only operator-pinned metadata locally.
        "client_id_metadata_document_supported": conf.clients.iter().any(|c| c.metadata_document),
        "token_endpoint_auth_methods_supported": methods,
        "revocation_endpoint_auth_methods_supported": methods,
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code","refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "scopes_supported": scopes
    }))
}

#[derive(Debug)]
struct Error(&'static str);

type Reply = Result<Response, Error>;
const INVALID: Error = Error("invalid_request");
const DENIED: Error = Error("access_denied");
const INTERNAL: Error = Error("server_error");

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self.0 {
            "invalid_client" => StatusCode::UNAUTHORIZED,
            "temporarily_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
            "server_error" => StatusCode::INTERNAL_SERVER_ERROR,
            "access_denied" => StatusCode::FORBIDDEN,
            _ => StatusCode::BAD_REQUEST,
        };
        let mut res = (status, Json(json!({"error": self.0}))).into_response();
        if self.0 == "invalid_client" {
            res.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Basic realm=\"MCP\""),
            );
        }
        res
    }
}

impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        tracing::error!("MCP OAuth storage unavailable");
        INTERNAL
    }
}

struct Fields(HashMap<String, String>);

impl Fields {
    fn parse(raw: &[u8]) -> Result<Self, Error> {
        let mut fields = HashMap::new();
        for (k, v) in url::form_urlencoded::parse(raw) {
            if k.is_empty()
                || k.contains('\0')
                || v.contains('\0')
                || fields.insert(k.into_owned(), v.into_owned()).is_some()
            {
                return Err(INVALID);
            }
        }
        Ok(Self(fields))
    }

    fn form(headers: &HeaderMap, raw: &[u8]) -> Result<Self, Error> {
        let mime = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .unwrap_or_default();
        if !mime
            .trim()
            .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        {
            return Err(INVALID);
        }
        Self::parse(raw)
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    fn required(&self, key: &str) -> Result<&str, Error> {
        self.get(key).filter(|s| !s.is_empty()).ok_or(INVALID)
    }
}
