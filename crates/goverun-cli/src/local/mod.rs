mod app;
mod check;
mod compose;
mod down;
mod guide;
pub use guide::command as guide;
mod operator;
mod profile;
mod settings;
mod trial;

pub use app::{check, deploy};
pub use operator::{fixture, fixture_selected};

use crate::{
    args::Args,
    docker::Docker,
    platform::{private_dir, profile as home},
};
use anyhow::{Context, Result, bail, ensure};
pub use settings::{fixtures, project_name, state};
use std::{env, fs::File, path::PathBuf, process::Command};
pub(crate) use trial::validate as validate_probe;

struct Local {
    home: PathBuf,
    state: PathBuf,
    project: String,
    port: String,
    web: String,
    fixture: bool,
    trial: bool,
    prefix: Option<String>,
}

impl Local {
    fn current() -> Result<Self> {
        let state = state()?;
        let home = if crate::checkout::root().is_some() {
            state.clone()
        } else {
            home()?
        };
        let project = project_name();
        let fixture = fixtures(&project)?;
        ensure!(
            regex::Regex::new("^[a-z0-9][a-z0-9_-]*$")?.is_match(&project),
            "Invalid local project name."
        );
        let port = env::var("GOVERUN_CORE_PORT").unwrap_or_else(|_| "9100".into());
        let web = env::var("GOVERUN_WEB_PORT").unwrap_or_else(|_| "9101".into());
        ensure!(
            [&port, &web]
                .iter()
                .all(|s| crate::api::positive_id(s) && s.parse::<u16>().is_ok()),
            "Invalid local port."
        );
        ensure!(port != web, "Use different Core and web ports.");
        let prefix = env::var("GOVERUN_SUBNET_PREFIX")
            .ok()
            .filter(|s| !s.is_empty());
        Ok(Self {
            home,
            state,
            project,
            port,
            web,
            fixture,
            trial: false,
            prefix,
        })
    }

    fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn account_file(&self) -> PathBuf {
        self.state.join("accounts.json")
    }
    fn key(&self) -> PathBuf {
        self.state.join("bootstrap.key")
    }

    fn open(self) -> Result<Installation> {
        self.open_with(Docker::local()?)
    }

    fn open_with(self, docker: Docker) -> Result<Installation> {
        profile::directory(&self.home)?;
        private_dir(&self.home)?;
        let lockfile = self.home.join("local.lock");
        profile::regular(&lockfile)?;
        let lock = File::options().create(true).append(true).open(lockfile)?;
        lock.try_lock()
            .context("Another local Goverun command is running. Try again when it finishes.")?;
        profile::directory(&self.state)?;
        let config = self.read_accounts()?;
        let base = compose::materialize(&self.home)?;
        let installation = Installation {
            local: self,
            docker,
            base,
            _lock: lock,
        };
        installation.verify(&config)?;
        Ok(installation)
    }
}

struct Installation {
    local: Local,
    docker: Docker,
    base: PathBuf,
    _lock: File,
}

impl Installation {
    fn command(&self) -> Result<Command> {
        let mut cmd = self.docker.command()?;
        cmd.current_dir(&self.local.home)
            .env("COMPOSE_PROJECT_NAME", &self.local.project)
            .env("COMPOSE_DISABLE_ENV_FILE", "1")
            .env("GOVERUN_CORE_PORT", &self.local.port)
            .env("GOVERUN_WEB_PORT", &self.local.web);
        Ok(cmd)
    }
}

pub fn lifecycle(cmd: &str, raw: &[String]) -> Result<()> {
    if env::var_os("GOVERUN_SERVER").is_some()
        || raw
            .iter()
            .any(|a| a == "--server" || a.starts_with("--server="))
    {
        if cmd == "down" {
            bail!("goverun down only works locally. Remove --server or unset GOVERUN_SERVER.")
        }
        bail!(
            "A company server is selected. Pass --server explicitly for company changes or unset GOVERUN_SERVER for local use."
        )
    }
    let flags: &[&str] = match cmd {
        "down" => &["volumes", "yes"],
        "up" => &["stdin", "totp", "no-browser"],
        _ => &[],
    };
    let args = if cmd == "stop" {
        let args = Args::application(raw, &[], flags)?;
        ensure!(args.positional.is_empty(), "Check goverun stop --help.");
        args
    } else {
        Args::options_only(raw, &[], flags)?
    };
    ensure!(
        !args.has("yes") || args.has("volumes"),
        "Use --yes only with goverun down -v."
    );
    ensure!(
        cmd != "up" || args.options.len() <= 1,
        "Choose --totp, --no-browser or --stdin."
    );
    let local = Local::current()?;
    if cmd == "up"
        && !local.fixture
        && !args.has("stdin")
        && crate::prompts::interactive()
        && env::var_os("GOVERUN_TOKEN").is_none_or(|v| v.is_empty())
    {
        return welcome(&args, false);
    }
    if cmd == "down" && !local.has_installation()? {
        println!("No local installation to remove. Run goverun up to start.");
        return Ok(());
    }
    let install = local.open()?;
    match cmd {
        "up" => install.up(&args, false),
        "stop" => install.stop(),
        "down" => install.down(args.has("volumes"), args.has("yes")),
        _ => unreachable!(),
    }
}

pub fn welcome(args: &Args, allow_join: bool) -> Result<()> {
    let choices = [
        (
            "Docker Compose",
            "Try a sample app or deploy your own on this computer.",
        ),
        (
            "Kubernetes",
            "Set up Goverun for your team on an existing cluster with Helm.",
        ),
        (
            "OpenShift",
            "Use Helm with OpenShift networking and security settings.",
        ),
        (
            "Connect to your organization",
            "Sign in or accept an invitation.",
        ),
    ];
    let Some(choice) = crate::prompts::choose(
        "Where do you want to run Goverun?",
        &choices[..if allow_join { 4 } else { 3 }],
    )?
    else {
        return Ok(());
    };
    ensure!(
        env::var_os("GOVERUN_TOKEN").is_none_or(|v| v.is_empty()),
        "Use an interactive session without GOVERUN_TOKEN."
    );
    match choice {
        0 => {
            ensure!(
                env::var_os("GOVERUN_SERVER").is_none(),
                "Unset GOVERUN_SERVER for local use."
            );
            Local::current()?.open()?.up(args, true)?;
            guide::menu(args)
        }
        3 => crate::deploy::company(),
        _ => crate::operator::install(choice == 2),
    }
}
