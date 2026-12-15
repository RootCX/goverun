use sqlx::PgPool;
use uuid::Uuid;

use crate::RuntimeError;

fn err(e: sqlx::Error) -> RuntimeError { RuntimeError::Schema(e) }

const TRIGGER_TYPES: &str = "'cron', 'hook', 'webhook', 'manual', 'channel', 'act_as'";

pub async fn bootstrap(pool: &PgPool) -> Result<(), RuntimeError> {
    sqlx::query(&format!(r#"
        CREATE TABLE IF NOT EXISTS rootcx_system.delegations (
            id            UUID PRIMARY KEY DEFAULT gen_random_uuid(),
            delegator_uid UUID NOT NULL,
            delegatee_uid UUID NOT NULL,
            trigger_type  TEXT NOT NULL CHECK (trigger_type IN ({TRIGGER_TYPES})),
            trigger_ref   UUID,
            created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
            expires_at    TIMESTAMPTZ,
            revoked_at    TIMESTAMPTZ
        )
    "#)).execute(pool).await.map_err(err)?;

    // Pre-existing DBs used `agent_uid`; a delegatee is any non-human principal
    // (agent OR service account), so the column is generalized. Rename in place.
    sqlx::query(
        "DO $$ BEGIN
            IF EXISTS (SELECT 1 FROM information_schema.columns
                       WHERE table_schema='rootcx_system' AND table_name='delegations'
                         AND column_name='agent_uid')
               AND NOT EXISTS (SELECT 1 FROM information_schema.columns
                       WHERE table_schema='rootcx_system' AND table_name='delegations'
                         AND column_name='delegatee_uid') THEN
                ALTER TABLE rootcx_system.delegations RENAME COLUMN agent_uid TO delegatee_uid;
            END IF;
        END $$"
    ).execute(pool).await.map_err(err)?;

    // Widen the CHECK explicitly (CREATE TABLE IF NOT EXISTS skips it on old DBs):
    // admit 'channel' (Phase 6b) and 'act_as' (service accounts).
    sqlx::query(&format!(
        "ALTER TABLE rootcx_system.delegations DROP CONSTRAINT IF EXISTS delegations_trigger_type_check, \
         ADD CONSTRAINT delegations_trigger_type_check \
         CHECK (trigger_type IN ({TRIGGER_TYPES}))"
    )).execute(pool).await.map_err(err)?;

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_delegations_lookup \
         ON rootcx_system.delegations (delegator_uid, delegatee_uid) WHERE revoked_at IS NULL"
    ).execute(pool).await.map_err(err)?;

    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_delegations_trigger \
         ON rootcx_system.delegations (trigger_type, trigger_ref) WHERE revoked_at IS NULL AND trigger_ref IS NOT NULL"
    ).execute(pool).await.map_err(err)?;

    Ok(())
}

/// Bootstrap never creates authority. An operator must explicitly re-register
/// legacy automations whose owner or delegation is missing.
pub async fn migrate_existing_triggers(pool: &PgPool) -> Result<(), RuntimeError> {
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM (
        SELECT id FROM rootcx_system.cron_schedules WHERE created_by IS NULL
        UNION ALL SELECT id FROM rootcx_system.entity_hooks WHERE created_by IS NULL AND action_type='agent'
        UNION ALL SELECT id FROM rootcx_system.webhooks WHERE created_by IS NULL AND method='agent'
    ) orphan").fetch_one(pool).await.map_err(err)?;
    if count>0 {tracing::warn!(count,"ownerless automations require explicit re-registration");}
    Ok(())
}

pub async fn valid_trigger(pool:&PgPool, delegator:Uuid, delegatee:Uuid, kind:&str, reference:Uuid) -> Result<bool,RuntimeError>{
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM rootcx_system.delegations d
      JOIN rootcx_system.users u ON u.id=d.delegatee_uid
      WHERE d.delegator_uid=$1 AND d.delegatee_uid=$2 AND u.disabled_at IS NULL AND u.kind='agent'
      AND d.trigger_type=$3 AND d.trigger_ref=$4 AND d.revoked_at IS NULL
      AND (d.expires_at IS NULL OR d.expires_at>clock_timestamp()))")
      .bind(delegator).bind(delegatee).bind(kind).bind(reference).fetch_one(pool).await.map_err(err)
}

pub async fn is_valid(pool: &PgPool, delegator: Uuid, delegatee: Uuid) -> Result<bool, RuntimeError> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM rootcx_system.delegations \
         WHERE delegator_uid = $1 AND delegatee_uid = $2 \
         AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > now()))"
    ).bind(delegator).bind(delegatee).fetch_one(pool).await.map_err(err)
}

pub async fn create(
    pool: &PgPool, delegator: Uuid, delegatee: Uuid, trigger_type: &str, trigger_ref: Option<Uuid>,
) -> Result<Uuid, RuntimeError> {
    validate_delegation_kinds(pool, delegator, delegatee, trigger_type).await?;
    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO rootcx_system.delegations (delegator_uid, delegatee_uid, trigger_type, trigger_ref) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (trigger_type, trigger_ref) WHERE revoked_at IS NULL AND trigger_ref IS NOT NULL \
         DO UPDATE SET delegator_uid = EXCLUDED.delegator_uid \
         RETURNING id"
    ).bind(delegator).bind(delegatee).bind(trigger_type).bind(trigger_ref)
    .fetch_one(pool).await.map_err(err)?;
    Ok(id)
}

async fn validate_delegation_kinds(
    pool: &PgPool, delegator: Uuid, delegatee: Uuid, trigger_type: &str,
) -> Result<(), RuntimeError> {
    let kinds: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, kind FROM rootcx_system.users WHERE id = ANY($1)"
    ).bind(&[delegator, delegatee][..])
    .fetch_all(pool).await.map_err(err)?;

    let delegatee_kind = kinds.iter().find(|(id, _)| *id == delegatee).map(|(_, k)| k.as_str());
    let delegator_kind = kinds.iter().find(|(id, _)| *id == delegator).map(|(_, k)| k.as_str());

    if delegatee_kind == Some("human") {
        return Err(RuntimeError::Delegation("delegatee must not be a human principal".into()));
    }
    if delegator_kind == Some("agent") && trigger_type == "act_as" {
        return Err(RuntimeError::Delegation("agent principals cannot initiate act_as delegations".into()));
    }
    Ok(())
}

pub async fn revoke(pool: &PgPool, delegation_id: Uuid) -> Result<(), RuntimeError> {
    sqlx::query("UPDATE rootcx_system.delegations SET revoked_at = now() WHERE id = $1 AND revoked_at IS NULL")
        .bind(delegation_id).execute(pool).await.map_err(err)?;
    Ok(())
}

pub async fn revoke_by_trigger(pool: &PgPool, trigger_type: &str, trigger_ref: Uuid) -> Result<(), RuntimeError> {
    sqlx::query(
        "UPDATE rootcx_system.delegations SET revoked_at = now() \
         WHERE trigger_type = $1 AND trigger_ref = $2 AND revoked_at IS NULL"
    ).bind(trigger_type).bind(trigger_ref).execute(pool).await.map_err(err)?;
    Ok(())
}
