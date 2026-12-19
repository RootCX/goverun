use super::*;
use axum::extract::Path;

pub(super) async fn list(State(rt): State<SharedRuntime>, identity: Identity) -> Reply {
    authority::require_admin(rt.pool(), identity.user_id).await?;
    let mut users=sqlx::query_scalar::<_,Value>(
        "SELECT json_build_object('email',u.email,'id',u.id,'status',
            CASE WHEN u.disabled_at IS NULL THEN 'Active' ELSE 'Disabled' END,
            'mfa',true,'method', CASE WHEN EXISTS(SELECT 1 FROM rootcx_system.native_passkeys p WHERE p.user_id=u.id)
            THEN CASE WHEN a.password_hash IS NULL OR (SELECT passkey_only FROM rootcx_system.native_organization) THEN 'Passkey' ELSE 'Passkey+TOTP' END ELSE 'TOTP' END,'admin',rootcx_system.has_permission(u.id,'*'))
         FROM rootcx_system.native_accounts a JOIN rootcx_system.users u ON a.user_id=u.id
         UNION ALL SELECT json_build_object('email',i.email,'status','Invited','mfa',false,'admin',false)
         FROM rootcx_system.native_invitations i JOIN rootcx_system.users inviter ON inviter.id=i.issuer
         WHERE i.expires_at>now() AND inviter.disabled_at IS NULL AND rootcx_system.has_permission(i.issuer,'*')"
    ).fetch_all(rt.pool()).await?;
    users.sort_by(|a, b| a["email"].as_str().cmp(&b["email"].as_str()));
    let name: Option<String> =
        sqlx::query_scalar("SELECT name FROM rootcx_system.native_organization")
            .fetch_optional(rt.pool())
            .await?;
    Ok(Json(json!({"organization":name,"users":users})))
}

