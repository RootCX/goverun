use super::{
    Installation,
    profile::{directory, regular},
};
use crate::{
    args::Args,
    platform::{atomic_write, private_dir, sha256},
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const BASE: &str = include_str!("../../../../compose.yaml");

// Image references are fixed at build time. Never accept replacements from
// the app, its .env file or environment variables at invocation time.
pub(super) fn core_image() -> &'static str {
    option_env!("GOVERUN_BUILD_CORE_IMAGE").unwrap_or("goverun-core:local")
}

pub(super) fn materialize(home: &Path) -> Result<PathBuf> {
    let image = core_image();
    ensure!(
        regex::Regex::new(r"^[a-z0-9][a-z0-9._:/-]+(@sha256:[0-9a-f]{64})?$")?.is_match(image),
        "Invalid bundled Core image."
    );
    let mut yaml = BASE
        .replace("\r\n", "\n")
        .replace("    build: .\n", "")
        .replace("goverun-core:local", image);
    if image.contains("@sha256:") {
        yaml = yaml.replace("pull_policy: never", "pull_policy: missing")
    }
    ensure!(
        !yaml.contains("build:") && yaml.matches(image).count() == 2,
        "Invalid bundled Compose configuration."
    );
    // The source checkout stores app subdirectories directly under home.
    // Keep an app called "runtime" separate from the bundled configuration.
    let runtime = home.join(if crate::checkout::root().is_some() {
        ".runtime"
    } else {
        "runtime"
    });
    directory(&runtime)?;
    let dir = runtime.join(sha256(&yaml));
    directory(&dir)?;
    private_dir(&dir)?;
    let path = dir.join("compose.yaml");
    if regular(&path)? {
        ensure!(
            fs::read(&path)? == yaml.as_bytes(),
            "The local Compose configuration has been modified. Restore the bundled file."
        );
    } else {
        atomic_write(&path, yaml)?;
    }
    Ok(path)
}

impl Installation {
    pub(super) fn compose(&self) -> Result<Command> {
        let mut cmd = self.command()?;
        cmd.args(["compose", "-f"]).arg(&self.base);
        let mut configs: Vec<_> = self
            .local
            .apps()?
            .iter()
            .map(|app| self.local.state.join(app).join("app.yaml"))
            .collect();
        configs.extend([
            self.local.account_file(),
            self.local.state.join("networks.json"),
        ]);
        for file in configs {
            if regular(&file)? {
                cmd.arg("-f").arg(file);
            }
        }
        Ok(cmd)
    }

    pub(super) fn logged(&self, cmd: &mut Command, dir: &Path) -> Result<()> {
        let file = dir.join("start.log");
        regular(&file)?;
        let log = tempfile::NamedTempFile::new_in(dir)?;
        cmd.stdin(Stdio::null())
            .stdout(log.as_file().try_clone()?)
            .stderr(log.as_file().try_clone()?);
        let status = cmd
            .status()
            .context("Install Docker with Compose and start Docker.")?;
        log.persist(&file)?;
        ensure!(
            status.success(),
            "Docker compose failed. See {}.",
            file.display()
        );
        Ok(())
    }

    pub(super) fn start(&self, only_core: bool, guided: bool) -> Result<()> {
        private_dir(&self.local.state)?;
        self.local.networks(None)?;
        if !self.local.trial {
            println!("Starting Goverun…");
        }
        if let Some(root) = crate::checkout::root() {
            if core_image() == "goverun-core:local" {
                let mut build = self.command()?;
                build.args(["build", "-q", "-t", core_image()]).arg(root);
                self.logged(&mut build, &self.local.state)?;
            }
            if option_env!("GOVERUN_BUILD_SQL_IMAGE").is_none() {
                let mut sql = self.command()?;
                sql.current_dir(root).args([
                    "build",
                    "-q",
                    "-t",
                    "goverun-sql:local",
                    "-f",
                    "docker/Sql.Dockerfile",
                    "docker",
                ]);
                self.logged(&mut sql, &self.local.state)?;
            }
        }
        let mut cmd = self.compose()?;
        cmd.args(["up", "--wait", "--no-build", "--quiet-pull"]);
        if only_core {
            cmd.arg("core");
        }
        self.logged(&mut cmd, &self.local.state)?;
        if !guided && !self.local.trial {
            println!("Goverun is ready at {}/ready", self.local.origin())
        }
        Ok(())
    }

    pub(super) fn up(&self, args: &Args, guided: bool) -> Result<()> {
        if !self.local.fixture {
            self.local.prepare_accounts()?
        }
        self.start(false, guided)?;
        if !self.local.fixture {
            self.local.initialize(args, guided)?
        }
        Ok(())
    }

    pub(super) fn stop(&self) -> Result<()> {
        let exit = self.compose()?.arg("stop").stdin(Stdio::null()).status()?;
        ensure!(exit.success(), "Docker compose failed.");
        Ok(())
    }
}
