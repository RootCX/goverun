//! An operator explicitly transfers one reviewed file. No source credentials,
//! developer SQL, automatic copy, UPDATE, DELETE or upsert. Only immutable
//! catalogs accept original keys, so existing customer/product links survive.
use super::{Scope, Table, install, invalid, revision};
use crate::{api_error::ApiError, governance::cross_app, manifest::quote_ident as q};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    table: String,
    rows: Vec<serde_json::Map<String, Value>>,
}

// Synthetic fixtures are local-only. A reviewed deployment must use adopt(),
// even on a host where the development endpoints were enabled by mistake.
pub(crate) async fn seed(
    pool: &PgPool,
    app: &str,
    actor: Uuid,
    trace: Uuid,
    bytes: &[u8],
) -> Result<Value, ApiError> {
    let batch: Batch = serde_json::from_slice(bytes).map_err(|_| invalid("invalid batch"))?;
    let count = batch.rows.len();
    if !(1..=500).contains(&count) {
        return Err(invalid("expected 1 to 500 fixture rows").into());
    }
    let mut lifecycle = cross_app::lock_app_lifecycle(pool, app).await?;
    let mut tx = lifecycle.begin().await?;
    for sql in [
        "SET LOCAL lock_timeout='3s'",
        "SET LOCAL statement_timeout='5s'",
        "SET LOCAL search_path=pg_catalog",
    ] {
        sqlx::query(sql).execute(&mut *tx).await?;
    }
    let Some((id, contract)) = revision(&mut tx, app).await? else {
        return Err(invalid("no governed deployment").into());
    };
    contract.manifest(app)?;
    let table = contract
        .tables
        .get(&batch.table)
        .filter(|t| t.seedable() && t.provision.is_none())
        .ok_or_else(|| {
            invalid("fixtures require a shared catalog or manually linked identity table")
        })?;
    let local: bool = sqlx::query_scalar("SELECT EXISTS (
        SELECT FROM rootcx_system.orm_contracts c JOIN rootcx_system.orm_revisions r ON r.id=c.revision
        JOIN rootcx_system.app_installations i ON i.app_id=c.app_id AND i.active
        WHERE c.app_id=$1 AND c.revision=$2 AND c.enabled AND r.digest='local' AND r.reviewer IS NULL
        FOR SHARE OF c,i)")
        .bind(app).bind(id).fetch_one(&mut *tx).await?;
    if !local {
        return Err(ApiError::Forbidden(
            "active local deployment required".into(),
        ));
    }
    let tab = format!("{}.{}", q(app), q(&batch.table));
    sqlx::query(&format!("LOCK TABLE {tab} IN ROW EXCLUSIVE MODE"))
        .execute(&mut *tx)
        .await?;
    install::verify(&mut tx, app, &contract).await?;
    crate::extensions::audit::set_context(&mut tx, Some(actor), None, &trace.to_string()).await?;
    let source = source_rows(&mut tx, bytes, batch.rows.len()).await?;
    for (row, data) in batch.rows.into_iter().zip(source) {
        insert_row(&mut tx, table, &tab, row, &data).await?;
    }
    tx.commit().await?;
    Ok(json!({"revision":id,"trace":trace,"imported":count}))
}

// Keep numeric values exactly as PostgreSQL parsed the reviewed bytes.
// The Rust map is used for policy checks only. Duplicate keys at any depth
// could otherwise make a reviewer and PostgreSQL see different rows.
async fn source_rows(
    conn: &mut PgConnection,
    bytes: &[u8],
    count: usize,
) -> Result<Vec<String>, ApiError> {
    let source = std::str::from_utf8(bytes).map_err(|_| invalid("expected UTF-8 data"))?;
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT item::text FROM jsonb_array_elements(
             CASE WHEN $1::text IS JSON OBJECT WITH UNIQUE KEYS
             THEN $1::text::jsonb->'rows' ELSE '[]'::jsonb END)
             WITH ORDINALITY AS data(item,idx) ORDER BY idx",
    )
    .bind(source)
    .fetch_all(conn)
    .await
    .map_err(|_| invalid("batch contains an unsupported PostgreSQL value"))?;
    if rows.len() != count {
        return Err(invalid("batch has duplicate keys or a row count mismatch").into());
    }
    Ok(rows)
}

