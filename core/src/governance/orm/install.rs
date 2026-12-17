use super::{Contract, invalid};
use crate::{
    RuntimeError,
    api_error::ApiError,
    extensions::rbac,
    governance::{cross_app, row_access},
    manifest::{self, quote_ident as q},
};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub(crate) async fn bootstrap(pool: &PgPool) -> Result<(), RuntimeError> {
    sqlx::raw_sql("ALTER TABLE rootcx_system.oci_deployments
        ADD COLUMN IF NOT EXISTS contract jsonb, ADD COLUMN IF NOT EXISTS parent uuid,
        ADD COLUMN IF NOT EXISTS plan text, ADD COLUMN IF NOT EXISTS reviewer uuid,
        ADD COLUMN IF NOT EXISTS reviewed_at timestamptz;
      CREATE TABLE IF NOT EXISTS rootcx_system.orm_revisions (
        id uuid PRIMARY KEY, app_id text NOT NULL, parent uuid REFERENCES rootcx_system.orm_revisions,
        actor uuid NOT NULL, reviewer uuid, executor uuid NOT NULL, digest text NOT NULL, plan text NOT NULL,
        contract jsonb NOT NULL, applied_at timestamptz NOT NULL DEFAULT clock_timestamp(),
        UNIQUE (app_id,id), CHECK ((reviewer IS NULL AND digest='local') OR
            (reviewer IS NOT NULL AND actor<>reviewer AND executor<>actor AND executor<>reviewer)));
      CREATE TABLE IF NOT EXISTS rootcx_system.orm_contracts (
        app_id text PRIMARY KEY, revision uuid NOT NULL, enabled boolean NOT NULL DEFAULT false,
        FOREIGN KEY (app_id,revision) REFERENCES rootcx_system.orm_revisions(app_id,id));
      CREATE TABLE IF NOT EXISTS rootcx_system.orm_imports (
        app_id text NOT NULL, revision uuid PRIMARY KEY, actor uuid NOT NULL, trace uuid UNIQUE NOT NULL,
        sha256 text NOT NULL, imported_at timestamptz NOT NULL DEFAULT clock_timestamp(),
        UNIQUE (app_id,sha256), FOREIGN KEY(app_id,revision) REFERENCES rootcx_system.orm_revisions(app_id,id));
      CREATE OR REPLACE FUNCTION rootcx_system.orm_enabled(target text)
        RETURNS boolean LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
          SELECT EXISTS (SELECT FROM rootcx_system.orm_contracts WHERE app_id=target AND enabled)
        $$;
      REVOKE ALL ON FUNCTION rootcx_system.orm_enabled(text) FROM PUBLIC;")
    .execute(pool).await.map_err(RuntimeError::Schema)?;
    Ok(())
}

pub(crate) async fn guarded(pool: &PgPool, app: &str) -> Result<bool, RuntimeError> {
    sqlx::query_scalar("SELECT EXISTS(SELECT FROM rootcx_system.orm_contracts WHERE app_id=$1)")
        .bind(app)
        .fetch_one(pool)
        .await
        .map_err(RuntimeError::Schema)
}

pub(crate) async fn revision(
    conn: &mut PgConnection,
    app: &str,
) -> Result<Option<(Uuid, Contract)>, RuntimeError> {
    let row:Option<(Uuid,sqlx::types::Json<Contract>)>=sqlx::query_as(
        "SELECT revision, contract FROM rootcx_system.orm_contracts c JOIN rootcx_system.orm_revisions r
            ON c.revision=r.id WHERE c.app_id=$1")
        .bind(app).fetch_optional(conn).await.map_err(RuntimeError::Schema)?;
    Ok(row.map(|(rev, c)| (rev, c.0)))
}

pub(crate) struct Change {
    pub id: Uuid,
    pub parent: Option<Uuid>,
    pub actor: Uuid,
    pub reviewer: Option<Uuid>,
    pub executor: Uuid,
    pub digest: String,
    pub plan: String,
}

async fn exec(conn: &mut PgConnection, sql: &str) -> Result<(), RuntimeError> {
    sqlx::query(sql)
        .execute(conn)
        .await
        .map_err(RuntimeError::Schema)?;
    Ok(())
}

// The actual owner is an inert PostgreSQL role. Never hand a developer,
// image, ORM or SQL connector a login with membership of that role.
async fn check_owner(conn: &mut PgConnection, app: &str) -> Result<(), RuntimeError> {
    let ok:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_catalog.pg_roles r
        JOIN pg_catalog.pg_namespace n ON n.nspowner=r.oid WHERE n.nspname=$1 AND r.rolname=$2
        AND NOT (r.rolcanlogin OR r.rolsuper OR r.rolbypassrls OR r.rolcreaterole OR r.rolcreatedb OR r.rolreplication)
        AND NOT EXISTS (SELECT FROM pg_catalog.pg_auth_members WHERE roleid=r.oid OR member=r.oid))")
        .bind(app).bind(format!("gv_owner_{app}")).fetch_one(conn).await.map_err(RuntimeError::Schema)?;
    if !ok {
        return Err(invalid("unexpected schema owner or memberships"));
    }
    Ok(())
}

// Compare the deployed catalog with the last accepted snapshot before
// evolving it. Never silently adopt a column, table or altered default.
pub(super) async fn verify(
    conn: &mut PgConnection,
    app: &str,
    contract: &Contract,
) -> Result<(), RuntimeError> {
    check_owner(conn, app).await?;
    let actual: Value = sqlx::query_scalar(
        "SELECT coalesce(jsonb_object_agg(c.relname,
        (SELECT jsonb_object_agg(a.attname,jsonb_build_array(format_type(a.atttypid,a.atttypmod),
            a.attnotnull,CASE WHEN a.attgenerated<>'' THEN 'unexpected'
            WHEN a.attidentity='a' THEN 'identity' WHEN a.attidentity<>'' THEN 'unexpected'
            ELSE pg_get_expr(d.adbin,d.adrelid) END))
         FROM pg_catalog.pg_attribute a LEFT JOIN pg_catalog.pg_attrdef d
             ON d.adrelid=a.attrelid AND d.adnum=a.attnum
         WHERE a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped)), '{}'::jsonb)
        FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON c.relnamespace=n.oid
        WHERE n.nspname=$1 AND c.relkind IN ('r','p','v','m','f')",
    )
    .bind(app)
    .fetch_one(&mut *conn)
    .await
    .map_err(RuntimeError::Schema)?;
    let bad:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        WHERE n.nspname=$1 AND c.relkind IN ('r','p','v','m','f') AND
          (c.relkind<>'r' OR c.relowner<>n.nspowner OR NOT c.relrowsecurity OR NOT c.relforcerowsecurity
           OR NOT EXISTS (SELECT FROM pg_index i JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum=i.indkey[0]
             WHERE i.indrelid=c.oid AND i.indisprimary AND i.indnatts=1 AND a.attname='id')))")
        .bind(app).fetch_one(&mut *conn).await.map_err(RuntimeError::Schema)?;
    let mut expected = json!({});
    for (name, t) in &contract.tables {
        let mut columns = json!({});
        for col in &t.columns {
            columns[&col.name] = col.catalog();
        }

        for key in ["created_at", "updated_at"] {
            columns[key] = json!(["timestamp with time zone", true, "now()"]);
        }
        expected[name] = columns;
    }
    let actual_keys: Vec<String> = sqlx::query_scalar(include_str!("keys.sql"))
        .bind(app)
        .fetch_all(&mut *conn)
        .await
        .map_err(RuntimeError::Schema)?;
    let mut keys = Vec::new();
    for (name, t) in &contract.tables {
        keys.push(format!("{name}:p:id"));
        for i in t.physical_indexes(name, contract) {
            keys.push(format!(
                "{name}:{}:{}",
                if i.unique { "u" } else { "i" },
                i.columns.join(",")
            ));
        }
        for r in &t.references {
            keys.push(format!(
                "{name}:f:{},{}:{}:{},id",
                t.owner, r.column, r.table, contract.tables[&r.table].owner
            ));
        }
    }
    keys.sort();
    if bad || expected != actual || keys != actual_keys {
        return Err(invalid("deployed catalog diverges from governance history"));
    }
    Ok(())
}

