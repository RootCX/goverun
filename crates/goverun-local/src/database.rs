use crate::contract::{Contract, Entity, Projection, Tables, identifier};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{env, fmt::Write, time::Duration};
use tokio_postgres::{Client, Config, NoTls};

pub async fn connect(signed: bool) -> Result<Client> {
    // Construct the connection explicitly. The Compose operator is only for
    // the local database, never a developer URL or a company server.
    let url = env::var("LOCAL_DATABASE_URL").context("Run the local Compose operator.")?;
    let password = url
        .strip_prefix("postgres://goverun:")
        .and_then(|s| s.strip_suffix("@postgres:5432/goverun"))
        .context("Invalid local database.")?;
    ensure!(
        if signed {
            credential(password)
        } else {
            password == "local" && env::var("GOVERUN_TEST_FIXTURES").as_deref() == Ok("1")
        },
        "Use the authenticated CLI."
    );
    let (client, connection) = Config::new()
        .user("goverun")
        .password(password)
        .host("postgres")
        .port(5432)
        .dbname("goverun")
        .connect_timeout(Duration::from_secs(10))
        .connect(NoTls)
        .await
        .context("Start the server with ./goverun up.")?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok(client)
}

fn credential(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

pub async fn close(db: &mut Client, app: &str) -> Result<()> {
    let role = identifier(&format!("pool_{app}"), false)?;
    let tx = db.transaction().await?;
    tx.execute(
        "UPDATE rootcx_system.orm_contracts SET enabled=false WHERE app_id=$1",
        &[&app],
    )
    .await?;
    tx.execute("DELETE FROM pooled.workloads WHERE installation IN (SELECT id FROM rootcx_system.app_installations WHERE app_id=$1)",&[&app]).await?;
    tx.batch_execute(&format!("DO $$ BEGIN
      IF EXISTS (SELECT FROM pg_roles WHERE rolname='pool_{app}' AND shobj_description(oid,'pg_authid')='Goverun local app') THEN
        ALTER ROLE {role} NOLOGIN;
      END IF;
    END $$;")).await?;
    tx.commit().await?;
    db.query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity JOIN pg_roles ON usesysid=oid
        WHERE usename=$1 AND shobj_description(oid,'pg_authid')='Goverun local app'",
        &[&format!("pool_{app}")],
    )
    .await?;
    Ok(())
}

pub struct Policy {
    pub plan: String,
    pub tables: Tables,
}

pub async fn policy(db: &Client, app: &str) -> Result<Option<Policy>> {
    db.query_opt(
        "SELECT r.plan, r.contract->'tables' AS tables
      FROM rootcx_system.orm_contracts c JOIN rootcx_system.orm_revisions r ON r.id=c.revision
      WHERE c.app_id=$1 AND c.enabled AND r.digest='local'",
        &[&app],
    )
    .await?
    .map(|row| {
        Ok(Policy {
            plan: row.try_get(0)?,
            tables: serde_json::from_value(row.try_get(1)?)?,
        })
    })
    .transpose()
}

fn grants(
    schema: &str,
    role: &str,
    entity: &Entity,
    approved: Option<&Projection>,
) -> Result<String> {
    let table = format!("{schema}.{}", identifier(&entity.entity_name, false)?);
    let fields = || {
        entity.fields.iter().filter(|f| {
            f.sensitive != Some(true)
                && !matches!(f.name.as_str(), "id" | "created_at" | "updated_at")
        })
    };
    let (selected, inserted, editable, delete) = if let Some(rule) = approved {
        let protected = rule.protected_read == Some(true);
        if protected
            || rule.scope.as_deref() == Some("shared")
            || rule.owner.as_deref() == Some("id")
        {
            ensure!(
                rule.insert.is_empty() && rule.update.is_empty() && !rule.delete,
                "Expected a read-only projection."
            );
        }
        if protected {
            return Ok(format!("DROP POLICY IF EXISTS goverun_ticket ON {table};
                CREATE POLICY goverun_ticket ON {table} AS RESTRICTIVE TO {role} USING (false) WITH CHECK (false);\n"));
        }
        let names = |items: &[String]| -> Result<String> {
            Ok(items
                .iter()
                .map(|name| identifier(name, rule.scope.is_some()))
                .collect::<Result<Vec<_>>>()?
                .join(","))
        };
        (
            names(&rule.select)?,
            names(&rule.insert)?,
            names(&rule.update)?,
            rule.delete,
        )
    } else {
        let columns = fields()
            .map(|f| identifier(&f.name, false))
            .collect::<Result<Vec<_>>>()?;
        let editable = fields()
            .filter(|f| f.owner != Some(true))
            .map(|f| identifier(&f.name, false))
            .collect::<Result<Vec<_>>>()?;
        let selected = std::iter::once("\"id\"")
            .chain(columns.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(",");
        (selected, columns.join(","), editable.join(","), false)
    };
    ensure!(!selected.is_empty(), "Missing readable columns.");
    let mut sql = format!(
        include_str!("projection.sql"),
        table = table,
        role = role,
        selected = selected
    );
    if !inserted.is_empty() {
        writeln!(sql, "GRANT INSERT ({inserted}) ON {table} TO {role};")?
    }
    if delete {
        writeln!(sql, "GRANT DELETE ON {table} TO {role};")?
    }
    if !editable.is_empty() {
        writeln!(sql, "GRANT UPDATE ({editable}) ON {table} TO {role};")?
    }
    Ok(sql)
}

// Role DDL cannot bind parameters. Only canonical quoted identifiers, a
// fixed-length hex secret and the parsed revision may enter the templates.
fn provisioning(contract: &Contract, secret: &str) -> Result<String> {
    let app = &contract.app_id;
    ensure!(credential(secret), "Invalid connector credential.");
    let schema = identifier(app, false)?;
    let role = identifier(&format!("pool_{app}"), false)?;
    let mut sql = format!(
        include_str!("role.sql"),
        app = app,
        role = role,
        schema = schema,
        secret = secret
    );
    for entity in &contract.data_contract {
        let approved = contract
            .collections
            .iter()
            .find(|r| r.entity == entity.entity_name);
        ensure!(
            contract.revision.is_none() || approved.is_some(),
            "Missing approved projection."
        );
        sql.push_str(&grants(&schema, &role, entity, approved)?);
    }
    if let Some(revision) = &contract.revision {
        let revision = uuid::Uuid::parse_str(revision).context("Invalid revision.")?;
        sql.push_str(&format!(
            include_str!("enable.sql"),
            role = role,
            app = app,
            revision = revision
        ));
    }
    Ok(sql)
}

pub async fn provision(db: &mut Client, c: &Contract, secret: &str) -> Result<()> {
    let tx = db.transaction().await?;
    if !c.data_contract.is_empty() {
        tx.batch_execute(&provisioning(c,secret)?).await.context("Cannot apply the local database policy. Check the managed role, row policies and revision.")?;
    }
    tx.execute(
        "INSERT INTO pooled.workloads(installation,address)
      SELECT id,'127.0.0.1'::inet FROM rootcx_system.app_installations WHERE app_id=$1 AND active
      ON CONFLICT(installation) DO NOTHING",
        &[&c.app_id],
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn audit(db: &Client, app: &str) -> Result<()> {
    for r in db.query("SELECT row_to_json(rev) FROM (SELECT to_char(r.applied_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') AS applied_at,
        r.id, r.plan, r.actor, r.reviewer, r.executor, coalesce(c.enabled,false) AS active FROM rootcx_system.orm_revisions r
        LEFT JOIN rootcx_system.orm_contracts c ON c.revision=r.id WHERE r.app_id=$1 ORDER BY r.applied_at DESC LIMIT 10) rev",&[&app]).await?{
        println!("Schema {}",r.try_get::<_,Value>(0)?)
    }
    for r in db.query("SELECT concat_ws(' ',to_char(a.started_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'),
        coalesce(u.email,'anonymous'),a.verb,coalesce(a.status::text,'-'),coalesce(a.outcome::text,'open'),a.trace)
        FROM pooled.http_audit a LEFT JOIN rootcx_system.users u ON a.actor=u.id
        WHERE a.route='web' AND a.source_app=$1 ORDER BY a.started_at DESC LIMIT 20",&[&app]).await?{
        println!("{}",r.try_get::<_,String>(0)?)
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn managed_roles_are_reset_before_grant_and_revision_activation() {
        let mut c:Contract=serde_json::from_value(json!({"appId":"shop","revision":"00000000-0000-0000-0000-000000000001",
            "dataContract":[{"entityName":"orders","fields":[]}],
            "collections":[{"entity":"orders","scope":"mapped","select":["id","fullName"],"insert":[],"update":[],"delete":false}]})).unwrap();
        let secret = "a".repeat(64);
        let sql = provisioning(&c, &secret).unwrap();
        assert!(sql.find("REVOKE ALL").unwrap() < sql.find("GRANT SELECT").unwrap());
        assert!(sql.find("GRANT SELECT").unwrap() < sql.find("SET enabled=true").unwrap());
        assert!(sql.contains("relforcerowsecurity") && sql.contains("\"fullName\""));
        assert!(!sql.contains("GRANT UPDATE"));
        c.collections[0].protected_read = Some(true);
        let sql = provisioning(&c, &secret).unwrap();
        assert!(sql.contains("USING (false)") && !sql.contains("GRANT SELECT"));
        c.collections[0].delete = true;
        assert!(provisioning(&c, &secret).is_err());
        c.collections.clear();
        assert!(provisioning(&c, &secret).is_err());
    }

    #[test]
    fn manifest_grants_exclude_sensitive_and_noneditable_columns() {
        let (c,_)=crate::contract::manifest("test",br#"{"dataContract":[{"entityName":"items","fields":[
          {"name":"mine","type":"uuid","owner":true},{"name":"hidden","type":"text","sensitive":true},{"name":"title","type":"text"}]}]}"#).unwrap();
        let sql = provisioning(&c, &"f".repeat(64)).unwrap();
        assert!(sql.contains("GRANT UPDATE (\"title\")") && !sql.contains("hidden"));
        assert!(provisioning(&c, &"'".repeat(64)).is_err());
        assert!(identifier("not a column", true).is_err());
    }
}
