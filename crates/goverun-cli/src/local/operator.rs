use super::{Installation, Local, fixtures, project_name};
use crate::{
    api::positive_id,
    args::Args,
    platform::capture_output,
    project::{app_id, identifier},
    remote::batch,
};
use anyhow::{Context, Result, ensure};
use std::{env, process::Stdio, time::Duration};

pub(super) const BINARY: &str = "/usr/local/bin/goverun-local";

pub(super) struct Operator<'a> {
    pub installation: &'a Installation,
    pub token: Option<String>,
}

impl Operator<'_> {
    pub(super) fn run(
        &self,
        args: &[&str],
        body: Vec<u8>,
        secret: Option<&str>,
        web: bool,
    ) -> Result<String> {
        let install = self.installation;
        let mut cmd = install.compose()?;
        cmd.args([
            "run",
            "--rm",
            "--no-deps",
            "-T",
            "-e",
            "GOVERUN_WEB",
            "-e",
            "CONNECTOR_SECRET",
        ])
        .env("GOVERUN_WEB", if web { "1" } else { "0" });
        if let Some(secret) = secret {
            cmd.env("CONNECTOR_SECRET", secret);
        }
        let input = if let Some(token) = &self.token {
            ensure!(
                !install.local.fixture,
                "Use a separate profile for test fixtures."
            );
            cmd.args(["-e", "GOVERUN_SIGNED=1"]);
            [token.as_bytes(), b"\n", &body].concat()
        } else {
            ensure!(
                install.local.fixture,
                "Run goverun up to create your organization first."
            );
            cmd.args(["-e", "GOVERUN_TEST_FIXTURES=1"]);
            body
        };
        cmd.arg("operator").args(args);
        if install.local.trial {
            cmd.stderr(Stdio::null());
        }
        let result = capture_output(
            &mut cmd,
            Some(input),
            8 * 1024 * 1024,
            Duration::from_secs(600),
        )
        .context("Docker compose failed.")?;
        Ok(String::from_utf8(result)?)
    }
}

pub fn fixture_selected(raw: &[String]) -> Result<bool> {
    Ok(env::var_os("GOVERUN_SERVER").is_none()
        && !raw
            .iter()
            .any(|a| a == "--server" || a.starts_with("--server="))
        && fixtures(&project_name())?)
}

pub fn fixture(cmd: &str, raw: &[String]) -> Result<()> {
    ensure!(
        fixture_selected(raw)?,
        "{}",
        if cmd == "audit" {
            "Use goverun audit APP --json."
        } else {
            "Use a reviewed import for existing rows."
        }
    );
    let named = matches!(cmd, "seed" | "link-user" | "unlink-user");
    let args = Args::parse(
        raw,
        if named { &["app"] } else { &[] },
        if cmd == "audit" { &["raw"] } else { &[] },
    )?;
    let pos = &args.positional;
    let (name, rest) = if named {
        (
            args.get("app").context("Supply --app APP.")?,
            pos.as_slice(),
        )
    } else {
        (
            pos.first().context("Supply a local app.")?.as_str(),
            &pos[1..],
        )
    };
    let id = app_id(name, false)?;
    let mut op = vec![cmd, id.as_str()];
    let user = |u: &str| identifier(u) && u.len() <= 31;
    let mut body = vec![];
    match cmd {
        "seed" => {
            ensure!(
                rest.len() == 1,
                "Supply a synthetic JSON file with table and rows."
            );
            body = batch(&rest[0])?.0;
        }
        "link-user" | "unlink-user" => {
            ensure!(
                rest.len() == 2 && user(&rest[0]),
                "Supply a local test user name and customer ID, e.g. --app shop paul 42."
            );
            ensure!(
                positive_id(&rest[1]) && rest[1].parse::<i64>().is_ok(),
                "Customer ID must be a positive integer."
            );
            op.extend([rest[0].as_str(), rest[1].as_str()]);
        }
        "audit" => ensure!(
            rest.is_empty() && args.has("raw"),
            "Use goverun audit APP --json."
        ),
        "access" | "login" => {
            let users = if cmd == "access" {
                let mode = rest
                    .first()
                    .context("Choose viewer, editor, editor-delete or none.")?
                    .as_str();
                ensure!(
                    matches!(mode, "viewer" | "editor" | "editor-delete" | "none"),
                    "Choose viewer, editor, editor-delete or none."
                );
                op.push(mode);
                &rest[1..]
            } else {
                rest
            };
            ensure!(
                users.len() <= 1 && users.iter().all(|u| user(u)),
                "Check the command and local user name with ./goverun help."
            );
            op.extend(users.iter().map(String::as_str));
        }
        _ => unreachable!(),
    }
    let install = Local::current()?.open()?;
    let operator = Operator {
        installation: &install,
        token: None,
    };
    print!("{}", operator.run(&op, body, None, true)?);
    Ok(())
}
