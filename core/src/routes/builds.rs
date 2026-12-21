//! The tenant operator, never an app principal, consumes the bounded source queue.
//! Keep raw input out of durable release metadata, WAL and audit triggers.
use super::{SharedRuntime, delivery};
use crate::{
    RuntimeError, api_error::ApiError, auth::identity::ExpiringIdentity,
    governance::request_audit::RequestAudit,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(crate) const LIMIT: usize = 16 * 1024 * 1024;

pub(crate) async fn bootstrap(pool: &sqlx::PgPool) -> Result<(), RuntimeError> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS rootcx_system.source_builds (
            id uuid PRIMARY KEY, actor uuid NOT NULL, app_id text NOT NULL,
            request_id uuid NOT NULL, source_sha256 text NOT NULL,
            state text NOT NULL DEFAULT 'queued'
                CHECK(state IN ('queued','building','ready','failed','expired','denied')),
            digest text, created_at timestamptz NOT NULL DEFAULT now(),
            expires_at timestamptz NOT NULL, UNIQUE(actor,app_id,request_id)
        );
        ALTER TABLE rootcx_system.source_builds ADD COLUMN IF NOT EXISTS session_id uuid,
            ADD COLUMN IF NOT EXISTS published_at timestamptz;
        CREATE UNIQUE INDEX IF NOT EXISTS one_build_per_app ON rootcx_system.source_builds(app_id)
            WHERE state IN ('queued','building');
        CREATE UNLOGGED TABLE IF NOT EXISTS rootcx_system.build_inputs (
            id uuid PRIMARY KEY REFERENCES rootcx_system.source_builds, source bytea NOT NULL
        );
        REVOKE ALL ON rootcx_system.source_builds, rootcx_system.build_inputs FROM PUBLIC;
        ALTER TABLE rootcx_system.oci_deployments ADD COLUMN IF NOT EXISTS build_id uuid
            REFERENCES rootcx_system.source_builds;
        CREATE UNIQUE INDEX IF NOT EXISTS one_release_per_build ON rootcx_system.oci_deployments(build_id)
            WHERE build_id IS NOT NULL;"
    ).execute(pool).await.map_err(RuntimeError::Schema)?;
    Ok(())
}

pub(crate) async fn submit(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Extension(trace): Extension<RequestAudit>,
    Path((app, request)): Path<(String, Uuid)>,
    body: axum::body::Body,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let actor = identity.identity.user_id;
    delivery::authorize(&rt, actor, &app).await?;
    delivery::require_human(&rt, actor).await?;
    // Authorize before buffering any source. Bound concurrent uploads per replica.
    static UPLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);
    let _slot = UPLOADS
        .try_acquire()
        .map_err(|_| ApiError::Unavailable("build uploads busy".into()))?;
    let source: Bytes = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        axum::body::to_bytes(body, LIMIT),
    )
    .await
    .map_err(|_| ApiError::BadRequest("build upload timed out".into()))?
    .map_err(|_| ApiError::BadRequest("invalid build context or larger than 16 MiB".into()))?;
    if source.is_empty()
        || request.is_nil()
        || identity.expires_at <= chrono::Utc::now().timestamp()
    {
        return Err(ApiError::BadRequest(
            "expected source, request ID and live session".into(),
        ));
    }
    let hash = hex::encode(Sha256::digest(&source));
    let mut tx = rt.pool().begin().await?;
    crate::governance::audit::set_context(&mut tx, Some(actor), None, "").await?;
    // Serialize only admission, not execution. A tenant can queue at most 16 contexts.
    sqlx::query("SELECT pg_advisory_xact_lock(77504123)")
        .execute(&mut *tx)
        .await?;
    expire(&mut tx).await?;
    let inserted = sqlx::query("INSERT INTO rootcx_system.source_builds
         (id,actor,app_id,request_id,source_sha256,expires_at,session_id)
         SELECT $1,$2,$3,$4,$5,least(to_timestamp($6),now()+interval '15 minutes'),$7
         WHERE (SELECT count(*) FROM rootcx_system.source_builds WHERE state IN ('queued','building')) < 16
         ON CONFLICT DO NOTHING")
        .bind(trace.trace).bind(actor).bind(&app).bind(request).bind(&hash)
        .bind(identity.expires_at as f64).bind(identity.session_id).execute(&mut *tx).await?;
    if inserted.rows_affected() == 1 {
        sqlx::query("INSERT INTO rootcx_system.build_inputs(id,source) VALUES($1,$2)")
            .bind(trace.trace)
            .bind(&source[..])
            .execute(&mut *tx)
            .await?;
    }
    let (id, state) = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id,state FROM rootcx_system.source_builds
         WHERE actor=$1 AND app_id=$2 AND request_id=$3 AND source_sha256=$4",
    )
    .bind(actor)
    .bind(app)
    .bind(request)
    .bind(&hash)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        ApiError::Conflict("build in progress, queue full or request ID reused".into())
    })?;
    tx.commit().await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"id":id,"state":state,"sha256":hash})),
    ))
}

