//! The PostgreSQL row is authoritative even when the callback happens
//! to land on its issuer. Each replica retains its own admission limits.
use super::*;
use std::sync::Weak;
type Limits = Mutex<HashMap<String, Weak<Semaphore>>>;
static LIMITS: LazyLock<Limits> = LazyLock::new(Default::default);

pub(super) async fn publish(
    pool: &PgPool,
    key: Digest,
    call: &Call,
    ttl: i64,
) -> Result<(), ApiError> {
    let owner = crate::replica::owner().ok_or_else(busy)?;
    sqlx::query(
        "INSERT INTO pooled.direct_leases
        (digest,issuer,parent,app,policy,file_id,workflow_id,request_id,expires)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,clock_timestamp()+$9*interval '1 millisecond')",
    )
    .bind(key.as_slice())
    .bind(owner)
    .bind(call.grant.parent)
    .bind(&call.grant.app)
    .bind(sqlx::types::Json(&call.grant))
    .bind(call.file)
    .bind(call.workflow)
    .bind(call.request_id)
    .bind(ttl as f64)
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) async fn consume(
    pool: &PgPool,
    key: Digest,
    app: &str,
    agent: bool,
) -> Result<Option<Arc<Call>>, ApiError> {
    let start = Instant::now();
    let row: Option<(
        sqlx::types::Json<Grant>,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
        i64,
        bool,
    )> = sqlx::query_as(
        // Preserve the actor and parent on a refused retry of a known live
        // grant. Only an atomic debit can authorize work, even under contention.
        "WITH debited AS (UPDATE pooled.direct_leases d
            SET remaining=d.remaining-1, agent_used=d.agent_used OR $3
            FROM pooled.live_leases l
            WHERE d.digest=$1 AND d.app=$2 AND l.digest=d.digest
            AND d.remaining>0 AND NOT ($3 AND d.agent_used) AND d.expires>clock_timestamp()
            RETURNING d.policy,d.file_id,d.workflow_id,d.request_id,
                floor(extract(epoch FROM d.expires-clock_timestamp())*1000)::bigint)
         SELECT debited.*,true FROM debited
         UNION ALL
         SELECT policy,file_id,workflow_id,request_id,0::bigint,false
         FROM pooled.live_leases WHERE digest=$1 AND app=$2 AND NOT EXISTS(SELECT FROM debited)",
    )
    .bind(key.as_slice())
    .bind(app)
    .bind(agent)
    .fetch_optional(pool)
    .await?;
    let Some((sqlx::types::Json(grant), file, workflow, request_id, ms, authorized)) = row else {
        return Ok(None);
    };
    let limit = app_limit(app)?;
    Ok(Some(Arc::new(Call {
        grant,
        file,
        workflow,
        request_id,
        limit,
        deadline: start + Duration::from_millis(ms.clamp(0, 7000) as u64),
        remaining: AtomicU8::new(u8::from(authorized)),
        agent_used: Default::default(),
        cancelled: CancellationToken::new(),
    })))
}

pub(super) async fn valid(pool: &PgPool, parent: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM pooled.live_leases WHERE parent=$1)")
        .bind(parent)
        .fetch_one(pool)
        .await
        .unwrap_or(false)
}

pub(super) async fn close(pool: &PgPool, digest: Digest) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM pooled.direct_leases WHERE digest=$1")
        .bind(digest.as_slice())
        .execute(pool)
        .await?;
    Ok(())
}

pub(super) fn app_limit(app: &str) -> Result<Arc<Semaphore>, ApiError> {
    let mut limits = LIMITS.lock().map_err(|_| busy())?;
    limits.retain(|_, limit| limit.strong_count() > 0);
    let limit = limits
        .get(app)
        .and_then(Weak::upgrade)
        .unwrap_or_else(|| Arc::new(Semaphore::new(APP_CONCURRENCY)));
    limits.insert(app.to_owned(), Arc::downgrade(&limit));
    Ok(limit)
}
