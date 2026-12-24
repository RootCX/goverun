use super::super::cluster::locked;
use super::{
    Operations, cms,
    snapshot::{SECRETS, check_roles, setting},
    volume::VOLUMES,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

// Online recovery creates new logins. No request authority, pending enrollment
// or source payload from the old cluster should be replayed by the new one.
const VOLATILE: &[&str] = &[
    "rootcx_system.build_inputs",
    "rootcx_system.native_invitations",
    "rootcx_system.native_ceremonies",
    "pooled.context",
    "pooled.requests",
    "pooled.web_sessions",
    "pooled.web_tickets",
    "pooled.direct_leases",
    "rootcx_system.sessions",
    "rootcx_system.oidc_state",
    "rootcx_system.auth_nonces",
    "rootcx_system.magic_link_tokens",
];

pub(super) fn elapsed(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 100.).round() / 100.
}
fn now() -> Result<f64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64())
}

impl Operations<'_> {
    pub(super) fn backup(&self, dir: &Path, cert: &Path) -> Result<Value> {
        ensure!(!dir.try_exists()?, "Choose a new backup directory.");
        cms::preflight(cert)?;
        crate::resources::directory(dir)?;
        #[cfg(windows)]
        crate::windows::verify_windows(dir, false)?;
        locked(self.t, "backup", |_| {
            let apps = self.applications()?;
            if self.managed {
                self.online(dir, cert, apps)
            } else {
                self.cold(dir, cert, apps)
            }
        })
    }

    fn online(&self, dir: &Path, cert: &Path, apps: Value) -> Result<Value> {
        let start = Instant::now();
        ensure!(
            setting(&self.values, "replicatedCore", false)?,
            "Use the stateless replicated profile."
        );
        let roles: Value = serde_json::from_str(&self.sql(
            "SELECT coalesce(json_object_agg(rolname,rolcanlogin),'{}'::json)
            FROM pg_roles WHERE shobj_description(oid,'pg_authid')='RootCX native workload'",
            45,
        )?)?;
        check_roles(&roles, &apps)?;
        let orm:Value=serde_json::from_str(&self.sql(
            "SELECT coalesce(json_agg(app_id ORDER BY app_id),'[]') FROM rootcx_system.orm_contracts",45)?)?;
        let keys = self.secret("core-keys")?;
        let master = keys["master"]
            .as_str()
            .filter(|v| !v.is_empty())
            .context("Missing Core master key.")?;
        let mut meta = json!({
            "format":3,"pool_roles":roles,"orm_apps":orm,"source":self.t.namespace,
            "core":self.values["coreImage"],"postgres":self.database_image()?,"master":master,
            "apps":apps,"started_unix":now()?
        });
        let mut dump = self.primary("pg_dump")?;
        dump.args(["-Fc", "--no-subscriptions", "--no-publications"]);
        for name in VOLATILE {
            dump.arg(format!("--exclude-table-data={name}"));
        }
        let data = cms::encrypt(&dir.join("database.cms"), cert, dump, None)?;
        meta["database_sha256"] = data.sha256.into();
        let manifest = cms::manifest(dir, cert, &meta)?;
        Ok(
            json!({"manifest_sha256":manifest.sha256,"encrypted_bytes":data.bytes,
            "elapsed_seconds":elapsed(start),"workloads":apps.as_object().unwrap().len()}),
        )
    }

    fn cold(&self, dir: &Path, cert: &Path, apps: Value) -> Result<Value> {
        for name in VOLUMES {
            let deployment = self.t.json(&["get", "deploy", name, "-o", "json"])?;
            ensure!(
                deployment["spec"]["replicas"] == 1 && deployment["status"]["readyReplicas"] == 1,
                "Backup requires a ready single-replica tenant."
            );
        }
        let mut protected = json!({});
        for name in SECRETS {
            protected[name] = self.secret(name)?;
        }
        let mut meta = json!({"format":1,"namespace":self.t.namespace,"apps":apps,"secrets":protected,
            "coreImage":self.values["coreImage"],"postgresImage":self.values["postgresImage"],"sha256":{}});
        let builds = setting(&self.values["builds"], "enabled", false)?;
        let start = Instant::now();
        let mut paused_db = false;
        let result = (|| -> Result<u64> {
            self.scale("core", false)?;
            if builds {
                ensure!(
                    self.sql("SELECT count(*) FROM rootcx_system.build_inputs", 45)? == "0",
                    "Wait for build inputs to drain before cold backup."
                );
            }
            paused_db = true;
            self.scale("postgres", false)?;
            meta["checkpoint_unix"] = now()?.into();
            let mut size = 0;
            for name in VOLUMES {
                let archive = self.volume(name, false, |pod| {
                    // The connector contains BusyBox. The stream is encrypted on
                    // the operator's machine and never staged in the cluster.
                    let mut cmd = self.t.kube()?;
                    cmd.args([
                        "exec",
                        pod,
                        "--",
                        "/bin/busybox",
                        "tar",
                        "-czf",
                        "-",
                        "-C",
                        "/volume",
                        "--exclude=./lost+found",
                        ".",
                    ]);
                    cms::encrypt(&dir.join(format!("{name}.cms")), cert, cmd, None)
                })?;
                size += archive.bytes;
                meta["sha256"][name] = archive.sha256.into();
            }
            Ok(size + cms::manifest(dir, cert, &meta)?.bytes)
        })();
        if paused_db {
            self.scale("postgres", true)
                .context("PostgreSQL did not restart. Recover it before starting Core.")?;
        }
        self.scale("core", true)
            .context("Core did not restart. Check the tenant before resuming writes.")?;
        let bytes = result?;
        Ok(
            json!({"seconds_with_write_pause":elapsed(start),"checkpoint_unix":meta["checkpoint_unix"],
            "encrypted_archive_bytes":bytes}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn online_snapshot_keeps_accounts_and_omits_transient_access() {
        for table in [
            "rootcx_system.build_inputs",
            "rootcx_system.native_invitations",
            "rootcx_system.native_ceremonies",
            "rootcx_system.sessions",
            "pooled.web_tickets",
            "pooled.direct_leases",
        ] {
            assert!(VOLATILE.contains(&table));
        }
        for table in [
            "rootcx_system.native_accounts",
            "rootcx_system.native_passkeys",
        ] {
            assert!(!VOLATILE.contains(&table));
        }
    }
}
