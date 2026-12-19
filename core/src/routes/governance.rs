//! Trusted identity provisioning is a separate operation from deploying code.
//! A developer cannot claim a business account in a migration or policy file.
mod actions;
use super::SharedRuntime;
use crate::{
    api_error::ApiError,
    auth::identity::ExpiringIdentity,
    governance::{audit, authority, cross_app, orm, request_audit::RequestAudit},
};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

fn local() -> bool {
    std::env::var("GOVERUN_LOCAL_IMPORT").as_deref() == Ok("1")
        && std::env::var("GOVERUN_DELIVERY").as_deref() != Ok("1")
}

pub(crate) fn register(mut router: Router<SharedRuntime>) -> Router<SharedRuntime> {
    if local() && !crate::routes::accounts::enabled() {
        router = router.route(
            "/api/v1/apps/{app_id}/development-seed",
            post(seed).layer(DefaultBodyLimit::max(1024 * 1024)),
        );
    }
    router
        .route(
            "/api/v1/apps/{app_id}/actions/{name}",
            post(actions::invoke).layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/api/v1/apps/{app_id}/deployments/identities",
            post(identity_link).layer(DefaultBodyLimit::max(1024)),
        )
}

async fn seed(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Extension(trace): Extension<RequestAudit>,
    Path(app): Path<String>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let actor = identity.identity.user_id;
    authority::require_admin(rt.pool(), actor).await?;
    Ok(Json(
        orm::seed(rt.pool(), &app, actor, trace.trace, &bytes).await?,
    ))
}

#[derive(Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Action {
    Link,
    Unlink,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Link {
    action: Action,
    plan: String,
    user: Uuid,
    customer_id: String,
}

impl Link {
    fn customer(&self) -> Result<i64, ApiError> {
        self.customer_id
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0 && self.customer_id == id.to_string())
            .ok_or_else(|| {
                ApiError::BadRequest("expected a positive, canonical customer ID".into())
            })
    }
}

const PERMISSION: &str = "admin:workloads.identities";

async fn identity_link(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Extension(trace): Extension<RequestAudit>,
    Path(app): Path<String>,
    Json(input): Json<Link>,
) -> Result<Json<Link>, ApiError> {
    let actor = identity.identity.user_id;
    if local() {
        authority::require_admin(rt.pool(), actor).await?;
    } else {
        authority::require_app_perm(rt.pool(), actor, PERMISSION, &app).await?;
    }
    let id = input.customer()?;
    let mut lifecycle = cross_app::lock_app_lifecycle(rt.pool(), &app).await?;
    let mut tx = lifecycle.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='3s'")
        .execute(&mut *tx)
        .await?;
    let row: Option<(Uuid, sqlx::types::Json<orm::Contract>)> = sqlx::query_as(
        "SELECT r.id,r.contract FROM rootcx_system.orm_contracts c
         JOIN rootcx_system.orm_revisions r ON r.id=c.revision AND r.app_id=c.app_id
         JOIN rootcx_system.users u ON u.id=$3 AND u.kind='human' AND NOT u.is_system AND u.disabled_at IS NULL
           AND NOT EXISTS(SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
         WHERE c.app_id=$1 AND c.enabled AND r.plan=$2 AND to_timestamp($6)>clock_timestamp()
           AND (rootcx_system.has_permission(u.id,'admin:workloads.identities')
                OR rootcx_system.has_permission(u.id,'admin:workloads.identities:'||c.app_id))
           AND (($4 AND r.reviewer IS NULL AND r.digest='local') OR
                (NOT $4 AND r.reviewer IS NOT NULL AND u.id<>r.actor AND u.id<>$5 AND EXISTS
                  (SELECT FROM rootcx_system.oci_deployments d WHERE d.id=r.id
                     AND d.state='deployed' AND d.plan=r.plan AND d.app_id=c.app_id)))
         FOR UPDATE OF c",
    )
    .bind(&app)
    .bind(&input.plan)
    .bind(actor)
    .bind(local())
    .bind(input.user)
    .bind(identity.expires_at as f64)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((revision, contract)) = row else {
        return Err(ApiError::Forbidden(
            "requires an independent administrator and the current active plan".into(),
        ));
    };
    if !contract.accepts_customer_id(id) {
        return Err(ApiError::BadRequest(
            "customer ID is incompatible with the active policy".into(),
        ));
    }
    audit::set_context(&mut tx, Some(actor), None, &trace.trace.to_string()).await?;
    // A held profile must never be recreated by JIT or transferred to another user.
    // Only the exact previous pair can be restored by an identity administrator.
    let statement = match input.action {
        Action::Link => "WITH linked AS (
            INSERT INTO rootcx_system.orm_identities(app_id,user_id,customer_id)
            SELECT $1,u.id,$3 FROM rootcx_system.users u
            WHERE u.id=$2 AND u.kind='human' AND u.disabled_at IS NULL AND NOT u.is_system
              AND (NOT $4 OR EXISTS (SELECT FROM rootcx_system.orm_profile_holds
                                      WHERE app_id=$1 AND user_id=$2 AND customer_id=$3))
              AND rootcx_system.has_permission(u.id,'app:'||$1||':invoke')
              AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
            ON CONFLICT DO NOTHING RETURNING app_id,user_id,customer_id),
            restored AS (DELETE FROM rootcx_system.orm_profile_holds h USING linked l
              WHERE h.app_id=l.app_id AND h.user_id=l.user_id AND h.customer_id=l.customer_id)
            SELECT 1 FROM linked",
        Action::Unlink => "WITH removed AS (
            DELETE FROM rootcx_system.orm_identities
            WHERE app_id=$1 AND user_id=$2 AND customer_id=$3 RETURNING *),
            held AS (INSERT INTO rootcx_system.orm_profile_holds(app_id,user_id,customer_id)
              SELECT app_id,user_id,customer_id FROM removed WHERE $4)
            SELECT 1 FROM removed",
    };
    let changed = sqlx::query(statement)
        .bind(&app)
        .bind(input.user)
        .bind(id)
        .bind(contract.provisions())
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 1;
    let metadata =
        json!({"app_id":app,"revision":revision,"user":input.user,"operation":input.action});
    sqlx::query("SELECT rootcx_system.record_decision($1,$2,$2,$3,$4,'identity_link',$5)")
        .bind(trace.trace)
        .bind(actor)
        .bind(format!("{PERMISSION}:{app}"))
        .bind(changed)
        .bind(metadata)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if !changed {
        return Err(ApiError::Conflict(
            "check the user's app access and existing identity links".into(),
        ));
    }
    Ok(Json(input))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_single_canonical_mapping_can_be_requested() {
        let mut input = Link {
            action: Action::Link,
            plan: "a".repeat(64),
            user: Uuid::new_v4(),
            customer_id: "42".into(),
        };
        assert_eq!(input.customer().unwrap(), 42);
        for id in ["", "0", "042", "+42", " 42", "-1", "9223372036854775808"] {
            input.customer_id = id.into();
            assert!(input.customer().is_err(), "{id}");
        }
        let mut forged = json!(input);
        forged["actor"] = json!(Uuid::new_v4());
        assert!(serde_json::from_value::<Link>(forged).is_err());
    }
}
