//! A hosted agent proposes function calls. Only Core owns credentials,
//! chooses the next destination and dispatches the authorized operation.
mod admission;
mod resources;
mod responses;
mod submission;
mod workload;
pub(crate) use submission::Submission;
pub(crate) use workload::reserved;

use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    RuntimeError,
    extensions::agents::agent_user_id,
    governance::{
        authority::has_permission,
        execution::{AgentAuthority, AgentSource, ExecutionOrigin},
    },
    manifest, mcp_business,
    mcp_oauth::{self, Grant},
};

const MAX_DEPTH: usize = 4;
const MAX_CALLS: u8 = 12;
const DENIED: &str = "Agent task unavailable or not permitted";
static AGENTS: OnceLock<Vec<Agent>> = OnceLock::new();
pub(crate) async fn drain() {
    if let Some(admission) = admission::ADMISSION.get() {
        admission.drain().await;
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct InvokeInput {
    /// An entry point returned by list_operations. The operator fixes the task.
    agent: String,
    /// Required for tasks with a submission operation. Reuse this UUID on retries.
    #[serde(default)]
    #[schemars(with = "String")]
    request_id: Option<Uuid>,
    /// Exact record returned by list_own when the task requires a selection.
    #[serde(default)]
    #[schemars(with = "mcp_business::RecordRef")]
    record: Option<mcp_business::RecordRef>,
    /// Only for a configured file inspection. The model cannot change this ID.
    #[serde(default)]
    #[schemars(with = "String")]
    file_id: Option<Uuid>,
}

impl InvokeInput {
    pub(crate) fn submission_agent(&self) -> Option<&str> {
        self.request_id
            .filter(|id| !id.is_nil())
            .map(|_| self.agent.as_str())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Agent {
    policy: String,
    agent: String,
    #[serde(default)]
    entry: bool,
    source_operation: Option<String>,
    endpoint: Option<String>,
    workload: Option<workload::Workload>,
    model: String,
    instructions: String,
    #[serde(default)]
    operations: Vec<String>,
    #[serde(default)]
    resources: Vec<resources::Resource>,
    #[serde(default)]
    children: Vec<String>,
    outcomes: Vec<String>,
    // This authenticates the fixed workload endpoint. It never authenticates
    // an employee and cannot be supplied by an MCP request.
    token: Option<String>,
}

impl Agent {
    // '.' cannot occur in an app id. Deploying an app with the same name
    // must not give it this workload's independent permissions.
    fn principal(&self) -> String {
        format!("mcp.{}.{}", self.policy, self.agent)
    }
}

fn find<'a>(all: &'a [Agent], policy: &str, id: &str) -> Option<&'a Agent> {
    all.iter().find(|r| r.policy == policy && r.agent == id)
}

fn parse(raw: &str, local: bool) -> Option<Vec<Agent>> {
    let rules: Vec<Agent> = serde_json::from_str(raw).ok()?;
    for (index, r) in rules.iter().enumerate() {
        if r.resources.iter().enumerate().any(|(i, res)| {
            !res.valid() || r.resources[..i].iter().any(|other| other.name == res.name)
        }) || !workload::valid(r, local)
            || r.token
                .as_ref()
                .is_some_and(|t| t.is_empty() || !t.bytes().all(|b| b.is_ascii_graphic()))
            || manifest::validate_new_ident(&r.policy, "policy").is_err()
            || manifest::validate_app_id(&r.agent).is_err()
            || r.instructions.trim().is_empty()
            || r.model.trim().is_empty()
            || r.outcomes.is_empty()
            || r.outcomes.iter().any(|o| {
                o.is_empty()
                    || o.len() > 80
                    || !o
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
            || find(&rules[..index], &r.policy, &r.agent).is_some()
            || r.children
                .iter()
                .any(|id| id == &r.agent || find(&rules, &r.policy, id).is_none())
            || r.operations
                .iter()
                .any(|op| mcp_business::read_scope(&r.policy, op).is_none())
        {
            return None;
        }
    }
    // Check the graph at installation as well as during admission.
    for rule in &rules {
        scope(&rules, rule)?;
        if rule.source_operation.is_some() && !rule.entry {
            return None;
        }
        if rule.entry {
            projections(&rules, rule)?;
        }
    }
    submission::validate(&rules)?;
    Some(rules)
}

// An entry selects either one operation and one record across the graph,
// or only operations whose policy allows a collection read.
fn projections(all: &[Agent], entry: &Agent) -> Option<BTreeSet<&'static str>> {
    let mut result = BTreeSet::new();
    let source = entry.source_operation.as_deref();
    let mut pending = vec![entry];
    let mut seen = std::collections::HashSet::new();
    let mut has_source = false;
    while let Some(node) = pending.pop() {
        if !seen.insert(&node.agent) {
            continue;
        }
        if source.is_some() && !node.resources.is_empty() {
            return None;
        }
        result.extend(node.resources.iter().map(resources::Resource::projection));
        for op in &node.operations {
            let selected = mcp_business::record_selection(&entry.policy, op);
            if selected != source.is_some() || source.is_some_and(|s| s != op) {
                return None;
            }
            has_source |= selected;
        }
        for child in &node.children {
            pending.push(find(all, &entry.policy, child)?);
        }
    }
    (has_source == source.is_some()).then_some(result)
}

// The task ceiling includes only the reachable graph. Memoize the largest
// depth visited per node so a dense graph cannot cause exponential work.
fn scope(all: &[Agent], node: &Agent) -> Option<Vec<String>> {
    fn visit(
        all: &[Agent],
        node: &Agent,
        depth: usize,
        seen: &mut Vec<(String, usize)>,
        out: &mut Vec<String>,
    ) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        if let Some((_, level)) = seen.iter_mut().find(|(name, _)| name == &node.agent) {
            if *level >= depth {
                return Some(());
            }
            *level = depth;
        } else {
            seen.push((node.agent.clone(), depth));
            out.push(format!("app:{}:invoke", node.principal()));
            if depth == 1
                && let Some(op) = mcp_business::submission(&node.policy, &node.agent)
            {
                out.extend([op.permission("create"), op.own_key("create"), op.invoke()]);
            }
            out.extend(node.resources.iter().flat_map(resources::Resource::scope));
            for op in &node.operations {
                out.extend(mcp_business::read_scope(&node.policy, op)?);
            }
        }
        for child in &node.children {
            visit(all, find(all, &node.policy, child)?, depth + 1, seen, out)?;
        }
        Some(())
    }
    let mut out = Vec::new();
    visit(all, node, 1, &mut Vec::new(), &mut out)?;
    out.sort();
    out.dedup();
    Some(out)
}

pub(crate) async fn install(pool: &PgPool) -> Result<(), RuntimeError> {
    if std::env::var_os("GOVERUN_MCP_CLIENTS").is_none()
        && ["GOVERUN_MCP_OPERATIONS", "GOVERUN_MCP_AGENTS"]
            .iter()
            .any(|key| std::env::var_os(key).is_some())
    {
        return Err(RuntimeError::Config(
            "MCP policies require GOVERUN_MCP_CLIENTS".into(),
        ));
    }
    admission::Admission::install()?;
    if std::env::var_os("GOVERUN_MCP_AGENTS").is_none()
        && mcp_business::submissions().next().is_some()
    {
        return Err(RuntimeError::Config(
            "submitVia requires a configured agent".into(),
        ));
    }
    if let Some(raw) = std::env::var_os("GOVERUN_MCP_AGENTS") {
        let local = mcp_oauth::issuer().is_some_and(|s| s.starts_with("http://"));
        let rules = raw
            .to_str()
            .and_then(|s| parse(s, local))
            .ok_or_else(|| RuntimeError::Config("Invalid GOVERUN_MCP_AGENTS policy".into()))?;
        let mut tx = pool.begin().await.map_err(RuntimeError::Schema)?;
        for agent in &rules {
            if let Some(workload) = &agent.workload {
                workload
                    .reserve(&mut tx)
                    .await
                    .map_err(RuntimeError::Schema)?;
            }
            let name = agent.principal();
            let id = agent_user_id(&name);
            let email = format!("agent+{name}@localhost");
            sqlx::query("INSERT INTO rootcx_system.users(id,email,is_system,kind) VALUES($1,$2,true,'agent') ON CONFLICT DO NOTHING")
                .bind(id).bind(&email).execute(&mut *tx).await.map_err(RuntimeError::Schema)?;
            let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM rootcx_system.users WHERE id=$1 AND email=$2 AND kind='agent' AND is_system)")
                .bind(id).bind(email).fetch_one(&mut *tx).await.map_err(RuntimeError::Schema)?;
            if !valid {
                return Err(RuntimeError::Config(
                    "MCP workload identity conflict".into(),
                ));
            }
        }
        tx.commit().await.map_err(RuntimeError::Schema)?;
        let _ = AGENTS.set(rules);
    }
    Ok(())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskInfo {
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submission: Option<String>,
    pub inspections: BTreeSet<&'static str>,
    pub accepts_file_id: bool,
}

impl TaskInfo {
    pub fn label(&self) -> String {
        let mut parts = vec![self.agent.clone()];
        if let Some(op) = &self.source_operation {
            parts.push(format!("one selected {op} record"));
        }
        if let Some(op) = &self.submission {
            parts.push(format!("submit {op} for independent approval"));
        }
        parts.extend(self.inspections.iter().map(|s| s.to_string()));
        parts.join(" · ")
    }
}

pub(crate) fn preview(policy: &str, permissions: &[String], operations: &[Value]) -> Vec<TaskInfo> {
    AGENTS
        .get()
        .into_iter()
        .flatten()
        .filter(|a| {
            a.policy == policy
                && a.entry
                && has_permission(permissions, &format!("app:{}:invoke", a.principal()))
        })
        .filter_map(|a| {
            let inspections = projections(AGENTS.get()?, a)?;
            let submission = mcp_business::submission(policy, &a.agent);
            if submission.is_some() && !operations.iter().any(|op| op["submitVia"] == a.agent) {
                return None;
            }
            Some(TaskInfo {
                agent: a.agent.clone(),
                submission: submission.map(|op| op.operation.clone()),
                source_operation: a.source_operation.clone(),
                accepts_file_id: inspections.contains("file size"),
                inspections,
            })
        })
        .collect()
}

#[derive(Debug)]
struct Origin {
    grant: Uuid,
    root: String,
    policy: String,
}

#[async_trait]
impl ExecutionOrigin for Origin {
    fn key(&self) -> String {
        format!("mcp:{}", self.grant)
    }

    async fn validate(&self, pool: &PgPool, human: Uuid, root_app: &str) -> Result<(), String> {
        let grant = mcp_oauth::revalidate(pool, self.grant)
            .await
            .map_err(|_| DENIED)?;
        if grant.identity.user_id != human
            || grant.policy != self.policy
            || root_app != self.root
            || !grant.scopes.contains("mcp:read")
        {
            return Err(DENIED.into());
        }
        Ok(())
    }
}

struct Task<'a> {
    pool: &'a PgPool,
    grant: &'a Grant,
    rules: &'a [Agent],
    trace: Uuid,
    frames: Vec<Uuid>,
    budget: u8,
    target: Option<mcp_business::RecordRef>,
    selected: bool,
    submission: Option<Submission>,
    values: Option<Value>,
    file: Option<Uuid>,
}

// Do not forward cached data or a previous tool result after a reduction
// in authority, even when the remaining rights still allow invocation.
async fn live_rights(auth: &AgentAuthority, pool: &PgPool) -> Result<Vec<String>, String> {
    let current = auth.revalidate(pool).await.map_err(|_| DENIED)?;
    for principal in auth.lineage() {
        let node = AGENTS
            .get()
            .and_then(|agents| agents.iter().find(|a| a.principal() == *principal))
            .ok_or(DENIED)?;
        if let Some(workload) = &node.workload {
            workload.address(pool).await?;
        }
    }
    if auth
        .ceiling()
        .iter()
        .any(|key| !has_permission(&current, key))
    {
        return Err(DENIED.into());
    }
    Ok(current)
}

impl Task<'_> {
    async fn record(
        &self,
        path: &[String],
        action: &str,
        allowed: bool,
        rights: &[String],
    ) -> Result<(), String> {
        let actor = if action == "invoke" && !allowed {
            None
        } else {
            path.last().map(|id| agent_user_id(id))
        };
        let workload = path
            .last()
            .and_then(|id| self.rules.iter().find(|r| r.principal() == *id))
            .and_then(|r| r.workload.as_ref());
        let details = json!({"workload_app_id":workload.map(|w|&w.app_id),"deployment_id":workload.map(|w|w.deployment_id),"grant_id":self.grant.id,"client_id":self.grant.client_id,
            "policy":self.grant.policy, "execution":self.frames.last(),
            "parent_execution":self.frames.iter().rev().nth(1),"chain":path,"effective":rights,"app_id":path.last(),
            "file_id":self.file,"selected":self.selected});
        sqlx::query("SELECT rootcx_system.append_evidence('mcp.agent',$1,$2,$3,$4,$5,NULL,$6)")
            .bind(self.trace)
            .bind(actor)
            .bind(self.grant.identity.user_id)
            .bind(action)
            .bind(allowed)
            .bind(details)
            .execute(self.pool)
            .await
            .map_err(|_| DENIED)?;
        Ok(())
    }

    async fn run(&mut self, agent: &Agent, source: AgentSource) -> Result<String, String> {
        let mut path = match &source {
            AgentSource::Child(parent) => parent.lineage().to_vec(),
            _ => Vec::new(),
        };
        path.push(agent.principal());
        // Only Core can turn the entry agent's final outcome into a proposal.
        let ceiling = if matches!(source, AgentSource::Child(_)) {
            None // AgentAuthority inherits the parent's already-restricted task.
        } else {
            Some(scope(self.rules, agent).ok_or(DENIED)?)
        };
        self.frames.push(Uuid::new_v4());
        let admitted = AgentAuthority::admit(
            self.pool,
            &agent.principal(),
            Some(self.grant.identity.user_id),
            ceiling,
            source,
        )
        .await;
        let Ok(auth) = admitted else {
            self.record(&path, "invoke", false, &[]).await?;
            self.frames.pop();
            return Err(DENIED.into());
        };
        if let Some(submission) = &mut self.submission {
            if self.frames.len() == 1
                && !mcp_business::submission(&agent.policy, &agent.agent)
                    .is_some_and(|op| op.allowed(self.grant, auth.ceiling(), "create"))
            {
                auth.finish();
                self.record(&path, "invoke", false, &[]).await?;
                self.frames.pop();
                return Err(DENIED.into());
            }
            submission.enter(agent, &self.frames, &auth)?;
        }
        self.record(&path, "invoke", true, auth.ceiling()).await?;
        let result = self.turn(agent, &auth).await;
        let live = live_rights(&auth, self.pool).await;
        auth.finish();
        let ok = result.is_ok() && live.is_ok();
        self.record(&path, "result", ok, live.as_deref().unwrap_or(&[]))
            .await?;
        let frame = self.frames.pop().ok_or(DENIED)?;
        if let Some(submission) = &mut self.submission
            && let Ok(outcome) = &result
        {
            submission.step(frame)?.outcome = outcome.clone();
        }
        if !ok {
            return Err(DENIED.into());
        }
        result
    }

    async fn turn(&mut self, agent: &Agent, auth: &AgentAuthority) -> Result<String, String> {
        let mut conversation = responses::Conversation::new(agent);
        loop {
            self.budget = self.budget.checked_sub(1).ok_or(DENIED)?;
            live_rights(auth, self.pool).await?;
            let proposal = conversation.next(self.pool).await?;
            let permissions = live_rights(auth, self.pool).await?;
            let result = match proposal {
                responses::Proposal::Done(outcome) => return Ok(outcome),
                responses::Proposal::Read(operation) if agent.operations.contains(&operation) => {
                    let input = mcp_business::ListOwnInput {
                        operation,
                        record: self.target.clone(),
                    };
                    let result =
                        mcp_business::list_own(self.pool, self.grant, input, Some(&permissions))
                            .await;
                    self.record(auth.lineage(), "list_own", result.is_ok(), &permissions)
                        .await?;
                    let data = result?;
                    if let Some(submission) = &mut self.submission {
                        submission.step(*self.frames.last().ok_or(DENIED)?)?.read = true;
                        self.values = Some(data["records"][0].clone());
                    }
                    self.selected |= self.target.is_some();
                    data
                }
                responses::Proposal::Inspect(name) => {
                    let resource = agent
                        .resources
                        .iter()
                        .find(|r| r.name == name)
                        .ok_or(DENIED)?;
                    let result = resource
                        .read(self.pool, auth, &permissions, self.file)
                        .await;
                    self.record(
                        auth.lineage(),
                        &format!("inspect:{}", resource.name),
                        result.is_ok(),
                        &permissions,
                    )
                    .await?;
                    result?
                }
                responses::Proposal::Child(id)
                    if agent.children.contains(&id) && auth.lineage().len() < MAX_DEPTH =>
                {
                    let child = find(self.rules, &agent.policy, &id).ok_or(DENIED)?;
                    let outcome =
                        Box::pin(self.run(child, AgentSource::Child(auth.clone()))).await?;
                    json!({"outcome":outcome})
                }
                _ => return Err(DENIED.into()),
            };
            conversation.resume(result)?;
        }
    }
}

