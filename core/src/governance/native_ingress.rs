use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use reqwest::{Certificate, Client, Identity as TlsIdentity};
use serde_json::Value;
use tokio::sync::{Semaphore, SemaphorePermit};
use uuid::Uuid;

use crate::api_error::ApiError;
use crate::auth::identity::ExpiringIdentity;
use crate::routes::SharedRuntime;

const MAX_BODY: usize = 64 * 1024;
static ADMISSION: Semaphore = Semaphore::const_new(256);
static SLOTS: Semaphore = Semaphore::const_new(64);

// Bound bursts before opening TLS connections or starting any ticket's
// lifetime. Dropping a queued request releases its admission automatically.
pub(super) async fn admit() -> Result<(SemaphorePermit<'static>, SemaphorePermit<'static>), ApiError> {
    let busy = || ApiError::Unavailable("application ingress busy".into());
    let admitted = ADMISSION.try_acquire().map_err(|_| busy())?;
    let slot = tokio::time::timeout(Duration::from_secs(8), SLOTS.acquire())
        .await
        .map_err(|_| busy())?
        .map_err(|_| busy())?;
    Ok((admitted, slot))
}

#[derive(PartialEq, sqlx::FromRow)]
pub(super) struct Route {
    execution: String,
    login: String,
    address: String,
    revision: i64,
    pub(super) principal: Uuid,
    pub(super) app: String,
}

