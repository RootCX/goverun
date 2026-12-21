use super::*;
use crate::{
    api_error::ApiError,
    auth::identity::Identity,
    governance::{audit, request_audit},
};
use axum::{
    extract::{Path, State},
    http::request::Parts,
};
use sqlx::{PgConnection, Row};
use std::collections::HashSet;

#[derive(Clone, Debug)]
pub(crate) struct Grant {
    pub id: Uuid,
    pub identity: Identity,
    pub client_id: String,
    pub policy: String,
    pub scopes: HashSet<String>,
    pub expires_at: i64,
}

pub(super) async fn install(pool: &PgPool, revision: Option<&str>) -> Result<(), sqlx::Error> {
    if revision.is_none()
        && !sqlx::query_scalar::<_, bool>(
            "SELECT to_regclass('rootcx_system.mcp_policy') IS NOT NULL",
        )
        .fetch_one(pool)
        .await?
    {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('goverun.mcp.oauth',0))")
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("schema.sql"))
        .execute(&mut *tx)
        .await?;
    let revision = revision.unwrap_or_default();
    sqlx::query(
        "INSERT INTO rootcx_system.mcp_policy(revision) VALUES($1)
        ON CONFLICT(singleton) DO UPDATE SET revision=$1 WHERE mcp_policy.revision<>$1",
    )
    .bind(revision)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM rootcx_system.mcp_requests WHERE revision<>$1 OR expires_at<=now()")
        .bind(revision)
        .execute(&mut *tx)
        .await?;
    // Restoring an old policy must never bring back its revoked grants.
    sqlx::query("WITH revoked AS (
        UPDATE rootcx_system.mcp_grants SET revoked_at=clock_timestamp()
        WHERE revoked_at IS NULL AND revision<>$1 RETURNING *)
        SELECT rootcx_system.append_evidence('mcp.oauth',id,NULL,user_id,'policy_changed',false,NULL,
            jsonb_build_object('grant_id',id,'client_id',client_id,'policy',policy,'policy_revision',revision))
        FROM revoked").bind(revision).execute(&mut *tx).await?;
    tx.commit().await
}

pub(super) async fn event(
    db: &mut PgConnection,
    id: Option<Uuid>,
    subject: Uuid,
    client: &Client,
    scope: &str,
    action: &str,
    allowed: bool,
) -> Result<(), sqlx::Error> {
    // Redemption proves use of a credential, not a contemporaneous user action.
    let actor = matches!(action, "allow" | "deny" | "disconnect").then_some(subject);
    sqlx::query("SELECT rootcx_system.append_evidence('mcp.oauth',$1,$2,$3,$4,$5,$6,$7)")
        .bind(audit::trace().or(id).unwrap_or_else(Uuid::new_v4))
        .bind(actor).bind(subject).bind(action).bind(allowed).bind(client.permission())
        .bind(json!({"grant_id": id, "client_id":client.client_id, "scope":scope, "policy":client.policy,
            "policy_revision":config().ok().flatten().map(|c| &c.revision)}))
        .execute(db).await?;
    Ok(())
}

pub(super) async fn revoke(db: &mut PgConnection, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE rootcx_system.mcp_grants SET revoked_at=clock_timestamp()
        WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

fn unauthorized() -> ApiError {
    ApiError::Unauthorized("Invalid or expired MCP authorization".into())
}

pub(crate) async fn authenticate(parts: &Parts, rt: &SharedRuntime) -> Result<Grant, ApiError> {
    let mut headers = parts.headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, token) = headers
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .ok_or_else(unauthorized)?;
    if headers.next().is_some()
        || !scheme.eq_ignore_ascii_case("Bearer")
        || !tokens::is_well_formed(token)
    {
        return Err(unauthorized());
    }
    let mut db = rt.pool().acquire().await?;
    let grant = live(&mut db, None, Some(tokens::hash(token))).await?;
    request_audit::authenticated(parts, grant.identity.user_id);
    Ok(grant)
}

pub(crate) async fn revalidate(pool: &PgPool, id: Uuid) -> Result<Grant, ApiError> {
    let mut db = pool.acquire().await?;
    revalidate_in(&mut db, id).await
}

pub(crate) async fn revalidate_in(db: &mut PgConnection, id: Uuid) -> Result<Grant, ApiError> {
    live(db, Some(id), None).await
}

