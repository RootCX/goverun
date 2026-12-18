//! Read-only operator views. Only Core chooses the tenant, namespace and data projections.
mod cluster;

use super::SharedRuntime;
use crate::{
    api_error::ApiError,
    auth::identity::ExpiringIdentity,
    governance::{authority, web},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::header,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const READ: &str = "admin:workloads.read";
type Reply = Result<([(header::HeaderName, &'static str); 1], Json<Value>), ApiError>;

pub(crate) fn register(router: Router<SharedRuntime>) -> Router<SharedRuntime> {
    router
        .route("/api/v1/console/apps", get(list))
        .route("/api/v1/console/apps/{app}/{view}", get(inspect))
}

fn reply(data: Value) -> Reply {
    Ok((
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(json!({
            "namespace":cluster::namespace(), "data":data
        })),
    ))
}

async fn list(identity: ExpiringIdentity, State(rt): State<SharedRuntime>) -> Reply {
    authority::require_perm(rt.pool(), identity.identity.user_id, READ).await?;
    reply(Value::Array(inventory(rt.pool(), None).await?))
}

async fn inventory(pool: &PgPool, app: Option<&str>) -> Result<Vec<Value>, ApiError> {
    let rows = sqlx::query_as::<_, (String, bool, bool)>(
        "SELECT a.id, w.installation IS NOT NULL, c.app_id IS NOT NULL
         FROM rootcx_system.apps a
         LEFT JOIN rootcx_system.app_installations i ON i.app_id=a.id AND i.active
         LEFT JOIN pooled.workloads w ON w.installation=i.id
         LEFT JOIN rootcx_system.orm_contracts c ON c.app_id=a.id
         WHERE a.status!='system' AND ($1::text IS NULL OR a.id=$1) ORDER BY a.id",
    )
    .bind(app)
    .fetch_all(pool)
    .await?;
    let web = web::config().map_err(|_| ApiError::NotReady)?;
    let mut deployments = cluster::deployments(app).await?;
    let live = cluster::namespace().is_some();
    Ok(rows
        .into_iter()
        .map(|(id, registered, orm)| {
            let deployment = deployments.remove(&id);
            let status = match &deployment {
                Some(d) => d.status(registered),
                None if live => "missing",
                None if registered => "registered",
                None => "unregistered",
            };
            let url = web
                .as_ref()
                .filter(|_| registered)
                .map(|config| config.origin(&id));
            let mut components = json!({"workload":status});
            if orm || deployment.as_ref().is_some_and(|d| d.sql) {
                components["connector"] = json!("configured");
            }
            json!({"app":id,"status":status,"url":url,"registered":registered,
               "components":components,"replicas":deployment})
        })
        .collect())
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Filters {
    who: String,
    seconds: i32,
    trace: Option<Uuid>,
    mode: Option<String>,
    count: Option<i32>,
}

fn missing() -> ApiError {
    ApiError::NotFound("App or view not found".into())
}
fn invalid() -> ApiError {
    ApiError::BadRequest("Invalid console filters".into())
}

async fn inspect(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Path((app, view)): Path<(String, String)>,
    Query(q): Query<Filters>,
) -> Reply {
    let pool = rt.pool();
    let actor = identity.identity.user_id;
    crate::manifest::validate_app_id(&app).map_err(|_| invalid())?;
    let permission = match view.as_str() {
        "describe" => READ,
        "access" => "admin:workloads.access.read",
        "logs" => "admin:workloads.logs",
        "audit" => "admin:audit.read",
        _ => return Err(missing()),
    };
    if view == "audit" {
        authority::require_perm(pool, actor, permission).await?;
    } else {
        authority::require_app_perm(pool, actor, permission, &app).await?;
    }
    if q.who.len() > 320
        || q.who.chars().any(char::is_control)
        || q.seconds < 0
        || (view != "audit" && (q.mode.is_some() || q.trace.is_some() || q.seconds != 0))
        || (view != "audit" && view != "logs" && q.count.is_some())
        || (view != "audit" && view != "access" && !q.who.is_empty())
    {
        return Err(invalid());
    }
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM rootcx_system.apps WHERE id=$1 AND status!='system')",
    )
    .bind(&app)
    .fetch_one(pool)
    .await?
    {
        return Err(missing());
    }
    if view == "logs" {
        let count = q.count.unwrap_or(80);
        if !(1..=1000).contains(&count) {
            return Err(invalid());
        }
        return reply(cluster::logs(&app, count).await?);
    }
    let mut state = if view == "describe" {
        inventory(pool, Some(&app))
            .await?
            .pop()
            .ok_or_else(missing)?
    } else {
        Value::Null
    };
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL statement_timeout='5s'")
        .execute(&mut *tx)
        .await?;
    let result = match view.as_str() {
        "describe" => {
            let description: Value = sqlx::query_scalar(include_str!("describe.sql"))
                .bind(&app)
                .fetch_one(&mut *tx)
                .await?;
            state["metadataAvailable"] = json!(true);
            for (key, value) in description.as_object().ok_or(ApiError::NotReady)? {
                state[key] = value.clone();
            }
            state
        }
        "access" => {
            let mut data: Value = sqlx::query_scalar(include_str!("access.sql"))
                .bind(&app)
                .bind(&q.who)
                .fetch_one(&mut *tx)
                .await?;
            let users = data["users"].as_array_mut().ok_or(ApiError::NotReady)?;
            let truncated = users.len() > 1000;
            users.truncate(1000);
            data["truncated"] = json!(truncated);
            data
        }
        "audit" => {
            let mode = q.mode.as_deref().unwrap_or("all");
            let count = q.count.unwrap_or(20);
            if !(1..=200).contains(&count)
                || !matches!(mode, "all" | "changes" | "requests" | "denied")
            {
                return Err(invalid());
            }
            sqlx::query_scalar(include_str!("audit.sql"))
                .bind(&app)
                .bind(&q.who)
                .bind(q.seconds)
                .bind(q.trace)
                .bind(mode)
                .bind(count)
                .fetch_one(&mut *tx)
                .await?
        }
        _ => return Err(missing()),
    };
    tx.commit().await?;
    reply(result)
}
