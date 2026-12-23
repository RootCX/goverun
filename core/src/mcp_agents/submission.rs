//! A completed task conveys no live credentials. Only Core can record its
//! bounded authority with a pending write and check it again on a different replica.
use super::{AGENTS, Agent, AgentAuthority, DENIED, Grant, Task, find};
use crate::{
    extensions::agents::agent_user_id,
    governance::authority::{has_permission, intersect_permissions},
    mcp_business::{self, CreateOwnInput, Operation},
    mcp_oauth::locked_permissions,
};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) fn validate(rules: &[Agent]) -> Option<()> {
    for (op, via) in mcp_business::submissions() {
        let root = find(rules, &op.policy, &via.agent)?;
        if !root.entry
            || root.source_operation != op.source_operation
            || !root.outcomes.contains(&via.outcome)
        {
            return None;
        }
        if let Some(check) = &via.check {
            let child = find(rules, &op.policy, &check.agent)?;
            if !root.children.contains(&check.agent)
                || !child.operations.contains(op.source_operation.as_ref()?)
                || !child.outcomes.contains(&check.outcome)
            {
                return None;
            }
        }
    }
    Some(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Step {
    agent: String,
    execution: Uuid,
    parent: Option<Uuid>,
    deployment: Option<Uuid>,
    ceiling: Vec<String>,
    pub(super) read: bool,
    pub(super) outcome: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Submission {
    trace: Uuid,
    steps: Vec<Step>,
}

impl Submission {
    pub(crate) fn summary(&self) -> serde_json::Value {
        let steps: Vec<_> = self
            .steps
            .iter()
            .map(|s| {
                serde_json::json!({
                    "agent":s.agent, "execution":s.execution, "parent":s.parent,
                    "deployment":s.deployment, "outcome":s.outcome, "read":s.read
                })
            })
            .collect();
        serde_json::json!({"trace":self.trace,"steps":steps})
    }

    pub(super) fn new(trace: Uuid) -> Self {
        Self {
            trace,
            steps: vec![],
        }
    }

    pub(super) fn enter(
        &mut self,
        agent: &Agent,
        frames: &[Uuid],
        auth: &AgentAuthority,
    ) -> Result<(), String> {
        self.steps.push(Step {
            agent: agent.agent.clone(),
            execution: *frames.last().ok_or(DENIED)?,
            parent: frames.iter().rev().nth(1).copied(),
            deployment: agent.workload.as_ref().map(|w| w.deployment_id),
            ceiling: auth.ceiling().to_vec(),
            read: false,
            outcome: String::new(),
        });
        Ok(())
    }

    pub(super) fn step(&mut self, id: Uuid) -> Result<&mut Step, String> {
        self.steps
            .iter_mut()
            .find(|step| step.execution == id)
            .ok_or_else(|| DENIED.into())
    }

    pub(super) async fn propose(
        &self,
        task: &Task<'_>,
        op: &Operation,
        id: Uuid,
    ) -> Result<serde_json::Value, String> {
        // Copy only the configured fields from the actual governed read.
        // Neither the agent nor the assistant supplies the owner or a replacement amount.
        let row = task.values.as_ref().ok_or(DENIED)?;
        let mut values = serde_json::Map::new();
        for field in &op.create_fields {
            values.insert(field.clone(), row.get(field).ok_or(DENIED)?.clone());
        }
        let input = CreateOwnInput {
            operation: op.operation.clone(),
            request_id: id,
            record: Some(task.target.clone().ok_or(DENIED)?),
            values,
        };
        mcp_business::propose(task.pool, task.grant, &input, self).await
    }

    pub(crate) async fn validate_in(
        &self,
        db: &mut PgConnection,
        grant: &Grant,
        op: &Operation,
        human: &[String],
    ) -> Result<(), String> {
        let via = op.submit_via.as_ref().ok_or(DENIED)?;
        let root = self.steps.first().ok_or(DENIED)?;
        if root.agent != via.agent
            || root.outcome != via.outcome
            || root.parent.is_some()
            || !op.allowed(grant, &root.ceiling, "create")
            || !self.steps.iter().any(|s| s.read)
        {
            return Err(DENIED.into());
        }
        if let Some(check) = &via.check {
            let mut matching = self
                .steps
                .iter()
                .filter(|s| s.parent == Some(root.execution) && s.agent == check.agent);
            let step = matching.next().ok_or(DENIED)?;
            if !step.read || step.outcome != check.outcome || matching.next().is_some() {
                return Err(DENIED.into());
            }
        }
        let rules = AGENTS.get().ok_or(DENIED)?;
        for (i, step) in self.steps.iter().enumerate() {
            let agent = find(rules, &grant.policy, &step.agent).ok_or(DENIED)?;
            let parent = if i == 0 {
                human
            } else {
                let prior = self.steps[..i]
                    .iter()
                    .find(|s| Some(s.execution) == step.parent)
                    .ok_or(DENIED)?;
                if !find(rules, &grant.policy, &prior.agent)
                    .ok_or(DENIED)?
                    .children
                    .contains(&step.agent)
                {
                    return Err(DENIED.into());
                }
                prior.ceiling.as_slice()
            };
            let principal = agent.principal();
            if !has_permission(parent, &format!("app:{principal}:invoke"))
                || !agent.outcomes.contains(&step.outcome)
                || step.deployment != agent.workload.as_ref().map(|w| w.deployment_id)
            {
                return Err(DENIED.into());
            }
            if let Some(workload) = &agent.workload {
                workload.lock(db).await?;
            }
            let id = agent_user_id(&principal);
            sqlx::query(
                "SELECT id FROM rootcx_system.users WHERE id=$1 AND kind='agent'
                AND is_system AND disabled_at IS NULL AND NOT EXISTS (
                 SELECT FROM rootcx_system.public_execution_principals WHERE user_id=$1) FOR SHARE",
            )
            .bind(id)
            .fetch_one(&mut *db)
            .await
            .map_err(|_| DENIED)?;
            let rights = locked_permissions(db, id).await.map_err(|_| DENIED)?;
            let live = intersect_permissions(parent, &rights);
            if step.ceiling.iter().any(|key| {
                crate::governance::authority::perms::meet(key, &live).as_ref() != Some(key)
            }) {
                return Err(DENIED.into());
            }
        }
        Ok(())
    }
}
