mod audit_ext;
pub use audit_ext::*;

use sqlx::PgPool;
use uuid::Uuid;

// Never derive the request link from headers, URLs or an app-provided GUC.
tokio::task_local! { pub(super) static TRACE: Uuid; }

pub(crate) fn trace() -> Option<Uuid> {
    TRACE.try_with(|id| *id).ok()
}

pub(crate) async fn permission(
    pool: &PgPool,
    trace: Uuid,
    actor: Uuid,
    required: &str,
    app: Option<&str>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT rootcx_system.permission_decision($1,$2,$3,$4)")
        .bind(trace)
        .bind(actor)
        .bind(required)
        .bind(app)
        .fetch_one(pool)
        .await
}
