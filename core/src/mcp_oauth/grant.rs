use super::*;
use crate::{
    api_error::ApiError,
    auth::identity::{ExpiringIdentity, Identity},
    governance::{audit, authority, request_audit},
};
use axum::{
    extract::{Path, Query, State, rejection::JsonRejection},
    http::request::Parts,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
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

async fn require_managed_issuer(db: &mut PgConnection, user: Uuid) -> Result<(), ApiError> {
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

// Keep assignments and inherited grants stable until the checked effect commits.
pub(crate) async fn locked_permissions(
    db: &mut PgConnection,
    user: Uuid,
) -> Result<Vec<String>, sqlx::Error> {
    let roles: Vec<String> = sqlx::query_scalar(
        "SELECT role FROM rootcx_system.rbac_assignments WHERE user_id=$1 ORDER BY role FOR SHARE",
    )
    .bind(user)
    .fetch_all(&mut *db)
    .await?;
    sqlx::query(
        "SELECT name FROM rootcx_system.rbac_roles
         WHERE name=ANY(rootcx_system.expand_roles($1)) ORDER BY name FOR SHARE",
    )
    .bind(roles)
    .execute(&mut *db)
    .await?;
    sqlx::query_scalar("SELECT rootcx_system.resolve_permissions($1)")
        .bind(user)
        .fetch_one(db)
        .await
}

// A direct approval or tenant-wide intervention requires a revocable human
// session, including on federated installations. A service JWT is insufficient.
pub(crate) async fn human_permissions(
    db: &mut PgConnection,
    caller: &ExpiringIdentity,
) -> Result<Vec<String>, ApiError> {
    let user = caller.identity.user_id;
    sqlx::query(
        "SELECT u.id FROM rootcx_system.users u
         JOIN rootcx_system.sessions s ON s.user_id=u.id AND s.id=$3
         WHERE u.id=$1 AND u.kind='human' AND NOT u.is_system AND u.disabled_at IS NULL
           AND clock_timestamp() < least(to_timestamp($2),s.expires_at)
           AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
         FOR SHARE OF u,s",
    )
    .bind(user)
    .bind(caller.expires_at as f64)
    .bind(caller.session_id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| ApiError::Forbidden("A human session is required".into()))?;
    require_managed_issuer(db, user).await?;
    Ok(locked_permissions(db, user).await?)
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
            floor(extract(epoch FROM g.expires_at))::bigint AS expiry
        FROM rootcx_system.mcp_grants g
        JOIN rootcx_system.mcp_policy p ON p.revision=g.revision
        JOIN rootcx_system.sessions s ON s.id=g.session_id AND s.user_id=g.user_id
        JOIN rootcx_system.users u ON u.id=g.user_id
        WHERE g.id=coalesce($1,(SELECT grant_id FROM rootcx_system.mcp_credentials
            WHERE digest=$2 AND kind='access' AND NOT consumed AND expires_at>clock_timestamp()))
        AND g.revoked_at IS NULL AND g.expires_at>clock_timestamp()
        AND (s.expires_at>clock_timestamp() OR ($5 AND g.absolute_expires_at IS NOT NULL))
        AND g.revision=$3 AND g.resource=$4
        AND u.kind='human' AND NOT u.is_system AND u.disabled_at IS NULL
        AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=g.user_id)
        AND rootcx_system.has_permission(u.id,'mcp:connect:'||g.policy)
        FOR SHARE OF g,s,u,p",
    )
    .bind(id).bind(digest.as_ref().map(|d| d.as_slice())).bind(revision).bind(resource)
    .bind(crate::routes::accounts::enabled())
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filter {
    user: Option<Uuid>,
    client: Option<String>,
    policy: Option<String>,
    after: Option<Uuid>,
}

// Make a missing or ambiguous selector an error, never a tenant-wide default.
#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
enum Target {
    Grant { id: Uuid },
    User { id: Uuid },
    Client { id: String },
    Policy { id: String },
    All {},
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Revocation {
    target: Target,
    confirm: Option<String>,
}

struct Operator {
    actor: Uuid,
    trace: Uuid,
    permission: &'static str,
}

impl Operator {
    async fn begin(
        pool: &PgPool,
        caller: &ExpiringIdentity,
        permission: &'static str,
        action: &str,
    ) -> Result<(Self, sqlx::Transaction<'static, sqlx::Postgres>), ApiError> {
        let op = Self {
            actor: caller.identity.user_id,
            trace: audit::trace().unwrap_or_else(Uuid::new_v4),
            permission,
        };
        let mut tx = pool.begin().await?;
        let allowed = match human_permissions(&mut tx, caller).await {
            Ok(perms) => authority::has_permission(&perms, permission),
            Err(ApiError::Forbidden(_) | ApiError::Unauthorized(_)) => false,
            Err(e) => return Err(e),
        };
        if !allowed {
            op.event(&mut tx, action, false, json!({})).await?;
            tx.commit().await?;
            return Err(ApiError::Forbidden("MCP administration denied".into()));
        }
        Ok((op, tx))
    }

    async fn event(
        &self,
        db: &mut PgConnection,
        action: &str,
        allowed: bool,
        details: Value,
    ) -> Result<(), ApiError> {
        sqlx::query("SELECT rootcx_system.append_evidence('mcp.oauth',$1,$2,NULL,$3,$4,$5,$6)")
            .bind(self.trace)
            .bind(self.actor)
            .bind(action)
            .bind(allowed)
            .bind(self.permission)
            .bind(details)
            .execute(db)
            .await?;
        Ok(())
    }
}

// Inventory includes unredeemed grants and grants suspended by a role change.
// They must remain revocable even when they cannot currently authorize a call.
pub(super) async fn inventory(
    State(rt): State<SharedRuntime>,
    axum::Extension(conf): Settings,
    caller: ExpiringIdentity,
    Query(filter): Query<Filter>,
) -> Result<Json<Value>, ApiError> {
    let (op, mut tx) = Operator::begin(rt.pool(), &caller, "admin:mcp.read", "inventory").await?;
    // Restrict evidence to registered identifiers. Never store raw query text.
    if filter
        .client
        .as_ref()
        .is_some_and(|id| conf.client(id).is_none())
        || filter
            .policy
            .as_ref()
            .is_some_and(|id| !conf.clients.iter().any(|c| c.policy == *id))
    {
        op.event(
            &mut tx,
            "inventory",
            false,
            json!({"reason":"unknown_target"}),
        )
        .await?;
        tx.commit().await?;
        return Err(ApiError::BadRequest("Unknown MCP client or policy".into()));
    }
    let mut grants: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',g.id,'user_id',g.user_id,'email',u.email,
            'client_id',g.client_id,'policy',g.policy,'scope',g.scope,
            'created_at',g.created_at,'expires_at',g.expires_at)
         FROM rootcx_system.mcp_grants g JOIN rootcx_system.users u ON u.id=g.user_id
         WHERE g.revoked_at IS NULL AND g.expires_at>statement_timestamp()
           AND ($1::uuid IS NULL OR g.user_id=$1) AND ($2::text IS NULL OR g.client_id=$2)
           AND ($3::text IS NULL OR g.policy=$3) AND ($4::uuid IS NULL OR g.id>$4)
         ORDER BY g.id LIMIT 201",
    )
    .bind(filter.user)
    .bind(&filter.client)
    .bind(&filter.policy)
    .bind(filter.after)
    .fetch_all(&mut *tx)
    .await?;
    let next = (grants.len() > 200).then(|| grants[199]["id"].clone());
    grants.truncate(200);
    op.event(
        &mut tx,
        "inventory",
        true,
        json!({
            "count":grants.len(),"after":filter.after,"user_id":filter.user,
            "client_id":filter.client,"policy":filter.policy
        }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"grants":grants,"next":next,"trace":op.trace})))
}

