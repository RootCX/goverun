//! Only Core can create a workflow mandate. The execution, its original ceiling,
//! the queue lease and the audit link commit together, including on retry.
use super::*;
use crate::extensions::workflows::routes::authorize_workflow;
use rootcx_types::{TriggerKind, WorkflowGraph, WorkflowNodeKind};
use sha2::{Digest as _, Sha256};

impl Grant {
    pub(crate) async fn workflow_permissions(
        &self,
        pool: &PgPool,
        human: Uuid,
        id: Uuid,
    ) -> Result<Vec<String>, ApiError> {
        if self.subject != human || !self.rule.workflows.contains(&id) {
            return Err(denied());
        }
        authorize_workflow(pool, human, id).await?;
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM rootcx_system.workflows WHERE id=$1 AND enabled)",
        )
        .bind(id)
        .fetch_one(pool)
        .await?;
        if !active {
            return Err(denied());
        }
        self.live(pool).await
    }
}

pub(super) async fn enqueue(
    rt: &SharedRuntime,
    grant: &Grant,
    id: Uuid,
    request: Uuid,
    trace: Uuid,
) -> Result<Uuid, ApiError> {
    let pool = rt.pool();
    let perms = grant.workflow_permissions(pool, grant.subject, id).await?;
    let mut hash = Sha256::new();
    for field in [grant.installation, grant.subject, id, request] {
        hash.update(field.as_bytes());
    }
    let key = hash.finalize();
    let mut tx = pool.begin().await?;
    if crate::replica::enabled() {
        sqlx::query(
            "SELECT 1 FROM pooled.live_leases l JOIN pooled.direct_leases d USING(digest)
                     WHERE d.parent=$1 FOR UPDATE OF d",
        )
        .bind(grant.parent)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(denied)?;
    }
    let (app, graph): (String, Value) = sqlx::query_as(
        "SELECT app_id,graph FROM rootcx_system.workflows
        WHERE id=$1 AND enabled FOR SHARE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(denied)?;
    let parsed: WorkflowGraph = serde_json::from_value(graph.clone()).map_err(|_| denied())?;
    for node in parsed.nodes {
        match node.kind {
            WorkflowNodeKind::Trigger {
                trigger: TriggerKind::Manual,
            }
            | WorkflowNodeKind::Control { .. } => {}
            WorkflowNodeKind::Tool { tool_name }
                if matches!(
                    tool_name.as_str(),
                    "query_data" | "describe_app" | "list_actions"
                ) && has_permission(&perms, &format!("tool:{tool_name}")) => {}
            _ => return Err(denied()),
        }
    }
    let fresh: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO rootcx_system.workflow_executions
         (id,workflow_id,app_id,status,run_as_user_id,graph,direct_grant,direct_key)
         VALUES(gen_random_uuid(),$1,$2,'queued',$3,$4,$5,$6)
         ON CONFLICT(direct_key) DO NOTHING RETURNING id",
    )
    .bind(id)
    .bind(&app)
    .bind(grant.subject)
    .bind(graph)
    .bind(sqlx::types::Json(grant))
    .bind(&key[..])
    .fetch_optional(&mut *tx)
    .await?;
    let exec = if let Some(exec) = fresh {
        crate::jobs::enqueue_workflow_in(&mut tx, &app, exec, grant.subject).await?;
        exec
    } else {
        sqlx::query_scalar("SELECT id FROM rootcx_system.workflow_executions WHERE direct_key=$1")
            .bind(&key[..])
            .fetch_one(&mut *tx)
            .await?
    };
    sqlx::query("UPDATE pooled.http_audit SET execution=$2 WHERE trace=$1")
        .bind(trace)
        .bind(exec)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    rt.wake_scheduler();
    Ok(exec)
}
