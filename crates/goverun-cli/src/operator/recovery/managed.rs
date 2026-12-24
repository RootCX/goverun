//! Restore only into a fresh, stateless tenant. Create fixed role attributes,
//! rotate login credentials locally and leave Core and scheduling suspended.
use super::{
    Operations, cms,
    restore::{App, Source},
    snapshot::{check_roles, setting},
};
use crate::{platform::random, project::identifier};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::fmt::Write;

fn roles(meta: &Value) -> Result<String> {
    check_roles(&meta["pool_roles"], &meta["apps"])?;
    let mut sql = String::from(
        "BEGIN;
        CREATE ROLE rootcx_app_executor NOLOGIN NOINHERIT NOBYPASSRLS;
        CREATE ROLE goverun_protected_reader NOLOGIN NOINHERIT NOSUPERUSER NOBYPASSRLS;
        COMMENT ON ROLE goverun_protected_reader IS 'Goverun protected projection';\n",
    );
    if let Some(items) = meta.get("orm_apps") {
        for item in items.as_array().context("Invalid ORM inventory.")? {
            let id = item
                .as_str()
                .filter(|s| s.len() <= 31 && identifier(s))
                .context("Unexpected ORM schema.")?;
            writeln!(
                sql,
                "CREATE ROLE \"gv_owner_{id}\" NOLOGIN NOSUPERUSER NOINHERIT NOBYPASSRLS;"
            )?;
        }
    }
    for name in meta["pool_roles"]
        .as_object()
        .context("Missing pool roles.")?
        .keys()
    {
        writeln!(
            sql,
            "CREATE ROLE \"{name}\" NOLOGIN NOSUPERUSER NOINHERIT NOBYPASSRLS;
            COMMENT ON ROLE \"{name}\" IS 'RootCX native workload';"
        )?;
    }
    sql.push_str("COMMIT;");
    Ok(sql)
}

impl Operations<'_> {
    pub(super) fn restore_managed(
        &self,
        source: &Source<'_>,
        meta: &Value,
        apps: &[App],
    ) -> Result<()> {
        let grants = roles(meta)?;
        let master = meta["master"]
            .as_str()
            .filter(|v| !v.is_empty() && STANDARD.decode(v).is_ok())
            .context("Missing Core master key.")?;
        let clear = source.read("database", &meta["database_sha256"])?;
        ensure!(
            self.sql("SHOW cron.launch_active_jobs", 45)? == "off",
            "Disable scheduled jobs before recovery."
        );
        ensure!(
            self.sql(
                "SELECT count(*) FROM pg_namespace WHERE nspname NOT LIKE 'pg_%'
            AND nspname NOT IN ('information_schema','public')",
                45
            )? == "0"
                && self.sql(
                    "SELECT count(*) FROM pg_class WHERE relnamespace='public'::regnamespace",
                    45
                )? == "0",
            "Refusing to restore over an existing database."
        );
        let mut users = String::new();
        let mut access = String::new();
        for app in apps {
            if setting(&app.config, "sqlAccess", true)? {
                let name = format!("pool_{}", app.id);
                let key = hex::encode(random::<32>()?);
                writeln!(users, "\"{name}\" \"{key}\"")?;
                writeln!(access, "ALTER ROLE \"{name}\" LOGIN PASSWORD '{key}';")?;
            }
        }
        self.sql(&grants, 90)?;
        let mut restore = self.primary("pg_restore")?;
        restore.args(["--single-transaction", "--exit-on-error"]);
        cms::restore(restore, clear)?;
        self.t
            .patch_secret("core-keys", &json!({"data":{"master":master}}))?;
        self.t.patch_secret(
            "rootcx-pool-users",
            &json!({"data":{"users":STANDARD.encode(users)}}),
        )?;
        self.activate(source, apps, &access)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn managed_roles_are_inactive_until_rebound() {
        let mut meta = json!({"pool_roles":{"pool_app":true,"pool_old":false},"orm_apps":["app"],
            "apps":{"rx-app":{"appId":"app"}}});
        let sql = roles(&meta).unwrap();
        for name in ["pool_app", "pool_old", "gv_owner_app"] {
            assert!(sql.contains(&format!(
                "\"{name}\" NOLOGIN NOSUPERUSER NOINHERIT NOBYPASSRLS"
            )));
        }
        assert!(!sql.contains("PASSWORD"));
        meta["orm_apps"][0] = "invalid-name".into();
        assert!(roles(&meta).is_err());
    }
}
