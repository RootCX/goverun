//! Only a human session on the Core API may request a record. Only an operator may choose a table,
//! fields and recipient. Never forward the browser's headers or request body.
use super::{ExpiringIdentity, Extension, Path, RequestAudit, SharedRuntime, State};
use crate::governance::orm::Contract;
use axum::Json;
use axum::{
    extract::Request,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::sync::Semaphore;
use uuid::Uuid;

const DENY: StatusCode = StatusCode::FORBIDDEN;
const BUSY: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
static SLOTS: Semaphore = Semaphore::const_new(32);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Action {
    app: String,
    name: String,
    plan: String,
    table: String,
    fields: Vec<String>,
    destination: Destination,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, tag = "type", rename_all = "lowercase")]
enum Destination {
    Read,
    Https { url: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Input {
    record_id: String,
    request_id: Uuid,
}

fn valid_key(s: &str) -> bool {
    if let Ok(n) = s.parse::<i64>() {
        return n > 0 && n.to_string() == s;
    }
    s.parse::<Uuid>().is_ok_and(|id| id.to_string() == s)
}

fn policy(bytes: &[u8], app: &str, name: &str) -> Option<Action> {
    let list: Vec<Action> = serde_json::from_slice(bytes).ok()?;
    let mut keys = BTreeSet::new();
    if list.len() > 512 {
        return None;
    }
    for action in &list {
        if !keys.insert((&action.app, &action.name))
            || crate::manifest::validate_app_id(&action.app).is_err()
            || crate::manifest::validate_new_ident(&action.name, "action").is_err()
            || action.plan.len() != 64
            || !action.plan.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return None;
        }
        if let Destination::Https { url } = &action.destination {
            let url = reqwest::Url::parse(url).ok()?;
            if url.scheme() != "https"
                || url.domain().is_none()
                || url.port().is_some()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return None;
            }
        }
    }
    list.into_iter()
        .find(|action| action.app == app && action.name == name)
}

async fn decision(
    conn: &mut PgConnection,
    trace: Uuid,
    actor: Uuid,
    permission: &str,
    allowed: Option<bool>,
    event: &str,
    details: &Value,
) -> Result<(), StatusCode> {
    sqlx::query("SELECT rootcx_system.record_decision($1,$2,$2,$3,$4,$5,$6)")
        .bind(trace)
        .bind(actor)
        .bind(permission)
        .bind(allowed)
        .bind(event)
        .bind(details)
        .execute(conn)
        .await
        .map_err(unavailable)?;
    Ok(())
}

fn unavailable(_: sqlx::Error) -> StatusCode {
    BUSY
}

