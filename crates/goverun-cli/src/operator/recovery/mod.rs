//! Operator commands use an explicit tenant even when a personal profile is active.
mod archive;
mod backup;
mod cms;
mod managed;
mod metrics;
mod restore;
mod snapshot;
mod volume;
use super::{
    Usage,
    cluster::{Tenant, output},
    target,
};
use crate::args::Args;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{path::Path, process::Command};

pub(super) const USAGE: &str =
    "Usage: goverun operator recover --kubeconfig FILE --context NAME --namespace NAME COMMAND

  backup DIRECTORY --certificate FILE
  restore DIRECTORY --certificate FILE --key FILE --tenant-chart FILE --workload-chart FILE
                    [--manifest-sha256 HASH]
  metrics --textfile FILE
  audit --output FILE --certificate FILE

  Use a dedicated namespace. The recipient certificate is required for encrypted exports.";

pub(super) fn command(raw: &[String]) -> Result<()> {
    let (t, action, rest) = target(raw).map_err(|e| Usage(format!("{e}\n{USAGE}")))?;
    let fields: &[&str] = match action {
        "backup" => &["certificate"],
        "restore" => &[
            "certificate",
            "key",
            "tenant-chart",
            "workload-chart",
            "manifest-sha256",
        ],
        "metrics" => &["textfile"],
        "audit" => &["certificate", "output"],
        _ => bail!(Usage(USAGE.to_owned())),
    };
    let args = Args::unique(rest, fields, &[]).map_err(|e| Usage(format!("{e}\n{USAGE}")))?;
    ensure!(
        args.positional.len() == usize::from(matches!(action, "backup" | "restore"))
            && fields
                .iter()
                .all(|k| *k == "manifest-sha256" || args.has(k)),
        Usage(USAGE.to_owned())
    );
    let file = |k: &str| Path::new(&args.options[k]);
    let ops = Operations::new(&t)?;
    let receipt = match action {
        "backup" => ops.backup(Path::new(&args.positional[0]), file("certificate"))?,
        "restore" => ops.restore(&restore::Source {
            dir: Path::new(&args.positional[0]),
            cert: file("certificate"),
            key: file("key"),
            tenant: file("tenant-chart"),
            workload: file("workload-chart"),
            manifest: args.get("manifest-sha256"),
        })?,
        "metrics" => metrics::export(&ops, file("textfile"))?,
        "audit" => ops.audit(file("output"), file("certificate"))?,
        _ => unreachable!(),
    };
    println!("{receipt}");
    Ok(())
}

struct Operations<'a> {
    t: &'a Tenant,
    managed: bool,
    values: Value,
    release: String,
}
impl<'a> Operations<'a> {
    fn new(t: &'a Tenant) -> Result<Self> {
        let svc = t.json(&["get", "svc", "core", "-o", "json"])?;
        let release = t.release(&svc)?;
        let values = t.helm_values(&release)?;
        let managed = match &values["cloudNativePG"] {
            Value::Null => false,
            _ => values["cloudNativePG"]
                .as_bool()
                .context("Invalid database profile.")?,
        };
        Ok(Self {
            t,
            managed,
            values,
            release,
        })
    }
    fn primary(&self, tool: &str) -> Result<Command> {
        ensure!(self.managed, "Requires a managed database.");
        let mut cmd = self.t.kube()?;
        cmd.args([
            "exec",
            "-i",
            &self.t.primary(30)?,
            "-c",
            "postgres",
            "--",
            tool,
            "-U",
            "postgres",
            "-d",
            "rootcx",
        ]);
        Ok(cmd)
    }
    fn psql(&self) -> Result<Command> {
        if self.managed {
            let mut cmd = self.primary("psql")?;
            cmd.args(["-XqAt", "-v", "ON_ERROR_STOP=1"]);
            Ok(cmd)
        } else {
            let mut cmd = self.t.kube()?;
            cmd.args(["exec","-i","deploy/postgres","--","sh","-ec",
                r#"export PGPASSWORD="$POSTGRES_PASSWORD"; exec psql -XqAt -v ON_ERROR_STOP=1 -h /tmp -U rootcx -d rootcx"#]);
            Ok(cmd)
        }
    }
    fn sql(&self, sql: &str, seconds: u64) -> Result<String> {
        output(&mut self.psql()?, Some(sql.as_bytes().to_vec()), seconds)
    }
    fn audit(&self, path: &Path, certificate: &Path) -> Result<Value> {
        let file = cms::encrypt(
            path,
            certificate,
            self.psql()?,
            Some(include_bytes!("audit.sql").to_vec()),
        )?;
        Ok(json!({"sha256":file.sha256,"encrypted_bytes":file.bytes}))
    }
}
