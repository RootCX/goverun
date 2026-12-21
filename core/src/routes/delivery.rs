//! An employee proposes an image digest and optional typed catalog.
//! A distinct reviewer accepts the exact plan. Only the tenant operator
//! chooses repositories, credentials, workload settings and activation.
use super::SharedRuntime;
use crate::auth::identity::ExpiringIdentity;
use crate::governance::{authority, orm, request_audit::RequestAudit};
use crate::{RuntimeError, api_error::ApiError};
use axum::extract::{Path, State};
use axum::{Extension, Json, http::StatusCode};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) async fn bootstrap(pool: &sqlx::PgPool) -> Result<(), RuntimeError> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS rootcx_system.oci_deployments (
            id uuid PRIMARY KEY,
            app_id text NOT NULL,
            actor uuid NOT NULL,
            request_id uuid NOT NULL,
            digest text NOT NULL,
            state text NOT NULL DEFAULT 'pending'
                CHECK (state IN ('pending','applying','deployed','denied','expired','failed')),
            created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
            expires_at timestamptz NOT NULL,
            finished_at timestamptz,
            UNIQUE(actor, app_id, request_id)
         );
         ALTER TABLE rootcx_system.oci_deployments
            ADD COLUMN IF NOT EXISTS actor_session uuid,
            ADD COLUMN IF NOT EXISTS reviewer_session uuid,
            ADD COLUMN IF NOT EXISTS operator_session uuid,
            ADD COLUMN IF NOT EXISTS operator_id uuid,
            ADD COLUMN IF NOT EXISTS operator_trace uuid,
            ADD COLUMN IF NOT EXISTS verified_source_sha256 text;
         CREATE UNIQUE INDEX IF NOT EXISTS oci_deployments_active
            ON rootcx_system.oci_deployments(app_id) WHERE state IN ('pending','applying');",
    )
    .execute(pool)
    .await
    .map_err(RuntimeError::Schema)?;
    super::builds::bootstrap(pool).await
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Request {
    digest: String,
    build_id: Option<Uuid>,
    request_id: Uuid,
    contract: Option<orm::Contract>,
}

pub(super) fn valid_digest(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}

pub(super) async fn authorize(rt: &SharedRuntime, actor: Uuid, app: &str) -> Result<(), ApiError> {
    if app.len() > 31
        || crate::manifest::validate_app_id(app).is_err()
        || !app.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        || !app
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        || matches!(app, "core" | "rootcx" | "postgres" | "control" | "operator")
    {
        return Err(ApiError::BadRequest("invalid app id".into()));
    }
    authority::require_app_perm(rt.pool(), actor, "admin:workloads.deploy", app).await
}

