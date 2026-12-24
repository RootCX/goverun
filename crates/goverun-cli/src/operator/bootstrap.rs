use super::{
    Usage,
    cluster::{Tenant, helm_connection, output},
    pki::{Authority, Pki, token},
};
use crate::{
    api::safe,
    args::Args,
    platform::{random, sha256},
    project::identifier,
    resources::chart,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const USAGE:&str="Usage: goverun operator bootstrap --kubeconfig FILE --context NAME --namespace NAME --pki DIR [OPTIONS]

  --pki DIR                Private directory outside the project, bound to the namespace UID
  --app ID                 Provision a workload ID. Repeat for each application.
  --direct                 Use a separate CA for delegated requests
  --rotate                 Renew leaf certificates now, retaining both CAs
  --enroll                 Prepare a private, one-time native setup key
  --install                Install or upgrade from the bundled Helm packages
  --values FILE            Tenant values file
  --replicated             Use CloudNativePG in the tenant release
  --database-values FILE   Existing deployments with a separate database release";

#[derive(Default)]
pub(super) struct Options {
    pub pki: PathBuf,
    pub apps: Vec<String>,
    pub direct: bool,
    pub rotate: bool,
    pub enroll: bool,
    pub install: bool,
    pub replicated: bool,
    pub values: Option<PathBuf>,
    pub database: Option<PathBuf>,
}

fn parse(raw: &[String]) -> Result<(Tenant, Options)> {
    let mut apps = Vec::new();
    let mut rest = Vec::new();
    let mut iter = raw.iter();
    while let Some(arg) = iter.next() {
        if arg == "--app" {
            apps.push(iter.next().context("Missing --app ID.")?.clone());
        } else if let Some(app) = arg.strip_prefix("--app=") {
            apps.push(app.into())
        } else {
            rest.push(arg.clone())
        }
    }
    let args = Args::unique(
        &rest,
        &[
            "context",
            "kubeconfig",
            "namespace",
            "pki",
            "values",
            "database-values",
        ],
        &["direct", "rotate", "install", "enroll", "replicated"],
    )?;
    ensure!(
        args.positional.is_empty(),
        "Unexpected bootstrap arguments."
    );
    ensure!(
        !args.has("replicated") || !args.has("database-values"),
        "Choose --replicated or --database-values."
    );
    let required = |key: &str| args.get(key).with_context(|| format!("Missing --{key}."));
    let pki = std::path::absolute(required("pki")?)?;
    let tenant = Tenant::new(
        required("kubeconfig")?.into(),
        required("context")?.into(),
        required("namespace")?.into(),
    )?;
    let file = |key: &str| -> Result<Option<PathBuf>> {
        args.get(key)
            .map(std::path::absolute)
            .transpose()
            .map_err(Into::into)
    };
    Ok((
        tenant,
        Options {
            apps,
            pki,
            install: args.has("install"),
            rotate: args.has("rotate"),
            replicated: args.has("replicated"),
            direct: args.has("direct"),
            enroll: args.has("enroll"),
            values: file("values")?,
            database: file("database-values")?,
        },
    ))
}

pub(super) fn command(raw: &[String]) -> Result<()> {
    let (tenant, options) = parse(raw).map_err(|e| Usage(format!("{e}\n{USAGE}")))?;
    run(&tenant, &options)
}

fn namespace(t: &Tenant) -> Result<String> {
    let ns = &t.namespace;
    if t.read(&["get", "namespace", ns, "--ignore-not-found", "-o", "name"])?
        .is_empty()
    {
        t.read(&["create", "namespace", ns])?;
        t.read(&[
            "label",
            "namespace",
            ns,
            "pod-security.kubernetes.io/enforce=restricted",
        ])?;
    }
    let state = t.json(&["get", "namespace", ns, "-o", "json"])?;
    let meta = &state["metadata"];
    ensure!(
        meta["labels"]["pod-security.kubernetes.io/enforce"] == "restricted",
        "Use a dedicated namespace enforcing restricted Pod Security."
    );
    Ok(meta["uid"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("Missing namespace UID.")?
        .into())
}

fn existing(t: &Tenant, name: &str) -> Result<Option<Value>> {
    let response = t.read(&["get", "secret", name, "-o", "json", "--ignore-not-found"])?;
    if response.is_empty() {
        return Ok(None);
    }
    let value: Value = serde_json::from_str(&response).context("Invalid Secret response.")?;
    ensure!(
        value["metadata"]["name"] == name,
        "Wrong Secret returned for {name}."
    );
    Ok(Some(value))
}

fn submit(t: &Tenant, secret: Value, replace: bool) -> Result<()> {
    let action = if replace { "replace" } else { "create" };
    t.request(&[action, "-f", "-"], Some(serde_json::to_vec(&secret)?), 45)?;
    Ok(())
}
fn create(t: &Tenant, name: &str, data: Value, kind: Option<&str>) -> Result<()> {
    let mut secret =
        json!({"apiVersion":"v1","kind":"Secret","metadata":{"name":name},"stringData":data});
    if let Some(kind) = kind {
        secret["type"] = kind.into();
    }
    submit(t, secret, false)
}

fn credentials(t: &Tenant, o: &Options, pki: &Pki, installed: bool, managed: bool) -> Result<()> {
    if existing(t, "goverun-build-worker")?.is_none() {
        let value = token()?;
        create(
            t,
            "goverun-build-worker",
            json!({"token":value,"sha256":sha256(&value)}),
            None,
        )?;
    }
    if o.enroll && existing(t, "goverun-enrollment")?.is_none() {
        ensure!(
            !installed,
            "Restore the existing enrollment Secret on an installed tenant."
        );
        let (file, digest) = pki.enrollment()?;
        create(t, "goverun-enrollment", json!({"sha256":digest}), None)?;
        println!(
            "Read the one-time setup key privately from {}",
            safe(&file.to_string_lossy())
        );
    }
    for name in ["database", "core-keys", "rootcx-pool-users"] {
        if existing(t, name)?.is_some() {
            continue;
        }
        ensure!(
            !installed,
            "{name} missing on an existing tenant. Restore its Secret."
        );
        let key = || random::<32>().map(hex::encode);
        let (data, kind) = match name {
            "database" if managed => (
                json!({"username":"rootcx","password":key()?}),
                Some("kubernetes.io/basic-auth"),
            ),
            "database" => (json!({"password":key()?}), None),
            "core-keys" => (json!({"master":key()?,"jwt":key()?}), None),
            _ => (json!({"users":""}), None),
        };
        create(t, name, data, kind)?;
    }
    Ok(())
}

struct Certificates<'a> {
    tenant: &'a Tenant,
    pki: &'a Pki,
    rotate: bool,
    // The workload and direct API trust domains must stay independent.
    workload: Option<Authority>,
    api: Option<Authority>,
    changed: BTreeSet<String>,
}

impl Certificates<'_> {
    fn leaf(
        &mut self,
        name: &str,
        cn: &str,
        dns: &str,
        usage: &str,
        deployment: &str,
        direct: bool,
    ) -> Result<()> {
        let current = existing(self.tenant, name)?;
        let ca = if direct {
            &mut self.api
        } else {
            &mut self.workload
        };
        if ca.is_none() {
            *ca = Some(
                self.pki
                    .authority(&self.tenant.namespace, direct, current.is_some())?,
            );
        }
        let ca = ca.as_ref().unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let pkcs12 = name == "ingress-client";
        let mut metadata = json!({"name":name,"annotations":{"goverun.io/renew-after":(now+60*86400).to_string()}});
        if pkcs12 {
            metadata["annotations"]["goverun.io/pkcs12"] = "aes256".into();
        }
        if let Some(secret) = &current {
            let annotations = &secret["metadata"]["annotations"];
            let expiry = annotations["goverun.io/renew-after"]
                .as_str()
                .and_then(|v| v.parse::<u64>().ok());
            ensure!(
                expiry.is_some() && secret["data"]["ca.crt"] == ca.cert,
                "Refusing to replace unmanaged credentials for {name}."
            );
            let legacy = pkcs12 && annotations["goverun.io/pkcs12"] != "aes256";
            if !legacy && !self.rotate && expiry.unwrap() > now {
                return Ok(());
            }
            metadata["resourceVersion"] = secret["metadata"]["resourceVersion"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("Missing Kubernetes resource version.")?
                .into();
        }
        let data = ca.issue(cn, dns, usage, pkcs12)?;
        submit(
            self.tenant,
            json!({"apiVersion":"v1","kind":"Secret","metadata":metadata,"data":data}),
            current.is_some(),
        )?;
        self.changed.insert(deployment.into());
        Ok(())
    }

    fn provision(&mut self, o: &Options, managed: bool) -> Result<()> {
        if !managed {
            self.leaf(
                "postgres-tls",
                "postgres",
                &format!("postgres.{}.svc", self.tenant.namespace),
                "serverAuth",
                "postgres",
                false,
            )?;
        }
        self.leaf(
            "gateway",
            "gateway",
            "gateway.rootcx.internal",
            "serverAuth",
            "core",
            false,
        )?;
        self.leaf(
            "ingress-client",
            "core-ingress",
            "core-ingress.workload.invalid",
            "clientAuth",
            "core",
            false,
        )?;
        if o.direct {
            self.leaf(
                "core-direct",
                "api",
                "api.direct.rootcx.internal",
                "serverAuth",
                "core",
                true,
            )?;
        }
        for app in &o.apps {
            let host = app.replace('_', "-");
            let release = format!("rx-{host}");
            self.leaf(
                &format!("{release}-tls"),
                &format!("pool_{app}"),
                &format!("pool-{host}.workload.invalid"),
                "clientAuth,serverAuth",
                &release,
                false,
            )?;
            if o.direct {
                self.leaf(
                    &format!("{release}-direct"),
                    &host,
                    &format!("{host}.direct.rootcx.internal"),
                    "clientAuth",
                    &release,
                    true,
                )?;
            }
        }
        Ok(())
    }
}

fn install(t: &Tenant, o: &Options, managed: bool) -> Result<()> {
    let upgrade =
        |release: &str, name: &str, values: Option<&Path>, options: &[String]| -> Result<()> {
            let package = chart(name)?;
            let mut cmd = t.helm()?;
            cmd.args(["upgrade", "--install", release])
                .arg(package.path());
            if let Some(file) = values {
                cmd.arg("-f").arg(file);
            }
            for entry in options {
                cmd.args(["--set", entry]);
            }
            output(cmd.args(["--wait", "--timeout", "10m"]), None, 660)
                .with_context(|| format!("Helm upgrade failed for {release}."))?;
            Ok(())
        };
    if let Some(database) = &o.database {
        upgrade("goverun-db", "goverun-database", Some(database), &[])?;
        t.request(
            &[
                "wait",
                "--for=condition=Ready",
                "cluster.postgresql.cnpg.io/pg",
                "--timeout=10m",
            ],
            None,
            630,
        )?;
    }
    upgrade(
        "goverun",
        "goverun",
        o.values.as_deref(),
        &[
            format!("database.enabled={}", o.replicated),
            format!("cloudNativePG={managed}"),
            format!("replicatedCore={managed}"),
            format!("directApi={}", o.direct),
        ],
    )
}

pub(super) fn run(t: &Tenant, o: &Options) -> Result<()> {
    for app in &o.apps {
        ensure!(
            identifier(app) && app.len() <= 41,
            "Invalid application identifier."
        );
    }
    if o.install {
        helm_connection()?;
        for file in o.values.iter().chain(o.database.iter()) {
            ensure!(file.is_file(), "Select a Helm values file.");
        }
    }
    let uid = namespace(t)?;
    let pki = Pki::open(&o.pki, &uid)?;
    let installed = !t
        .read(&["get", "service", "core", "--ignore-not-found", "-o", "name"])?
        .is_empty();
    let mut managed = o.replicated || o.database.is_some();
    if installed {
        let running = !t
            .read(&["get", "svc", "pg-rw", "-o", "name", "--ignore-not-found"])?
            .is_empty();
        if running != managed && (o.install || managed) {
            bail!("Keep the tenant's existing PostgreSQL profile.")
        }
        managed = running;
    }
    credentials(t, o, &pki, installed, managed)?;
    let mut certs = Certificates {
        tenant: t,
        pki: &pki,
        rotate: o.rotate,
        workload: None,
        api: None,
        changed: BTreeSet::new(),
    };
    certs.provision(o, managed)?;
    if o.install {
        install(t, o, managed)?
    }
    let mut deployments: Vec<_> = certs.changed.into_iter().collect();
    if installed {
        deployments.sort_by_key(|name| name != "postgres");
        for name in &deployments {
            if !t
                .read(&["get", "deploy", name, "--ignore-not-found", "-o", "name"])?
                .is_empty()
            {
                let target = format!("deploy/{name}");
                t.read(&["rollout", "restart", &target])?;
                t.request(&["rollout", "status", &target, "--timeout=5m"], None, 330)?;
            }
        }
    }
    println!(
        "{}: credentials ready. Updated certificate sets: {}.",
        t.namespace,
        deployments.len()
    );
    Ok(())
}