pub(crate) async fn status(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Path((app, id)): Path<(String, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let actor = identity.identity.user_id;
    delivery::authorize(&rt, actor, &app).await?;
    delivery::require_human(&rt, actor).await?;
    let row: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'sha256',source_sha256,
        'state',CASE WHEN expires_at<=now() THEN 'expired' ELSE state END,'digest',digest)
        FROM rootcx_system.source_builds WHERE id=$1 AND app_id=$2 AND actor=$3",
    )
    .bind(id)
    .bind(app)
    .bind(actor)
    .fetch_optional(rt.pool())
    .await?
    .ok_or_else(|| ApiError::NotFound("build".into()))?;
    Ok(Json(row))
}

async fn expire(tx: &mut sqlx::PgConnection) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE rootcx_system.source_builds SET state='expired'
        WHERE state IN ('queued','building') AND expires_at<=now()",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM rootcx_system.build_inputs i USING rootcx_system.source_builds b
        WHERE i.id=b.id AND b.state='expired'",
    )
    .execute(&mut *tx)
    .await?;
    Ok(())
}

// A build worker has one capability: take the next context and report its result.
// It never receives an employee session, SQL access or deployment permission.
fn worker(headers: &axum::http::HeaderMap) -> Result<(), ApiError> {
    use crate::auth::secure_tokens;
    let valid = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|s| s.len() == secure_tokens::TOKEN_LEN)
        .zip(
            std::env::var("GOVERUN_BUILD_WORKER_SHA256")
                .ok()
                .and_then(|s| hex::decode(s).ok()),
        )
        .is_some_and(|(s, expected)| secure_tokens::verify(&expected, &secure_tokens::hash(s)));
    if !valid {
        return Err(ApiError::Forbidden("build worker required".into()));
    }
    Ok(())
}

async fn live(tx: &mut sqlx::PgConnection, id: Uuid) -> Result<bool, ApiError> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT FROM rootcx_system.source_builds b
          JOIN rootcx_system.users u ON u.id=b.actor
          WHERE b.id=$1 AND b.expires_at>clock_timestamp() AND u.kind='human' AND NOT u.is_system
          AND u.disabled_at IS NULL AND (NOT $2 OR EXISTS (
              SELECT FROM rootcx_system.sessions s WHERE s.user_id=u.id AND s.id=b.session_id AND s.expires_at>now()))
          AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
          AND (rootcx_system.has_permission(u.id,'admin:workloads.deploy:'||b.app_id)
               OR rootcx_system.has_permission(u.id,'admin:workloads.deploy')))")
      .bind(id).bind(super::accounts::enabled()).fetch_one(tx).await?)
}

