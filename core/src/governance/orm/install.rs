use super::{Contract, invalid};
use crate::{
    RuntimeError,
    api_error::ApiError,
    extensions::rbac,
    governance::{cross_app, row_access},
    manifest::{self, quote_ident as q, quote_literal as lit},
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
      ALTER TABLE rootcx_system.orm_contracts ADD COLUMN IF NOT EXISTS profile_table text;
      CREATE TABLE IF NOT EXISTS rootcx_system.orm_profile_holds (
        app_id text NOT NULL REFERENCES rootcx_system.orm_contracts(app_id) ON DELETE CASCADE,
        user_id uuid NOT NULL REFERENCES rootcx_system.users(id) ON DELETE CASCADE,
        customer_id bigint NOT NULL CHECK(customer_id>0),
        PRIMARY KEY(app_id,user_id), UNIQUE(app_id,customer_id));
      REVOKE ALL ON TABLE rootcx_system.orm_profile_holds FROM PUBLIC;
      CREATE TABLE IF NOT EXISTS rootcx_system.orm_identities (
        app_id text NOT NULL REFERENCES rootcx_system.orm_contracts(app_id) ON DELETE CASCADE,
        user_id uuid NOT NULL REFERENCES rootcx_system.users(id) ON DELETE CASCADE,
        customer_id bigint NOT NULL CHECK(customer_id>0),
        PRIMARY KEY(app_id,user_id), UNIQUE(app_id,customer_id));
      REVOKE ALL ON TABLE rootcx_system.orm_identities FROM PUBLIC;
      CREATE OR REPLACE FUNCTION rootcx_system.orm_customer_id(target text)
        RETURNS bigint LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
        BEGIN
          IF target IS DISTINCT FROM nullif(current_setting('rootcx.app_id',true),'') THEN
            RETURN NULL;
          END IF;
          IF session_user = 'rootcx_app_executor' THEN
            -- Only Core's delegated MCP read sets this local marker, after
            -- locking the identity. Ordinary executor calls stay closed.
            IF current_setting('rootcx.is_delegated',true) IS DISTINCT FROM '1'
               OR current_setting('rootcx.mcp_mapping',true) IS DISTINCT FROM
                  target || ':' || current_setting('rootcx.user_id',true) THEN
              RETURN NULL;
            END IF;
          ELSIF session_user <> current_user THEN
            IF session_user <> 'pool_' || target OR pooled.live() IS NOT TRUE THEN
              RETURN NULL;
            END IF;
          END IF;
          RETURN (SELECT m.customer_id FROM rootcx_system.orm_identities m
            JOIN rootcx_system.orm_contracts c ON c.app_id=m.app_id AND c.enabled
            JOIN rootcx_system.users u ON u.id=m.user_id AND u.kind='human' AND u.disabled_at IS NULL
            WHERE m.app_id=target AND m.user_id=nullif(current_setting('rootcx.user_id',true),'')::uuid
              AND rootcx_system.has_permission(u.id,'app:'||target||':invoke'));
        END $$;
      REVOKE ALL ON FUNCTION rootcx_system.orm_customer_id(text) FROM PUBLIC;
      CREATE TABLE IF NOT EXISTS rootcx_system.orm_imports (
        app_id text NOT NULL, revision uuid PRIMARY KEY, actor uuid NOT NULL, trace uuid UNIQUE NOT NULL,
        sha256 text NOT NULL, imported_at timestamptz NOT NULL DEFAULT clock_timestamp(),
        UNIQUE (app_id,sha256), FOREIGN KEY(app_id,revision) REFERENCES rootcx_system.orm_revisions(app_id,id));
      CREATE OR REPLACE FUNCTION rootcx_system.orm_enabled(target text)
        RETURNS boolean LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
          SELECT EXISTS (SELECT FROM rootcx_system.orm_contracts WHERE app_id=target AND enabled)
        $$;
      REVOKE ALL ON FUNCTION rootcx_system.orm_enabled(text) FROM PUBLIC;
      DO $$ BEGIN
        IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname='goverun_protected_reader') THEN
           CREATE ROLE goverun_protected_reader NOLOGIN NOINHERIT NOSUPERUSER NOBYPASSRLS;
           COMMENT ON ROLE goverun_protected_reader IS 'Goverun protected projection';
        END IF;
        IF NOT EXISTS (SELECT FROM pg_roles r WHERE rolname='goverun_protected_reader'
           AND NOT (rolcanlogin OR rolinherit OR rolsuper OR rolbypassrls OR rolcreaterole OR rolcreatedb OR rolreplication)
           AND NOT EXISTS (SELECT FROM pg_auth_members WHERE roleid=r.oid OR member=r.oid)
           AND shobj_description(r.oid,'pg_authid')='Goverun protected projection')
        THEN RAISE EXCEPTION 'unexpected governed reader role'; END IF;
      END $$;")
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
    pub executor_expires_at: i64,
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
        (SELECT jsonb_object_agg(a.attname,jsonb_build_array(
            CASE WHEN t.typtype='e' AND t.typnamespace=n.oid THEN jsonb_build_array('enum',t.typname)
            ELSE to_jsonb(format_type(a.atttypid,a.atttypmod)) END,
            a.attnotnull,CASE WHEN a.attgenerated<>'' THEN 'unexpected'
            WHEN a.attidentity='a' THEN 'identity' WHEN a.attidentity<>'' THEN 'unexpected'
            WHEN t.typtype='e' AND d.oid IS NOT NULL THEN coalesce((SELECT e.enumlabel::text
              FROM pg_catalog.pg_enum e WHERE e.enumtypid=t.oid AND pg_get_expr(d.adbin,d.adrelid)=
                format('%L::%s',e.enumlabel,t.oid::regtype)),'!unexpected')
            ELSE pg_get_expr(d.adbin,d.adrelid) END))
         FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_type t ON t.oid=a.atttypid
         LEFT JOIN pg_catalog.pg_attrdef d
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
    let actual_enums: Value = sqlx::query_scalar("SELECT coalesce(jsonb_object_agg(t.typname,
        (SELECT jsonb_agg(e.enumlabel ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid=t.oid)),'{}')
        FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace WHERE n.nspname=$1 AND t.typtype='e'")
        .bind(app).fetch_one(&mut *conn).await.map_err(RuntimeError::Schema)?;
    let mut expected = json!({});
    for (name, t) in &contract.tables {
        let mut columns = json!({});
        for col in &t.columns {
            columns[&col.name] = col.catalog();
        }

        for key in ["created_at", "updated_at"] {
            if columns.get(key).is_none() {
                columns[key] = json!(["timestamp with time zone", true, "now()"]);
            }
        }
        expected[name] = columns;
    }
    let mut checks = json!({});
    let mut keys = Vec::new();
    for (name, t) in &contract.tables {
        keys.push(format!("{name}:p:id"));
        for col in &t.columns {
            if let Some(expr) = col.check_expression("%I") {
                checks[name][&col.name] = json!(expr);
                keys.push(format!("{name}:c:{}", col.name));
            }
        }
        for i in t.physical_indexes(name, contract) {
            keys.push(format!(
                "{name}:{}:{}",
                if i.unique { "u" } else { "i" },
                i.columns.join(",")
            ));
        }
        for r in &t.references {
            keys.push(r.key(name, t, contract));
        }
    }
    let actual_keys: Vec<String> = sqlx::query_scalar(include_str!("keys.sql"))
        .bind(app)
        .bind(checks)
        .fetch_all(&mut *conn)
        .await
        .map_err(RuntimeError::Schema)?;
    keys.sort();
    if bad || expected != actual || keys != actual_keys || json!(contract.enums()?) != actual_enums
    {
        return Err(invalid("deployed catalog diverges from governance history"));
    }
    Ok(())
}