#[derive(Clone, Copy)]
pub(super) enum Selector<'a> {
    Human(Uuid, &'a str),
    Certificate(&'a str),
}

pub(super) async fn route(rt: &SharedRuntime, selection: Selector<'_>) -> Result<Route, ApiError> {
    let (actor, app, login) = match selection {
        Selector::Human(actor, app) => (Some(actor), Some(app), None),
        Selector::Certificate(login) => (None, None, Some(login)),
    };
    let rows = sqlx::query_as::<_, Route>(
        "SELECT e.login::text AS execution, e.app_login::text AS login, host(r.address) AS address, e.revision, e.principal, i.app_id AS app
         FROM rootcx_system.native_executions e
         JOIN rootcx_system.native_workload_routes r ON r.execution_login=e.login
         JOIN rootcx_system.users u ON u.id=e.principal AND u.disabled_at IS NULL
         JOIN rootcx_system.app_installations i ON i.id=e.installation AND i.active
         WHERE ((e.principal=$1 AND i.app_id=$2) OR e.app_login::text=$3) AND e.expires_at>clock_timestamp()
           AND rootcx_system.has_permission(e.principal,'app:' || i.app_id || ':invoke') LIMIT 2",
    )
    .bind(actor)
    .bind(app)
    .bind(login)
    .fetch_all(rt.pool())
    .await?;
    let mut rows = rows.into_iter();
    match (rows.next(), rows.next()) {
        (Some(row), None) => Ok(row),
        _ => Err(ApiError::Forbidden("no unique active execution".into())),
    }
}

// Both the tenant CA and the client identity are mounted only in Core. A
// recycled Service IP must still prove the reserved workload's certificate.
pub(super) fn client(login: &str, address: &str) -> Result<(Client, String), ApiError> {
    upstream(login, address, false)
}

pub(super) fn upstream(login: &str, address: &str, streaming: bool) -> Result<(Client, String), ApiError> {
    static TLS: OnceLock<(Certificate, TlsIdentity)> = OnceLock::new();
    if TLS.get().is_none() {
        let cert = std::fs::read("/native-ingress/ca.crt")
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        let key = std::fs::read("/native-ingress/client.p12")
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        let ca = Certificate::from_pem(&cert).map_err(|e| ApiError::Internal(e.to_string()))?;
        let identity = TlsIdentity::from_pkcs12_der(&key, "")
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        let _ = TLS.set((ca, identity));
    }
    let (ca, identity) = TLS.get().expect("installed TLS identity");
    let host = format!("{}.workload.invalid", login.replace('_', "-"));
    let ip = address
        .parse::<IpAddr>()
        .map_err(|_| ApiError::Internal("invalid service address".into()))?;
    // A client owns its TLS session cache and DNS override. Share it only for
    // this certificate name and reserved address. Bound the operator's cache.
    struct Upstream {
        host: String,
        ip: IpAddr,
        streaming: bool,
        client: Client,
    }
    static CLIENTS: Mutex<VecDeque<Upstream>> = Mutex::new(VecDeque::new());
    let mut clients = CLIENTS
        .lock()
        .map_err(|_| ApiError::Unavailable("TLS pool unavailable".into()))?;
    if let Some(entry) = clients.iter().find(|e| e.host == host && e.ip == ip && e.streaming == streaming) {
        return Ok((entry.client.clone(), host));
    }
    let builder = Client::builder()
        .use_native_tls()
        .no_proxy()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .tls_built_in_root_certs(false)
        .add_root_certificate(ca.clone())
        .identity(identity.clone())
        .resolve(&host, SocketAddr::new(ip, 8443));
    let client = if streaming {
        builder.http1_only()
    } else {
        // Retire idle HTTP/1 sockets ahead of common application keep-alive
        // deadlines. A TCP tunnel can report a peer close late. Never replay
        // an ambiguous write. SQL sessions have an independent lifetime.
        builder
            .pool_idle_timeout(Duration::from_secs(3))
            .pool_max_idle_per_host(64)
            .timeout(Duration::from_secs(8))
    }
    .build()
    .map_err(|e| ApiError::Internal(e.to_string()))?;
    if clients.len() == 128 {
        clients.pop_front();
    }
    clients.push_back(Upstream {
        host: host.clone(),
        streaming,
        ip,
        client: client.clone(),
    });
    Ok((client, host))
}

pub(crate) async fn forward(
    State(rt): State<SharedRuntime>,
    caller: ExpiringIdentity,
    method: Method,
    Path((app, path)): Path<(String, String)>,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    if path.len() > 256
        || path.split('/').any(|s| {
            s.is_empty()
                || !s
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        })
    {
        return Err(ApiError::BadRequest("invalid application path".into()));
    }
    let _admission = admit().await?;
    let selection = Selector::Human(caller.identity.user_id, &app);
    let before = route(&rt, selection).await?;
    let (client, host) = client(&before.login, &before.address)?;
    // Only the JSON body reaches the app. User tokens, cookies, origin and
    // forwarding headers stay outside the untrusted process.
    let mut request = client.request(method, format!("https://{host}:8443/{path}"));
    if !body.is_empty() {
        let json: Value = serde_json::from_slice(&body)
            .map_err(|_| ApiError::BadRequest("expected JSON".into()))?;
        request = request.json(&json);
    }
    let unavailable = || ApiError::Unavailable("application unavailable".into());
    let response = request.send().await.map_err(|_| unavailable())?;
    let (status, value) = read_json(response).await?;
    if before != route(&rt, selection).await? || chrono::Utc::now().timestamp() >= caller.expires_at {
        return Err(ApiError::Forbidden("execution changed during request".into()));
    }
    Ok((status, Json(value)))
}

pub(super) async fn read_json(mut response: reqwest::Response) -> Result<(StatusCode, Value), ApiError> {
    let unavailable = || ApiError::Unavailable("application unavailable".into());
    let status = response.status();
    if status.is_redirection()
        || response
            .content_length()
            .is_some_and(|n| n > MAX_BODY as u64)
    {
        return Err(unavailable());
    }
    let mut content = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if chunk.len() > MAX_BODY - content.len() {
            return Err(unavailable());
        }
        content.extend_from_slice(&chunk);
    }
    let value = serde_json::from_slice(&content).map_err(|_| unavailable())?;
    Ok((status, value))
}
