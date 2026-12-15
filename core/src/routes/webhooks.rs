use axum::Json;
use axum::extract::{Path, State};
use serde::Serialize;
use serde_json::{Value as JsonValue, json};
use uuid::Uuid;

use super::{SharedRuntime, pool};
use super::crud::validate_app_id;
use crate::api_error::ApiError;
use crate::auth::identity::Identity;
use crate::governance::authority::{resolve_permissions, has_permission};
use crate::webhooks;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WebhookResponse {
    id: Uuid,
    name: String,
    method: String,
    prefix: String,
    url: String,
    created_at: chrono::DateTime<chrono::Utc>,
}

pub async fn list_webhooks(
    identity: Identity,
    State(rt): State<SharedRuntime>,
    Path(app_id): Path<String>,
) -> Result<Json<JsonValue>, ApiError> {
    validate_app_id(&app_id)?;
    let db = pool(&rt);

    let (_, perms) = resolve_permissions(&db, identity.user_id).await?;
    if !has_permission(&perms, &format!("app:{app_id}:webhook.read")) {
        return Err(ApiError::Forbidden(format!("missing app:{app_id}:webhook.read")));
    }

    let rows = webhooks::list_webhooks(&db, &app_id).await?;

    let result: Vec<WebhookResponse> = rows.into_iter().map(|r| {
        let prefix = r.prefix.unwrap_or_else(|| r.token.chars().take(12).collect());
        let url = format!("/api/v1/hooks/{}...", &prefix);
        WebhookResponse {
            id: r.id,
            name: r.name,
            method: r.method,
            prefix,
            url,
            created_at: r.created_at,
        }
    }).collect();

    Ok(Json(json!(result)))
}

pub async fn rotate_webhook(
    identity: Identity, State(rt): State<SharedRuntime>, Path((app,id)): Path<(String,Uuid)>,
) -> Result<Json<JsonValue>,ApiError> {
    crate::governance::authority::require_app_perm(rt.pool(),identity.user_id,"admin:apps.deploy",&app).await?;
    let token=crate::auth::secure_tokens::generate();
    let key=crate::auth::secure_tokens::generate();
    let mut tx=rt.pool().begin().await?;
    let changed=sqlx::query("UPDATE rootcx_system.webhooks SET token=$1, prefix=left($1,12), token_hash=$2 WHERE id=$3 AND app_id=$4")
        .bind(&token).bind(crate::auth::secure_tokens::hash(&token).to_vec()).bind(id).bind(app)
        .execute(&mut *tx).await?;
    if changed.rows_affected()!=1 { return Err(ApiError::NotFound("webhook not found".into())); }
    rt.secret_manager().set_on(&mut *tx,&format!("webhook:{id}"),"signing_secret",&key).await?;
    tx.commit().await?;
    Ok(Json(json!({"path":format!("/api/v1/hooks/{token}"),"signingKey":key})))
}
