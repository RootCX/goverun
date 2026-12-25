//! All operator SQL goes to psql on stdin. The approval is claimed once.
//! Enabling a revision and recording its deployment share a transaction.
use super::{
    Tenant,
    package::{Package, app_name},
};
use crate::api::hash;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    fmt::Write,
    net::IpAddr,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const SQL_TIMEOUT: u64 = 90;

pub(super) fn digest(image: &str) -> Result<&str> {
    image
        .rsplit_once('@')
        .map(|(_, d)| d)
        .filter(|s| s.strip_prefix("sha256:").is_some_and(hash))
        .context("The operator must approve an immutable image.")
}

fn decision(app: &str, image: &str, id: Uuid, require_build: bool) -> Result<String> {
    ensure!(app_name(app), "Invalid application.");
    let digest = digest(image)?;
    Ok(format!(
        include_str!("sql/claim.sql"),
        app = app,
        digest = digest,
        id = id,
        require_build = require_build
    ))
}

pub(super) fn claim(t: &Tenant, package: &Package, id: Uuid, require_build: bool) -> Result<()> {
    let query = decision(&package.app, &package.workload.image, id, require_build)?;
    let result = t.sql(&query, SQL_TIMEOUT)?;
    let denied = "Deployment unavailable, denied, expired or awaiting review.";
    let (returned, state) = result.split_once('|').context(denied)?;
    ensure!(
        Uuid::parse_str(returned).ok() == Some(id)
            && matches!(state, "denied" | "expired" | "applying"),
        "Unexpected deployment decision."
    );
    println!("{id} {state}");
    ensure!(state == "applying", "{denied}");
    Ok(())
}

pub(super) fn fail(t: &Tenant, id: Uuid) -> Result<()> {
    let row = t.sql(
        &format!(
            "UPDATE rootcx_system.oci_deployments SET state='failed', finished_at=clock_timestamp()
        WHERE id='{id}' AND state='applying' RETURNING id;"
        ),
        SQL_TIMEOUT,
    )?;
    ensure!(
        Uuid::parse_str(&row).ok() == Some(id),
        "Check the operator journal before retrying."
    );
    println!("{id} failed");
    Ok(())
}

pub(super) fn wait_for_image(t: &Tenant, id: Uuid) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(180);
    let query = format!(include_str!("sql/wait_for_image.sql"), id = id);
    loop {
        let state = t.sql(&query, 30)?;
        match state.as_str() {
            "ready" => return Ok(()),
            "wait" if Instant::now() < deadline => thread::sleep(Duration::from_secs(2)),
            _ => bail!("Release denied or staged image unavailable."),
        }
    }
}

pub(super) fn reviewed(t: &Tenant, id: Uuid) -> Result<bool> {
    match t
        .sql(
            &format!(
                "SELECT contract IS NOT NULL FROM rootcx_system.oci_deployments WHERE id='{id}'"
            ),
            30,
        )?
        .as_str()
    {
        "t" => Ok(true),
        "f" => Ok(false),
        _ => bail!("Cannot verify the approved revision."),
    }
}

pub(super) fn require_unmanaged(t: &Tenant, app: &str) -> Result<()> {
    ensure!(app_name(app), "Invalid application.");
    ensure!(
        t.sql(
            &format!("SELECT EXISTS(SELECT FROM rootcx_system.orm_contracts WHERE app_id='{app}')"),
            30
        )? == "f",
        "A reviewed schema is required."
    );
    Ok(())
}

