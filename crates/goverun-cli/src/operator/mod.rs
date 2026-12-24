mod bootstrap;
mod cluster;
mod inventory;
mod network;
mod pki;
mod recovery;
mod setup;
mod values;
mod workload;
pub use setup::install;

use crate::args::Args;
use anyhow::{Context, Result, bail, ensure};

const USAGE: &str =
    "Usage: goverun operator --kubeconfig FILE --context NAME --namespace NAME COMMAND

  bootstrap    Create or renew tenant credentials. Run goverun operator bootstrap --help.
  inventory    Report Core registrations and observed workloads as JSON
  deploy       Install an approved application package
  sync         Apply a reviewed deployment
  revoke       Revoke a deployed application
  recover      Backups, restoration, audit export and metrics. Run goverun operator recover --help.";

#[derive(Debug)]
pub struct Usage(pub String);
impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Usage {}

pub fn command(raw: &[String]) -> Result<()> {
    let help = raw.iter().any(|a| matches!(a.as_str(), "-h" | "--help"));
    if let Some((first, args)) = raw.split_first()
        && first == "bootstrap"
    {
        if help {
            println!("{}", bootstrap::USAGE);
            return Ok(());
        }
        return bootstrap::command(args);
    }
    if let Some((first, args)) = raw.split_first()
        && first == "recover"
    {
        if help {
            println!("{}", recovery::USAGE);
            return Ok(());
        }
        return recovery::command(args);
    }
    if help
        && raw
            .iter()
            .any(|a| matches!(a.as_str(), "deploy" | "sync" | "revoke"))
    {
        println!("{}", workload::USAGE);
        return Ok(());
    }
    if help {
        println!("{USAGE}");
        return Ok(());
    }
    let (t, action, rest) = target(raw).map_err(|e| Usage(format!("{e}\n{USAGE}")))?;
    match action {
        "inventory" if rest.is_empty() => inventory::command(&t),
        "deploy" | "sync" | "revoke" => workload::command(&t, action, rest),
        _ => bail!(Usage(USAGE.to_owned())),
    }
}

// Cluster selection belongs before the action. Parameter values can also be
// valid command names, so split only at the first positional argument.
fn target(raw: &[String]) -> Result<(cluster::Tenant, &str, &[String])> {
    let mut i = 0;
    while let Some(arg) = raw.get(i).filter(|a| a.starts_with("--")) {
        let key = arg.split_once('=').map_or(arg.as_str(), |(k, _)| k);
        ensure!(
            matches!(key, "--kubeconfig" | "--context" | "--namespace"),
            "Unknown cluster option."
        );
        i += if arg.contains('=') { 1 } else { 2 };
    }
    let action = raw.get(i).context("Choose an operator command.")?;
    let args = Args::unique(&raw[..i], &["context", "kubeconfig", "namespace"], &[])?;
    let required = |key: &str| args.get(key).with_context(|| format!("Missing --{key}."));
    let t = cluster::Tenant::new(
        required("kubeconfig")?.into(),
        required("context")?.into(),
        required("namespace")?.into(),
    )?;
    Ok((t, action, &raw[i + 1..]))
}