// Project only named evidence fields. Never expose raw authentication inputs.
pub(super) async fn history(State(rt): State<SharedRuntime>, identity: Identity) -> Reply {
    authority::require_admin(rt.pool(), identity.user_id).await?;
    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT json_strip_nulls(json_build_object(
            'id',e.id::text, 'at',e.at, 'action',e.action, 'allowed',e.allowed,
            'actor',a.email, 'account',coalesce(s.email,e.details->>'user'),
            'app',e.app_id,'method',e.details->>'method','role',e.details->>'operation'))
         FROM rootcx_system.governance_evidence e
         LEFT JOIN rootcx_system.users a ON a.id=e.actor
         LEFT JOIN rootcx_system.users s ON s.id=e.subject
         WHERE e.kind='account' ORDER BY e.id DESC LIMIT 100",
    )
    .fetch_all(rt.pool())
    .await?;
    Ok(Json(json!(events)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    email: String,
}

pub(super) async fn manage(
    State(rt): State<SharedRuntime>,
    identity: Identity,
    Path(action): Path<String>,
    bytes: Bytes,
) -> Reply {
    let actor = identity.user_id;
    authority::require_admin(rt.pool(), actor).await?;
    let email = address(&parse::<Target>(&bytes)?.email)?;
    let mut tx = rt.pool().begin().await?;
    let mut data = json!({"email":email});
    let mut target = None;
    match action.as_str() {
        "invite" => {
            let token = tokens::generate();
            let result=sqlx::query("INSERT INTO rootcx_system.native_invitations(email,digest,issuer,expires_at)
                SELECT $1,$2,$3,now()+interval '24 hours' WHERE NOT EXISTS(
                    SELECT 1 FROM rootcx_system.users WHERE lower(email)=$1)
                ON CONFLICT(email) DO UPDATE SET digest=$2,issuer=$3,expires_at=excluded.expires_at")
                .bind(&email).bind(tokens::hash(&token).as_slice()).bind(actor).execute(&mut *tx).await?;
            if result.rows_affected() != 1 {
                return Err(ApiError::Conflict("Account already exists".into()));
            }
            data["invitation"] = json!(token);
        }
        "cancel" => {
            if sqlx::query("DELETE FROM rootcx_system.native_invitations WHERE email=$1")
                .bind(&email)
                .execute(&mut *tx)
                .await?
                .rows_affected()
                != 1
            {
                return Err(ApiError::NotFound("No invitation".into()));
            }
        }
        "disable" | "enable" => {
            lock_admin_change(&mut tx, actor).await?;
            let id: Uuid = sqlx::query_scalar(
                "SELECT u.id FROM rootcx_system.users u JOIN rootcx_system.native_accounts a
                ON a.user_id=u.id WHERE u.email=$1 FOR UPDATE OF u",
            )
            .bind(&email)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(missing)?;
            if id == actor {
                return Err(ApiError::Forbidden(
                    "Cannot change your own account status".into(),
                ));
            }
            if action == "enable"
                && !sqlx::query_scalar::<_, bool>("SELECT rootcx_system.native_credentials_allowed($1)")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?
            {
                return Err(ApiError::Conflict(
                    "This account needs a passkey. Restore passkey-preferred before enabling it.".into(),
                ));
            }
            if action == "disable"
                && sqlx::query_scalar::<_, bool>("SELECT rootcx_system.has_permission($1,'*')")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?
            {
                return Err(ApiError::Conflict(
                    "Revoke administrator access first".into(),
                ));
            }
            sqlx::query("UPDATE rootcx_system.users SET disabled_at=CASE WHEN $2 THEN now() END WHERE id=$1")
                .bind(id).bind(action=="disable").execute(&mut *tx).await?;
            revoke(&mut tx, id).await?;
            sqlx::query("DELETE FROM rootcx_system.native_invitations WHERE issuer=$1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            target = Some(id);
        }
        _ => return Err(bad()),
    }
    record(
        &mut tx,
        Some(actor),
        target,
        &action,
        true,
        json!({"user":email}),
    )
    .await?;
    tx.commit().await?;
    if let Some(id) = target {
        crate::routes::wm(&rt).invalidate_for_principal(id).await;
    }
    Ok(Json(data))
}

fn missing() -> ApiError {
    ApiError::NotFound("Active user or application not found".into())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Grant {
    email: String,
    role: String,
}

fn permissions(
    app: &str,
    role: &str,
    manifest: &Value,
    contract: Option<&Value>,
) -> Result<Vec<String>, ApiError> {
    if role == "none" {
        return Ok(vec![]);
    }
    if !matches!(role, "viewer" | "editor" | "editor-delete") {
        return Err(bad());
    }
    let mut keys = vec![format!("app:{app}:invoke")];
    let mut table = |name: &str, t: Option<&Value>| -> Result<(), ApiError> {
        crate::manifest::validate_new_ident(name, "table").map_err(|_| bad())?;
        let prefix = format!("app:{app}:{name}.");
        if t.is_some_and(|t| t["scope"] == "shared") {
            keys.push(prefix + "read");
            return Ok(());
        }
        keys.push(format!("{prefix}read.own"));
        if role == "viewer" || t.is_some_and(|t| t["owner"] == "id") {
            return Ok(());
        }
        for (field, op) in [("insert", "create"), ("update", "update")] {
            if t.is_none_or(|t| t[field].as_array().is_some_and(|a| !a.is_empty())) {
                keys.push(format!("{prefix}{op}.own"));
            }
        }
        if role == "editor-delete" && t.is_some_and(|t| t["delete"] == true) {
            keys.push(format!("{prefix}delete.own"));
        }
        Ok(())
    };
    if let Some(contract) = contract {
        for (name, t) in contract["tables"].as_object().ok_or_else(bad)? {
            table(name, Some(t))?;
        }
    } else if let Some(entities) = manifest["dataContract"].as_array() {
        for entity in entities {
            table(entity["entityName"].as_str().ok_or_else(bad)?, None)?;
        }
    }
    if role == "editor-delete" && !keys.iter().any(|key| key.ends_with(".delete.own")) {
        return Err(ApiError::BadRequest(
            "No private table permits deletion".into(),
        ));
    }
    Ok(keys)
}

// OIDC preserves provider spelling. An email must identify exactly one human,
// even when one of the matching accounts is disabled.
pub(crate) async fn account_by_email(
    db: &mut PgConnection,
    email: &str,
    include_disabled: bool,
) -> Result<(Uuid, String), ApiError> {
    let accounts: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT id, email, disabled_at IS NULL FROM rootcx_system.users
         WHERE lower(email)=lower($1) AND NOT is_system AND kind='human'
         ORDER BY id LIMIT 2 FOR UPDATE",
    )
    .bind(email.trim())
    .fetch_all(db)
    .await?;
    match accounts.as_slice() {
        [(id, email, active)] if *active || include_disabled => Ok((*id, email.clone())),
        [_, _] => Err(ApiError::Conflict("Ambiguous account email".into())),
        _ => Err(missing()),
    }
}

pub(super) async fn access(
    State(rt): State<SharedRuntime>,
    identity: Identity,
    Path(app): Path<String>,
    Json(grant): Json<Grant>,
) -> Reply {
    let actor = identity.user_id;
    authority::require_admin(rt.pool(), actor).await?;
    crate::manifest::validate_app_id(&app).map_err(|_| bad())?;
    let email = address(&grant.email)?;
    let mut lifecycle = crate::governance::cross_app::lock_app_lifecycle(rt.pool(), &app).await?;
    let mut tx = lifecycle.begin().await?;
    let (user, email) = account_by_email(&mut tx, &email, grant.role == "none").await?;
    let (manifest, contract, enabled): (Value, Option<Value>, Option<bool>) = sqlx::query_as(
        "SELECT coalesce(a.manifest,'{}'),r.contract,c.enabled FROM rootcx_system.apps a
         LEFT JOIN rootcx_system.orm_contracts c ON c.app_id=a.id
         LEFT JOIN rootcx_system.orm_revisions r ON r.id=c.revision AND r.app_id=a.id
         WHERE a.id=$1 AND a.status!='system'",
    )
    .bind(&app)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(missing)?;
    if grant.role != "none" && enabled.is_some() && (enabled != Some(true) || contract.is_none()) {
        return Err(ApiError::Conflict("Inactive data policy".into()));
    }
    let keys = permissions(&app, &grant.role, &manifest, contract.as_ref())?;
    let role = format!("goverun:{app}:{user}");
    audit::set_context(&mut tx, Some(actor), None, "").await?;
    // Never edit a shared role or silently report a downgrade if another role
    // would leave this employee with broader access.
    sqlx::query("LOCK TABLE rootcx_system.rbac_roles,rootcx_system.rbac_assignments IN SHARE ROW EXCLUSIVE MODE").execute(&mut *tx).await?;
    let shared:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM rootcx_system.rbac_assignments WHERE role=$1 AND user_id<>$2)
        OR EXISTS(SELECT FROM rootcx_system.rbac_roles WHERE $1=ANY(inherits) OR (name=$1 AND cardinality(inherits)>0))")
        .bind(&role).bind(user).fetch_one(&mut *tx).await?;
    if shared {
        return Err(ApiError::Conflict("This managed role is shared".into()));
    }
    sqlx::query("DELETE FROM rootcx_system.rbac_assignments WHERE role=$1 AND user_id=$2")
        .bind(&role)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    let inherited: Vec<String> =
        sqlx::query_scalar("SELECT unnest(rootcx_system.resolve_permissions($1))")
            .bind(user)
            .fetch_all(&mut *tx)
            .await?;
    let prefix = format!("app:{app}:");
    if inherited.iter().any(|k| {
        matches!(k.as_str(), "*" | "app:*") || (k.starts_with(&prefix) && !keys.contains(k))
    }) {
        return Err(ApiError::Conflict("Other roles still grant access".into()));
    }
    sqlx::query("DELETE FROM rootcx_system.rbac_roles WHERE name=$1")
        .bind(&role)
        .execute(&mut *tx)
        .await?;
    if !keys.is_empty() {
        sqlx::query("INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES($1,$2)")
            .bind(&role)
            .bind(&keys)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES($1,$2)")
            .bind(user)
            .bind(&role)
            .execute(&mut *tx)
            .await?;
    }
    record(
        &mut tx,
        Some(actor),
        Some(user),
        "access",
        true,
        json!({"app_id":app,"user":email,"operation":grant.role}),
    )
    .await?;
    tx.commit().await?;
    crate::routes::wm(&rt).invalidate_for_principal(user).await;
    Ok(Json(json!({"email":email,"app":app,"role":grant.role})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grants_follow_the_active_data_contract() {
        let contract = json!({"tables":{
            "customers":{"scope":"mapped","owner":"id","delete":false},
            "products":{"scope":"shared","owner":"","delete":false},
            "orders":{"scope":"mapped","owner":"customer_id","insert":["title"],"update":[],"delete":true}
        }});
        let grants = |role| permissions("store", role, &Value::Null, Some(&contract)).unwrap();
        assert!(grants("none").is_empty());
        assert_eq!(grants("viewer").len(), 4);
        let editor = grants("editor");
        assert_eq!(editor.len(), 5);
        for expected in [
            "invoke",
            "products.read",
            "customers.read.own",
            "orders.read.own",
            "orders.create.own",
        ] {
            assert!(editor.contains(&format!("app:store:{expected}")));
        }
        let delete = grants("editor-delete");
        assert_eq!(delete.len(), 6);
        assert!(delete.contains(&"app:store:orders.delete.own".to_owned()));
        assert!(
            permissions(
                "store",
                "editor-delete",
                &json!({"dataContract":[{"entityName":"orders"}]}),
                None
            )
            .is_err()
        );
    }
}
