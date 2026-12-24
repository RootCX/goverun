use super::{
    Installation, Local,
    profile::{directory, regular},
};
use crate::{api::session_file, platform::capture, prompts};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, IsTerminal},
    path::Path,
    process::Command,
    time::Duration,
};

const KEPT: &str = "Could not complete the local Docker command. Check Docker and retry. Local credentials were kept.";

impl Local {
    pub(super) fn apps(&self) -> Result<Vec<String>> {
        let mut apps = Vec::new();
        if !directory(&self.state)? {
            return Ok(apps);
        }
        for e in fs::read_dir(&self.state)? {
            let entry = e?;
            let Some(name) = entry.file_name().to_str().map(String::from) else {
                continue;
            };
            if !crate::project::identifier(&name) || name.len() > 31 || !entry.file_type()?.is_dir()
            {
                continue;
            }
            if regular(&entry.path().join("app.yaml"))? || regular(&entry.path().join("password"))?
            {
                apps.push(name)
            }
        }
        apps.sort();
        Ok(apps)
    }

    pub(super) fn has_installation(&self) -> Result<bool> {
        if !directory(&self.home)? || !directory(&self.state)? {
            return Ok(false);
        }
        Ok(regular(&self.account_file())
            .context("Cannot read the local account profile. Check accounts.json and retry.")?
            || regular(&self.key())?
            || regular(&self.state.join("start.log"))?
            || !self.apps()?.is_empty())
    }

    pub(super) fn mismatch(&self) -> String {
        format!(
            "Docker project {} does not match this local profile. Check your Docker context, Goverun project, home and ports.",
            self.project
        )
    }

    fn confirm(&self) -> Result<bool> {
        ensure!(
            io::stdin().is_terminal() && io::stderr().is_terminal(),
            "Reset requires confirmation. Run goverun down -v in a terminal or add --yes to erase local data."
        );
        eprintln!(
            "This permanently deletes the local organization, accounts, apps, data and audit history.\nYour source files and development databases stay intact."
        );
        let answer = prompts::ask(&format!("Reset {} [y/N]", self.project), false)?;
        Ok(matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes"))
    }
}

fn output(cmd: &mut Command, body: Option<Vec<u8>>) -> Result<String> {
    let bytes = capture(cmd, body, 8 * 1024 * 1024, Duration::from_secs(120)).context(KEPT)?;
    Ok(String::from_utf8(bytes).context(KEPT)?.trim().to_owned())
}

fn remove_file(path: &Path) -> Result<()> {
    if regular(path)? {
        fs::remove_file(path)?
    }
    Ok(())
}

impl Installation {
    fn containers(&self) -> Result<String> {
        output(
            self.command()?.args([
                "ps",
                "-a",
                "--filter",
                &format!("label=com.docker.compose.project={}", self.local.project),
                "--format",
                r#"{{.ID}} {{.Label "com.docker.compose.project.config_files"}}"#,
            ]),
            None,
        )
    }

    fn volume(&self) -> Result<String> {
        let template = concat!(
            r#"{{.Name}} {{.Label "com.docker.compose.project"}} "#,
            r#"{{.Label "com.docker.compose.volume"}} {{.Label "io.goverun.profile"}}"#
        );
        let filter = format!("name=^{}_postgres-data$", self.local.project);
        output(
            self.command()?
                .args(["volume", "ls", "--filter", &filter, "--format", template]),
            None,
        )
    }

    pub(super) fn verify(&self, config: &Option<Value>) -> Result<()> {
        let local = &self.local;
        let expected = if config.is_some() {
            local.account_file()
        } else {
            self.base.clone()
        };
        let expected = dunce::canonicalize(expected)?;
        let mismatch = || local.mismatch();
        for row in self.containers()?.lines().filter(|s| !s.is_empty()) {
            let (_, files) = row.split_once(' ').with_context(mismatch)?;
            ensure!(
                files
                    .split(',')
                    .filter_map(|s| dunce::canonicalize(s).ok())
                    .any(|p| p == expected),
                "{}",
                mismatch()
            );
        }
        let db = self.volume()?;
        if db.is_empty() {
            ensure!(config.is_none() || regular(&local.key())?, "{}", mismatch());
        } else {
            let label = config
                .as_ref()
                .and_then(|v| {
                    v["volumes"]["postgres-data"]["labels"]["io.goverun.profile"].as_str()
                })
                .unwrap_or_default();
            let project = &local.project;
            ensure!(
                db == format!("{project}_postgres-data {project} postgres-data {label}").trim(),
                "{}",
                mismatch()
            );
        }
        Ok(())
    }

    pub(super) fn down(&self, volumes: bool, yes: bool) -> Result<()> {
        let local = &self.local;
        let apps = local.apps()?;
        let session = session_file(&local.origin())?;
        if volumes {
            directory(&crate::platform::profile()?.join("sessions"))?;
            regular(&session)?;
            // Reject unsafe profile paths before removing any Docker resources.
            for app in &apps {
                for file in ["app.yaml", "password", "start.log"] {
                    regular(&local.state.join(app).join(file))?;
                }
            }
            for file in [
                "networks.json",
                "start.log",
                "bootstrap.key",
                "accounts.json",
            ] {
                regular(&local.state.join(file))?;
            }
            if !yes && !local.confirm()? {
                println!("Cancelled. Nothing changed.");
                return Ok(());
            }
        }
        // Never load app overrides, their volume declarations or profile
        // credentials during teardown. Use only the bundled base and names.
        let mut networks = json!({});
        for app in &apps {
            networks[format!("net-{}", app.replace('_', "-"))] = json!({})
        }
        let overlay = json!({"networks":networks,"services":{"core":{"networks":networks}}});
        println!("Stopping Goverun…");
        let mut cmd = self.command()?;
        cmd.args(["compose", "-p", &local.project, "-f"])
            .arg(&self.base)
            .args(["-f", "-", "down", "--remove-orphans"]);
        if volumes {
            cmd.arg("--volumes");
        }
        output(&mut cmd, Some(serde_json::to_vec(&overlay)?))?;
        if !self.containers()?.is_empty() || (volumes && !self.volume()?.is_empty()) {
            bail!(
                "Local resources are still in use. Local credentials were kept. Close other containers and retry."
            )
        }
        if !volumes {
            println!("Local data kept. Run goverun up to resume.");
            return Ok(());
        }
        for app in apps {
            let dir = local.state.join(&app);
            if !directory(&dir)? {
                continue;
            }
            for name in ["app.yaml", "password", "start.log"] {
                remove_file(&dir.join(name))?;
            }
            if fs::read_dir(&dir)?.next().is_none() {
                fs::remove_dir(dir)?;
            }
        }
        remove_file(&session)?;
        for name in [
            "networks.json",
            "start.log",
            "bootstrap.key",
            "accounts.json",
        ] {
            remove_file(&local.state.join(name))?;
        }
        println!("Local installation reset. Run goverun up to start fresh.");
        Ok(())
    }
}
