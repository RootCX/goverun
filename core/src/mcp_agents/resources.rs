//! Read-only projections, never storage handles, workflow payloads or arbitrary
//! tool dispatch. An agent selects an operator-assigned name, not a target.
use super::{DENIED, has_permission};
use crate::{
    extensions::agents::agent_user_id,
    extensions::{storage::authority::FileAccess, workflows::routes::authorize_workflow},
    governance::execution::AgentAuthority,
    manifest,
    tools::list_actions::invocable_actions,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Resource {
    pub name: String,
    app_id: String,
    read: Projection,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum Projection {
    FileSize,
    WorkflowStatus { workflow: Uuid },
    ActionAvailable { action: String },
}

impl Resource {
    pub fn projection(&self) -> &'static str {
        match self.read {
            Projection::FileSize => "file size",
            Projection::WorkflowStatus { .. } => "workflow status",
            Projection::ActionAvailable { .. } => "action availability",
        }
    }

    pub fn valid(&self) -> bool {
        self.app_id != "core"
            && manifest::validate_app_id(&self.app_id).is_ok()
            && manifest::validate_new_ident(&self.name, "resource").is_ok()
            && match &self.read {
                Projection::FileSize => true,
                Projection::WorkflowStatus { workflow } => !workflow.is_nil(),
                Projection::ActionAvailable { action } => {
                    manifest::validate_new_ident(action, "action").is_ok()
                }
            }
    }

    pub fn scope(&self) -> Vec<String> {
        let app = &self.app_id;
        let mut keys = vec![
            format!("app:{app}:invoke"),
            format!("app:{app}:mcp:{}.inspect", self.name),
        ];
        match self.read {
            Projection::FileSize => keys.push(format!("app:{app}:files:read:own")),
            Projection::ActionAvailable { .. } => keys.push("tool:list_actions".into()),
            Projection::WorkflowStatus { .. } => {}
        }
        keys
    }

    pub async fn read(
        &self,
        pool: &PgPool,
        authority: &AgentAuthority,
        permissions: &[String],
        file: Option<Uuid>,
    ) -> Result<Value, String> {
        let subject = authority.human();
        if self
            .scope()
            .iter()
            .any(|key| !has_permission(permissions, key))
        {
            return Err(DENIED.into());
        }
        match &self.read {
            Projection::FileSize => {
                let id = file.ok_or(DENIED)?;
                // Resolve each unmodified grant too: on an app with a storage
                // table, legacy storage.read is not a file permission.
                for agent in authority.lineage() {
                    FileAccess::human(agent_user_id(agent))
                        .scope(pool, &self.app_id, "read")
                        .await
                        .map_err(|_| DENIED)?;
                }
                FileAccess::delegated(subject, permissions.to_vec())
                    .scope(pool, &self.app_id, "read")
                    .await
                    .map_err(|_| DENIED)?;
                // Always apply the owner predicate, even if every principal is an admin.
                let size: i64 = sqlx::query_scalar(
                    "SELECT size FROM rootcx_system.files
                    WHERE id=$1 AND app_id=$2 AND uploaded_by=$3 AND size>=0",
                )
                .bind(id)
                .bind(&self.app_id)
                .bind(subject)
                .fetch_one(pool)
                .await
                .map_err(|_| DENIED)?;
                Ok(json!({"bytes":size.to_string()}))
            }
            Projection::WorkflowStatus { workflow } => {
                authorize_workflow(pool, subject, *workflow)
                    .await
                    .map_err(|_| DENIED)?;
                let status: String = sqlx::query_scalar(
                    "SELECT e.status FROM rootcx_system.workflow_executions e
                    JOIN rootcx_system.workflows w ON w.id=e.workflow_id AND w.app_id=e.app_id
                    WHERE w.id=$1 AND w.app_id='wf-'||w.id::text AND w.created_by=$2 AND e.run_as_user_id=$2
                    ORDER BY e.created_at DESC, e.id DESC LIMIT 1",
                )
                .bind(workflow)
                .bind(subject)
                .fetch_one(pool)
                .await
                .map_err(|_| DENIED)?;
                if !matches!(
                    status.as_str(),
                    "queued" | "running" | "succeeded" | "failed" | "canceled"
                ) {
                    return Err(DENIED.into());
                }
                Ok(json!({"status":status}))
            }
            Projection::ActionAvailable { action } => {
                let actions:Value=sqlx::query_scalar("SELECT manifest->'actions' FROM rootcx_system.apps
                    WHERE id=$1 AND status='installed' AND jsonb_typeof(manifest->'actions')='array'")
                    .bind(&self.app_id).fetch_one(pool).await.map_err(|_|DENIED)?;
                let available = invocable_actions(&actions, &self.app_id, permissions)
                    .iter()
                    .any(|item| item["id"].as_str() == Some(action));
                Ok(json!({"available":available}))
            }
        }
    }
}
