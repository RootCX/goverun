mod audit;
mod headers;
mod proxy;
mod session;

use crate::{auth::secure_tokens, routes::SharedRuntime};
use audit::Audit;
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
pub(crate) use session::launch;
use sqlx::PgPool;
use std::{io, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use uuid::Uuid;

pub(crate) struct Config {
    domain: String,
    secure: bool,
}

impl Config {
    pub(crate) fn origin(&self, app: &str) -> String {
        let scheme = if self.secure { "https" } else { "http" };
        format!("{scheme}://{}.{}", app.replace('_', "-"), self.domain)
    }
    fn app(&self, req: &Request) -> Option<String> {
        let host = req.headers().get(header::HOST)?.to_str().ok()?;
        let label = host.strip_suffix(&self.domain)?.strip_suffix('.')?;
        if label.len() > 41
            || !label.as_bytes().first()?.is_ascii_lowercase()
            || !label
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            return None;
        }
        Some(label.replace('-', "_"))
    }
}

pub(crate) fn config() -> io::Result<Option<Config>> {
    let Ok(domain) = std::env::var("GOVERUN_WEB_DOMAIN") else {
        return Ok(None);
    };
    let local = domain == "localhost:9101" || (
        std::env::var("GOVERUN_LOCAL_IMPORT").as_deref() == Ok("1")
        && std::env::var("GOVERUN_DELIVERY").as_deref() != Ok("1")
        && domain.strip_prefix("localhost:").is_some_and(|port|
            port.parse::<u16>().is_ok_and(|n| n != 0 && n.to_string() == port))
    );
    if !super::pooled::ingress_enabled()
        || (!local
            && (!domain.contains('.')
                || !domain.bytes().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-')
                })))
    {
        return Err(io::Error::other(
            "web ingress requires pooled mode and a DNS suffix or localhost:PORT",
        ));
    }
    Ok(Some(Config {
        domain,
        secure: !local,
    }))
}

#[derive(Clone)]
struct Web {
    cfg: Arc<Config>,
    pool: PgPool,
    client: reqwest::Client,
    slots: Arc<Semaphore>,
    per_app: Arc<std::sync::Mutex<std::collections::HashMap<String, std::sync::Weak<Semaphore>>>>,
}

pub(crate) async fn serve(rt: SharedRuntime, config: Option<Config>) -> io::Result<()> {
    let Some(cfg) = config else {
        return std::future::pending().await;
    };
    let bind = std::env::var("GOVERUN_CONTROL_BIND").unwrap_or_else(|_| "0.0.0.0".into());
    let listener = tokio::net::TcpListener::bind((bind.as_str(), 9101)).await?;
    let client = reqwest::Client::builder()
        .http1_only()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(Duration::from_secs(4))
        .pool_max_idle_per_host(32)
        .build()
        .map_err(io::Error::other)?;
    let web = Web {
        cfg: Arc::new(cfg),
        pool: rt.pool().clone(),
        client,
        slots: Arc::new(Semaphore::new(1024)),
        per_app: Default::default(),
    };
    axum::serve(listener, Router::new().fallback(entry).with_state(web)).await
}

fn unavailable(e: sqlx::Error) -> StatusCode {
    tracing::error!(%e,"web policy storage unavailable");
    StatusCode::SERVICE_UNAVAILABLE
}

async fn entry(State(web): State<Web>, req: Request) -> Response {
    let Some(app) = web.cfg.app(&req) else {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    };
    let Ok(slot) = web.slots.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let mut log = match Audit::start(&web.pool, &app, req.method(), req.uri().path()).await {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let trace = log.trace;
    log.global = Some(slot);
    let mut audit = Some(log);
    let mut res = match handle(&web, &app, req, &mut audit).await {
        Ok(res) => res,
        Err(status) => (
            status,
            status.canonical_reason().unwrap_or("Request failed"),
        )
            .into_response(),
    };
    if let Some(record) = audit.as_mut() {
        record.finish(
            res.status(),
            if res.status().is_success() {
                "complete"
            } else {
                "rejected"
            },
        );
    }
    headers::response(res.headers_mut(), trace, audit.is_none());
    res
}

async fn handle(
    web: &Web,
    app: &str,
    req: Request,
    audit: &mut Option<Audit>,
) -> Result<Response, StatusCode> {
    let cfg = &web.cfg;
    if crate::mcp_agents::reserved(app) {
        return Err(StatusCode::FORBIDDEN);
    }
    let ws = headers::validate(&req, &cfg.origin(app))?;
    let record = audit.as_mut().unwrap();
    let trace = record.trace;
    if req.uri().path() == "/.goverun/login" {
        return match *req.method() {
            Method::GET => Ok(session::landing()),
            Method::POST => session::exchange(&web.pool, app, req, trace, cfg.secure).await,
            _ => Err(StatusCode::METHOD_NOT_ALLOWED),
        };
    }
    let (digest, cookie) = headers::cookies(req.headers(), cfg.secure)?;
    let actor = session::Principal::identify(&web.pool, app, digest, trace).await?;
    if req.uri().path() == "/.goverun/logout" {
        if req.method() != Method::POST {
            return Err(StatusCode::METHOD_NOT_ALLOWED);
        }
        sqlx::query("DELETE FROM pooled.web_sessions WHERE digest=$1")
            .bind(digest.as_slice())
            .execute(&web.pool)
            .await
            .map_err(unavailable)?;
        return Ok(session::cookie_response("", cfg.secure));
    }
    if req.uri().path().starts_with("/.goverun/") {
        return Err(StatusCode::NOT_FOUND);
    }
    let limiter = {
        let mut apps = web.per_app.lock().unwrap_or_else(|e| e.into_inner());
        let entry = apps.entry(app.to_owned()).or_default();
        entry.upgrade().unwrap_or_else(|| {
            let limit = Arc::new(Semaphore::new(384));
            *entry = Arc::downgrade(&limit);
            limit
        })
    };
    record.slot = Some(
        limiter
            .try_acquire_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?,
    );
    proxy::forward(web, app, req, actor, cookie, ws, audit).await
}

#[cfg(test)]
mod tests;
