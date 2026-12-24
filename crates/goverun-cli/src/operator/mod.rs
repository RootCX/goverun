mod bootstrap;
mod cluster;
mod network;
mod pki;
mod setup;
mod values;
pub use setup::install;

use anyhow::{Result, bail};

const USAGE: &str =
    "Usage: goverun operator --kubeconfig FILE --context NAME --namespace NAME COMMAND

  bootstrap    Create or renew tenant credentials. Run goverun operator bootstrap --help.
  inventory    Report Core registrations and observed workloads as JSON
  deploy       Install an approved application package
  sync         Apply a reviewed deployment
  revoke       Revoke a deployed application
  recover      Restore a tenant from a backup";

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
    if help {
        println!("{USAGE}");
        return Ok(());
    }
    bail!(Usage(USAGE.to_owned()))
}
