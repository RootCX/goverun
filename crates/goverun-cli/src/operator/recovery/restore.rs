use super::super::cluster::{locked, output};
use super::{
    Operations, archive,
    backup::elapsed,
    cms,
    snapshot::{SECRETS, app_name, setting},
    volume::VOLUMES,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{fmt::Write, fs::File, io::Read, net::IpAddr, path::Path, time::Instant};

pub(super) struct Source<'a> {
    pub dir: &'a Path,
    pub cert: &'a Path,
    pub key: &'a Path,
    pub tenant: &'a Path,
    pub workload: &'a Path,
    pub manifest: Option<&'a str>,
}

impl Source<'_> {
    pub(super) fn read(&self, name: &str, hash: &Value) -> Result<File> {
        let digest = hash.as_str().context("Missing archive digest.")?;
        cms::decrypt(
            &self.dir.join(format!("{name}.cms")),
            self.cert,
            self.key,
            Some(digest),
        )
    }

    fn metadata(&self) -> Result<Value> {
        ensure!(
            self.tenant.exists() && self.workload.exists(),
            "Choose the matching Helm packages."
        );
        let file = cms::decrypt(
            &self.dir.join("manifest.cms"),
            self.cert,
            self.key,
            self.manifest,
        )?;
        ensure!(
            file.metadata()?.len() <= 64 * 1024 * 1024,
            "Backup manifest too large."
        );
        let mut bytes = Vec::new();
        file.take(64 * 1024 * 1024).read_to_end(&mut bytes)?;
        serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("Invalid backup manifest."))
    }
}

pub(super) struct App {
    pub release: String,
    pub id: String,
    pub config: Value,
}