// CI can still request an HTTP-only release. An ORM decision commits a new
// schema and grants, so each participant must be an active human principal.
pub(super) async fn require_human(rt: &SharedRuntime, actor: Uuid) -> Result<(), ApiError> {
    let human: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM rootcx_system.users u
         WHERE u.id=$1 AND u.kind='human' AND NOT u.is_system AND u.disabled_at IS NULL
         AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id))",
    )
    .bind(actor)
    .fetch_one(rt.pool())
    .await?;
    if !human {
        return Err(ApiError::Forbidden(
            "active human deployment identity required".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn request(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Extension(trace): Extension<RequestAudit>,
    Path(app): Path<String>,
    Json(input): Json<Request>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let actor = identity.identity.user_id;
    authorize(&rt, actor, &app).await?;
    if input.contract.is_some() || input.build_id.is_some() {
        require_human(&rt, actor).await?;
    }
    if !valid_digest(&input.digest) {
        return Err(ApiError::BadRequest("expected sha256 image digest".into()));
    }
    let mut tx = rt.pool().begin().await?;
    crate::governance::audit::set_context(&mut tx, Some(actor), None, "").await?;
    if let Some(build) = input.build_id {
        let ready: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM rootcx_system.source_builds
             WHERE id=$1 AND actor=$2 AND app_id=$3 AND request_id=$4 AND digest=$5
             AND state='ready' AND expires_at>clock_timestamp())",
        )
        .bind(build)
        .bind(actor)
        .bind(&app)
        .bind(input.request_id)
        .bind(&input.digest)
        .fetch_one(&mut *tx)
        .await?;
        if !ready {
            return Err(ApiError::Conflict(
                "expected your live build and its exact digest".into(),
            ));
        }
    } else if std::env::var("GOVERUN_BUILDS").as_deref() == Ok("required") {
        return Err(ApiError::Forbidden(
            "this tenant requires a Goverun build".into(),
        ));
    }
    let previous = orm::revision(&mut tx, &app).await?;
    let parent = previous.as_ref().map(|(rev, _)| *rev);
    if let Some(contract) = &input.contract {
        contract.manifest(&app)?;
        if let Some((_, old)) = &previous {
            contract.extends(old)?;
        }
    } else if previous.is_some() {
        return Err(ApiError::Conflict(
            "supply the application's governance policy".into(),
        ));
    }
    let plan = input
        .contract
        .as_ref()
        .map(|c| c.hash(&app, &input.digest, parent, trace.trace, actor));
    let proposed = input.contract.as_ref().map(|c| json!(c));
    sqlx::query(
        "UPDATE rootcx_system.oci_deployments SET state='expired', finished_at=now()
        WHERE app_id=$1 AND state='pending' AND expires_at <= now()",
    )
    .bind(&app)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO rootcx_system.oci_deployments
        (id, app_id, actor, digest, request_id, expires_at,contract,parent,plan,build_id,actor_session)
        VALUES ($1,$2,$3,$4,$5,least(to_timestamp($6),now()+interval '15 minutes',
            (SELECT expires_at FROM rootcx_system.source_builds WHERE id=$10)),$7,$8,$9,$10,$11)
        ON CONFLICT DO NOTHING",
    )
    .bind(trace.trace)
    .bind(&app)
    .bind(actor)
    .bind(&input.digest)
    .bind(input.request_id)
    .bind(identity.expires_at as f64)
    .bind(&proposed)
    .bind(parent)
    .bind(plan)
    .bind(input.build_id)
    .bind(identity.session_id)
    .execute(&mut *tx)
    .await?;
    let (id, state, plan) = sqlx::query_as::<_, (Uuid, String,Option<String>)>(
        "SELECT id,state,plan FROM rootcx_system.oci_deployments
         WHERE app_id=$1 AND actor=$2 AND request_id=$3 AND digest=$4 AND contract IS NOT DISTINCT FROM $5 AND build_id IS NOT DISTINCT FROM $6",
    )
    .bind(&app)
    .bind(actor)
    .bind(input.request_id)
    .bind(&input.digest).bind(proposed).bind(input.build_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        ApiError::Conflict("deployment in progress or request id already used".into())
    })?;
    tx.commit().await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"id": id, "state": state, "plan":plan})),
    ))
}

