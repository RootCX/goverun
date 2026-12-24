//! Keep credentials on stdin and check mounted Secret versions without
//! printing the contents of the gateway registry on a terminal.
use super::{Tenant, package::app_name};
use crate::platform::{random, sha256};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
    thread,
    time::Duration,
};

const REGISTRY: &str = "rootcx-pool-users";
const INVALID: &str = "Invalid gateway registry.";
struct Registry {
    version: String,
    digest: String,
    users: BTreeMap<String, String>,
}

impl Registry {
    fn fetch(t: &Tenant) -> Result<Self> {
        let object = t.json(&["get", "secret", REGISTRY, "-o", "json"])?;
        let version = object["metadata"]["resourceVersion"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context(INVALID)?
            .to_owned();
        let data = STANDARD
            .decode(object["data"]["users"].as_str().context(INVALID)?)
            .context(INVALID)?;
        let digest = sha256(&data);
        static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"^"(pool_[a-z][a-z0-9_]{0,40})" "([0-9a-f]{64})"$"#).unwrap()
        });
        let mut users = BTreeMap::new();
        for line in std::str::from_utf8(&data)
            .context(INVALID)?
            .lines()
            .filter(|s| !s.trim().is_empty())
        {
            let captures = ENTRY.captures(line).context(INVALID)?;
            ensure!(
                users
                    .insert(captures[1].to_owned(), captures[2].to_owned())
                    .is_none(),
                "{INVALID}"
            );
        }
        Ok(Self {
            version,
            digest,
            users,
        })
    }

    fn set(&mut self, login: &str, password: Option<&str>) -> Option<Value> {
        if let Some(password) = password {
            self.users.insert(login.into(), password.into());
        } else {
            self.users.remove(login);
        }
        let content = self
            .users
            .iter()
            .map(|(name, secret)| format!("\"{name}\" \"{secret}\"\n"))
            .collect::<String>();
        let digest = sha256(&content);
        if self.digest == digest {
            return None;
        }
        self.digest = digest;
        Some(
            json!([{"op":"test","path":"/metadata/resourceVersion","value":self.version},
            {"op":"replace","path":"/data/users","value":STANDARD.encode(content)}]),
        )
    }
}

fn patch(t: &Tenant, change: &Value) -> Result<()> {
    let mut cmd = t.kube()?;
    cmd.args(["patch", "secret", REGISTRY, "--type=json"]);
    let bytes = serde_json::to_vec(change)?;
    #[cfg(unix)]
    {
        super::super::cluster::output(cmd.arg("--patch-file=/dev/stdin"), Some(bytes), 45)?;
    }
    #[cfg(windows)]
    {
        // kubectl requires a filename for JSON patches on Windows. The
        // profile verifies its private ACL and NamedTempFile unlinks on drop.
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new_in(crate::platform::profile()?)?;
        crate::windows::verify_windows(file.path(), true)?;
        file.write_all(&bytes)?;
        file.flush()?;
        super::super::cluster::output(cmd.arg("--patch-file").arg(file.path()), None, 45)?;
    }
    Ok(())
}

pub(super) fn configure(t: &Tenant, app: &str, enabled: bool) -> Result<Option<String>> {
    ensure!(app_name(app), "Invalid gateway login.");
    let login = format!("pool_{app}");
    let password = if enabled {
        Some(hex::encode(random::<32>()?))
    } else {
        None
    };
    for attempt in 1..=8 {
        let mut registry = Registry::fetch(t)?;
        if let Some(change) = registry.set(&login, password.as_deref())
            && patch(t, &change).is_err()
        {
            ensure!(attempt < 8, "Gateway registry update failed.");
            thread::sleep(Duration::from_millis(200 * attempt));
            continue;
        }
        reload(t, &login, password.as_deref(), registry.digest)?;
        return Ok(password);
    }
    unreachable!()
}

// The Alpine connector already includes both BusyBox applets. Only a file
// digest crosses the pod boundary. On unrelated concurrent edits remember
// each confirmed registry version that still has our exact login entry.
fn reload(t: &Tenant, login: &str, password: Option<&str>, digest: String) -> Result<()> {
    let mut accepted = BTreeSet::from([digest]);
    for attempt in 0..70 {
        if attempt > 0 {
            thread::sleep(Duration::from_secs(2));
            let current = Registry::fetch(t)?;
            ensure!(
                current.users.get(login).map(String::as_str) == password,
                "The gateway login changed during deployment."
            );
            accepted.insert(current.digest);
        }
        let pods = t.json(&["get", "pods", "-l", "component=core", "-o", "json"])?;
        let active = pods["items"]
            .as_array()
            .context("Missing Core pod list.")?
            .iter()
            .filter(|pod| pod["metadata"]["deletionTimestamp"].is_null());
        let mut mounted = Vec::new();
        for pod in active {
            let name = pod["metadata"]["name"]
                .as_str()
                .filter(|s| !s.is_empty() && s.split('.').all(super::super::cluster::label))
                .context("Invalid gateway pod name.")?;
            let result = t.read(&[
                "exec",
                name,
                "-c",
                "sql-gateway",
                "--",
                "/bin/busybox",
                "sha256sum",
                "/pool-users/users",
            ]);
            if !result
                .as_deref()
                .ok()
                .and_then(|s| s.split_whitespace().next())
                .is_some_and(|s| accepted.contains(s))
            {
                mounted.clear();
                break;
            }
            mounted.push(name);
        }
        if !mounted.is_empty()
            && mounted.iter().all(|name| {
                t.read(&[
                    "exec",
                    name,
                    "-c",
                    "sql-gateway",
                    "--",
                    "/bin/busybox",
                    "kill",
                    "-HUP",
                    "1",
                ])
                .is_ok()
            })
        {
            return Ok(());
        }
    }
    bail!("Gateway did not reload its Secret.")
}