async fn insert_row(
    conn: &mut PgConnection,
    table: &Table,
    tab: &str,
    row: serde_json::Map<String, Value>,
    source: &str,
) -> Result<(), ApiError> {
    let override_key = if table.seedable() {
        if row.get("id").is_none_or(|id| id.is_null())
            || row
                .keys()
                .any(|k| k != "id" && !table.select.contains(k) && !table.import_only.contains(k))
            || (table.owner == "id" && !row["id"].as_i64().is_some_and(|id| id > 0))
        {
            return Err(invalid(
                "catalog rows require id and only approved readable or import-only columns",
            )
            .into());
        }
        "OVERRIDING SYSTEM VALUE"
    } else {
        if row.keys().any(|k| !table.insert.contains(k)) {
            return Err(invalid("batch includes a protected column").into());
        }
        sqlx::query("SET LOCAL ROLE rootcx_app_executor")
            .execute(&mut *conn)
            .await?;
        ""
    };
    let cols = row.keys().map(|k| q(k)).collect::<Vec<_>>().join(",");
    let insert = format!(
        "INSERT INTO {tab} ({cols}) {override_key} SELECT {cols} FROM jsonb_populate_record(NULL::{tab},$1::text::jsonb)"
    );
    sqlx::query(&insert)
        .bind(source)
        .execute(&mut *conn)
        .await
        .map_err(|_| invalid("row refused by policy or constraint, no batch changes committed"))?;
    if !table.seedable() {
        sqlx::query("RESET ROLE").execute(conn).await?;
    }
    Ok(())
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
        JOIN rootcx_system.users u ON u.id=$3 AND u.kind='human' AND NOT u.is_system AND u.disabled_at IS NULL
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
    let source = source_rows(&mut tx, bytes, batch.rows.len()).await?;
    for (row, data) in batch.rows.into_iter().zip(source) {
        if table.seedable() {
            insert_row(&mut tx, table, &tab, row, &data).await?;
            continue;
        }
        let owner = row
            .get(&table.owner)
            .ok_or_else(|| invalid("missing owner"))?;
        let uid = if table.scope == Some(Scope::Mapped) {
            let customer = owner
                .as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("expected an integer customer ID"))?;
            // Only a directory mapping can resolve the customer's identity.
            // Keep the link stable until the audited insert transaction ends.
            sqlx::query_scalar::<_, Uuid>(
                "SELECT user_id FROM rootcx_system.orm_identities
                WHERE app_id=$1 AND customer_id=$2 FOR SHARE",
            )
            .bind(app)
            .bind(customer)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| invalid("customer has no active identity link"))?
        } else {
            owner
                .as_str()
                .and_then(|s| s.parse::<Uuid>().ok())
                .filter(|id| owner == &id.to_string())
                .ok_or_else(|| invalid("provide a verified user UUID per row"))?
        };
        let subject:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM rootcx_system.users u
            WHERE u.id=$1 AND u.disabled_at IS NULL AND u.kind='human' AND NOT u.is_system
              AND NOT EXISTS(SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
              AND rootcx_system.has_permission(u.id,'app:'||$2||':invoke'))")
            .bind(uid).bind(app).fetch_one(&mut *tx).await?;
        if !subject {
            return Err(invalid("owner must be an active user of this application").into());
        }
        sqlx::query("SELECT set_config('rootcx.app_id',$1,true),set_config('rootcx.user_id',$2,true),
            set_config('rootcx.import_subject',$2,true),set_config('rootcx.is_delegated','0',true),set_config('rootcx.effective_perms','',true)")
            .bind(app).bind(uid.to_string()).execute(&mut *tx).await?;
        insert_row(&mut tx, table, &tab, row, &data).await?;
    }
    // A revocation while the batch is in progress invalidates the whole batch.
    let authorized:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM rootcx_system.oci_deployments d
        JOIN rootcx_system.orm_contracts c ON c.revision=d.id AND c.enabled
        JOIN rootcx_system.app_installations i ON i.app_id=c.app_id AND i.active
        WHERE d.id=$1 AND d.state='deployed' AND d.expires_at>clock_timestamp() AND NOT EXISTS (
          SELECT FROM (VALUES(d.actor,'admin:workloads.deploy'),(d.reviewer,'admin:workloads.approve'),
            ($2::uuid,'admin:workloads.import')) p(uid,perm)
          WHERE NOT EXISTS (SELECT FROM rootcx_system.users u WHERE u.id=p.uid
            AND u.kind='human' AND NOT u.is_system AND u.disabled_at IS NULL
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reviewed_rows_keep_exact_decimals_and_reject_ambiguous_keys() {
        let pool = crate::extensions::test_db::pool().await;
        let mut tx = pool.begin().await.unwrap();
        let data = br#"{"rows":[{"balance":1234567890.01000000000000001},{"balance":2}]}"#;
        let rows = source_rows(&mut tx, data, 2).await.unwrap();
        assert_eq!(rows[0], r#"{"balance": 1234567890.01000000000000001}"#);
        assert_eq!(rows[1], r#"{"balance": 2}"#);
        for duplicate in [
            br#"{"rows":[],"rows":[{}]}"#.as_slice(),
            br#"{"rows":[{"balance":1,"balance":2}]}"#,
            br#"{"rows":[{"nested":{"id":1,"id":2}}]}"#,
        ] {
            assert!(source_rows(&mut tx, duplicate, 1).await.is_err());
        }
    }
}
