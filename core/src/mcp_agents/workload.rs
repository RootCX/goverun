//! A hosted agent is an ordinary workload, pinned by the operator to an
//! approved deployment. Never send it an employee ticket or a Core bearer.
use super::{AGENTS, Agent, DENIED};
use crate::{governance, manifest};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Workload {
    pub(super) app_id: String,
    pub(super) deployment_id: Uuid,
}

pub(crate) fn reserved(app: &str) -> bool {
    AGENTS.get().is_some_and(|agents| {
        agents
            .iter()
            .any(|a| a.workload.as_ref().is_some_and(|w| w.app_id == app))
    })
}

pub(super) fn valid(agent: &Agent, local: bool) -> bool {
    match (&agent.endpoint, &agent.workload) {
        (None, Some(w)) => {
            agent.token.is_none()
                && w.app_id != "core"
                && manifest::validate_app_id(&w.app_id).is_ok()
                && !w.deployment_id.is_nil()
        }
        (Some(endpoint), None) => {
            let Ok(url) = url::Url::parse(endpoint) else {
                return false;
            };
            (url.scheme() == "https"
                || (local && url.scheme() == "http" && url.host_str() == Some("127.0.0.1")))
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path().ends_with("/responses")
        }
        _ => false,
    }
}

impl Workload {
    // A deployment stays dedicated even while replicas roll or an old
    // policy is restored. Only replacing the workload can remove the mark.
    pub(super) async fn reserve(&self, db: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE pooled.workloads w SET agent_only=true
            FROM rootcx_system.app_installations i WHERE i.id=w.installation
            AND i.app_id=$1 AND w.deployment_id=$2 AND NOT w.agent_only",
        )
        .bind(&self.app_id)
        .bind(self.deployment_id)
        .execute(db)
        .await?;
        Ok(())
    }

    // Delivery removes the route before replacement and atomically publishes
    // the deployment with the new route. Pin it until a decision commits.
    const ROUTE: &'static str = "SELECT host(w.address)
            FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation
            JOIN rootcx_system.oci_deployments d ON d.app_id=i.app_id AND d.id=w.deployment_id
            WHERE i.app_id=$1 AND i.active AND w.agent_only AND d.id=$2 AND d.state='deployed'
              AND d.finished_at >= i.installed_at AND d.contract IS NULL
              AND d.actor<>d.operator_id AND d.reviewer IS DISTINCT FROM d.operator_id";

    pub(super) async fn lock(&self, db: &mut sqlx::PgConnection) -> Result<(), String> {
        sqlx::query(&format!("{} FOR SHARE OF w,i,d", Self::ROUTE))
            .bind(&self.app_id)
            .bind(self.deployment_id)
            .fetch_one(db)
            .await
            .map(|_| ())
            .map_err(|_| DENIED.to_string())
    }

    pub(super) async fn address(&self, pool: &PgPool) -> Result<String, String> {
        sqlx::query_scalar(Self::ROUTE)
            .bind(&self.app_id)
            .bind(self.deployment_id)
            .fetch_one(pool)
            .await
            .map_err(|_| DENIED.to_string())
    }

    pub(super) async fn request(&self, pool: &PgPool) -> Result<reqwest::RequestBuilder, String> {
        let address = self.address(pool).await?;
        governance::pooled::agent_request(&self.app_id, &address).map_err(|_| DENIED.into())
    }
}
