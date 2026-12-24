use super::super::cluster::output;
use super::Operations;
use crate::project::identifier;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) const SECRETS: [&str; 3] = ["database", "core-keys", "rootcx-pool-users"];

pub(super) fn app_name<'a>(release: &str, v: &'a Value) -> Result<&'a str> {
    let app = v["appId"]
        .as_str()
        .filter(|s| s.len() <= 41 && identifier(s))
        .context("Invalid archived app ID.")?;
    ensure!(
        release == format!("rx-{}", app.replace('_', "-")),
        "Unknown application release."
    );
    Ok(app)
}

pub(super) fn setting(values: &Value, key: &str, default: bool) -> Result<bool> {
    values
        .get(key)
        .map(|v| v.as_bool().context("Invalid tenant flag."))
        .unwrap_or(Ok(default))
}

pub(super) fn check_roles(roles: &Value, apps: &Value) -> Result<()> {
    let message = "The managed SQL roles and deployed applications disagree.";
    let mut expected = BTreeSet::new();
    for (release, v) in apps.as_object().context(message)? {
        let app = app_name(release, v)?;
        if setting(v, "sqlAccess", true)? {
            expected.insert(format!("pool_{app}"));
        }
    }
    for (name, enabled) in roles.as_object().context(message)? {
        ensure!(
            name.strip_prefix("pool_")
                .is_some_and(|s| s.len() <= 41 && identifier(s)),
            "{message}"
        );
        ensure!(
            expected.remove(name) == enabled.as_bool().context(message)?,
            "{message}"
        );
    }
    ensure!(expected.is_empty(), "{message}");
    Ok(())
}

impl Operations<'_> {
    pub(super) fn applications(&self) -> Result<Value> {
        let mut apps = json!({});
        let releases: Value = serde_json::from_str(&output(
            self.t.helm()?.args(["list", "--max", "0", "-o", "json"]),
            None,
            45,
        )?)?;
        for data in releases.as_array().context("Missing Helm releases.")? {
            let chart = data["chart"].as_str().context("Missing release chart.")?;
            if chart.starts_with("rootcx-workload-") || chart.starts_with("goverun-workload-") {
                let name = data["name"].as_str().context("Missing release name.")?;
                let v = self.t.helm_values(name)?;
                app_name(name, &v)?;
                apps[name] = v;
            }
        }
        Ok(apps)
    }

    pub(super) fn secret(&self, name: &str) -> Result<Value> {
        let mut object = self.t.json(&["get", "secret", name, "-o", "json"])?;
        ensure!(object["data"].is_object(), "Missing tenant secret.");
        Ok(object["data"].take())
    }
    pub(super) fn database_image(&self) -> Result<String> {
        let s = self.t.read(&[
            "get",
            "clusters.postgresql.cnpg.io",
            "pg",
            "-o",
            "jsonpath={.spec.imageName}",
        ])?;
        ensure!(!s.is_empty(), "Missing managed database image.");
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_deployed_sql_apps_have_enabled_roles() {
        let apps = json!({"rx-expenses":{"appId":"expenses"},"rx-portal":{"appId":"portal","sqlAccess":false}});
        assert!(check_roles(&json!({"pool_expenses":true,"pool_old":false}), &apps).is_ok());
        for malformed in [
            json!({}),
            json!({"pool_expenses":1}),
            json!({"pool_expenses":false}),
            json!({"pool_expenses":true,"pool_other":true}),
            json!({"pool_expenses":true,"pool_portal":true}),
            json!({"pool_expenses":true,"admin":false}),
            json!({"pool_expenses":true,"pool_":false}),
        ] {
            assert!(check_roles(&malformed, &apps).is_err());
        }
        assert!(app_name("rx-expenses", &json!({"appId":"other"})).is_err());
    }
}
