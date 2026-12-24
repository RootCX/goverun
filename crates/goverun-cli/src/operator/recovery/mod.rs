//! Operator commands use an explicit tenant even when a personal profile is active.
mod backup;
mod cms;
mod metrics;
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
  metrics --textfile FILE
  audit --output FILE --certificate FILE

  Use a dedicated namespace. The recipient certificate is required for encrypted exports.";

pub(super) fn command(raw: &[String]) -> Result<()> {
    let (t, action, rest) = target(raw).map_err(|e| Usage(format!("{e}\n{USAGE}")))?;
    let fields: &[&str] = match action {
        "backup" => &["certificate"],
        "metrics" => &["textfile"],
        "audit" => &["certificate", "output"],
        _ => bail!(Usage(USAGE.to_owned())),
    };
    let args = Args::unique(rest, fields, &[]).map_err(|e| Usage(format!("{e}\n{USAGE}")))?;
    ensure!(
        args.positional.len() == usize::from(action == "backup")
            && fields.iter().all(|k| args.has(k)),
        Usage(USAGE.to_owned())
    );
    let file = |k: &str| Path::new(&args.options[k]);
    let ops = Operations::new(&t)?;
    let receipt = match action {
        "backup" => ops.backup(Path::new(&args.positional[0]), file("certificate"))?,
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
}
impl<'a> Operations<'a> {
    fn new(t: &'a Tenant) -> Result<Self> {
        let svc = t.json(&["get", "svc", "core", "-o", "json"])?;
        let values = t.helm_values(&t.release(&svc)?)?;
        let managed = match &values["cloudNativePG"] {
            Value::Null => false,
            _ => values["cloudNativePG"]
                .as_bool()
                .context("Invalid database profile.")?,
        };
        Ok(Self { t, managed, values })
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
