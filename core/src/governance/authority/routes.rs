use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use uuid::Uuid;

use super::perms::detect_cycle;
use super::policy::{require_admin, resolve_permissions};
use super::perms::has_permission;
use crate::api_error::ApiError;
use crate::auth::identity::Identity;
use crate::routes::{self, SharedRuntime, wm};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RoleResponse {
    name: String,
    description: Option<String>,
    inherits: Vec<String>,
    permissions: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AssignmentResponse {
    user_id: Uuid,
    role: String,
    assigned_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EffectivePermissions {
    roles: Vec<String>,
    permissions: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PermissionDeclarationResponse {
    key: String,
    description: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RoleAssignment {
    user_id: Option<Uuid>,
    email: Option<String>,
    role: String,
}

impl RoleAssignment {
    async fn target(&self, db: &mut sqlx::PgConnection, actor: Uuid, revoke: bool) -> Result<Uuid, ApiError> {
        if self.role == "admin" && routes::accounts::enabled() {
            routes::accounts::lock_admin_change(db, actor).await?;
        }
        match (self.user_id, &self.email) {
            (Some(id), None) => Ok(id),
            (None, Some(email)) if email.starts_with("agent+mcp.") && email.ends_with("@localhost") => {
                sqlx::query_scalar("SELECT id FROM rootcx_system.users WHERE email=$1 AND is_system AND kind='agent' AND ($2 OR disabled_at IS NULL)")
                    .bind(email).bind(revoke).fetch_optional(db).await?
                    .ok_or_else(|| ApiError::BadRequest("Unknown MCP agent".into()))
            }
            (None, Some(email)) => Ok(routes::accounts::account_by_email(db, email, revoke).await?.0),
            _ => Err(ApiError::BadRequest("Specify either userId or email".into())),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateRoleRequest {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    inherits: Vec<String>,
    #[serde(default)]
    permissions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateRoleRequest {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    inherits: Option<Vec<String>>,
    #[serde(default)]
    permissions: Option<Vec<String>>,
}

fn validate_hierarchy(pool_roles: Vec<(String, Vec<String>)>, name: &str, inherits: &[String]) -> Result<(), ApiError> {
    let mut role_map: HashMap<String, Vec<String>> = pool_roles.into_iter().collect();
    role_map.insert(name.to_string(), inherits.to_vec());
    if let Some(cycle) = detect_cycle(&role_map) {
        return Err(ApiError::BadRequest(format!("role hierarchy cycle involving '{cycle}'")));
    }
    Ok(())
}

pub(crate) async fn list_roles(
    State(rt): State<SharedRuntime>,
    identity: Identity,
) -> Result<Json<Vec<RoleResponse>>, ApiError> {
    let pool = routes::pool(&rt);
    require_admin(&pool, identity.user_id).await?;
    let rows: Vec<(String, Option<String>, Vec<String>, Vec<String>)> = sqlx::query_as(
        "SELECT name, description, inherits, permissions FROM rootcx_system.rbac_roles ORDER BY name",
    ).fetch_all(&pool).await?;
    Ok(Json(rows.into_iter().map(|(name, description, inherits, permissions)| RoleResponse { name, description, inherits, permissions }).collect()))
}

fn validate_role_permission(key: &str) -> Result<(), ApiError> {
    if crate::extensions::platform_storage::is_bucket_permission(key) {
        return Ok(());
    }
    crate::manifest::validate_perm_key(key).map_err(ApiError::BadRequest)
}

async fn role_change(
    pool: &sqlx::PgPool,
    actor: Uuid,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, ApiError> {
    let mut tx = pool.begin().await?;
    crate::governance::audit::set_context(&mut tx, Some(actor), None, "").await?;
    Ok(tx)
}

pub(crate) async fn create_role(
    State(rt): State<SharedRuntime>,
    identity: Identity,
    Json(body): Json<CreateRoleRequest>,
) -> Result<Json<JsonValue>, ApiError> {
    let pool = routes::pool(&rt);
    require_admin(&pool, identity.user_id).await?;

    if body.name.is_empty() { return Err(ApiError::BadRequest("role name must not be empty".into())); }
    if body.name == "admin" { return Err(ApiError::BadRequest("cannot create a role named 'admin' (reserved)".into())); }
    for p in &body.permissions { validate_role_permission(p)?; }

    if !body.inherits.is_empty() {
        let existing = sqlx::query_as("SELECT name, inherits FROM rootcx_system.rbac_roles")
            .fetch_all(&pool).await?;
        validate_hierarchy(existing, &body.name, &body.inherits)?;
    }

    let inherits: Vec<&str> = body.inherits.iter().map(|s| s.as_str()).collect();
    let permissions: Vec<&str> = body.permissions.iter().map(|s| s.as_str()).collect();

    let mut tx = role_change(&pool, identity.user_id).await?;
    sqlx::query("INSERT INTO rootcx_system.rbac_roles (name, description, inherits, permissions) VALUES ($1, $2, $3, $4)")
        .bind(&body.name).bind(body.description.as_deref()).bind(&inherits).bind(&permissions)
        .execute(&mut *tx).await
        .map_err(|e| match e {
            sqlx::Error::Database(ref db) if db.constraint().is_some() => ApiError::BadRequest(format!("role '{}' already exists", body.name)),
            _ => ApiError::Internal(e.to_string()),
        })?;
    tx.commit().await?;

    Ok(Json(json!({ "message": format!("role '{}' created", body.name) })))
}

pub(crate) async fn update_role(
    State(rt): State<SharedRuntime>,
    Path(role_name): Path<String>,
    identity: Identity,
    Json(body): Json<UpdateRoleRequest>,
) -> Result<Json<JsonValue>, ApiError> {
    let pool = routes::pool(&rt);
    require_admin(&pool, identity.user_id).await?;

    if role_name == "admin" && (body.permissions.is_some() || body.inherits.is_some()) {
        return Err(ApiError::BadRequest("cannot modify permissions or inherits on built-in admin role".into()));
    }
    if body.description.is_none() && body.inherits.is_none() && body.permissions.is_none() {
        return Err(ApiError::BadRequest("no fields to update".into()));
    }
    if let Some(ref perms) = body.permissions {
        for p in perms { validate_role_permission(p)?; }
    }

    if let Some(ref new_inherits) = body.inherits {
        let existing = sqlx::query_as("SELECT name, inherits FROM rootcx_system.rbac_roles")
            .fetch_all(&pool).await?;
        validate_hierarchy(existing, &role_name, new_inherits)?;
    }

    let mut qb: sqlx::QueryBuilder<sqlx::Postgres> = sqlx::QueryBuilder::new("UPDATE rootcx_system.rbac_roles SET ");
    let mut first = true;
    if let Some(ref d) = body.description {
        qb.push("description = ").push_bind(d.as_str());
        first = false;
    }
    if let Some(ref i) = body.inherits {
        if !first { qb.push(", "); }
        qb.push("inherits = ").push_bind(i.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        first = false;
    }
    if let Some(ref p) = body.permissions {
        if !first { qb.push(", "); }
        qb.push("permissions = ").push_bind(p.iter().map(|s| s.as_str()).collect::<Vec<_>>());
    }
    qb.push(" WHERE name = ").push_bind(&role_name);

    let mut tx = role_change(&pool, identity.user_id).await?;
    let r = qb.build().execute(&mut *tx).await?;
    if r.rows_affected() == 0 { return Err(ApiError::NotFound(format!("role '{role_name}' not found"))); }

    tx.commit().await?;
    if body.permissions.is_some() || body.inherits.is_some() {
        wm(&rt).invalidate_for_role(&pool, &role_name).await;
    }
    Ok(Json(json!({ "message": format!("role '{role_name}' updated") })))
}

pub(crate) async fn delete_role(
    State(rt): State<SharedRuntime>,
    Path(role_name): Path<String>,
    identity: Identity,
) -> Result<Json<JsonValue>, ApiError> {
    let pool = routes::pool(&rt);
    require_admin(&pool, identity.user_id).await?;
    if role_name == "admin" { return Err(ApiError::BadRequest("cannot delete built-in admin role".into())); }

    // Invalidate before deleting assignments so we can still find affected principals
    wm(&rt).invalidate_for_role(&pool, &role_name).await;

    let mut tx = role_change(&pool, identity.user_id).await?;
    let r = sqlx::query("DELETE FROM rootcx_system.rbac_roles WHERE name = $1")
        .bind(&role_name).execute(&mut *tx).await?;
    if r.rows_affected() == 0 { return Err(ApiError::NotFound(format!("role '{role_name}' not found"))); }

    sqlx::query("DELETE FROM rootcx_system.rbac_assignments WHERE role = $1")
        .bind(&role_name).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({ "message": format!("role '{role_name}' deleted") })))
}

pub(crate) async fn list_assignments(
    State(rt): State<SharedRuntime>,
    identity: Identity,
) -> Result<Json<Vec<AssignmentResponse>>, ApiError> {
    let pool = routes::pool(&rt);
    require_admin(&pool, identity.user_id).await?;
    let rows: Vec<(Uuid, String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT user_id, role, assigned_at FROM rootcx_system.rbac_assignments ORDER BY assigned_at DESC",
    ).fetch_all(&pool).await?;
    Ok(Json(rows.into_iter().map(|(user_id, role, assigned_at)| AssignmentResponse { user_id, role, assigned_at }).collect()))
}

pub(crate) async fn assign_role(
    State(rt): State<SharedRuntime>,
    identity: Identity,
    Json(body): Json<RoleAssignment>,
) -> Result<Json<JsonValue>, ApiError> {
    let pool = routes::pool(&rt);
    require_admin(&pool, identity.user_id).await?;

    if !super::policy::role_exists(&pool, &body.role).await? {
        return Err(ApiError::BadRequest(format!("role '{}' not defined", body.role)));
    }

    let mut tx = role_change(&pool, identity.user_id).await?;
    let target = body.target(&mut tx, identity.user_id, false).await?;
    if body.role == "admin" {
        let eligible: bool = if crate::routes::accounts::enabled() {
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM rootcx_system.users WHERE id=$1 AND disabled_at IS NULL
                    AND rootcx_system.native_credentials_allowed(id))",
            ).bind(target).fetch_one(&mut *tx).await?
        } else {
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM rootcx_system.users WHERE id=$1 AND disabled_at IS NULL
                    AND NOT is_system AND kind='human')",
            ).bind(target).fetch_one(&mut *tx).await?
        };
        if !eligible {
            return Err(ApiError::Conflict("Administrator must be active and able to sign in".into()));
        }
    }
    sqlx::query("INSERT INTO rootcx_system.rbac_assignments (user_id, role) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(target).bind(&body.role).execute(&mut *tx).await?;

    tx.commit().await?;
    wm(&rt).invalidate_for_principal(target).await;
    Ok(Json(json!({ "message": format!("role '{}' assigned", body.role) })))
}

pub(crate) async fn revoke_role(
    State(rt): State<SharedRuntime>,
    identity: Identity,
    Json(body): Json<RoleAssignment>,
) -> Result<Json<JsonValue>, ApiError> {
    let pool = routes::pool(&rt);
    require_admin(&pool, identity.user_id).await?;

    let mut tx = role_change(&pool, identity.user_id).await?;
    let target = body.target(&mut tx, identity.user_id, true).await?;
    if body.role == "admin" {
        let remaining = if crate::routes::accounts::enabled() {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM rootcx_system.rbac_assignments r
                    JOIN rootcx_system.users u ON u.id=r.user_id
                    WHERE r.role='admin' AND r.user_id<>$1 AND u.disabled_at IS NULL
                    AND rootcx_system.native_credentials_allowed(r.user_id))",
            ).bind(target).fetch_one(&mut *tx).await?
        } else {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM (SELECT 1 FROM rootcx_system.rbac_assignments WHERE role='admin' FOR UPDATE) t",
            ).fetch_one(&mut *tx).await? > 1
        };
        if !remaining {
            return Err(ApiError::BadRequest("cannot revoke the last admin".into()));
        }
    }

    let r = sqlx::query("DELETE FROM rootcx_system.rbac_assignments WHERE user_id = $1 AND role = $2")
        .bind(target).bind(&body.role).execute(&mut *tx).await?;
    tx.commit().await?;

    if r.rows_affected() == 0 { return Err(ApiError::NotFound(format!("assignment not found for role '{}'", body.role))); }

    wm(&rt).invalidate_for_principal(target).await;
    Ok(Json(json!({ "message": format!("role '{}' revoked", body.role) })))
}

pub(crate) async fn my_permissions(
    State(rt): State<SharedRuntime>,
    identity: Identity,
) -> Result<Json<EffectivePermissions>, ApiError> {
    let pool = routes::pool(&rt);
    let (roles, permissions) = resolve_permissions(&pool, identity.user_id).await?;
    Ok(Json(EffectivePermissions { roles, permissions }))
}

pub(crate) async fn user_permissions(
    State(rt): State<SharedRuntime>,
    Path(target): Path<Uuid>,
    identity: Identity,
) -> Result<Json<EffectivePermissions>, ApiError> {
    let pool = routes::pool(&rt);
    if identity.user_id != target { require_admin(&pool, identity.user_id).await?; }
    let (roles, permissions) = resolve_permissions(&pool, target).await?;
    Ok(Json(EffectivePermissions { roles, permissions }))
}

pub(crate) async fn list_available_permissions(
    State(rt): State<SharedRuntime>,
    identity: Identity,
) -> Result<Json<Vec<PermissionDeclarationResponse>>, ApiError> {
    let pool = routes::pool(&rt);
    let (_, caller_perms) = resolve_permissions(&pool, identity.user_id).await?;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT key, description FROM rootcx_system.rbac_permissions ORDER BY key",
    ).fetch_all(&pool).await?;
    Ok(Json(rows.into_iter()
        .filter(|(key, _)| has_permission(&caller_perms, key))
        .map(|(key, description)| PermissionDeclarationResponse { key, description })
        .collect()))
}