pub(crate) async fn status(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Path((app, id)): Path<(String, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let actor = identity.identity.user_id;
    authorize(&rt, actor, &app).await?;
    let state: String = sqlx::query_scalar(
        "SELECT CASE WHEN state='pending' AND expires_at <= now() THEN 'expired' ELSE state END
         FROM rootcx_system.oci_deployments WHERE app_id=$1 AND id=$2 AND actor=$3",
    )
    .bind(&app)
    .bind(id)
    .bind(actor)
    .fetch_optional(rt.pool())
    .await?
    .ok_or_else(|| ApiError::NotFound("deployment".into()))?;
    Ok(Json(json!({"id": id, "state": state})))
}

pub(crate) async fn review(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Path((app, id)): Path<(String, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    require_human(&rt, identity.identity.user_id).await?;
    authority::require_app_perm(
        rt.pool(),
        identity.identity.user_id,
        "admin:workloads.approve",
        &app,
    )
    .await?;
    let report:Value=sqlx::query_scalar("SELECT jsonb_build_object('id',d.id,'app',d.app_id,
        'actor',d.actor,'image',d.digest,'build',d.build_id,'plan',d.plan,'parent',d.parent,'state',d.state,
        'reviewer',d.reviewer,'expiresAt',d.expires_at,'before',r.contract,'proposed',d.contract)
        FROM rootcx_system.oci_deployments d LEFT JOIN rootcx_system.orm_revisions r ON r.id=d.parent
        WHERE d.app_id=$1 AND d.id=$2 AND d.contract IS NOT NULL")
        .bind(&app).bind(id).fetch_optional(rt.pool()).await?.ok_or_else(||ApiError::NotFound("plan".into()))?;
    Ok(Json(report))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    plan: String,
    approve: bool,
}

pub(crate) async fn decide(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Path((app, id)): Path<(String, Uuid)>,
    Json(input): Json<Decision>,
) -> Result<Json<Value>, ApiError> {
    let reviewer = identity.identity.user_id;
    require_human(&rt, reviewer).await?;
    authority::require_app_perm(rt.pool(), reviewer, "admin:workloads.approve", &app).await?;
    let mut tx = rt.pool().begin().await?;
    crate::governance::audit::set_context(&mut tx, Some(reviewer), None, "").await?;
    let state:String=sqlx::query_scalar("UPDATE rootcx_system.oci_deployments SET
        reviewer=$3, reviewer_session=$7, reviewed_at=clock_timestamp(), state=CASE WHEN $5 THEN 'pending' ELSE 'denied' END,
        finished_at=CASE WHEN NOT $5 THEN clock_timestamp() END,
        expires_at=least(expires_at,to_timestamp($6))
        WHERE app_id=$1 AND id=$2 AND actor<>$3 AND plan=$4 AND state='pending' AND contract IS NOT NULL
        AND (NOT $5 OR NOT jsonb_path_exists(contract,'$.tables.*.provision')
             OR rootcx_system.has_permission($3,'admin:workloads.identities')
             OR rootcx_system.has_permission($3,'admin:workloads.identities:'||app_id))
        AND reviewer IS NULL AND expires_at>clock_timestamp() RETURNING state")
        .bind(app).bind(id).bind(reviewer).bind(input.plan).bind(input.approve).bind(identity.expires_at as f64).bind(identity.session_id)
        .fetch_optional(&mut *tx).await?.ok_or_else(||ApiError::Conflict("expected an unexpired matching plan and independent reviewer".into()))?;
    tx.commit().await?;
    Ok(Json(
        json!({"id":id,"approved":input.approve,"state":state}),
    ))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Activation {
    digest: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approval {
    digest: String,
    source_sha256: Option<String>,
}

// Kubernetes claims one request. Core binds a distinct, authenticated operator to it.
pub(crate) async fn authorize_release(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Extension(trace): Extension<RequestAudit>,
    Path((app, id)): Path<(String, Uuid)>,
    Json(input): Json<Approval>,
) -> Result<Json<Value>, ApiError> {
    let operator = identity.identity.user_id;
    authority::require_admin(rt.pool(), operator).await?;
    require_human(&rt, operator).await?;
    if input.source_sha256.is_none() && std::env::var("GOVERUN_VERIFY_SOURCE").as_deref() == Ok("1")
    {
        return Err(ApiError::Forbidden(
            "independently verified source hash required".into(),
        ));
    }
    let mut tx = rt.pool().begin().await?;
    crate::governance::audit::set_context(&mut tx, Some(operator), None, "").await?;
    let result = sqlx::query(
        "UPDATE rootcx_system.oci_deployments d
         SET operator_id=$4, operator_trace=$5, verified_source_sha256=$6, operator_session=$8,
             expires_at=least(expires_at,to_timestamp($7))
         WHERE d.id=$1 AND d.app_id=$2 AND d.digest=$3 AND d.state='applying'
           AND d.operator_id IS NULL AND d.actor<>$4 AND d.reviewer IS DISTINCT FROM $4
           AND ($6 IS NULL OR EXISTS (SELECT FROM rootcx_system.source_builds b
                WHERE b.id=d.build_id AND b.source_sha256=$6))",
    )
    .bind(id)
    .bind(&app)
    .bind(&input.digest)
    .bind(operator)
    .bind(trace.trace)
    .bind(input.source_sha256)
    .bind(identity.expires_at as f64)
    .bind(identity.session_id)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != 1
        || !sqlx::query_scalar::<_, bool>("SELECT rootcx_system.delivery_allowed($1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?
    {
        return Err(ApiError::Conflict(
            "expected a live deployment, matching source and independent operator".into(),
        ));
    }
    tx.commit().await?;
    Ok(Json(json!({"id":id,"operator":operator})))
}

pub(crate) async fn apply(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Path((app, id)): Path<(String, Uuid)>,
    Json(input): Json<Activation>,
) -> Result<Json<Value>, ApiError> {
    let executor = identity.identity.user_id;
    authority::require_admin(rt.pool(), executor).await?;
    require_human(&rt, executor).await?;
    let (actor, reviewer, parent, plan, contract): (
        Uuid,
        Uuid,
        Option<Uuid>,
        String,
        sqlx::types::Json<orm::Contract>,
    ) = sqlx::query_as(
        "SELECT actor,reviewer,parent,plan,contract FROM rootcx_system.oci_deployments
            WHERE app_id=$1 AND id=$2 AND digest=$3 AND state='applying' AND reviewer IS NOT NULL
            AND contract IS NOT NULL AND operator_id=$4 AND rootcx_system.delivery_allowed($2)
            AND (build_id IS NULL OR EXISTS (SELECT FROM rootcx_system.source_builds b
                 WHERE b.id=build_id AND b.published_at IS NOT NULL))",
    )
    .bind(&app)
    .bind(id)
    .bind(&input.digest)
    .bind(executor)
    .fetch_optional(rt.pool())
    .await?
    .ok_or_else(|| ApiError::Conflict("missing live approval".into()))?;
    Ok(Json(
        orm::apply(
            rt.pool(),
            &app,
            &contract,
            orm::Change {
                id,
                parent,
                actor,
                reviewer: Some(reviewer),
                executor,
                executor_expires_at: identity.expires_at,
                digest: input.digest,
                plan,
            },
        )
        .await?,
    ))
}

// This route is registered only in the local Compose profile.
pub(crate) async fn development(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Extension(trace): Extension<RequestAudit>,
    Path(app): Path<String>,
    Json(c): Json<orm::Contract>,
) -> Result<Json<Value>, ApiError> {
    let actor = identity.identity.user_id;
    authority::require_admin(rt.pool(), actor).await?;
    let parent = orm::revision(&mut *rt.pool().acquire().await?, &app)
        .await?
        .map(|(id, _)| id);
    let id = trace.trace;
    Ok(Json(
        orm::apply(
            rt.pool(),
            &app,
            &c,
            orm::Change {
                id,
                parent,
                actor,
                reviewer: None,
                executor: actor,
                executor_expires_at: identity.expires_at,
                digest: "local".into(),
                plan: c.hash(&app, "local", parent, id, actor),
            },
        )
        .await?,
    ))
}

pub(crate) async fn import_plan(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Extension(trace): Extension<RequestAudit>,
    Path((app, id)): Path<(String, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let actor = identity.identity.user_id;
    authority::require_app_perm(rt.pool(), actor, "admin:workloads.import", &app).await?;
    Ok(Json(
        orm::adopt(rt.pool(), &app, id, actor, trace.trace, &[]).await?,
    ))
}

pub(crate) async fn import_rows(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Extension(trace): Extension<RequestAudit>,
    Path((app, id)): Path<(String, Uuid)>,
    bytes: axum::body::Bytes,
) -> Result<Json<Value>, ApiError> {
    let actor = identity.identity.user_id;
    authority::require_app_perm(rt.pool(), actor, "admin:workloads.import", &app).await?;
    Ok(Json(
        orm::adopt(rt.pool(), &app, id, actor, trace.trace, &bytes).await?,
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_immutable_digests_are_accepted() {
        let good = format!("sha256:{}", "a".repeat(64));
        assert!(super::valid_digest(&good));
        for v in [
            "latest",
            "sha256:123",
            &good.to_uppercase(),
            &format!("other@{good}"),
        ] {
            assert!(!super::valid_digest(v));
        }
    }
}
