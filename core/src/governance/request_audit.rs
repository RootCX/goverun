use std::sync::{Arc, OnceLock};

use axum::{
    extract::{MatchedPath, Request, State},
    http::{HeaderValue, Method, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use uuid::Uuid;

use crate::{api_error::ApiError, routes::SharedRuntime};

#[derive(Clone)]
pub(crate) struct RequestAudit {
    pub trace: Uuid,
    actor: Arc<OnceLock<Uuid>>,
}

pub(super) fn verb(method: &Method) -> &str {
    match method.as_str() {
        "GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "PATCH" | "OPTIONS" | "CONNECT" | "TRACE" => method.as_str(),
        _ => "OTHER",
    }
}

pub(crate) fn authenticated(parts: &Parts, user: Uuid) {
    if let Some(record) = parts.extensions.get::<RequestAudit>() {
        let _ = record.actor.set(user);
    }
}

pub(super) struct Incomplete {
    trace: Uuid,
    pool: Option<sqlx::PgPool>,
}

impl Incomplete {
    pub(super) fn watch(trace: Uuid, pool: &sqlx::PgPool) -> Self {
        Self { trace, pool: Some(pool.clone()) }
    }

    pub(super) fn complete(mut self) {
        self.pool = None;
    }
}

impl Drop for Incomplete {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            let trace = self.trace;
            tokio::spawn(async move {
                if let Err(e) = sqlx::query("UPDATE pooled.http_audit SET status=499,
                    finished_at=clock_timestamp() WHERE trace=$1 AND finished_at IS NULL")
                    .bind(trace).execute(&pool).await {
                    tracing::error!(%trace,%e,"failed to close interrupted request");
                }
            });
        }
    }
}

pub(crate) async fn observe(
    State(rt): State<SharedRuntime>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
        .unwrap_or("");
    if !(path.starts_with("/api/") || path.starts_with("/mcp") || path.starts_with("/oauth/")) {
        return next.run(req).await;
    }
    let record = RequestAudit {
        trace: Uuid::new_v4(),
        actor: Arc::default(),
    };
    // MatchedPath contains parameter names. Webhook secrets, raw URLs, query
    // strings, bearer tokens and request bodies must never enter this journal.
    let start = sqlx::query("INSERT INTO pooled.http_audit(trace,verb,route,issuer) VALUES($1,$2,$3,$4)")
        .bind(record.trace)
        .bind(verb(req.method()))
        .bind(path)
        .bind(crate::replica::owner())
        .execute(rt.pool())
        .await;
    if let Err(e) = start {
        return ApiError::from(e).into_response();
    }
    let pending = Incomplete::watch(record.trace, rt.pool());
    req.extensions_mut().insert(record.clone());
    let mut res = super::audit::TRACE.scope(record.trace, next.run(req)).await;
    let end=sqlx::query("UPDATE pooled.http_audit SET actor=$2,status=$3,finished_at=clock_timestamp() WHERE trace=$1 AND finished_at IS NULL")
        .bind(record.trace).bind(record.actor.get().copied()).bind(i32::from(res.status().as_u16())).execute(rt.pool()).await;
    if let Err(e) = end {
        return ApiError::from(e).into_response();
    }
    pending.complete();
    if let Ok(value) = HeaderValue::from_str(&record.trace.to_string()) {
        res.headers_mut().insert("x-rootcx-trace", value);
    }
    res
}
