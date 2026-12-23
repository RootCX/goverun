//! Operator-approved operations on the caller's own rows. The model cannot
//! choose an app, a predicate, an owner, an approver or any SQL fragment.
//!
//! An independent decision gates this MCP operation. Separate credentials
//! (including direct collection CRUD) retain their own RBAC. A created record
//! is a request in the target application, not proof of a downstream payment.
mod policy;
mod records;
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
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{Executor as _, PgConnection, PgPool};
use uuid::Uuid;

use crate::{
    auth::identity::ExpiringIdentity,
    data_types::FieldTypes,
    governance::{
        audit, authority,
        enforcement::{Audit, ContextState, DataAccess, TIMEOUT_INTERACTIVE_MS},
        orm,
    },
    mcp_agents::Submission,
    mcp_oauth::{Grant, locked_permissions, revalidate_in},
    routes::SharedRuntime,
};
pub(crate) use policy::{Operation, read_scope, record_selection, submission, submissions};
pub(crate) use records::RecordRef;

#[derive(Debug)]
struct Denied;
impl From<sqlx::Error> for Denied {
    fn from(_: sqlx::Error) -> Self {
        Denied
    }
}
type Result<T> = std::result::Result<T, Denied>;
type Reply = std::result::Result<Value, String>;

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct ListOwnInput {
    pub operation: String,
    /// Pass the exact reference issued by a recordSelection operation.
    #[serde(
        default,
        deserialize_with = "policy::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "RecordRef")]
    pub record: Option<RecordRef>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct CreateOwnInput {
    pub operation: String,
    /// Pass the exact reference issued by a recordSelection operation.
    #[serde(
        default,
        deserialize_with = "policy::present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "RecordRef")]
    pub record: Option<RecordRef>,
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
    #[serde(default, deserialize_with = "policy::present")]
    record: Option<RecordRef>,
    #[serde(default, deserialize_with = "policy::present")]
    approve: Option<bool>,
}

pub(crate) fn validate() -> std::result::Result<(), crate::RuntimeError> {
    if let Some(raw) = std::env::var_os("GOVERUN_MCP_OPERATIONS") {
        let invalid = || crate::RuntimeError::Config("Invalid GOVERUN_MCP_OPERATIONS".into());
        policy::parse(raw.to_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
    }
    Ok(())
}

const APPROVAL_BYTES: usize = 32 * 1024;

pub(crate) fn router() -> Router<SharedRuntime> {
    Router::new()
        .route("/api/v1/mcp/approvals", post(decide))
        .route("/api/v1/mcp/approvals/review", post(review))
        .layer(DefaultBodyLimit::max(APPROVAL_BYTES))
}

async fn review(
    State(rt): State<SharedRuntime>,
    reviewer: ExpiringIdentity,
    input: std::result::Result<Json<Decision>, JsonRejection>,
) -> std::result::Result<Json<Value>, StatusCode> {
    let Json(proposal) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
    if proposal.approve.is_some() || proposal.record.is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    respond(&rt, &reviewer, &proposal).await
}

async fn decide(
    State(rt): State<SharedRuntime>,
    reviewer: ExpiringIdentity,
    input: std::result::Result<Json<Decision>, JsonRejection>,
) -> std::result::Result<Json<Value>, StatusCode> {
    let Json(decision) = input.map_err(|_| StatusCode::BAD_REQUEST)?;
    if decision.approve.is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    respond(&rt, &reviewer, &decision).await
}

async fn respond(
    rt: &SharedRuntime,
    reviewer: &ExpiringIdentity,
    decision: &Decision,
) -> std::result::Result<Json<Value>, StatusCode> {
    Call::Decision(reviewer, decision)
        .run(rt.pool(), policy::rules())
        .await
        .map(Json)
        .map_err(|_| StatusCode::FORBIDDEN)
}

// Before the OAuth decision there is no grant. Previewing a projection
// performs no data access and never issues or synthesizes credentials.
pub(crate) async fn preview(
    pool: &PgPool,
    subject: Uuid,
    policy: &str,
    write: bool,
    permissions: &[String],
) -> std::result::Result<Vec<Value>, ()> {
    let mut tx = DataAccess::begin_checks(pool, TIMEOUT_INTERACTIVE_MS)
        .await
        .map_err(|_| ())?;
    let result = descriptions(
        &mut tx,
        subject,
        policy,
        write,
        permissions,
        policy::rules(),
    )
    .await;
    tx.commit().await.map_err(|_| ())?;
    Ok(result)
}

async fn descriptions(
    db: &mut PgConnection,
    subject: Uuid,
    policy: &str,
    write: bool,
    permissions: &[String],
    rules: &[Operation],
) -> Vec<Value> {
    let mut result = Vec::new();
    if !authority::has_permission(permissions, &format!("mcp:connect:{policy}")) {
        return result;
    }
    let mut selectable = std::collections::HashSet::new();
    for rule in rules {
        if let Some(description) = rule.describe(policy, write, permissions)
            && Target::load(db, rule, subject).await.is_ok()
        {
            if description["recordSelection"] == true {
                selectable.insert(rule.operation.as_str());
            }
            result.push(description);
        }
    }
    // A linked write cannot disclose an unavailable source operation.
    result.retain_mut(|d| {
        if d["sourceOperation"]
            .as_str()
            .is_none_or(|name| selectable.contains(name))
        {
            return true;
        }
        // A missing source only disables creation. A separately authorized
        // read must remain visible to the employee and the client.
        if d["fields"].as_array().is_none_or(Vec::is_empty) {
            return false;
        }
        if let Some(fields) = d.as_object_mut() {
            fields.remove("sourceOperation");
            fields.remove("submitVia");
        }
        d["createFields"] = json!([]);
        d["approvalRequired"] = json!(false);
        true
    });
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
        grant.identity.user_id,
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
    Call::Create(grant, &input, None)
        .run(pool, policy::rules())
        .await
}

pub(crate) async fn propose(
    pool: &PgPool,
    grant: &Grant,
    input: &CreateOwnInput,
    submission: &Submission,
) -> Reply {
    Call::Create(grant, input, Some(submission))
        .run(pool, policy::rules())
        .await
}

enum Call<'a> {
    List(&'a Grant, &'a ListOwnInput, Option<&'a [String]>),
    Create(&'a Grant, &'a CreateOwnInput, Option<&'a Submission>),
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
        if let Some(details) = self.details.as_object_mut() {
            details.remove("record_ids");
            details.remove("row_count");
        }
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
        let signer = matches!(self.action, "approve" | "reject" | "review").then_some(self.actor);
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
            Self::Create(grant, input, _) => (
                grant.identity.user_id,
                grant.id,
                "create",
                Some(input.request_id),
            ),
            Self::Decision(reviewer, d) => (
                reviewer.identity.user_id,
                d.mandate_id,
                match d.approve {
                    Some(true) => "approve",
                    Some(false) => "reject",
                    None => "review",
                },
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
        let record = match self {
            Self::List(_, i, _) => &i.record,
            Self::Create(_, i, _) => &i.record,
            Self::Decision(_, i) => &i.record,
        };
        if let Some(record) = record.as_ref().filter(|r| r.valid()) {
            evidence.details["record"] = json!(record);
        }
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
            Self::Create(_, input, _) => (&input.operation, "create"),
            Self::Decision(_, input) => (&input.operation, "create"),
        };
        let rule = rules
            .iter()
            .find(|r| r.policy == grant.policy && r.operation == *name)
            .ok_or(Denied)?;
        audit.permission = Some(rule.permission(if audit.action == "review" {
            "review"
        } else if matches!(self, Self::Decision(..)) {
            "approve"
        } else {
            action
        }));
        audit.details["operation"] = json!(rule.operation);
        audit.details["app_id"] = json!(rule.app_id);
        audit.details["client_id"] = json!(grant.client_id);
        audit.details["entity"] = json!(rule.entity);

        let target = Target::load(&mut tx, rule, subject).await?;
        audit.details["installation"] = json!(target.installation);
        audit.details["revision"] = json!(target.revision);
        let permissions = locked_permissions(&mut tx, subject).await?;
        if !rule.allowed(&grant, &permissions, action) {
            return Err(Denied);
        }
        match self {
            Self::List(original, ..) | Self::Create(original, ..) => {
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
                if let Self::Create(_, _, submission) = self {
                    if rule.submit_via.is_some() != submission.is_some() {
                        return Err(Denied);
                    }
                    if let Some(submission) = submission {
                        audit.details["delegation"] = submission.summary();
                        submission
                            .validate_in(&mut tx, &grant, rule, &permissions)
                            .await
                            .map_err(|_| Denied)?;
                    }
                }
            }
            Self::Decision(reviewer, _) => {
                if !rule.approval_required || subject == audit.actor {
                    return Err(Denied);
                }
                writes::reviewer(&mut tx, reviewer, rule, audit.action == "review").await?;
            }
        }

        let (reply, outcome) = if let Self::List(_, input, _) = self {
            let records;
            (tx, records) = target
                .read(tx, rule, &grant, input.record.as_ref(), audit)
                .await?;
            (json!({"records":records}), "read")
        } else {
            let write = writes::Write::from_call(self)?;
            rule.check_values(&target.entity, write.values)?;
            let source = rule.source(rules);
            if source.is_some() != write.record.is_some()
                || source.is_some() != rule.source_operation.is_some()
            {
                return Err(Denied);
            }
            if let Some(source) = source {
                audit.details["source_operation"] = json!(source.operation);
                audit.details["source_entity"] = json!(source.entity);
                if !source.allowed(&grant, &permissions, "read") {
                    return Err(Denied);
                }
            }
            let reservation = write
                .reserve(&mut tx, &grant, rule, &target, source)
                .await?;
            // A retry or a decision must use the original chain, even if a
            // different replica or a later execution handles the request.
            if rule.submit_via.is_some() && !matches!(reservation, writes::Transition::Pending) {
                let sqlx::types::Json(submission): sqlx::types::Json<Submission> =
                    sqlx::query_scalar(
                        "SELECT delegation FROM rootcx_system.mcp_writes
                     WHERE requester_id=$1 AND request_id=$2 AND mandate_id=$3",
                    )
                    .bind(subject)
                    .bind(write.id)
                    .bind(grant.id)
                    .fetch_one(&mut *tx)
                    .await?;
                audit.details["delegation"] = submission.summary();
                submission
                    .validate_in(&mut tx, &grant, rule, &permissions)
                    .await
                    .map_err(|_| Denied)?;
            }
            let mut original = Value::Null;
            let mut selected = None;
            if let Some(source) = source {
                let from = Target::load(&mut tx, source, subject).await?;
                let mut records;
                (tx, records) = from.read(tx, source, &grant, write.record, audit).await?;
                original = records[0].take();
                write.check_source(&target.types, &original)?;
                selected = Some((source, from));
            }
            let effect = if matches!(reservation, writes::Transition::Create) {
                tx = target
                    .restrict(tx, rule, action, subject, audit.trace)
                    .await?;
                let effect = write
                    .insert(&mut tx, rule, &target.types, target.owner, subject)
                    .await?;
                restore_core(&mut tx).await?;
                // A trigger on the destination runs in our own transaction
                // and is therefore not blocked by the shared source lock.
                if let Some((source, from)) = selected {
                    (tx, _) = from.read(tx, source, &grant, write.record, audit).await?;
                }
                audit.details["effect_id"] = json!(effect);
                Some(effect)
            } else {
                None
            };
            let (mut reply, outcome) = write.finish(&mut tx, &grant, &reservation, effect).await?;
            if let Some(record) = write.record {
                reply["record"] = json!(record);
                if matches!(reservation, writes::Transition::Review) {
                    reply["source"] = original;
                    reply["sourceOperation"] = json!(rule.source_operation);
                    reply["requesterId"] = json!(subject);
                    reply["operation"] = json!(rule.operation);
                    reply["values"] = json!(write.values);
                    if rule.submit_via.is_some() {
                        reply["delegation"] = audit.details["delegation"].clone();
                    }
                } else if reply["status"] == "pending" {
                    reply["proposal"] = json!({"requestId":reply["requestId"],"mandateId":grant.id,
                        "operation":rule.operation,"values":write.values,"record":record});
                }
            }
            if reply["status"] == "pending" && !matches!(reservation, writes::Transition::Review) {
                let mut proposal = json!({"requestId":write.id,"mandateId":grant.id,
                    "operation":rule.operation,"values":write.values,"approve":false});
                if let Some(record) = write.record {
                    proposal["record"] = json!(record);
                }
                if serde_json::to_vec(&proposal).map_err(|_| Denied)?.len() > APPROVAL_BYTES {
                    return Err(Denied);
                }
            }
            (reply, outcome)
        };
        // The audit append can itself wait for a lock. A failed final check
        // rolls back the effect, receipt and any positive evidence together.
        audit.save(&mut tx, outcome).await?;
        revalidate_in(&mut tx, audit.mandate)
            .await
            .map_err(|_| Denied)?;
        if let Self::Decision(reviewer, _) = self {
            writes::reviewer(&mut tx, reviewer, rule, audit.action == "review").await?;
        }
        if reply["status"] == "pending" {
            sqlx::query(
                "SELECT 1 FROM rootcx_system.mcp_writes WHERE requester_id=$1 AND mandate_id=$2
                AND request_id=$3 AND status='pending' AND expires_at>clock_timestamp()",
            )
            .bind(subject)
            .bind(grant.id)
            .bind(writes::Write::from_call(self)?.id)
            .fetch_one(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(reply)
    }
}

async fn restore_core(db: &mut PgConnection) -> Result<()> {
    db.execute(sqlx::raw_sql(
        "SET LOCAL SESSION AUTHORIZATION DEFAULT; SET LOCAL search_path TO pg_catalog",
    ))
    .await?;
    Ok(())
}

// The installation lock acquired above prevents an ORM revision from being
// introduced mid-call. A disabled or unreadable contract is never a fallback
// to the generic collection policy.
async fn active_orm(
    db: &mut PgConnection,
    rule: &Operation,
    app: &AppManifest,
) -> Result<Option<(Uuid, orm::Contract)>> {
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
        || json!(
            contract
                .manifest(&rule.app_id)
                .map_err(|_| Denied)?
                .data_contract
        ) != json!(app.data_contract)
    {
        return Err(Denied);
    }
    Ok(Some((revision, contract)))
}

// Discovery and execution share this check so an old configuration cannot
// announce the name of a field that the app now marks as private.
struct Target {
    installation: Uuid,
    revision: Option<Uuid>,
    entity: EntityContract,
    owner: String,
    mapping: Option<i64>,
    types: FieldTypes,
    binding: Value,
}

impl Target {
    async fn load(db: &mut PgConnection, rule: &Operation, subject: Uuid) -> Result<Self> {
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
        let orm = active_orm(db, rule, &app).await?;
        let (owner, types, mapping) = if rule.mapped {
            let (_, contract) = orm.as_ref().ok_or(Denied)?;
            let owner = contract
                .mapped_read_owner(&rule.entity, &rule.fields)
                .ok_or(Denied)?;
            if !rule.create_fields.is_empty() {
                return Err(Denied);
            }
            // The mapping is metadata. Stabilize it independently of RLS,
            // including when deciding which operations may be advertised.
            let customer: i64 = sqlx::query_scalar(
                "SELECT customer_id FROM rootcx_system.orm_identities
                 WHERE app_id=$1 AND user_id=$2 FOR SHARE",
            )
            .bind(&rule.app_id)
            .bind(subject)
            .fetch_one(db)
            .await?;
            (
                owner.to_owned(),
                rule.projection(entity, owner)?,
                Some(customer),
            )
        } else {
            let (owner, types) = rule.contract(entity)?;
            if let Some((_, contract)) = &orm
                && !contract.allows_user_operation(
                    &rule.entity,
                    &owner,
                    &rule.fields,
                    &rule.create_fields,
                )
            {
                return Err(Denied);
            }
            (owner, types, None)
        };
        let revision = orm.map(|(id, _)| id);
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
            mapping,
            types,
            binding,
        })
    }
}