pub(super) async fn invoke(
    identity: ExpiringIdentity,
    State(rt): State<SharedRuntime>,
    Extension(request): Extension<RequestAudit>,
    Path((app, name)): Path<(String, String)>,
    req: Request,
) -> Result<Response, StatusCode> {
    let _slot = SLOTS.try_acquire().map_err(|_| BUSY)?;
    // No browser cookies, application-origin hook, SQL ticket or agent lease.
    if req.headers().contains_key(header::ORIGIN)
        || req.uri().query().is_some()
        || req
            .headers()
            .get(header::CONTENT_TYPE)
            .is_none_or(|v| v != "application/json")
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let trace = request.trace;
    let pool = rt.pool();
    let actor = identity.identity.user_id;
    let app = app.as_str();
    let file = std::env::var_os("GOVERUN_ACTIONS_FILE").ok_or(DENY)?;
    let bytes = tokio::fs::read(file).await.map_err(|_| BUSY)?;
    let rule = policy(&bytes, app, &name).ok_or(DENY)?;
    let body = axum::body::to_bytes(req.into_body(), 1024)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let input: Input = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if !valid_key(&input.record_id) || input.request_id.is_nil() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let permission = format!("app:{app}:action:{}", rule.name);
    let mut details = json!({"app_id":app,
        "action":rule.name,"table":rule.table,"fields":rule.fields,
        "request_id":input.request_id,"record_id":input.record_id,
        "policy_sha256":hex::encode(Sha256::digest(serde_json::to_vec(&rule).map_err(|_| BUSY)?))});
    let mut tx = pool.begin().await.map_err(unavailable)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    sqlx::query("SET LOCAL statement_timeout='3s'")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    // Evaluate session, enrollment, permissions, plan, RLS and evidence on
    // one database snapshot. No caller-supplied identity or SQL fragment.
    let active:Option<(sqlx::types::Json<Contract>,Option<i64>,Uuid,Uuid)>=sqlx::query_as(
        "SELECT r.contract,m.customer_id,i.id,r.id FROM rootcx_system.orm_contracts c
         JOIN rootcx_system.orm_revisions r ON c.revision=r.id AND r.app_id=c.app_id
         JOIN rootcx_system.app_installations i ON i.app_id=c.app_id AND i.active
         JOIN rootcx_system.users u ON u.id=$2 AND u.kind='human' AND u.disabled_at IS NULL AND NOT u.is_system
         LEFT JOIN rootcx_system.orm_identities m ON m.app_id=c.app_id AND m.user_id=u.id
         WHERE c.enabled AND c.app_id=$1 AND to_timestamp($3)>clock_timestamp()
           AND r.plan=$4 AND r.contract->>'version'='2'
           AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
           AND rootcx_system.has_permission(u.id,'app:'||c.app_id||':invoke')
           AND rootcx_system.has_permission(u.id,$5)
         FOR SHARE OF c,i,u")
        .bind(app).bind(actor).bind(identity.expires_at as f64)
        .bind(&rule.plan).bind(&permission).fetch_optional(&mut *tx).await.map_err(unavailable)?;
    let installation = active.as_ref().map(|(_, _, id, _)| *id);
    let mut record = None;
    if let Some((contract, customer, instance, revision)) = active {
        details["customer_id"] = json!(customer);
        details["installation"] = json!(instance);
        details["revision"] = json!(revision);
        let protected = contract.protected_read(&rule.table);
        if let Ok(query) = contract.projection_sql(app, &rule.table, &rule.fields) {
            sqlx::query("SELECT set_config('rootcx.app_id',$1,true),set_config('rootcx.user_id',$2,true),
                set_config('rootcx.is_delegated','0',true),set_config('rootcx.effective_perms','',true)")
                .bind(app).bind(actor.to_string()).execute(&mut *tx).await.map_err(unavailable)?;
            let role = if protected {
                "SET LOCAL ROLE goverun_protected_reader"
            } else {
                "SET LOCAL ROLE rootcx_app_executor"
            };
            sqlx::query(role)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            // Preserve PostgreSQL numeric precision and keep the result bounded.
            let projected = format!(
                "SELECT CASE WHEN octet_length(doc::text)<=65536 THEN doc::text ELSE '' END FROM ({query}) approved(doc)"
            );
            record = sqlx::query_scalar::<_, String>(&projected)
                .bind(&input.record_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
            sqlx::query("RESET ROLE")
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
        }
    }
    let Some(record) = record else {
        decision(
            &mut tx,
            trace,
            actor,
            &permission,
            Some(false),
            "record.denied",
            &details,
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        return Err(DENY);
    };
    let data = record.into_bytes();
    if data.is_empty() {
        decision(
            &mut tx,
            trace,
            actor,
            &permission,
            Some(false),
            "record.oversize",
            &details,
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    details["sha256"] = json!(hex::encode(Sha256::digest(&data)));
    let reserved = sqlx::query(
        "INSERT INTO pooled.action_requests(installation,subject,request_id,trace)
        VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING",
    )
    .bind(installation.ok_or(DENY)?)
    .bind(actor)
    .bind(input.request_id)
    .bind(trace)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?
    .rows_affected()
        == 1;
    let event = match rule.destination {
        _ if !reserved => "record.duplicate",
        Destination::Read => "record.read",
        Destination::Https { .. } => "transfer.authorized",
    };
    decision(
        &mut tx,
        trace,
        actor,
        &permission,
        Some(reserved),
        event,
        &details,
    )
    .await?;
    tx.commit().await.map_err(unavailable)?;
    if !reserved {
        return Err(StatusCode::CONFLICT);
    }
    // A durable authorization without an outcome is indeterminate. Never
    // retry automatically, including after loss of the recipient's reply.
    let Destination::Https { url } = rule.destination else {
        return Ok((
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "private, no-store"),
            ],
            data,
        )
            .into_response());
    };
    let response = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(4))
        .build()
        .map_err(|_| BUSY)?
        .post(url)
        .header("idempotency-key", trace.to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .body(data)
        .send()
        .await;
    let (ok, outcome) = match response {
        Ok(res) => {
            details["status"] = json!(res.status().as_u16());
            if res.status().is_success() {
                (Some(true), "transfer.accepted")
            } else {
                (Some(false), "transfer.rejected")
            }
        }
        Err(_) => (None, "transfer.unknown"),
    };
    let mut conn = pool.acquire().await.map_err(unavailable)?;
    decision(&mut conn, trace, actor, &permission, ok, outcome, &details).await?;
    if ok != Some(true) {
        return Err(StatusCode::BAD_GATEWAY);
    }
    Ok(Json(json!({"trace":trace,"accepted":true})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_projection_and_operator_destination_only() {
        let rule = json!({"app":"shop","name":"finance","table":"orders","fields":["status"],
            "plan":"a".repeat(64),"destination":{"type":"https","url":"https://finance.example.test/orders"}});
        let valid = |list: Value| policy(list.to_string().as_bytes(), "shop", "finance").is_some();
        assert!(valid(json!([rule])));
        assert!(!valid(json!([rule, rule])));
        for dest in [
            "https://foo:user@finance.example.test",
            "http://example.test/",
            "https://127.0.0.1",
            "https://example.test/?token=1",
            "https://example.test:9090",
        ] {
            let mut bad = rule.clone();
            bad["destination"]["url"] = json!(dest);
            assert!(!valid(json!([bad])));
        }
        let mut input = json!({"recordId":"42","requestId":Uuid::new_v4()});
        assert!(serde_json::from_value::<Input>(input.clone()).is_ok());
        for key in ["actor", "url", "fields", "body", "app", "sql", "headers"] {
            input[key] = json!("spoof");
            assert!(serde_json::from_value::<Input>(input.clone()).is_err());
            input.as_object_mut().unwrap().remove(key);
        }
        for id in ["+42", "0042", "0", "-1", "1.0", "", "💡"] {
            assert!(!valid_key(id));
        }
    }
}