pub(crate) async fn require_managed_issuer(
    db: &mut PgConnection,
    user: Uuid,
) -> Result<(), ApiError> {
    if crate::extensions::oidc::managed_tenant() {
        sqlx::query(
            "SELECT p.id FROM rootcx_system.users u JOIN rootcx_system.oidc_providers p
                ON p.id=u.oidc_provider AND p.issuer_url=u.oidc_issuer
                WHERE u.id=$1 AND p.enabled AND p.id='rootcx' AND p.issuer_url=$2
                AND u.oidc_sub IS NOT NULL FOR SHARE OF p",
        )
        .bind(user)
        .bind(std::env::var("ROOTCX_OIDC_ISSUER").ok())
        .fetch_optional(db)
        .await?
        .ok_or_else(unauthorized)?;
    }
    Ok(())
}

async fn live(
    db: &mut PgConnection,
    id: Option<Uuid>,
    digest: Option<[u8; 32]>,
) -> Result<Grant, ApiError> {
    let conf = config().ok().flatten();
    let (revision, resource) = match conf {
        Some(conf) => (conf.revision.as_str(), conf.resource.as_str()),
        #[cfg(test)]
        None => (super::tests::REVISION, super::tests::RESOURCE),
        #[cfg(not(test))]
        None => return Err(unauthorized()),
    };
    let grant = sqlx::query(
        "SELECT g.id,g.user_id,u.email,g.client_id,g.scope,g.policy,
            floor(extract(epoch FROM least(g.expires_at,s.expires_at)))::bigint AS expiry
        FROM rootcx_system.mcp_grants g
        JOIN rootcx_system.mcp_policy p ON p.revision=g.revision
        JOIN rootcx_system.sessions s ON s.id=g.session_id AND s.user_id=g.user_id
        JOIN rootcx_system.users u ON u.id=g.user_id
        WHERE g.id=coalesce($1,(SELECT grant_id FROM rootcx_system.mcp_credentials
            WHERE digest=$2 AND kind='access' AND NOT consumed AND expires_at>clock_timestamp()))
        AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp() AND s.expires_at>clock_timestamp()
        AND g.revision=$3 AND g.resource=$4
        AND u.kind='human' AND NOT u.is_system AND u.disabled_at IS NULL
        AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=g.user_id)
        AND rootcx_system.has_permission(u.id,'mcp:connect:'||g.policy)
        FOR SHARE OF g,s,u,p",
    )
    .bind(id).bind(digest.as_ref().map(|d| d.as_slice())).bind(revision).bind(resource)
    .fetch_optional(&mut *db).await?.ok_or_else(unauthorized)?;
    let identity = Identity {
        user_id: grant.try_get("user_id")?,
        email: grant.try_get("email")?,
    };
    require_managed_issuer(db, identity.user_id).await?;
    Ok(Grant {
        id: grant.try_get("id")?,
        identity,
        client_id: grant.try_get("client_id")?,
        scopes: grant
            .try_get::<String, _>("scope")?
            .split(' ')
            .map(str::to_owned)
            .collect(),
        policy: grant.try_get("policy")?,
        expires_at: grant.try_get("expiry")?,
    })
}

pub(super) async fn list(
    State(rt): State<SharedRuntime>,
    user: Identity,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let grants = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'client_id',client_id,'policy',policy,
            'scope',scope,'created_at',created_at,'expires_at',expires_at)
        FROM rootcx_system.mcp_grants WHERE user_id=$1 AND revoked_at IS NULL
            AND expires_at>clock_timestamp() ORDER BY created_at DESC",
    )
    .bind(user.user_id)
    .fetch_all(rt.pool())
    .await?;
    Ok(Json(grants))
}

pub(super) async fn disconnect(
    State(rt): State<SharedRuntime>,
    axum::Extension(conf): Settings,
    user: Identity,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let mut tx = rt.pool().begin().await?;
    let row: Option<(String, String)> = sqlx::query_as(
        "UPDATE rootcx_system.mcp_grants SET revoked_at=clock_timestamp()
        WHERE id=$1 AND user_id=$2 AND revoked_at IS NULL RETURNING client_id,scope",
    )
    .bind(id)
    .bind(user.user_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((client, scope)) = row {
        event(
            &mut tx,
            Some(id),
            user.user_id,
            conf.client(&client).ok_or_else(unauthorized)?,
            &scope,
            "disconnect",
            true,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
