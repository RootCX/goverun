//! A delegation lives only as long as the outer request. SQL and HTTP credentials
//! have different verifiers, lifetimes and audiences.
mod services;
mod shared;
mod tls;
pub(crate) mod workflow;
use super::authority::{has_permission, intersect_permissions, resolve_permissions};
use crate::{
    api_error::ApiError,
    auth::{identity::principal_enabled, secure_tokens},
    routes::SharedRuntime,
};
use axum::{
    Extension,
    body::Bytes,
    extract::{MatchedPath, Path, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
pub(crate) use tls::serve;
use tokio::{
    sync::Semaphore,
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(crate) fn enabled() -> bool {
    super::pooled::ingress_enabled() && std::env::var("ROOTCX_DIRECT_API").as_deref() == Ok("1")
}

fn denied() -> ApiError {
    ApiError::Forbidden("delegation denied".into())
}
fn busy() -> ApiError {
    ApiError::Unavailable("delegated service busy".into())
}

#[derive(Clone)]
struct Peer(String);

#[derive(Debug, Default, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Rule {
    files: bool,
    agents: Vec<String>,
    tools: Vec<String>,
    workflows: Vec<Uuid>,
    permissions: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Grant {
    installation: Uuid,
    revision: Uuid,
    app: String,
    route: String,
    parent: Uuid,
    subject: Uuid,
    rule: Rule,
    ceiling: Vec<String>,
}

impl Grant {
    async fn live(&self, pool: &PgPool) -> Result<Vec<String>, ApiError> {
        if !enabled() || !principal_enabled(pool, self.subject).await {
            return Err(denied());
        }
        let current: Option<Value> = sqlx::query_scalar(
            "SELECT p.routes->$4::text FROM pooled.direct_policies p
            JOIN rootcx_system.app_installations i ON i.id=p.installation
            WHERE i.id=$1 AND i.active AND i.app_id=$2 AND p.revision=$3 AND p.routes ? $4",
        )
        .bind(self.installation)
        .bind(&self.app)
        .bind(self.revision)
        .bind(&self.route)
        .fetch_optional(pool)
        .await?;
        if current
            .and_then(|v| serde_json::from_value::<Rule>(v).ok())
            .as_ref()
            != Some(&self.rule)
        {
            return Err(denied());
        }
        let perms = resolve_permissions(pool, self.subject).await?.1;
        if !has_permission(&perms, &format!("app:{}:invoke", self.app)) {
            return Err(denied());
        }
        Ok(intersect_permissions(&self.ceiling, &perms))
    }
}

#[derive(Debug)]
struct Call {
    grant: Grant,
    deadline: Instant,
    cancelled: CancellationToken,
    file: Option<Uuid>,
    workflow: Option<Uuid>,
    request_id: Option<Uuid>,
    remaining: AtomicU8,
    agent_used: std::sync::atomic::AtomicBool,
    limit: Arc<Semaphore>,
}

type Digest = [u8; 32];
static CALLS: LazyLock<Mutex<HashMap<Digest, Arc<Call>>>> = LazyLock::new(Default::default);
static CAPACITY: Semaphore = Semaphore::const_new(96);
const APP_CONCURRENCY: usize = 32;

pub(super) struct Lease {
    pub token: String,
    digest: Digest,
    pool: Option<PgPool>,
}
impl Lease {
    pub(super) async fn finish(mut self) -> Result<(), ApiError> {
        if let Some(pool) = &self.pool {
            shared::close(pool, self.digest).await?;
            self.pool = None;
        }
        Ok(())
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take() {
            let digest = self.digest;
            tokio::spawn(async move {
                if let Err(e) = shared::close(&pool, digest).await {
                    tracing::error!(%e,"direct grant cleanup failed");
                }
            });
            return;
        }
        if let Some(call) = CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.digest)
        {
            call.cancelled.cancel();
        }
    }
}

pub(super) async fn issue(
    pool: &PgPool,
    installation: Uuid,
    subject: Uuid,
    app: &str,
    route: &str,
    parent: Uuid,
    payload: Option<&Value>,
    expires: i64,
) -> Result<Option<Lease>, ApiError> {
    if !enabled() {
        return Ok(None);
    }
    let entry: Option<(Uuid, Value)> = sqlx::query_as(
        "SELECT revision, routes->$2::text FROM pooled.direct_policies
        WHERE installation=$1 AND routes ? $2",
    )
    .bind(installation)
    .bind(route)
    .fetch_optional(pool)
    .await?;
    let Some((revision, raw)) = entry else {
        return Ok(None);
    };
    let rule: Rule = serde_json::from_value(raw).map_err(|_| denied())?;
    let user = resolve_permissions(pool, subject).await?.1;
    let ceiling = intersect_permissions(&user, &rule.permissions);
    let grant = Grant {
        installation,
        revision,
        app: app.to_owned(),
        route: route.to_owned(),
        parent,
        subject,
        rule,
        ceiling,
    };
    let id = |name: &str| payload?.get(name)?.as_str()?.parse().ok();
    let token = secure_tokens::generate();
    let digest = secure_tokens::hash(&token);
    let ttl = (expires.saturating_mul(1000) - chrono::Utc::now().timestamp_millis()).clamp(0, 7000);
    let limit = shared::app_limit(app)?;
    let call = Call {
        grant,
        deadline: Instant::now() + Duration::from_millis(ttl as u64),
        cancelled: CancellationToken::new(),
        file: id("fileId"),
        workflow: id("workflowId"),
        request_id: id("requestId"),
        remaining: AtomicU8::new(8),
        agent_used: Default::default(),
        limit,
    };
    sqlx::query(
        "SELECT rootcx_system.record_decision($1,$2,$2,NULL,true,'delegation.issue',
            jsonb_build_object('installation',$3::uuid,'policy_revision',$4::uuid,'ceiling',$5::text[]))",
    )
    .bind(parent)
    .bind(subject)
    .bind(installation)
    .bind(revision)
    .bind(&call.grant.ceiling)
    .execute(pool)
    .await?;
    let registry = if crate::replica::enabled() {
        shared::publish(pool, digest, &call, ttl).await?;
        Some(pool.clone())
    } else {
        CALLS
            .lock()
            .map_err(|_| busy())?
            .insert(digest, Arc::new(call));
        None
    };
    Ok(Some(Lease {
        token,
        digest,
        pool: registry,
    }))
}

async fn dispatch(
    State(rt): State<SharedRuntime>,
    Extension(peer): Extension<Peer>,
    route: MatchedPath,
    Path(target): Path<String>,
    method: Method,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Result<Response, ApiError> {
    let digest = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| secure_tokens::is_well_formed(s))
        .map(secure_tokens::hash);
    let call = match digest {
        Some(key) if crate::replica::enabled() => {
            shared::consume(
                rt.pool(),
                key,
                &peer.0,
                route.as_str() == "/v1/agents/{target}",
            )
            .await?
        }
        Some(key) => CALLS.lock().map_err(|_| busy())?.get(&key).cloned(),
        None => None,
    }
    .filter(|c| c.grant.app == peer.0);
    let trace = Uuid::new_v4();
    let g = call.as_ref().map(|c| &c.grant);
    // Only log recognized identifiers. A refused path segment can contain
    // credentials or other application-controlled text.
    let known = g.is_some_and(|grant| match route.as_str() {
        "/v1/agents/{target}" => grant.rule.agents.contains(&target),
        "/v1/tools/{target}" => grant.rule.tools.contains(&target),
        "/v1/files/{target}" | "/v1/workflows/{target}" => Uuid::parse_str(&target).is_ok(),
        _ => false,
    });
    let log = sqlx::query(
        "INSERT INTO pooled.http_audit(trace,verb,route,actor,parent_trace,installation,source_app,target)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(trace)
    .bind(super::request_audit::verb(&method))
    .bind(route.as_str())
    .bind(g.map(|v|v.subject))
    .bind(g.map(|v|v.parent))
    .bind(g.map(|v|v.installation))
    .bind(&peer.0)
    .bind(known.then_some(&target));
    let deadline = call
        .as_ref()
        .map(|c| c.deadline)
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(1));
    // Queue within the application's own budget before competing for Core slots.
    let _app = if let Some(active) = &call {
        if active.deadline > Instant::now() {
            Some(
                timeout_at(deadline, active.limit.acquire())
                    .await
                    .map_err(|_| busy())?
                    .map_err(|_| busy())?,
            )
        } else {
            None
        }
    } else {
        None
    };
    let _slot = CAPACITY.try_acquire().map_err(|_| busy())?;
    // A cancelled insert may still commit. Keep a guard through both writes
    // and let the database pool bound acquisition, independent of the grant.
    let pending = super::request_audit::Incomplete::watch(trace, rt.pool());
    log.execute(rt.pool()).await?;
    let mut effective = None;
    let run = async {
        let call = call.as_ref().ok_or_else(denied)?;
        if Instant::now() >= deadline {
            return Err(denied());
        }
        call.remaining
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
            .map_err(|_| denied())?;
        let bytes = axum::body::to_bytes(body, 65536)
            .await
            .map_err(|_| ApiError::BadRequest("invalid request".into()))?;
        let perms = call.grant.live(rt.pool()).await?;
        let valid = || async {
            if crate::replica::enabled() && !shared::valid(rt.pool(), call.grant.parent).await {
                return Err(denied());
            }
            Ok(())
        };
        valid().await?;
        effective = Some(perms.clone());
        let result = services::run(&rt, call, route.as_str(), &target, bytes, perms, trace).await?;
        valid().await?;
        Ok::<_, ApiError>(result)
    };
    let stopped = async {
        if let Some(c) = &call {
            c.cancelled.cancelled().await
        } else {
            std::future::pending::<()>().await
        }
    };
    let response = tokio::select! {
        biased;
        _ = stopped => denied().into_response(),
        result = timeout_at(deadline, super::audit::TRACE.scope(trace, run)) => match result {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => err.into_response(),
            Err(_) => StatusCode::GATEWAY_TIMEOUT.into_response(),
        }
    };
    let allowed = match response.status().as_u16() {
        200..=299 => Some(true),
        401 | 403 => Some(false),
        _ => None,
    };
    let agent = (known && route.as_str() == "/v1/agents/{target}" && allowed == Some(true))
        .then(|| crate::extensions::agents::agent_user_id(&target));
    let finish = sqlx::query(
        "WITH closed AS (UPDATE pooled.http_audit SET status=$2,finished_at=clock_timestamp()
            WHERE trace=$1 AND finished_at IS NULL RETURNING *)
         SELECT rootcx_system.record_decision(trace,actor,coalesce($3::uuid,actor),NULL,$4,route,
            jsonb_build_object('installation',installation,'parent_trace',parent_trace,'target',target,
                'app_id',source_app,'execution',execution,'policy_revision',$5::uuid,
                'ceiling',$6::text[],'effective',$7::text[])) FROM closed",
    )
    .bind(trace)
    .bind(i32::from(response.status().as_u16()))
    .bind(agent)
    .bind(allowed)
    .bind(g.map(|grant| grant.revision))
    .bind(g.map(|grant| &grant.ceiling))
    .bind(effective);
    finish.execute(rt.pool()).await?;
    pending.complete();
    Ok(response)
}