// RLS is not a column ACL. Restrict the executor used by the Core itself
// as well as the app connector. Replay this ceiling on every Core restart.
pub(crate) async fn projection(
    conn: &mut PgConnection,
    manifest: &rootcx_types::AppManifest,
    tables: &[String],
) -> Result<Option<Contract>, RuntimeError> {
    let app = manifest.app_id.as_str();
    let Some((_, contract)) = revision(conn, app).await? else {
        return Ok(None);
    };
    let approved = contract.manifest(app)?;
    if json!(approved.data_contract) != json!(manifest.data_contract) {
        return Err(invalid(
            "row access projection diverges from governance history",
        ));
    }
    verify(conn, app, &contract).await?;
    exec(
        conn,
        "GRANT EXECUTE ON FUNCTION rootcx_system.orm_enabled(text),rootcx_system.orm_customer_id(text) TO rootcx_app_executor",
    )
    .await?;
    if tables.iter().any(|name| contract.protected_read(name)) {
        exec(
            conn,
            &format!(
                "GRANT USAGE ON SCHEMA rootcx_system, {} TO goverun_protected_reader",
                q(app)
            ),
        )
        .await?;
        exec(conn,"GRANT EXECUTE ON FUNCTION rootcx_system.orm_enabled(text),rootcx_system.orm_customer_id(text),
            rootcx_system.check_access(text),rootcx_system.check_cross_app_access(text),
            rootcx_system.check_publication_access(text),rootcx_system.check_approved_action_access(text)
            TO goverun_protected_reader").await?;
    }
    for name in tables {
        let t = contract
            .tables
            .get(name)
            .ok_or_else(|| invalid("unknown table"))?;
        let tab = format!("{}.{}", q(app), q(name));
        for policy in t.policies(app, name)? {
            exec(conn, &policy).await?;
        }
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
            &format!("REVOKE ALL PRIVILEGES ON {tab} FROM PUBLIC, rootcx_app_executor, goverun_protected_reader"),
        )
        .await?;
        exec(
            conn,
            &format!("REVOKE ALL PRIVILEGES ({all}) ON {tab} FROM PUBLIC, rootcx_app_executor, goverun_protected_reader"),
        )
        .await?;
        let reader = if contract.protected_read(name) {
            "goverun_protected_reader"
        } else {
            "rootcx_app_executor"
        };
        for (verb, cols, role) in [
            ("SELECT", &t.readable(), reader),
            ("INSERT", &t.insert, "rootcx_app_executor"),
            ("UPDATE", &t.update, "rootcx_app_executor"),
        ] {
            if !cols.is_empty() {
                let fields = cols.iter().map(|c| q(c)).collect::<Vec<_>>().join(",");
                exec(conn, &format!("GRANT {verb} ({fields}) ON {tab} TO {role}")).await?;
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
    Ok(Some(contract))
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
    crate::governance::audit::set_context(&mut tx, Some(change.executor), None, "").await?;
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
        let live: Option<Uuid> = sqlx::query_scalar(
            "UPDATE rootcx_system.oci_deployments SET expires_at=least(expires_at,to_timestamp($9))
             WHERE id=$1 AND app_id=$2 AND state='applying' AND to_timestamp($9)>clock_timestamp()
             AND expires_at>clock_timestamp() AND plan=$3 AND reviewer=$4 AND actor=$5 AND digest=$6
             AND contract=$7 AND parent IS NOT DISTINCT FROM $8 RETURNING id",
        )
        .bind(change.id)
        .bind(app)
        .bind(&change.plan)
        .bind(reviewer)
        .bind(change.actor)
        .bind(&change.digest)
        .bind(json!(c))
        .bind(change.parent)
        .bind(change.executor_expires_at as f64)
        .fetch_optional(&mut *tx)
        .await?;
        if live.is_none()
            || reviewer == change.actor
            || [reviewer, change.actor].contains(&change.executor)
        {
            return Err(ApiError::Forbidden(
                "independent live approval and operator required".into(),
            ));
        }
        check_authority(&mut tx, &change).await?;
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
        // Adding a table with a narrower integer type must not strand existing
        // identities (including the administrator's ability to unlink them).
        let largest: Option<i64> = sqlx::query_scalar(
            "SELECT max(customer_id) FROM rootcx_system.orm_identities WHERE app_id=$1",
        )
        .bind(app)
        .fetch_one(&mut *tx)
        .await?;
        if largest.is_some_and(|id| !c.accepts_customer_id(id)) {
            return Err(ApiError::Conflict(
                "existing identity cannot fit the proposed customer key".into(),
            ));
        }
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
    let existing_enums = previous
        .as_ref()
        .map(|(_, old)| old.enums())
        .transpose()?
        .unwrap_or_default();
    for (name, labels) in c.enums()? {
        if !existing_enums.contains_key(name) {
            let values = labels.iter().map(|v| lit(v)).collect::<Vec<_>>().join(",");
            exec(
                &mut tx,
                &format!("CREATE TYPE {schema}.{} AS ENUM ({values})", q(name)),
            )
            .await?;
        }
    }
    for (name, t) in &c.tables {
        let table = format!("{schema}.{}", q(name));
        let old = previous.as_ref().and_then(|(_, c)| c.tables.get(name));
        if let Some(old) = old {
            for field in t.columns.iter().filter(|col| !old.columns.contains(col)) {
                let col = field.definition(&schema)?;
                exec(&mut tx, &format!("ALTER TABLE {table} ADD COLUMN {col}")).await?;
            }
        } else {
            exec(&mut tx, &t.create(&schema, &table)?).await?;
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

    // Generic hook delivery runs as the definer and cannot enforce the native
    // contract's mandatory ownership ceiling. Never publish those row payloads.
    let tracking = if c.version == 2 {
        "SELECT rootcx_system.enable_tracking($1::regclass),rootcx_system.disable_hooks($1::regclass)"
    } else {
        "SELECT rootcx_system.enable_tracking($1::regclass),rootcx_system.enable_hooks($1::regclass)"
    };
    for name in c.tables.keys() {
        sqlx::query(tracking)
            .bind(format!("{schema}.{}", q(name)))
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO rootcx_system.orm_revisions(id,app_id,parent,actor,reviewer,executor,digest,plan,contract)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
        .bind(change.id).bind(app).bind(change.parent).bind(change.actor).bind(change.reviewer)
        .bind(change.executor).bind(&change.digest).bind(&change.plan).bind(json!(c)).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO rootcx_system.orm_contracts(app_id,revision,profile_table) VALUES($1,$2,$3)
         ON CONFLICT(app_id) DO UPDATE SET revision=excluded.revision,
             profile_table=excluded.profile_table,enabled=false",
    )
    .bind(app)
    .bind(change.id)
    .bind(c.profile().map(|(name, _)| name))
    .execute(&mut *tx)
    .await?;
    manifest::register_app_tx(&mut tx, &m).await?;
    row_access::install_tx(&mut tx, &m).await?;
    // Mint .own keys without passing integer or parent ownership to the
    // generic UUID resolver, which cannot interpret either.
    let mut permissions = m.clone();
    for entity in &mut permissions.data_contract {
        let owner = &c.tables[&entity.entity_name].owner;
        if let Some(field) = entity.fields.iter_mut().find(|f| f.name == *owner) {
            field.owner = true;
        }
    }
    rbac::register_permissions(&mut tx, &permissions).await?;
    cross_app::register_installation_tx(&mut tx, app).await?;
    if change.reviewer.is_some() {
        check_authority(&mut tx, &change).await?;
    }
    tx.commit().await?;
    Ok(
        json!({"appId":app,"dataContract":m.data_contract,"collections":c.collections(),"revision":change.id}),
    )
}

// DDL can wait for active queries. Check again immediately before commit so a
// revocation or expiry during those waits rolls back the complete revision.
async fn check_authority(conn: &mut PgConnection, change: &Change) -> Result<(), ApiError> {
    let allowed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM rootcx_system.oci_deployments d
         WHERE d.id=$1 AND d.expires_at>clock_timestamp()
           AND (NOT jsonb_path_exists(d.contract,'$.tables.*.provision')
                OR rootcx_system.has_permission(d.reviewer,'admin:workloads.identities')
                OR rootcx_system.has_permission(d.reviewer,'admin:workloads.identities:'||d.app_id))
           AND NOT EXISTS (
           SELECT FROM (VALUES(d.actor,'admin:workloads.deploy'),(d.reviewer,'admin:workloads.approve'),
             ($2::uuid,'*')) p(uid,perm)
           WHERE NOT EXISTS (SELECT FROM rootcx_system.users u
             WHERE u.id=p.uid AND u.disabled_at IS NULL AND u.kind='human' AND NOT u.is_system
               AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
               AND (rootcx_system.has_permission(u.id,p.perm)
                 OR (p.perm<>'*' AND rootcx_system.has_permission(u.id,p.perm||':'||d.app_id))))))",
    )
    .bind(change.id)
    .bind(change.executor)
    .fetch_one(conn)
    .await?;
    if !allowed {
        return Err(ApiError::Forbidden(
            "deployment expired or authority withdrawn".into(),
        ));
    }
    Ok(())
}