// RLS is not a column ACL. Restrict the executor used by the Core itself
// as well as the app connector. Replay this ceiling on every Core restart.
pub(crate) async fn projection(
    conn: &mut PgConnection,
    app: &str,
    tables: &[String],
) -> Result<(), RuntimeError> {
    let Some((_, contract)) = revision(conn, app).await? else {
        return Ok(());
    };
    contract.manifest(app)?;
    verify(conn, app, &contract).await?;
    exec(
        conn,
        "GRANT EXECUTE ON FUNCTION rootcx_system.orm_enabled(text) TO rootcx_app_executor",
    )
    .await?;
    for name in tables {
        let t = contract
            .tables
            .get(name)
            .ok_or_else(|| invalid("unknown table"))?;
        let tab = format!("{}.{}", q(app), q(name));
        let all = t
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .chain(["created_at", "updated_at"])
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(q)
            .collect::<Vec<_>>()
            .join(",");
        exec(
            conn,
            &format!("REVOKE ALL PRIVILEGES ON {tab} FROM PUBLIC, rootcx_app_executor"),
        )
        .await?;
        exec(
            conn,
            &format!("REVOKE ALL PRIVILEGES ({all}) ON {tab} FROM PUBLIC, rootcx_app_executor"),
        )
        .await?;
        for (verb, cols) in [
            ("SELECT", &t.readable()),
            ("INSERT", &t.insert),
            ("UPDATE", &t.update),
        ] {
            if !cols.is_empty() {
                let fields = cols.iter().map(|c| q(c)).collect::<Vec<_>>().join(",");
                exec(
                    conn,
                    &format!("GRANT {verb} ({fields}) ON {tab} TO rootcx_app_executor"),
                )
                .await?;
            }
        }
        if t.delete {
            exec(
                conn,
                &format!("GRANT DELETE ON {tab} TO rootcx_app_executor"),
            )
            .await?;
        }
        exec(
            conn,
            &format!("DROP POLICY IF EXISTS goverun_activation ON {tab}"),
        )
        .await?;
        exec(
            conn,
            &format!(
                "CREATE POLICY goverun_activation ON {tab} AS RESTRICTIVE USING
            ((SELECT rootcx_system.orm_enabled('{app}')))"
            ),
        )
        .await?;
    }
    Ok(())
}

