//! Operator lifecycle for a shared application in a dedicated namespace.
mod core;
mod database;
mod gateway;
mod package;
mod rollout;

use super::{
    Usage,
    cluster::{Tenant, helm_connection, label, output},
};
use crate::{api::hash, args::Args, platform::random, resources};
use anyhow::{Context, Result, bail, ensure};
use package::Package;
use serde_json::{Value, json};
use std::{
    fs,
    net::IpAddr,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const LOCK: &str = "rootcx-onprem-operation";
pub(super) const USAGE: &str =
    "Usage: goverun operator --kubeconfig FILE --context NAME --namespace NAME COMMAND

  deploy DIRECTORY --token-file FILE [OPTIONS]
  sync DIRECTORY --token-file FILE --deployment UUID [--source-sha256 HASH] [OPTIONS]
  revoke APP_ID

  --direct-policy FILE   Operator-approved permissions by method and application path
  --replicas 1|2         Shared pods for a stateless application (default 1)
  --chart PATH           Override the embedded workload chart with a trusted package

  Use goverun source-hash from an independent checkout to verify a source build.";

struct Options {
    dir: PathBuf,
    token: PathBuf,
    policy: Option<PathBuf>,
    chart: Option<PathBuf>,
    replicas: u64,
    request: Option<Uuid>,
    source: Option<String>,
}

impl Options {
    fn parse(action: &str, raw: &[String]) -> Result<Self> {
        let mut keys = vec!["token-file", "direct-policy", "chart", "replicas"];
        if action == "sync" {
            keys.extend(["deployment", "source-sha256"]);
        }
        let args = Args::unique(raw, &keys, &[])?;
        let [dir] = &args.positional[..] else {
            bail!("Supply one workload directory.")
        };
        let replicas = match args.get("replicas").unwrap_or("1") {
            "1" => 1,
            "2" => 2,
            _ => bail!("Use --replicas 1 or 2."),
        };
        let request = if action == "sync" {
            Some(
                Uuid::parse_str(args.get("deployment").context("Missing --deployment.")?)
                    .context("Invalid deployment ID.")?,
            )
        } else {
            None
        };
        let source = args.get("source-sha256");
        ensure!(source.is_none_or(hash), "Invalid approved source hash.");
        Ok(Self {
            dir: dir.into(),
            token: args
                .get("token-file")
                .context("Missing --token-file.")?
                .into(),
            chart: args.get("chart").map(Into::into),
            policy: args.get("direct-policy").map(Into::into),
            request,
            replicas,
            source: source.map(str::to_owned),
        })
    }
}

fn locked(t: &Tenant, action: &str, run: impl FnOnce(&str) -> Result<()>) -> Result<()> {
    let uid = t
        .read(&[
            "create",
            "configmap",
            LOCK,
            &format!("--from-literal=operation={action}"),
            "-o",
            "jsonpath={.metadata.uid}",
        ])
        .context("Cannot acquire the operator lock. Check for an operation in progress.")?;
    ensure!(!uid.is_empty(), "Missing operator lock UID.");
    let result = run(&uid);
    let release = (|| -> Result<()> {
        if t.read(&["get", "configmap", LOCK, "-o", "jsonpath={.metadata.uid}"])? == uid {
            t.read(&["delete", "configmap", LOCK])?;
        }
        Ok(())
    })();
    if release.is_err() && result.is_err() {
        eprintln!("Could not release the operator lock. Review the tenant before retrying.");
    }
    result.and(release)
}

pub(super) fn command(t: &Tenant, action: &str, raw: &[String]) -> Result<()> {
    if action == "revoke" {
        let [app] = raw else {
            bail!(Usage(USAGE.to_owned()))
        };
        ensure!(package::app_name(app), "Invalid application identifier.");
        helm_connection()?;
        let release = format!("rx-{}", app.replace('_', "-"));
        return locked(t, action, |_| {
            database::close_access(t, app, true)?;
            gateway::configure(t, app, false)?;
            output(
                t.helm()?
                    .args(["uninstall", &release, "--ignore-not-found", "--wait"]),
                None,
                360,
            )
            .context("Cannot remove the workload release.")?;
            Ok(())
        });
    }
    let opts = Options::parse(action, raw).map_err(|e| Usage(format!("{e}\n{USAGE}")))?;
    let package = Package::load(&opts.dir, opts.policy.as_deref())?;
    let token = fs::read_to_string(&opts.token).context("Cannot read the operator token file.")?;
    let token = token.trim();
    ensure!(
        !token.is_empty() && token.bytes().all(|c| c.is_ascii_graphic()),
        "Invalid operator token."
    );
    let bundled;
    let chart = if let Some(path) = opts.chart.as_deref() {
        ensure!(path.exists(), "Choose a trusted workload chart.");
        std::path::absolute(path)?
    } else {
        bundled = resources::chart("goverun-workload")?;
        bundled.path().to_owned()
    };
    let mut deployment = Deployment::prepare(t, package, &opts, &chart)?;
    locked(t, action, |uid| {
        if let Some(id) = opts.request {
            database::claim(t, &deployment.package, id, deployment.require_build)?;
        }
        if let Err(e) = deployment.install(&opts, token, uid) {
            if let Some(id) = opts.request {
                database::fail(t, id).context(
                    "Cannot confirm failure. Check the operator journal before retrying.",
                )?;
            }
            return Err(e);
        }
        if let Some(id) = opts.request {
            println!("{id} deployed");
        }
        Ok(())
    })
}

struct Deployment<'a> {
    t: &'a Tenant,
    package: Package,
    release: String,
    chart: &'a Path,
    config: Value,
    require_build: bool,
}