pub(super) async fn intervene(
    State(rt): State<SharedRuntime>,
    axum::Extension(conf): Settings,
    caller: ExpiringIdentity,
    input: Result<Json<Revocation>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let Json(Revocation { target, confirm }) =
        input.map_err(|_| ApiError::BadRequest("Specify one MCP revocation target".into()))?;
    let permission = match target {
        Target::Grant { .. } => "admin:mcp.revoke",
        _ => "admin:mcp.revoke_all",
    };
    let action = if confirm.is_some() {
        "revoke"
    } else {
        "preview"
    };
    let (op, mut tx) = Operator::begin(rt.pool(), &caller, permission, action).await?;
    let (grant, user, client, policy) = match &target {
        Target::Grant { id } => (Some(*id), None, None, None),
        Target::User { id } => (None, Some(*id), None, None),
        Target::Client { id } if conf.client(id).is_some() => (None, None, Some(id), None),
        Target::Policy { id } if conf.clients.iter().any(|c| c.policy == *id) => {
            (None, None, None, Some(id))
        }
        Target::All {} => (None, None, None, None),
        _ => {
            op.event(&mut tx, action, false, json!({"reason":"unknown_target"}))
                .await?;
            tx.commit().await?;
            return Err(ApiError::BadRequest("Unknown MCP client or policy".into()));
        }
    };
    // The operator confirms the exact set on this tenant. Never widen the
    // update to a new consent that arrives between selection and commit.
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM rootcx_system.mcp_grants
         WHERE revoked_at IS NULL AND expires_at>statement_timestamp()
           AND ($1::uuid IS NULL OR id=$1) AND ($2::uuid IS NULL OR user_id=$2)
           AND ($3::text IS NULL OR client_id=$3) AND ($4::text IS NULL OR policy=$4)
         ORDER BY id FOR UPDATE",
    )
    .bind(grant)
    .bind(user)
    .bind(client)
    .bind(policy)
    .fetch_all(&mut *tx)
    .await?;
    let mut hash = Sha256::new();
    hash.update(json!(["mcp.revoke", conf.origin, op.actor, target]).to_string());
    for id in &ids {
        hash.update(id.as_bytes());
    }
    let plan = hex::encode(hash.finalize());
    let matched = confirm.as_ref().is_none_or(|value| *value == plan);
    let details = json!({"target":target,"count":ids.len(),"plan_sha256":plan});
    op.event(&mut tx, action, matched, details).await?;
    if !matched {
        tx.commit().await?;
        return Err(ApiError::Conflict(
            "Review the current MCP revocation plan".into(),
        ));
    }
    if confirm.is_some() {
        sqlx::query(
            "WITH revoked AS (
                UPDATE rootcx_system.mcp_grants SET revoked_at=clock_timestamp()
                WHERE id=ANY($1) AND revoked_at IS NULL
                RETURNING id,user_id,client_id,scope,policy,revision)
             SELECT rootcx_system.append_evidence('mcp.oauth',$2,$3,user_id,'admin_disconnect',true,$4,
                jsonb_build_object('grant_id',id,'client_id',client_id,'scope',scope,
                    'policy',policy,'policy_revision',revision))
             FROM revoked",
        )
        .bind(&ids)
        .bind(op.trace)
        .bind(op.actor)
        .bind(permission)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Json(
        json!({"target":target,"count":ids.len(),"plan":plan,"trace":op.trace,
        "revoked":confirm.is_some()}),
    ))
}
