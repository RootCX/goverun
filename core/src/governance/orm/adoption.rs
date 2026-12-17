//! An operator explicitly transfers one reviewed file. No source credentials,
//! developer SQL, automatic copy, UPDATE, DELETE, upsert or client-supplied key.
use super::{install, invalid, revision};
use crate::{api_error::ApiError, governance::cross_app, manifest::quote_ident as q};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    table: String,
    rows: Vec<serde_json::Map<String, Value>>,
}

pub(crate) async fn adopt(
    pool: &PgPool,
    app: &str,
    id: Uuid,
    actor: Uuid,
    trace: Uuid,
    bytes: &[u8],
) -> Result<Value, ApiError> {
    let mut lifecycle = cross_app::lock_app_lifecycle(pool, app).await?;
    let mut tx = lifecycle.begin().await?;
    for sql in [
        "SET LOCAL lock_timeout='3s'",
        "SET LOCAL statement_timeout='5s'",
        "SET LOCAL search_path=pg_catalog",
    ] {
        sqlx::query(sql).execute(&mut *tx).await?;
    }
    let Some((current, contract)) = revision(&mut tx, app).await? else {
        return Err(invalid("no governed deployment").into());
    };
    contract.manifest(app)?;
    let spec = contract
        .adoption
        .as_ref()
        .ok_or_else(|| invalid("no approved data batch"))?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM rootcx_system.oci_deployments d
        JOIN rootcx_system.orm_contracts c ON c.revision=d.id AND c.enabled
        JOIN rootcx_system.app_installations i ON i.app_id=c.app_id AND i.active
        JOIN rootcx_system.users u ON u.id=$3 AND u.kind='human' AND u.disabled_at IS NULL
        WHERE c.app_id=$1 AND d.id=$2 AND d.state='deployed' AND d.expires_at>clock_timestamp()
          AND d.actor<>u.id AND d.reviewer<>u.id AND d.contract=$4
          AND NOT EXISTS(SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
          AND NOT EXISTS(SELECT FROM rootcx_system.orm_imports WHERE app_id=$1 AND sha256=$5))",
    )
    .bind(app)
    .bind(id)
    .bind(actor)
    .bind(json!(contract))
    .bind(&spec.sha256)
    .fetch_one(&mut *tx)
    .await?;
    if current != id || !live {
        return Err(ApiError::Conflict(
            "expected an unused, active, approved release and an independent importer".into(),
        ));
    }
    if bytes.is_empty() {
        return Ok(json!(spec));
    }
    if hex::encode(Sha256::digest(bytes)) != spec.sha256 {
        return Err(ApiError::Conflict(
            "file digest does not match the reviewed plan".into(),
        ));
    }
    let batch: Batch = serde_json::from_slice(bytes).map_err(|_| invalid("invalid batch"))?;
    if batch.table != spec.table || batch.rows.len() != usize::from(spec.rows) {
        return Err(invalid("batch differs from review").into());
    }
    let table = &contract.tables[&spec.table];
    let tab = format!("{}.{}", q(app), q(&spec.table));
    sqlx::query(&format!("LOCK TABLE {tab} IN ROW EXCLUSIVE MODE"))
        .execute(&mut *tx)
        .await?;
    install::verify(&mut tx, app, &contract).await?;
    sqlx::query("INSERT INTO rootcx_system.orm_imports(app_id,revision,actor,trace,sha256) VALUES($1,$2,$3,$4,$5)")
        .bind(app).bind(id).bind(actor).bind(trace).bind(&spec.sha256).execute(&mut *tx).await?;
    crate::extensions::audit::set_context(&mut tx, Some(actor), None, &trace.to_string()).await?;
    for row in batch.rows {
        if row.keys().any(|k| !table.insert.contains(k)) {
            return Err(invalid("batch includes a protected column").into());
        }
        let uid = row
            .get(&table.owner)
            .and_then(|v| v.as_str())
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or_else(|| invalid("provide a verified user UUID per row"))?;
        let subject:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM rootcx_system.users u
            WHERE u.id=$1 AND u.disabled_at IS NULL AND u.kind='human'
              AND NOT EXISTS(SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
              AND rootcx_system.has_permission(u.id,'app:'||$2||':invoke'))")
            .bind(uid).bind(app).fetch_one(&mut *tx).await?;
        if !subject || row[&table.owner] != uid.to_string() {
            return Err(invalid("owner must be an active user of this application").into());
        }
        sqlx::query("SELECT set_config('rootcx.app_id',$1,true),set_config('rootcx.user_id',$2,true),
            set_config('rootcx.is_delegated','0',true),set_config('rootcx.effective_perms','',true)")
            .bind(app).bind(uid.to_string()).execute(&mut *tx).await?;
        let cols = row.keys().map(|k| q(k)).collect::<Vec<_>>().join(",");
        sqlx::query("SET LOCAL ROLE rootcx_app_executor")
            .execute(&mut *tx)
            .await?;
        let insert = format!(
            "INSERT INTO {tab} ({cols}) SELECT {cols} FROM jsonb_populate_record(NULL::{tab},$1)"
        );
        sqlx::query(&insert)
            .bind(Value::Object(row))
            .execute(&mut *tx)
            .await
            .map_err(|_| {
                invalid("row refused by policy or constraint, no batch changes committed")
            })?;
        sqlx::query("RESET ROLE").execute(&mut *tx).await?;
    }
    // A revocation while the batch is in progress invalidates the whole batch.
    let authorized:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM rootcx_system.oci_deployments d
        WHERE id=$1 AND state='deployed' AND expires_at>clock_timestamp() AND NOT EXISTS (
          SELECT FROM (VALUES(d.actor,'admin:workloads.deploy'),(d.reviewer,'admin:workloads.approve'),
            ($2::uuid,'admin:workloads.import')) p(uid,perm)
          WHERE NOT EXISTS (SELECT FROM rootcx_system.users u WHERE u.id=p.uid
            AND u.kind='human' AND u.disabled_at IS NULL
            AND NOT EXISTS(SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
            AND (rootcx_system.has_permission(u.id,p.perm)
             OR rootcx_system.has_permission(u.id,p.perm||':'||d.app_id)))))")
        .bind(id).bind(actor).fetch_one(&mut *tx).await?;
    if !authorized {
        return Err(ApiError::Forbidden(
            "data approval expired or authority withdrawn".into(),
        ));
    }
    tx.commit().await?;
    Ok(json!({"revision":id,"trace":trace,"imported":spec.rows,"sha256":spec.sha256}))
}