fn flag(value: &Value) -> Result<bool> {
    if value.is_null() {
        return Ok(false);
    }
    value
        .as_bool()
        .context("Expected a boolean tenant setting.")
}

impl<'a> Deployment<'a> {
    fn prepare(t: &'a Tenant, package: Package, opts: &Options, chart: &'a Path) -> Result<Self> {
        helm_connection()?;
        let svc = t.json(&["get", "svc", "core", "-o", "json"])?;
        let address = svc["spec"]["clusterIP"]
            .as_str()
            .context("Missing Core Service IP.")?
            .parse::<IpAddr>()
            .context("Invalid Core Service IP.")?;
        let tenant = svc["metadata"]["annotations"]["meta.helm.sh/release-name"]
            .as_str()
            .filter(|s| s.split('.').all(label))
            .context("Check the tenant release name.")?;
        let v: Value = serde_json::from_str(
            &output(
                t.helm()?
                    .args(["get", "values", tenant, "--all", "-o", "json"]),
                None,
                45,
            )
            .context("Cannot read the tenant Helm values.")?,
        )
        .context("Invalid Helm values.")?;
        ensure!(
            opts.request.is_none() || flag(&v["delivery"])?,
            "Enable delivery in the tenant chart first."
        );
        ensure!(!flag(&v["maintenance"])?, "Tenant is in maintenance.");
        let app = &package.app;
        let host = app.replace('_', "-");
        let release = format!("rx-{host}");
        let work = &package.workload;
        let builds = &v["builds"];
        let enabled = flag(&builds["enabled"])?;
        let require_build = enabled && !flag(&builds["allowExternalImages"])?;
        if let Some(_id) = opts.request {
            database::digest(&work.image)?;
            ensure!(
                !flag(&builds["requireSourceApproval"])? || opts.source.is_some(),
                "Supply --source-sha256 from a trusted checkout."
            );
            if require_build {
                let prefix = builds["repositoryPrefix"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .context("Missing build repository.")?;
                let expected = format!("{prefix}/{host}");
                ensure!(
                    work.image
                        .rsplit_once('@')
                        .is_some_and(|(path, _)| path == expected),
                    "Use the tenant build repository for this app."
                );
            }
        } else {
            ensure!(
                !require_build,
                "Use sync to activate an approved Goverun build."
            );
        }
        let mut config = json!({
            "appId":app,"rolloutId":hex::encode(random::<16>()?),"replicas":opts.replicas,
            "image":work.image,"connectorImage":v["connectorImage"].as_str().context("Missing connector image.")?,
            "localImages":flag(&v["localImages"])?,"gatewayIP":address.to_string(),"sqlAccess":!package.grants.is_empty(),
            "command":work.command,"arguments":work.arguments,
            "webIngress":v["webIngress"].as_object().cloned().unwrap_or_default(),
            "podIdentity":v["podIdentity"].as_str().unwrap_or("fixed")
        });
        let isolation = &v["isolation"];
        match isolation["profile"].as_str() {
            Some("hardened") => {
                config["runtimeClassName"] = isolation["runtimeClassName"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("Hardened isolation requires an application sandbox.")?
                    .into()
            }
            Some("standard") => {}
            None if isolation.is_null() => {}
            _ => bail!("Unknown application isolation profile."),
        }
        if enabled && let Some(pull) = builds["pullSecret"].as_str().filter(|s| !s.is_empty()) {
            config["pullSecret"] = pull.into();
        }
        if package.policy.is_some() {
            ensure!(
                v["directApi"] == true,
                "Direct API disabled for this tenant."
            );
            config["directApi"] = true.into();
            t.read(&["get", "secret", &format!("{release}-direct"), "-o", "name"])?;
        }
        let pending = Self {
            t,
            package,
            release,
            chart,
            config,
            require_build,
        };
        pending.helm(true)?;
        t.read(&[
            "get",
            "secret",
            &format!("{}-tls", pending.release),
            "-o",
            "name",
        ])?;
        Ok(pending)
    }

    fn helm(&self, preview: bool) -> Result<()> {
        let mut cmd = self.t.helm()?;
        if preview {
            cmd.arg("template");
        } else {
            cmd.args(["upgrade", "--install"]);
        }
        cmd.arg(&self.release).arg(self.chart).args(["-f", "-"]);
        if !preview {
            cmd.args(["--timeout", "4m"]);
        }
        output(
            &mut cmd,
            Some(serde_json::to_vec(&self.config)?),
            if preview { 45 } else { 270 },
        )
        .context(if preview {
            "Cannot render the application chart."
        } else {
            "Cannot apply the workload chart. Access stays closed."
        })?;
        Ok(())
    }

    fn install(&mut self, opts: &Options, token: &str, uid: &str) -> Result<()> {
        let t = self.t;
        let reviewed = if let Some(id) = opts.request {
            core::authorize(t, token, &self.package, id, opts.source.as_deref())?;
            database::wait_for_image(t, id)?;
            self.config["rolloutId"] = id.simple().to_string().into();
            let reviewed = database::reviewed(t, id)?;
            if reviewed {
                ensure!(
                    self.package.image_only
                        && self.package.policy.is_none()
                        && !opts.dir.join("manifest.json").try_exists()?,
                    "Use only workload.json with the approved image for ORM deployments."
                );
                self.config["sqlAccess"] = true.into();
                self.helm(true)?;
                core::apply(t, token, &mut self.package, id)?;
            }
            reviewed
        } else {
            false
        };
        let app = &self.package.app;
        if !reviewed {
            database::require_unmanaged(t, app)?;
        }
        database::close_access(t, app, false)?;
        if !reviewed {
            core::manifest(t, token, &self.package)?;
        }
        let secret = gateway::configure(t, app, !self.package.grants.is_empty())?;
        self.helm(false)?;
        let address = rollout::verify(t, &self.release, &self.config, uid)?;
        database::activate(
            t,
            &self.package,
            secret.as_deref(),
            address,
            reviewed,
            opts.request,
        )
    }
}