pub(crate) async fn claim(
    State(rt): State<SharedRuntime>,
    headers: axum::http::HeaderMap,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;
    worker(&headers)?;
    let mut tx = rt.pool().begin().await?;
    crate::governance::audit::set_context(&mut tx, None, None, "build-worker").await?;
    expire(&mut tx).await?;
    let next = sqlx::query_as::<_, (Uuid, String, String)>(
        "SELECT id,app_id,source_sha256
        FROM rootcx_system.source_builds WHERE state='queued'
        ORDER BY created_at LIMIT 1 FOR UPDATE SKIP LOCKED",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, app, sha)) = next else {
        tx.commit().await?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    };
    let source = sqlx::query_scalar::<_, Vec<u8>>(
        "DELETE FROM rootcx_system.build_inputs WHERE id=$1 RETURNING source",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let state = if !live(&mut tx, id).await? {
        "denied"
    } else if source.is_none() {
        "failed"
    } else {
        "building"
    };
    sqlx::query("UPDATE rootcx_system.source_builds SET state=$2 WHERE id=$1")
        .bind(id)
        .bind(state)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if state != "building" {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    Ok((
        [
            (axum::http::header::CACHE_CONTROL, "no-store".to_string()),
            (
                axum::http::HeaderName::from_static("x-build-id"),
                id.to_string(),
            ),
            (axum::http::HeaderName::from_static("x-build-app"), app),
            (axum::http::HeaderName::from_static("x-build-sha256"), sha),
        ],
        source.unwrap_or_default(),
    )
        .into_response())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResultBody {
    digest: Option<String>,
}

pub(crate) async fn finish(
    State(rt): State<SharedRuntime>,
    Path(id): Path<Uuid>,
    headers: axum::http::HeaderMap,
    Json(input): Json<ResultBody>,
) -> Result<Json<Value>, ApiError> {
    worker(&headers)?;
    if input
        .digest
        .as_deref()
        .is_some_and(|s| !delivery::valid_digest(s))
    {
        return Err(ApiError::BadRequest("invalid build digest".into()));
    }
    let mut tx = rt.pool().begin().await?;
    crate::governance::audit::set_context(&mut tx, None, None, "build-worker").await?;
    let state = if !live(&mut tx, id).await? {
        "denied"
    } else if input.digest.is_some() {
        "ready"
    } else {
        "failed"
    };
    let updated = sqlx::query(
        "UPDATE rootcx_system.source_builds SET state=$2,digest=$3
        WHERE id=$1 AND state='building' AND expires_at>clock_timestamp()",
    )
    .bind(id)
    .bind(state)
    .bind(input.digest)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(ApiError::Conflict("inactive build".into()));
    }
    tx.commit().await?;
    Ok(Json(json!({"state":state})))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publication {
    digest: String,
    published: bool,
}

// Only an independently authorized, live deployment can release a staged image.
// A second check after the registry write prevents late results from enabling access.
pub(crate) async fn publication(
    State(rt): State<SharedRuntime>,
    Path(id): Path<Uuid>,
    headers: axum::http::HeaderMap,
    Json(input): Json<Publication>,
) -> Result<Json<Value>, ApiError> {
    worker(&headers)?;
    let mut tx = rt.pool().begin().await?;
    if !live(&mut tx, id).await? {
        return Ok(Json(json!({"state":"discard"})));
    }
    let state: Option<String> = sqlx::query_scalar(
        "SELECT CASE
           WHEN d.id IS NULL OR (d.state='pending' AND d.expires_at>clock_timestamp()) THEN 'wait'
           WHEN d.state='applying' AND d.operator_id IS NULL THEN 'wait'
           WHEN rootcx_system.delivery_allowed(d.id) THEN 'publish'
           ELSE 'discard' END
         FROM rootcx_system.source_builds b
         LEFT JOIN rootcx_system.oci_deployments d ON d.build_id=b.id
         WHERE b.id=$1 AND b.state='ready' AND b.digest=$2 AND b.published_at IS NULL
         FOR UPDATE OF b",
    )
    .bind(id)
    .bind(&input.digest)
    .fetch_optional(&mut *tx)
    .await?;
    let mut state = state.as_deref().unwrap_or("discard");
    if input.published && state == "publish" {
        crate::governance::audit::set_context(&mut tx, None, None, "build-worker").await?;
        sqlx::query(
            "UPDATE rootcx_system.source_builds SET published_at=clock_timestamp() WHERE id=$1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        state = "published";
    }
    tx.commit().await?;
    Ok(Json(json!({"state":state})))
}