pub(super) fn close_access(t: &Tenant, app: &str, revoke: bool) -> Result<()> {
    ensure!(app_name(app), "Invalid application.");
    if revoke {
        t.sql(&format!("UPDATE rootcx_system.oci_deployments SET state='denied',finished_at=clock_timestamp()
            WHERE app_id='{app}' AND state IN ('pending','applying');"),SQL_TIMEOUT)?;
    }
    t.sql(
        &format!(
            include_str!("sql/close_access.sql"),
            login = format_args!("pool_{app}"),
            app = app
        ),
        SQL_TIMEOUT,
    )?;
    Ok(())
}

fn columns(names: &[String]) -> String {
    names
        .iter()
        .map(|n| format!("\"{n}\""))
        .collect::<Vec<_>>()
        .join(",")
}

fn activation(
    package: &Package,
    secret: Option<&str>,
    address: IpAddr,
    revision: bool,
    request: Option<Uuid>,
) -> Result<String> {
    let app = &package.app;
    let gate = request
        .map(|id| format!(include_str!("sql/final_gate.sql"), id = id, app = app))
        .unwrap_or_default();
    if package.grants.is_empty() {
        ensure!(
            package.policy.is_none() && !revision,
            "HTTP-only workloads do not receive direct API credentials."
        );
        let deployment = request
            .map(|id| format!("'{id}'::uuid"))
            .unwrap_or_else(|| "NULL::uuid".into());
        return Ok(format!(
            include_str!("sql/http.sql"),
            deployment = deployment,
            address = address,
            app = app,
            gate = gate
        ));
    }
    let login = format!("pool_{app}");
    let secret = secret
        .filter(|s| hash(s))
        .context("Invalid gateway credential.")?;
    let mut sql = format!(
        include_str!("sql/role.sql"),
        app = app,
        login = login,
        address = address,
        secret = secret
    );
    let scope = if revision {
        ensure!(
            package.workload.callbacks.is_empty(),
            "ORM revisions do not expose native callbacks."
        );
        "(SELECT pooled.target()) IS NULL"
    } else {
        "((SELECT pooled.target()) IS NULL OR id=(SELECT pooled.target()))"
    };
    for (entity, grant) in &package.grants {
        let tab = format!("\"{app}\".\"{entity}\"");
        if grant.select.is_empty() {
            ensure!(
                revision && grant.insert.is_empty() && grant.update.is_empty() && !grant.delete,
                "Invalid protected projection."
            );
            writeln!(
                sql,
                "CREATE POLICY rootcx_native_request ON {tab} AS RESTRICTIVE TO \"{login}\" USING (false) WITH CHECK (false);"
            )?;
            continue;
        }
        write!(
            sql,
            include_str!("sql/select.sql"),
            tab = tab,
            login = login,
            scope = scope,
            columns = columns(&grant.select)
        )?;
        if !grant.insert.is_empty() {
            writeln!(sql,"GRANT INSERT ({}) ON {tab} TO \"{login}\";
                CREATE POLICY rootcx_native_insert ON {tab} AS RESTRICTIVE FOR INSERT TO \"{login}\" WITH CHECK ((SELECT pooled.target()) IS NULL);",columns(&grant.insert))?;
        }
        if grant.delete {
            writeln!(sql,"GRANT DELETE ON {tab} TO \"{login}\";
                CREATE POLICY rootcx_native_delete ON {tab} AS RESTRICTIVE FOR DELETE TO \"{login}\" USING ((SELECT pooled.target()) IS NULL);")?;
        }
        if !grant.update.is_empty() {
            write!(
                sql,
                include_str!("sql/update.sql"),
                tab = tab,
                login = login,
                columns = columns(&grant.update)
            )?;
        }
    }
    if let Some(policy) = &package.policy {
        write!(
            sql,
            include_str!("sql/direct.sql"),
            encoded = STANDARD.encode(serde_json::to_vec(policy)?),
            app = app
        )?;
    }
    for callback in &package.workload.callbacks {
        write!(
            sql,
            include_str!("sql/callback.sql"),
            app = app,
            method = callback.method,
            entity = callback.entity,
            field = callback.field
        )?;
    }
    if revision {
        let id = request.context("Missing deployment ID.")?;
        write!(
            sql,
            include_str!("sql/revision.sql"),
            app = app,
            login = login,
            revision = id
        )?;
    }
    sql.push_str(&gate);
    sql.push_str("COMMIT;");
    Ok(sql)
}

pub(super) fn activate(
    t: &Tenant,
    package: &Package,
    secret: Option<&str>,
    address: IpAddr,
    revision: bool,
    request: Option<Uuid>,
) -> Result<()> {
    let query = activation(package, secret, address, revision, request)?;
    let result = t.sql(&query, SQL_TIMEOUT)?;
    ensure!(
        !package.grants.is_empty() || !result.is_empty(),
        "Active installation required."
    );
    Ok(())
}

#[cfg(test)]
#[path = "database_tests.rs"]
mod tests;
