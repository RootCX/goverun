use super::Local;
use crate::{
    accounts,
    api::Core,
    args::Args,
    platform::{atomic_write, private_dir, random, sha256},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(item) => Ok(Some(item)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub(super) fn directory(path: &Path) -> Result<bool> {
    let Some(item) = metadata(path)? else {
        return Ok(false);
    };
    ensure!(
        item.is_dir(),
        "Expected a local directory. Refusing to follow a link."
    );
    Ok(true)
}
pub(super) fn regular(path: &Path) -> Result<bool> {
    let Some(item) = metadata(path)? else {
        return Ok(false);
    };
    ensure!(
        item.is_file(),
        "Expected a regular file. Refusing to follow a link."
    );
    Ok(true)
}

fn create(path: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().context("Missing profile directory.")?)?;
    tmp.write_all(data.as_ref())?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(path)?;
    Ok(())
}

impl Local {
    pub(super) fn read_accounts(&self) -> Result<Option<Value>> {
        let file = self.account_file();
        let invalid = "Cannot read the local account profile. Check accounts.json and retry.";
        if !regular(&file).context(invalid)? {
            return Ok(None);
        }
        ensure!(!self.fixture, "Use a separate profile for test fixtures.");
        let value: Value =
            serde_json::from_slice(&fs::read(file).context(invalid)?).context(invalid)?;
        ensure!(value.is_object(), "{invalid}");
        if let Some(identity) = value.get("x-goverun") {
            ensure!(
                identity["project"] == self.project && identity["origin"] == self.origin(),
                "{}",
                self.mismatch()
            );
        }
        Ok(Some(value))
    }

    pub(super) fn prepare_accounts(&self) -> Result<()> {
        if regular(&self.account_file())? {
            return Ok(());
        }
        private_dir(&self.state)?;
        for entry in fs::read_dir(&self.state)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && entry.path().join("app.yaml").try_exists()? {
                bail!(
                    "This profile contains legacy apps. Use a fresh GOVERUN_HOME, GOVERUN_PROJECT and port pair. Your existing apps are unchanged."
                )
            }
        }
        let key = self.key();
        if !regular(&key)? {
            create(&key, URL_SAFE_NO_PAD.encode(random::<32>()?))?
        }
        let password = hex::encode(random::<32>()?);
        let db = format!("postgres://goverun:{password}@postgres:5432/goverun");
        let data = json!({
            "x-goverun":{"project":self.project,"origin":self.origin()},
            "volumes":{"postgres-data":{"labels":{"io.goverun.profile":hex::encode(random::<16>()?)}}},
            "services":{
                "core":{"environment":{
                    "DATABASE_URL":db,"GOVERUN_NATIVE_AUTH":"1",
                    "GOVERUN_BOOTSTRAP_SHA256":sha256(fs::read(key)?),
                    "ROOTCX_MASTER_KEY":hex::encode(random::<32>()?),
                    "ROOTCX_JWT_SECRET":hex::encode(random::<32>()?)
                }},
                "postgres":{"environment":{"POSTGRES_PASSWORD":password}},
                "operator":{"environment":{"LOCAL_DATABASE_URL":db}}
            }
        });
        create(&self.account_file(), serde_json::to_vec(&data)?)
    }

    pub(super) fn initialize(&self, args: &Args, guided: bool) -> Result<()> {
        let api = Core::new(&self.origin(), None)?;
        let status = api.get("auth/native/status")?;
        let initialized = status["initialized"]
            .as_bool()
            .context("Could not confirm the organization on this server.")?;
        let key = self.key();
        let exists = regular(&key)?;
        if !initialized {
            ensure!(
                exists,
                "The local setup key is missing. Restore your original Goverun profile."
            );
            if guided {
                println!("\nCreate your local organization. You’ll be its first administrator.")
            }
            accounts::sign_in(
                &api,
                "bootstrap",
                args,
                Some(&fs::read_to_string(&key)?),
                Some(&status),
            )?;
        }
        if exists {
            fs::remove_file(key)?
        }
        if !guided && !args.has("stdin") && initialized {
            println!("Run goverun whoami to check your session or goverun login to sign in.");
            if status["passkeys"] == true && status["policy"] != "passkey-only" {
                println!(
                    "Already using a password and an authenticator app? Run goverun passkey add --totp."
                )
            }
        }
        Ok(())
    }

    pub(super) fn networks(&self, app: Option<&str>) -> Result<()> {
        let Some(prefix) = &self.prefix else {
            return Ok(());
        };
        ensure!(
            prefix
                .strip_prefix("10.")
                .and_then(|s| s.parse::<u8>().ok())
                .is_some_and(|n| format!("10.{n}") == *prefix),
            "Use an unallocated private subnet prefix such as 10.245."
        );
        private_dir(&self.state)?;
        let file = self.state.join("networks.json");
        let mut data: Value = if regular(&file)? {
            serde_json::from_slice(&fs::read(&file)?).context("Invalid local network settings.")?
        } else {
            json!({"networks":{}})
        };
        let networks = data
            .get_mut("networks")
            .and_then(Value::as_object_mut)
            .context("Invalid local network settings.")?;
        let base = format!("{prefix}.0.0/24");
        let matches = networks
            .get("default")
            .is_some_and(|v| v["ipam"]["config"][0]["subnet"] == base);
        ensure!(
            networks.is_empty() || matches,
            "Use the original subnet prefix for this local project."
        );
        let mut names = vec!["default".into(), "database".into()];
        if let Some(id) = app {
            names.push(format!("net-{}", id.replace('_', "-")))
        }
        let previous = networks.len();
        for name in names {
            if networks.contains_key(&name) {
                continue;
            }
            let i = networks.len();
            ensure!(i < 256, "Local subnet range exhausted.");
            networks.insert(
                name,
                json!({"ipam":{"config":[{"subnet":format!("{prefix}.{i}.0/24")}]}}),
            );
        }
        if previous != networks.len() {
            atomic_write(&file, serde_json::to_vec(&data)?)?
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn local_subnets_survive_reordering_and_reject_prefix_changes() -> Result<()> {
        let home = tempfile::tempdir()?;
        let mut local = Local {
            home: home.path().to_owned(),
            state: home.path().join(".goverun"),
            project: "gvrtest".into(),
            port: "9100".into(),
            web: "9101".into(),
            fixture: false,
            trial: false,
            prefix: None,
        };
        let file = local.state.join("networks.json");
        let read = || -> Result<Value> {
            let config: Value = serde_json::from_slice(&fs::read(&file)?)?;
            Ok(config["networks"].clone())
        };
        local.networks(Some("catalog"))?;
        assert!(!local.state.exists());

        local.prefix = Some("10.211".into());
        local.networks(None)?;
        local.networks(Some("my_store"))?;
        let before = read()?;
        local.networks(Some("accounting"))?;
        local.networks(Some("my_store"))?;
        let after = read()?;
        let networks = after.as_object().unwrap();
        assert_eq!(networks.len(), 4);
        assert_eq!(before["net-my-store"], networks["net-my-store"]);
        let ranges: HashSet<_> = networks
            .values()
            .map(|v| v["ipam"]["config"][0]["subnet"].as_str().unwrap())
            .collect();
        assert_eq!(ranges.len(), 4);
        assert!(ranges.contains("10.211.0.0/24"));
        for prefix in ["10.212", "10.256", "127.0", "10.01", "junk"] {
            local.prefix = Some(prefix.into());
            assert!(local.networks(None).is_err());
            assert_eq!(read()?, after);
        }
        Ok(())
    }
}