fn routing(values: &Value, v: &mut Value, gateway: IpAddr) -> Result<()> {
    let isolation = &values["isolation"];
    let message = "Restore sandboxed workloads into a hardened tenant with an application runtime.";
    let runtime = match isolation.get("profile").and_then(Value::as_str) {
        Some("hardened") => isolation["runtimeClassName"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context(message)?,
        Some("standard") | None if isolation.get("profile").is_none_or(|v| v == "standard") => {
            ensure!(
                v.get("runtimeClassName")
                    .is_none_or(|r| r.is_null() || r == ""),
                "{message}"
            );
            ""
        }
        _ => bail!(message),
    };
    let builds = &values["builds"];
    let pull = if setting(builds, "enabled", false)? {
        builds["pullSecret"].as_str().unwrap_or("")
    } else {
        ""
    };
    v["gatewayIP"] = gateway.to_string().into();
    v["runtimeClassName"] = runtime.into();
    v["podIdentity"] = values["podIdentity"].as_str().unwrap_or("fixed").into();
    v["webIngress"] = values["webIngress"]
        .as_object()
        .cloned()
        .unwrap_or_default()
        .into();
    v["pullSecret"] = pull.into();
    Ok(())
}

impl Operations<'_> {
    pub(super) fn restore(&self, source: &Source<'_>) -> Result<Value> {
        let started = Instant::now();
        ensure!(
            setting(&self.values, "maintenance", false)?,
            "Install the target with maintenance=true first."
        );
        if self.managed {
            ensure!(
                setting(&self.values, "replicatedCore", false)? && source.manifest.is_some(),
                "A replicated target and a trusted manifest SHA-256 are required."
            );
        }
        let meta = source.metadata()?;
        let image = self.values["coreImage"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("Missing Core image.")?;
        if self.managed {
            ensure!(
                meta["format"] == 3
                    && meta["core"] == image
                    && meta["postgres"] == self.database_image()?,
                "Restore requires the archived profile and image digests."
            );
        } else {
            ensure!(
                meta["format"] == 1
                    && meta["coreImage"] == image
                    && self.values["postgresImage"].is_string()
                    && meta["postgresImage"] == self.values["postgresImage"],
                "Restore requires the archived Core and PostgreSQL versions."
            );
        }
        locked(self.t, "restore", |_| {
            ensure!(
                self.t
                    .read(&["get", "deploy", "-l", "rootcx.io/workload", "-o", "name"])?
                    .is_empty()
                    && self
                        .applications()?
                        .as_object()
                        .is_some_and(|o| o.is_empty()),
                "Restore requires a fresh tenant with no workloads."
            );
            self.stopped("core")?;
            let apps = self.prepare(source, &meta)?;
            if self.managed {
                self.restore_managed(source, &meta, &apps)?;
                return Ok(
                    json!({"elapsed_seconds":elapsed(started),"workloads":apps.len(),
                   "maintenance":true,"cron":false,"source":meta["source"]}),
                );
            }
            self.restore_cold(source, &meta, &apps)?;
            Ok(
                json!({"seconds_to_ready":elapsed(started),"checkpoint_unix":meta["checkpoint_unix"],"workloads":apps.len()}),
            )
        })
    }

    fn stopped(&self, component: &str) -> Result<()> {
        let deployment = self.t.json(&["get", "deploy", component, "-o", "json"])?;
        ensure!(
            deployment["spec"]["replicas"] == 0
                && deployment["status"].get("replicas").is_none_or(|v| v == 0),
            "Wait until the target is in maintenance with no running replicas."
        );
        Ok(())
    }

    fn address(&self, name: &str) -> Result<IpAddr> {
        self.t
            .read(&["get", "svc", name, "-o", "jsonpath={.spec.clusterIP}"])?
            .parse()
            .context("Invalid Service address.")
    }

    fn prepare(&self, source: &Source<'_>, meta: &Value) -> Result<Vec<App>> {
        let gateway = self.address("core")?;
        let mut result = Vec::new();
        for (release, v) in meta["apps"]
            .as_object()
            .context("Missing application inventory.")?
        {
            let id = app_name(release, v)?.to_owned();
            let check = |suffix: &str| {
                self.t.read(&[
                    "get",
                    "secret",
                    &format!("{release}-{suffix}"),
                    "-o",
                    "name",
                ])
            };
            check("tls")?;
            if setting(v, "directApi", false)? {
                ensure!(
                    setting(&self.values, "directApi", false)?,
                    "Enable directApi before restoring delegated workloads."
                );
                check("direct")?;
            }
            let mut config = v.clone();
            routing(&self.values, &mut config, gateway)?;
            output(
                self.t
                    .helm()?
                    .args(["template", release])
                    .arg(std::path::absolute(source.workload)?)
                    .args(["-f", "-"]),
                Some(serde_json::to_vec(&config)?),
                60,
            )
            .context("Cannot render a restored application.")?;
            result.push(App {
                release: release.to_owned(),
                id,
                config,
            });
        }
        Ok(result)
    }

    pub(super) fn activate(&self, source: &Source<'_>, apps: &[App], logins: &str) -> Result<()> {
        let mut sql = format!("BEGIN;\n{}\n{logins}\n", include_str!("reset.sql"));
        for app in apps {
            output(
                self.t
                    .helm()?
                    .args(["install", &app.release])
                    .arg(std::path::absolute(source.workload)?)
                    .args(["-f", "-", "--wait", "--timeout", "4m"]),
                Some(serde_json::to_vec(&app.config)?),
                270,
            )
            .context("Cannot restore application release.")?;
            let address = self.address(&app.release)?;
            for table in ["workloads", "routes"] {
                // app_name validated every identifier before any tenant writes.
                writeln!(sql,"UPDATE pooled.{table} SET address='{address}' FROM rootcx_system.app_installations i
                    WHERE installation=i.id AND i.active AND i.app_id='{}';",app.id)?;
            }
        }
        sql.push_str("COMMIT;");
        self.sql(&sql, 300)?;
        Ok(())
    }

    fn empty(&self, pod: &str) -> Result<()> {
        ensure!(
            self.t
                .read(&[
                    "exec",
                    pod,
                    "--",
                    "find",
                    "/volume",
                    "-mindepth",
                    "1",
                    "-maxdepth",
                    "1",
                    "!",
                    "-name",
                    "lost+found"
                ])?
                .is_empty(),
            "Refusing to overwrite an existing volume."
        );
        Ok(())
    }

    fn restore_cold(&self, source: &Source<'_>, meta: &Value, apps: &[App]) -> Result<()> {
        self.stopped("postgres")?;
        for (name, fields) in [
            ("database", &["password"][..]),
            ("core-keys", &["master", "jwt"][..]),
            ("rootcx-pool-users", &["users"][..]),
        ] {
            let data = &meta["secrets"][name];
            ensure!(
                fields.iter().all(|field| data[*field].is_string()),
                "Missing tenant secrets."
            );
        }
        let mut volumes = Vec::new();
        for name in VOLUMES {
            let compressed = source.read(name, &meta["sha256"][name])?;
            volumes.push((
                name,
                archive::validated(compressed).context("Invalid volume archive.")?,
            ));
        }
        // Both archives have passed their integrity checks. Check both volumes
        // before any writes, and check each again on its extraction mount.
        for name in VOLUMES {
            self.volume(name, true, |pod| self.empty(pod))?;
        }
        for (name, data) in volumes {
            self.volume(name, true, |pod| {
                self.empty(pod)?;
                let mut cmd = self.t.kube()?;
                cmd.args([
                    "exec",
                    "-i",
                    pod,
                    "--",
                    "/bin/busybox",
                    "tar",
                    "-xokf",
                    "-",
                    "-C",
                    "/volume",
                ]);
                cms::restore(cmd, data)
            })?;
        }
        for name in SECRETS {
            self.t
                .patch_secret(name, &json!({"data":meta["secrets"][name]}))?;
        }
        self.scale("postgres", true)?;
        self.activate(source, apps, "")?;
        output(
            self.t
                .helm()?
                .args(["upgrade", &self.release])
                .arg(std::path::absolute(source.tenant)?)
                .args([
                    "--reuse-values",
                    "--set",
                    "maintenance=false",
                    "--wait",
                    "--timeout",
                    "4m",
                ]),
            None,
            270,
        )
        .context("Cannot restart the restored tenant.")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn target_owns_routing_and_sandbox() {
        let mut app = json!({"runtimeClassName":"old","podIdentity":"fixed","pullSecret":"old"});
        let mut values = json!({"podIdentity":"assigned","webIngress":{"perApp":true}});
        let ip = "192.0.2.3".parse().unwrap();
        assert!(routing(&values, &mut app, ip).is_err());
        values["isolation"] = json!({"profile":"hardened","runtimeClassName":"approved"});
        routing(&values, &mut app, ip).unwrap();
        assert_eq!(app["runtimeClassName"], "approved");
        assert_eq!(app["podIdentity"], "assigned");
        assert_eq!(app["gatewayIP"], "192.0.2.3");
        assert_eq!(app["webIngress"]["perApp"], true);
        assert_eq!(app["pullSecret"], "");
    }
}