pub(crate) async fn apply(
    pool: &PgPool,
    app: &str,
    c: &Contract,
    change: Change,
) -> Result<Value, ApiError> {
    let m = c.manifest(app)?;
    let mut lock = cross_app::lock_app_lifecycle(pool, app).await?;
    let mut tx = lock.begin().await?;
    for sql in [
        "SET LOCAL lock_timeout='3s'",
        "SET LOCAL statement_timeout='15s'",
        "SET LOCAL search_path=pg_catalog",
    ] {
        exec(&mut tx, sql).await?;
    }
    if change.plan != c.hash(app, &change.digest, change.parent, change.id, change.actor) {
        return Err(ApiError::Conflict(
            "approval does not match the plan".into(),
        ));
    }
    if let Some(reviewer) = change.reviewer {
        let live:Option<Uuid>=sqlx::query_scalar(
            "SELECT id FROM rootcx_system.oci_deployments WHERE id=$1 AND app_id=$2 AND state='applying'
             AND expires_at>clock_timestamp() AND plan=$3 AND reviewer=$4 AND actor=$5 AND digest=$6
             AND contract=$7 AND parent IS NOT DISTINCT FROM $8 FOR UPDATE")
            .bind(change.id).bind(app).bind(&change.plan).bind(reviewer).bind(change.actor)
            .bind(&change.digest).bind(json!(c)).bind(change.parent).fetch_optional(&mut *tx).await?;
        if live.is_none()
            || reviewer == change.actor
            || [reviewer, change.actor].contains(&change.executor)
        {
            return Err(ApiError::Forbidden(
                "independent live approval and operator required".into(),
            ));
        }
        for (user, key) in [
            (change.actor, "admin:workloads.deploy"),
            (reviewer, "admin:workloads.approve"),
        ] {
            let allowed:bool=sqlx::query_scalar("SELECT EXISTS (SELECT FROM rootcx_system.users u
                WHERE u.id=$1 AND u.disabled_at IS NULL AND u.kind='human'
                AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
                AND (rootcx_system.has_permission(u.id,$2) OR rootcx_system.has_permission(u.id,$3)))")
                .bind(user).bind(key).bind(format!("{key}:{app}")).fetch_one(&mut *tx).await?;
            if !allowed {
                return Err(ApiError::Forbidden(
                    "deployment or approval authority revoked".into(),
                ));
            }
        }
    } else if change.digest != "local" || c.adoption.is_some() {
        return Err(ApiError::Forbidden("review required".into()));
    }
    let previous = revision(&mut tx, app).await?;
    if previous.as_ref().map(|(rev, _)| *rev) != change.parent {
        return Err(ApiError::Conflict("schema changed since review".into()));
    }
    let schema = q(app);
    let owner = q(&format!("gv_owner_{app}"));
    if let Some((_, old)) = &previous {
        c.extends(old)?;
        old.manifest(app)?;
        for name in old.tables.keys() {
            exec(
                &mut tx,
                &format!("LOCK TABLE {schema}.{} IN ACCESS EXCLUSIVE MODE", q(name)),
            )
            .await?;
        }
        verify(&mut tx, app, old).await?;
        cross_app::deactivate_installation_tx(
            &mut tx,
            app,
            Some(change.executor),
            "approved ORM revision",
        )
        .await?;
    } else {
        let occupied: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM rootcx_system.apps WHERE id=$1)
           OR EXISTS (SELECT FROM pg_namespace WHERE nspname=$1)",
        )
        .bind(app)
        .fetch_one(&mut *tx)
        .await?;
        if occupied {
            return Err(ApiError::Conflict(
                "existing application requires an explicit migration".into(),
            ));
        }
        exec(
            &mut tx,
            &format!("CREATE ROLE {owner} NOLOGIN NOINHERIT NOSUPERUSER NOBYPASSRLS"),
        )
        .await?;
        exec(
            &mut tx,
            &format!("CREATE SCHEMA {schema} AUTHORIZATION {owner}"),
        )
        .await?;
        check_owner(&mut tx, app).await?;
    }
    exec(&mut tx, &format!("SET LOCAL ROLE {owner}")).await?;
    for (name, t) in &c.tables {
        let table = format!("{schema}.{}", q(name));
        let old = previous.as_ref().and_then(|(_, c)| c.tables.get(name));
        if let Some(old) = old {
            for field in t.columns.iter().filter(|col| !old.columns.contains(col)) {
                let col = field.definition()?;
                exec(&mut tx, &format!("ALTER TABLE {table} ADD COLUMN {col}")).await?;
            }
        } else {
            exec(&mut tx, &t.create(&table)?).await?;
        }
        let existing = previous
            .as_ref()
            .and_then(|(_, p)| p.tables.get(name).map(|t| t.physical_indexes(name, p)))
            .unwrap_or_default();
        for index in t.physical_indexes(name, c).difference(&existing) {
            exec(&mut tx, &index.create(&table)).await?;
        }
    }
    // PostgreSQL validates new FKs with a join over both tables. An existing
    // parent's FORCE RLS can hide keys from the non-login schema owner.
    // The trusted Core validates the complete same-owner relationship while
    // holding the locks. Neither the app nor its owner receives extra grants.
    exec(&mut tx, "RESET ROLE").await?;
    for (name, t) in &c.tables {
        let table = format!("{schema}.{}", q(name));
        let old = previous.as_ref().and_then(|(_, c)| c.tables.get(name));
        for reference in &t.references {
            if old.is_none_or(|old| !old.references.contains(reference)) {
                exec(&mut tx, &reference.create(&schema, &table, t, c)).await?;
            }
        }
    }

    for name in c.tables.keys() {
        sqlx::query("SELECT rootcx_system.enable_tracking($1::regclass),rootcx_system.enable_hooks($1::regclass)")
            .bind(format!("{schema}.{}",q(name))).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO rootcx_system.orm_revisions(id,app_id,parent,actor,reviewer,executor,digest,plan,contract)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(change.id).bind(app).bind(change.parent).bind(change.actor).bind(change.reviewer)
        .bind(change.executor).bind(&change.digest).bind(&change.plan).bind(json!(c)).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO rootcx_system.orm_contracts(app_id,revision) VALUES($1,$2)
         ON CONFLICT(app_id) DO UPDATE SET revision=excluded.revision,enabled=false",
    )
    .bind(app)
    .bind(change.id)
    .execute(&mut *tx)
    .await?;
    manifest::register_app_tx(&mut tx, &m).await?;
    row_access::install_tx(&mut tx, &m).await?;
    rbac::register_permissions(&mut tx, &m).await?;
    cross_app::register_installation_tx(&mut tx, app).await?;
    tx.commit().await?;
    Ok(
        json!({"appId":app,"dataContract":m.data_contract,"collections":c.collections(),"revision":change.id}),
    )
}
