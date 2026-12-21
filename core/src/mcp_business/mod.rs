//! Operator-approved operations on the caller's own rows. The model cannot
//! choose an app, a predicate, an owner, an approver or any SQL fragment.
//!
//! An independent decision gates this MCP operation. Separate credentials
//! (including direct collection CRUD) retain their own RBAC. A created record
//! is a request in the target application, not proof of a downstream payment.
mod policy;
#[cfg(test)]
mod tests;
mod writes;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::StatusCode,
    routing::post,
};
use rootcx_types::{AppManifest, EntityContract};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{Executor as _, PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    auth::identity::ExpiringIdentity,
    data_types::FieldTypes,
    governance::{
        audit, authority, collection_reads,
        enforcement::{Audit, ContextState, DataAccess, TIMEOUT_INTERACTIVE_MS},
        orm,
    },
    mcp_oauth::{Grant, revalidate_in},
    routes::SharedRuntime,
};
use policy::Operation;
pub(crate) use policy::read_scope;

#[derive(Debug)]
struct Denied;
impl From<sqlx::Error> for Denied {
    fn from(_: sqlx::Error) -> Self {
        Denied
    }
}
type Result<T> = std::result::Result<T, Denied>;
type Reply = std::result::Result<Value, String>;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ListOwnInput {
    pub operation: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct CreateOwnInput {
    pub operation: String,
    /// Use a fresh UUID for each new request and reuse it for every retry.
    #[schemars(with = "String")]
    pub request_id: Uuid,
    /// Supply exactly the approved create fields. Decimals are strings.
    pub values: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Decision {
    mandate_id: Uuid,
    request_id: Uuid,
    operation: String,
    values: Map<String, Value>,
    approve: bool,
}

pub(crate) fn validate() -> std::result::Result<(), crate::RuntimeError> {
    if let Some(raw) = std::env::var_os("GOVERUN_MCP_OPERATIONS") {
        let invalid = || crate::RuntimeError::Config("Invalid GOVERUN_MCP_OPERATIONS".into());
        policy::parse(raw.to_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
    }
    Ok(())
}

pub(crate) fn router() -> Router<SharedRuntime> {
    Router::new()
        .route("/api/v1/mcp/approvals", post(decide))
        .layer(DefaultBodyLimit::max(32 * 1024))
}

async fn decide(
    State(rt): State<SharedRuntime>,
    reviewer: ExpiringIdentity,
    input: std::result::Result<Json<Decision>, JsonRejection>,
) -> std::result::Result<Json<Value>, StatusCode> {
    let Json(decision) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
    Call::Decision(&reviewer, &decision)
        .run(rt.pool(), policy::rules())
        .await
        .map(Json)
        .map_err(|_| StatusCode::FORBIDDEN)
}

// Before the OAuth decision there is no grant. Previewing a projection
// performs no data access and never issues or synthesizes credentials.
pub(crate) async fn preview(
    pool: &PgPool,
    policy: &str,
    write: bool,
    permissions: &[String],
) -> std::result::Result<Vec<Value>, ()> {
    let mut tx = DataAccess::begin_checks(pool, TIMEOUT_INTERACTIVE_MS)
        .await
        .map_err(|_| ())?;
    let result = descriptions(&mut tx, policy, write, permissions, policy::rules()).await;
    tx.commit().await.map_err(|_| ())?;
    Ok(result)
}

async fn descriptions(
    db: &mut PgConnection,
    policy: &str,
    write: bool,
    permissions: &[String],
    rules: &[Operation],
) -> Vec<Value> {
    let mut result = Vec::new();
    if !authority::has_permission(permissions, &format!("mcp:connect:{policy}")) {
        return result;
    }
    for rule in rules {
        if let Some(description) = rule.describe(policy, write, permissions)
            && Target::load(db, rule).await.is_ok()
        {
            result.push(description);
        }
    }
    result
}

pub(crate) async fn catalogue(pool: &PgPool, grant: &Grant, permissions: &[String]) -> Vec<Value> {
    match available(pool, grant, permissions, policy::rules()).await {
        Ok(descriptions) => descriptions,
        Err(_) => {
            Evidence::catalogue(grant).denied(pool).await;
            Vec::new()
        }
    }
}

async fn available(
    pool: &PgPool,
    presented: &Grant,
    permissions: &[String],
    rules: &[Operation],
) -> Result<Vec<Value>> {
    let mut tx = DataAccess::begin_checks(pool, TIMEOUT_INTERACTIVE_MS).await?;
    let grant = revalidate_in(&mut tx, presented.id)
        .await
        .map_err(|_| Denied)?;
    if grant.identity.user_id != presented.identity.user_id
        || grant.policy != presented.policy
        || grant.client_id != presented.client_id
        || !grant.scopes.contains("mcp:read")
        || grant.scopes != presented.scopes
    {
        return Err(Denied);
    }
    let live = locked_permissions(&mut tx, grant.identity.user_id).await?;
    let permissions = authority::intersect_permissions(&live, permissions);
    let result = descriptions(
        &mut tx,
        &grant.policy,
        grant.scopes.contains("mcp:write"),
        &permissions,
        rules,
    )
    .await;
    let mut audit = Evidence::catalogue(&grant);
    audit.details["operations"] = json!(result);
    audit.save(&mut tx, "listed").await?;
    revalidate_in(&mut tx, grant.id).await.map_err(|_| Denied)?;
    tx.commit().await?;
    Ok(result)
}

pub(crate) async fn list_own(
    pool: &PgPool,
    grant: &Grant,
    input: ListOwnInput,
    ceiling: Option<&[String]>,
) -> Reply {
    Call::List(grant, &input, ceiling)
        .run(pool, policy::rules())
        .await
}

pub(crate) async fn create_own(pool: &PgPool, grant: &Grant, input: CreateOwnInput) -> Reply {
    Call::Create(grant, &input).run(pool, policy::rules()).await
}

enum Call<'a> {
    List(&'a Grant, &'a ListOwnInput, Option<&'a [String]>),
    Create(&'a Grant, &'a CreateOwnInput),
    Decision(&'a ExpiringIdentity, &'a Decision),
}

struct Evidence {
    trace: Uuid,
    actor: Uuid,
    mandate: Uuid,
    action: &'static str,
    subject: Option<Uuid>,
    permission: Option<String>,
    details: Value,
}

impl Evidence {
    fn catalogue(grant: &Grant) -> Self {
        Self {
            trace: audit::trace().unwrap_or_else(Uuid::new_v4),
            actor: grant.identity.user_id,
            mandate: grant.id,
            action: "catalogue",
            subject: Some(grant.identity.user_id),
            permission: Some(format!("mcp:connect:{}", grant.policy)),
            details: json!({"grant_id":grant.id,"client_id":grant.client_id}),
        }
    }

    async fn denied(mut self, pool: &PgPool) {
        // Failed transactions roll back attempts as well as data. Never
        // record an uncommitted effect or a raw driver error.
        self.details["effect_id"] = Value::Null;
        if let Ok(mut db) = pool.acquire().await
            && self.save(&mut db, "denied").await.is_ok()
        {
            return;
        }
        tracing::error!(trace = %self.trace, action = self.action, "Unable to persist MCP denial");
    }

    async fn save(&mut self, db: &mut PgConnection, outcome: &str) -> Result<()> {
        self.details["outcome"] = json!(outcome);
        // A bearer establishes use of the grant. Only an independently
        // authenticated Core decision identifies a separate signer.
        let signer = matches!(self.action, "approve" | "reject").then_some(self.actor);
        sqlx::query("SELECT rootcx_system.append_evidence('mcp.business',$1,$2,$3,$4,$5,$6,$7)")
            .bind(self.trace)
            .bind(signer)
            .bind(self.subject)
            .bind(self.action)
            .bind(!matches!(outcome, "denied" | "rejected"))
            .bind(&self.permission)
            .bind(&self.details)
            .execute(db)
            .await?;
        Ok(())
    }
}

impl Call<'_> {
    async fn run(&self, pool: &PgPool, rules: &[Operation]) -> Reply {
        let (actor, mandate, action, request_id) = match self {
            Self::List(grant, ..) => (grant.identity.user_id, grant.id, "read", None),
            Self::Create(grant, input) => (
                grant.identity.user_id,
                grant.id,
                "create",
                Some(input.request_id),
            ),
            Self::Decision(reviewer, d) => (
                reviewer.identity.user_id,
                d.mandate_id,
                if d.approve { "approve" } else { "reject" },
                Some(d.request_id),
            ),
        };
        let mut evidence = Evidence {
            trace: audit::trace().unwrap_or_else(Uuid::new_v4),
            actor,
            mandate,
            action,
            subject: (!matches!(self, Self::Decision(..))).then_some(actor),
            permission: None,
            details: json!({"grant_id":mandate,"request_id":request_id}),
        };
        match self.execute(pool, rules, &mut evidence).await {
            Ok(reply) => Ok(reply),
            Err(_) => {
                evidence.denied(pool).await;
                Err("Business operation denied or unavailable".into())
            }
        }
    }

    async fn execute(
        &self,
        pool: &PgPool,
        rules: &[Operation],
        audit: &mut Evidence,
    ) -> Result<Value> {
        let mut tx = DataAccess::begin_checks(pool, TIMEOUT_INTERACTIVE_MS).await?;
        let grant = revalidate_in(&mut tx, audit.mandate)
            .await
            .map_err(|_| Denied)?;
        let subject = grant.identity.user_id;
        audit.subject = Some(subject);
        let (name, action) = match self {
            Self::List(_, input, _) => (&input.operation, "read"),
            Self::Create(_, input) => (&input.operation, "create"),
            Self::Decision(_, input) => (&input.operation, "create"),
        };
        let rule = rules
            .iter()
            .find(|r| r.policy == grant.policy && r.operation == *name)
            .ok_or(Denied)?;
        audit.permission = Some(rule.permission(if matches!(self, Self::Decision(..)) {
            "approve"
        } else {
            action
        }));
        audit.details["operation"] = json!(rule.operation);
        audit.details["app_id"] = json!(rule.app_id);
        audit.details["client_id"] = json!(grant.client_id);
        audit.details["entity"] = json!(rule.entity);

        let Target {
            installation,
            revision,
            entity,
            owner,
            types,
            binding,
        } = Target::load(&mut tx, rule).await?;
        audit.details["installation"] = json!(installation);
        audit.details["revision"] = json!(revision);
        let permissions = locked_permissions(&mut tx, subject).await?;
        if !rule.allowed(&grant, &permissions, action) {
            return Err(Denied);
        }
        match self {
            Self::List(original, ..) | Self::Create(original, _) => {
                if subject != original.identity.user_id
                    || original.client_id != grant.client_id
                    || !rule.allowed(original, &permissions, action)
                {
                    return Err(Denied);
                }
                if let Self::List(_, _, Some(ceiling)) = self
                    && !rule.allowed(&grant, ceiling, "read")
                {
                    return Err(Denied);
                }
            }
            Self::Decision(reviewer, _) => {
                if !rule.approval_required || subject == audit.actor {
                    return Err(Denied);
                }
                writes::reviewer(&mut tx, reviewer, rule).await?;
            }
        }

        // Even a user with full collection access receives only its .own
        // capability. Core's RLS policy AND the fixed predicate constrain reads.
        let state = ContextState {
            user_id: Some(subject),
            is_delegated: true,
            effective_perms: vec![rule.own_key(action), rule.invoke()],
            ..Default::default()
        };
        let trigger = format!("mcp:{}", audit.trace);
        let access = DataAccess::app(&rule.app_id, &state, &trigger, TIMEOUT_INTERACTIVE_MS)
            .audited(Audit {
                actor: Some(subject),
                delegator: None,
            })
            .for_delegated_collection(&rule.entity, action, &types);

        let (reply, outcome) = if let Self::List(..) = self {
            audit.details["projection"] = json!(rule.fields);
            if let Some(max_rows) = rule.max_rows {
                audit.details["max_rows"] = json!(max_rows);
            }
            tx = access.restrict(tx).await?;
            let records = read_projection(&mut tx, &types, rule, &owner, subject).await?;
            restore_core(&mut tx).await?;
            audit.details["row_count"] = json!(records.as_array().ok_or(Denied)?.len());
            (json!({"records":records}), "read")
        } else {
            let write = writes::Write::from_call(self)?;
            rule.check_values(&entity, write.values)?;
            let reservation = write
                .reserve(&mut tx, &grant, rule, installation, &binding)
                .await?;
            let effect = if matches!(reservation, writes::Transition::Create) {
                tx = access.restrict(tx).await?;
                let effect = write.insert(&mut tx, rule, &types, owner, subject).await?;
                restore_core(&mut tx).await?;
                audit.details["effect_id"] = json!(effect);
                Some(effect)
            } else {
                None
            };
            write.finish(&mut tx, &grant, &reservation, effect).await?
        };
        // The audit append can itself wait for a lock. A failed final check
        // rolls back the effect, receipt and any positive evidence together.
        audit.save(&mut tx, outcome).await?;
        revalidate_in(&mut tx, audit.mandate)
            .await
            .map_err(|_| Denied)?;
        if let Self::Decision(reviewer, _) = self {
            writes::reviewer(&mut tx, reviewer, rule).await?;
        }
        tx.commit().await?;
        Ok(reply)
    }
}

async fn read_projection(
    db: &mut PgConnection,
    types: &FieldTypes,
    rule: &Operation,
    owner: &str,
    subject: Uuid,
) -> Result<Value> {
    use collection_reads::PublicationRead;
    let mut options = Map::new();
    let mode = if let Some(limit) = rule.max_rows {
        options.insert("limit".into(), json!(limit));
        PublicationRead::Page
    } else {
        PublicationRead::All
    };
    let mut result = collection_reads::published(
        db,
        types,
        &rule.app_id,
        &rule.entity,
        &rule.fields,
        &json!({(owner):subject}),
        &json!({}),
        &options,
        mode,
    )
    .await
    .map_err(|_| Denied)?;
    if let Some(limit) = rule.max_rows {
        // The page and count share a statement, snapshot and owner predicate.
        // Never expose a partial page or pick an arbitrary matching record.
        let total = result["total"].as_u64().ok_or(Denied)?;
        if total > u64::from(limit)
            || result["data"].as_array().ok_or(Denied)?.len() as u64 != total
        {
            return Err(Denied);
        }
        return Ok(result["data"].take());
    }
    Ok(result)
}

async fn restore_core(db: &mut PgConnection) -> Result<()> {
    db.execute(sqlx::raw_sql(
        "SET LOCAL SESSION AUTHORIZATION DEFAULT; SET LOCAL search_path TO pg_catalog",
    ))
    .await?;
    Ok(())
}

// Keep the actual assignments and inherited grants stable until the effect
// commits. All permission interpretation remains in the Core RBAC functions.
async fn locked_permissions(db: &mut PgConnection, user: Uuid) -> Result<Vec<String>> {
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
    Ok(
        sqlx::query_scalar("SELECT rootcx_system.resolve_permissions($1)")
            .bind(user)
            .fetch_one(db)
            .await?,
    )
}

// The installation lock acquired above prevents an ORM revision from being
// introduced mid-call. A disabled or unreadable contract is never a fallback
// to the generic collection policy.
async fn active_orm(
    db: &mut PgConnection,
    rule: &Operation,
    owner: &str,
    app: &AppManifest,
) -> Result<Option<Uuid>> {
    let row: Option<(Uuid, bool, sqlx::types::Json<orm::Contract>)> = sqlx::query_as(
        "SELECT c.revision,c.enabled,r.contract
         FROM rootcx_system.orm_contracts c JOIN rootcx_system.orm_revisions r
           ON r.app_id=c.app_id AND r.id=c.revision
         WHERE c.app_id=$1 FOR SHARE OF c,r",
    )
    .bind(&rule.app_id)
    .fetch_optional(db)
    .await?;
    let Some((revision, enabled, sqlx::types::Json(contract))) = row else {
        return Ok(None);
    };
    if !enabled
        || !contract.allows_user_operation(&rule.entity, owner, &rule.fields, &rule.create_fields)
        || json!(
            contract
                .manifest(&rule.app_id)
                .map_err(|_| Denied)?
                .data_contract
        ) != json!(app.data_contract)
    {
        return Err(Denied);
    }
    Ok(Some(revision))
}

// Discovery and execution share this check so an old configuration cannot
// announce the name of a field that the app now marks as private.
struct Target {
    installation: Uuid,
    revision: Option<Uuid>,
    entity: EntityContract,
    owner: String,
    types: FieldTypes,
    binding: Value,
}

impl Target {
    async fn load(db: &mut PgConnection, rule: &Operation) -> Result<Self> {
        let (installation, manifest): (Uuid, Value) = sqlx::query_as(
            "SELECT i.id,a.manifest FROM rootcx_system.app_installations i
             JOIN rootcx_system.apps a ON a.id=i.app_id
             WHERE i.app_id=$1 AND i.active AND a.status IN ('installed','system')
             FOR SHARE OF i,a",
        )
        .bind(&rule.app_id)
        .fetch_one(&mut *db)
        .await?;
        let app: AppManifest = serde_json::from_value(manifest.clone()).map_err(|_| Denied)?;
        let entity = app
            .data_contract
            .iter()
            .find(|e| e.entity_name == rule.entity)
            .ok_or(Denied)?;
        let (owner, types) = rule.contract(entity)?;
        let revision = active_orm(db, rule, &owner, &app).await?;
        let binding = match revision {
            Some(revision) => {
                json!({"revision":revision,"manifest":manifest})
            }
            None => manifest,
        };
        Ok(Self {
            installation,
            revision,
            entity: entity.clone(),
            owner,
            types,
            binding,
        })
    }
}
