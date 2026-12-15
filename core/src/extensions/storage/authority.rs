use super::super::integrations::connections::binding_allows;
use crate::api_error::ApiError;
use crate::auth::identity::principal_enabled;
use crate::governance::authority::{has_permission, resolve_permissions};
use crate::governance::enforcement::ContextState;
use sqlx::PgPool;
use uuid::Uuid;

/// Authority on a one-use transfer is captured by Core and checked again at redemption.
#[derive(Clone, Debug)]
pub struct FileAccess {
    pub subject: Uuid,
    actor: Option<Uuid>,
    ceiling: Option<Vec<String>>,
    source: Option<String>,
}

impl FileAccess {
    pub(crate) fn delegated(subject: Uuid, ceiling: Vec<String>) -> Self {
        Self { ceiling: Some(ceiling), ..Self::human(subject) }
    }

    pub fn human(subject: Uuid) -> Self {
        Self {
            subject,
            actor: None,
            ceiling: None,
            source: None,
        }
    }

    pub fn worker(state: &ContextState, app: &str) -> Option<Self> {
        let subject = state.user_id?;
        Some(Self {
            subject,
            actor: state.audit_actor_id.filter(|id| *id != subject),
            ceiling: state.is_delegated.then(|| state.effective_perms.clone()),
            source: Some(app.to_owned()),
        })
    }

    pub async fn scope(
        &self,
        pool: &PgPool,
        app: &str,
        verb: &str,
    ) -> Result<Option<Uuid>, ApiError> {
        let broad = format!("app:{app}:files:{verb}:*");
        let legacy = format!("app:{app}:storage.{verb}");
        // Keep the public denial message stable for existing storage clients.
        let deny = || ApiError::Forbidden(format!("permission denied: {legacy}"));
        if !principal_enabled(pool, self.subject).await {
            return Err(deny());
        }
        if let Some(source) = self.source.as_deref().filter(|s| *s != app) {
            if !binding_allows(pool, source, app, self.subject, self.subject)
                .await
                .unwrap_or(false)
            {
                return Err(deny());
            }
        }
        let (_, subject) = resolve_permissions(pool, self.subject).await?;
        let mut grants = vec![subject];
        if let Some(actor) = self.actor {
            if !principal_enabled(pool, actor).await {
                return Err(deny());
            }
            grants.push(resolve_permissions(pool, actor).await?.1);
        }
        let own = format!("app:{app}:files:{verb}:own");
        let sets = || grants.iter().chain(self.ceiling.iter());
        // The historical file key also names a CRUD operation if the app declares
        // a collection called storage. Such apps must grant the explicit file key.
        let legacy_unambiguous = if sets().any(|permissions| permissions.contains(&legacy)) {
            sqlx::query_scalar::<_, bool>(
                "SELECT to_regclass(format('%I.storage', $1::text)) IS NULL",
            )
            .bind(app)
            .fetch_one(pool)
            .await?
        } else {
            false
        };
        let full = |p: &Vec<String>| {
            has_permission(p, &broad) || (legacy_unambiguous && p.contains(&legacy))
        };
        if sets().all(full) {
            return Ok(None);
        }
        if sets().all(|p| has_permission(p, &own) || full(p)) {
            return Ok(Some(self.subject));
        }
        Err(deny())
    }
}
