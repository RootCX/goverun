//! An employee can request an image digest. Only a tenant operator can supply
//! the repository, contract, privileges, credentials and Kubernetes configuration.
use super::SharedRuntime;
use crate::auth::identity::ExpiringIdentity;
use crate::governance::{authority, request_audit::RequestAudit};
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
         CREATE UNIQUE INDEX IF NOT EXISTS oci_deployments_active
            ON rootcx_system.oci_deployments(app_id) WHERE state IN ('pending','applying');",
    )
    .execute(pool)
    .await
    .map_err(RuntimeError::Schema)?;
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct Request {
    digest: String,
    request_id: Uuid,
}

fn valid_digest(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}

async fn authorize(rt: &SharedRuntime, actor: Uuid, app: &str) -> Result<(), ApiError> {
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

pub(crate) async fn request(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Extension(trace): Extension<RequestAudit>,
    Path(app): Path<String>,
    Json(input): Json<Request>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let actor = identity.identity.user_id;
    authorize(&rt, actor, &app).await?;
    if !valid_digest(&input.digest) {
        return Err(ApiError::BadRequest("expected sha256 image digest".into()));
    }
    let mut tx = rt.pool().begin().await?;
    sqlx::query(
        "UPDATE rootcx_system.oci_deployments SET state='expired', finished_at=now()
        WHERE app_id=$1 AND state='pending' AND expires_at <= now()",
    )
    .bind(&app)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO rootcx_system.oci_deployments
        (id, app_id, actor, digest, request_id, expires_at)
        VALUES ($1,$2,$3,$4,$5,least(to_timestamp($6),now()+interval '15 minutes'))
        ON CONFLICT DO NOTHING",
    )
    .bind(trace.trace)
    .bind(&app)
    .bind(actor)
    .bind(&input.digest)
    .bind(input.request_id)
    .bind(identity.expires_at as f64)
    .execute(&mut *tx)
    .await?;
    let (id, state) = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id,state FROM rootcx_system.oci_deployments
         WHERE app_id=$1 AND actor=$2 AND request_id=$3 AND digest=$4",
    )
    .bind(&app)
    .bind(actor)
    .bind(input.request_id)
    .bind(&input.digest)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        ApiError::Conflict("deployment in progress or request id already used".into())
    })?;
    tx.commit().await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"id": id, "state": state})),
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
