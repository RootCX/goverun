//! Operator commands use an explicit tenant even when a personal profile is active.
mod cms;
mod metrics;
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

  metrics --textfile FILE
  audit --output FILE --certificate FILE

  Use a dedicated namespace. The recipient certificate is required for encrypted exports.";

pub(super) fn command(raw: &[String]) -> Result<()> {
    let (t, action, rest) = target(raw).map_err(|e| Usage(format!("{e}\n{USAGE}")))?;
    let fields: &[&str] = match action {
        "metrics" => &["textfile"],
        "audit" => &["certificate", "output"],
        _ => bail!(Usage(USAGE.to_owned())),
    };
    let args = Args::unique(rest, fields, &[]).map_err(|e| Usage(format!("{e}\n{USAGE}")))?;
    ensure!(
        args.positional.is_empty() && fields.iter().all(|k| args.has(k)),
        Usage(USAGE.to_owned())
    );
    let file = |k: &str| Path::new(&args.options[k]);
    let managed = Operations::new(&t)?;
    let receipt = match action {
        "metrics" => metrics::export(&managed, file("textfile"))?,
        "audit" => managed.audit(file("output"), file("certificate"))?,
        _ => unreachable!(),
    };
    println!("{receipt}");
    Ok(())
}

struct Operations<'a> {
    t: &'a Tenant,
    managed: bool,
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
        Ok(Self { t, managed })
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