pub(crate) async fn invoke(
    pool: &PgPool,
    grant: &Grant,
    input: InvokeInput,
    trace: Uuid,
) -> Result<Value, String> {
    let rules = AGENTS.get().map(Vec::as_slice).unwrap_or_default();
    let mut task = Task {
        pool,
        grant,
        rules,
        trace,
        frames: Vec::new(),
        budget: MAX_CALLS,
        target: input.record,
        file: input.file_id,
        selected: false,
        submission: None,
        values: None,
    };
    let Some(agent) = find(rules, &grant.policy, &input.agent).filter(|r| {
        r.entry
            && r.source_operation.is_some() == task.target.is_some()
            && task
                .target
                .as_ref()
                .is_none_or(mcp_business::RecordRef::valid)
            && (task.file.is_none()
                || projections(rules, r).is_some_and(|p| p.contains("file size")))
    }) else {
        task.record(&[], "invoke", false, &[]).await?;
        return Err(DENIED.into());
    };
    let operation = mcp_business::submission(&agent.policy, &agent.agent);
    if operation.is_some() != input.request_id.is_some()
        || input
            .request_id
            .is_some_and(|id| id.is_nil() || !grant.scopes.contains("mcp:write"))
    {
        task.record(&[], "invoke", false, &[]).await?;
        return Err(DENIED.into());
    }
    task.submission = operation.map(|_| Submission::new(trace));
    let admission = admission::ADMISSION.get().ok_or(DENIED)?;
    let Some((_admitted, _slot, deadline)) = admission.enter().await else {
        task.record(&[], "capacity", false, &[]).await?;
        return Err("Agent capacity reached".into());
    };
    let origin = Origin {
        grant: grant.id,
        root: agent.principal(),
        policy: grant.policy.clone(),
    };
    let run = async {
        let outcome = task
            .run(agent, AgentSource::Origin(Arc::new(origin)))
            .await?;
        if task.target.is_some() && !task.selected {
            task.record(&[], "selection", false, &[]).await?;
            return Err(DENIED.to_string());
        }
        if let (Some(op), Some(id), Some(submission)) =
            (operation, input.request_id, &task.submission)
            && op
                .submit_via
                .as_ref()
                .is_some_and(|via| via.outcome == outcome)
        {
            return submission.propose(&task, op, id).await;
        }
        Ok(json!({"outcome":outcome}))
    };
    match tokio::time::timeout_at(deadline, run).await {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(_)) => Err(DENIED.into()),
        Err(_) => {
            task.record(&[], "timeout", false, &[]).await?;
            Err(DENIED.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(agent: &str, children: &[&str]) -> Value {
        json!({"agent":agent,"policy":"pilot","endpoint":"https://agent.example/v1/responses","model":"test",
            "instructions":"Review","children":children,"outcomes":["ok"]})
    }

    #[test]
    fn only_operator_destinations_and_bounded_graphs() {
        let leaf = rule("travel", &[]);
        let all = vec![
            rule("finance", &["travel"]),
            leaf.clone(),
            rule("separate", &[]),
        ];
        let rules = parse(&json!(all).to_string(), false).unwrap();
        assert_eq!(
            scope(&rules, &rules[0]).unwrap(),
            vec![
                "app:mcp.pilot.finance:invoke",
                "app:mcp.pilot.travel:invoke"
            ]
        );
        assert!(parse(&json!([leaf, leaf]).to_string(), false).is_none());
        assert!(
            parse(
                &json!([rule("a", &["b"]), rule("b", &["a"])]).to_string(),
                false
            )
            .is_none()
        );
        assert!(
            parse(
                &json!([
                    rule("a", &["b"]),
                    rule("b", &["c"]),
                    rule("c", &["d"]),
                    rule("d", &["e"]),
                    rule("e", &[])
                ])
                .to_string(),
                false
            )
            .is_none()
        );
        for url in [
            "http://agent.example/v1/responses",
            "https://user@agent.example/v1/responses",
            "https://example/v1/responses?extra=1",
            "https://agent.example/v1/other",
            "http://127.0.0.1:8000/v1/responses",
        ] {
            let mut item = leaf.clone();
            item["endpoint"] = json!(url);
            assert!(parse(&json!([item]).to_string(), false).is_none());
        }
    }
}
