//! Verify a handoff with the installed binary and the developer's default
//! profile. Each step runs in a fresh process, even after creating a link.
use crate::{
    args::Args,
    platform::capture,
    project::{app_id, policy},
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    env,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const DONE: &str = "Local deployment verified · temporary project removed";
const FAILED: &str = "Local deployment has not been verified.";

fn clean_command(binary: &Path) -> Command {
    let mut command = Command::new(binary);
    for (name, _) in env::vars_os() {
        let key = name.to_string_lossy().to_ascii_uppercase();
        if key.starts_with("GOVERUN_") || key.starts_with("COMPOSE_") {
            command.env_remove(name);
        }
    }
    command
}

pub fn command(raw: &[String]) -> Result<()> {
    let binary = dunce::canonicalize(env::current_exe()?)?;
    let root = dunce::canonicalize(".")?;
    ensure!(
        !crate::platform::within(&root, &binary),
        "Use an installed Goverun CLI outside the app directory."
    );
    verify(&binary, &root, raw)
}

fn verify(binary: &Path, root: &Path, raw: &[String]) -> Result<()> {
    let args = Args::parse(raw, &["app", "compose", "sample", "probe"], &["link"])?;
    ensure!(
        args.positional.is_empty(),
        "Run goverun ready from the app directory."
    );
    let linking = args.has("compose") || args.has("link");
    ensure!(
        args.get("compose")
            .is_none_or(|s| !s.is_empty() && !args.has("link")),
        "Choose a Compose service or --link for a loopback URL."
    );
    ensure!(
        !args.has("sample"),
        "Verify a fresh deployment without --sample. Sample rows do not transfer to the signed deployment."
    );
    let config = root.join("governance.json").try_exists()?;
    if let Some(id) = args.get("app") {
        app_id(id, false)?;
        ensure!(
            !linking && !config && !root.join("manifest.json").try_exists()?,
            "Use the app ID declared in the project."
        );
    }
    if let Some(probe) = args.get("probe") {
        crate::local::validate_probe(probe)?
    }
    ensure!(!linking || config, "Prepare the app policy before linking.");

    let run = || clean_command(binary);
    if linking {
        let mut inspect = run();
        inspect.args(["inspect", "--link"]);
        if let Some(service) = args.get("compose") {
            inspect.args(["--compose", service]);
        } else if let Some(source) = env::var_os("GOVERUN_DEV_DATABASE_URL") {
            inspect.env("GOVERUN_DEV_DATABASE_URL", source);
        }
        ensure!(inspect.stdin(Stdio::null()).status()?.success(), "{FAILED}");
    }

    let config = policy(root)?;
    let automatic = if let Some(config) = &config {
        let tables = config["tables"]
            .as_object()
            .context("Missing policy tables.")?;
        let auto = tables.values().any(|t| t["provision"].is_object());
        ensure!(
            auto || !tables.values().any(|t| t["scope"] == "mapped"),
            "A manual profile needs a verified identity link. A fresh deployment cannot verify that link."
        );
        auto
    } else {
        false
    };
    let mut trial = run();
    trial.args(["check", "--trial"]);
    for key in ["app", "probe"] {
        if let Some(value) = args.get(key) {
            trial.arg(format!("--{key}")).arg(value);
        }
    }
    let trial = trial
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()?;
    let stdout = std::str::from_utf8(&trial.stdout).context(FAILED)?;
    for line in stdout
        .lines()
        .filter(|s| !s.contains("Local deployment verified"))
    {
        println!("{line}")
    }
    let evidence = if automatic {
        "Two committed SQL bindings · same private profile"
    } else {
        "Committed SQL binding verified"
    };
    ensure!(
        trial.status.success()
            && stdout.trim_end().lines().next_back() == Some(DONE)
            && (config.is_none() || stdout.lines().any(|line| line == evidence)),
        "{FAILED}"
    );

    println!("{}", assessment(binary, &args));
    Ok(())
}

fn assessment(binary: &Path, args: &Args) -> String {
    let run = || clean_command(binary);
    let who = capture(
        run().args(["whoami", "--json"]),
        None,
        1024 * 1024,
        Duration::from_secs(25),
    )
    .ok()
    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    .and_then(|profile| profile["canDeployLocally"].as_bool());
    match who {
        None => String::from(
            "Trial passed. Local access unverified. Run goverun up or sign in with goverun login.",
        ),
        Some(false) => {
            String::from("Trial passed. A local administrator must sign in before deployment.")
        }
        Some(true) => {
            let unlinked = capture(run().arg("link"), None, 8192, Duration::from_secs(15))
                .is_ok_and(|bytes| {
                    String::from_utf8_lossy(&bytes).trim() == "No company deployment link."
                });
            let local = if unlinked { "" } else { " --local" };
            let app = args
                .get("app")
                .map(|id| format!(" --app {id}"))
                .unwrap_or_default();
            format!("{DONE}\nLocal administrator verified. Run goverun deploy{local}{app}")
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn only_a_verified_administrator_receives_the_local_deploy_command() {
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("installed");
        let args = Args::parse(&["--app".into(), "shop".into()], &["app"], &[]).unwrap();
        let output = |profile: &str, link: &str| {
            fs::write(
                &executable,
                format!(
                    r#"#!/bin/sh
case "$*" in
  'whoami --json') echo '{profile}' ;;
  link) echo '{link}' ;;
  *) exit 4 ;;
esac
"#
                ),
            )
            .unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
            assessment(&executable, &args)
        };
        let missing = output("malformed private value", "");
        assert!(
            missing.contains("unverified")
                && !missing.contains("private")
                && !missing.contains("goverun deploy")
        );
        let member = output(r#"{"canDeployLocally":false}"#, "");
        assert!(
            member.contains("administrator must sign in") && !member.contains("goverun deploy")
        );
        let admin = r#"{"canDeployLocally":true}"#;
        assert!(
            output(admin, "No company deployment link.").ends_with("goverun deploy --app shop")
        );
        assert!(
            output(admin, "shop · https://company.test")
                .ends_with("goverun deploy --local --app shop")
        );
    }

    #[test]
    fn checks_trial_evidence_and_runs_account_check_in_a_new_process() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("governance.json");
        fs::write(
            &file,
            r#"{"version":2,"appId":"shop","tables":{"items":{"scope":"user","owner":"uid"}}}"#,
        )
        .unwrap();
        let program = root.path().join("installed");
        let account = root.path().join("whoami");
        let fake = |output: &str| {
            fs::write(
                &program,
                format!(
                    r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$1" in
    check)
        test "$*" = "check --trial --probe /account"
        echo '{output}'
        ;;
    whoami) echo 'malformed' >whoami; cat whoami;;
    *) exit 3;;
esac
"#
                ),
            )
            .unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        };
        let run = || {
            verify(
                &program,
                root.path(),
                &["--probe".into(), "/account".into()],
            )
        };
        for output in ["HTTP 200", DONE] {
            fake(output);
            assert!(run().is_err() && !account.exists());
        }
        fake(&format!("Committed SQL binding verified\n{DONE}"));
        run().unwrap();
        assert!(account.exists());
        fs::write(&file,r#"{"version":2,"appId":"shop","tables":{"people":{"scope":"mapped","owner":"id","provision":{"name":"displayName"}}}}"#).unwrap();
        assert!(run().is_err());
        fake(&format!(
            "Two committed SQL bindings · same private profile\n{DONE}"
        ));
        run().unwrap();
        fs::write(
            &file,
            r#"{"version":2,"appId":"shop","tables":{"people":{"scope":"mapped","owner":"id"}}}"#,
        )
        .unwrap();
        assert!(run().unwrap_err().to_string().contains("manual profile"));
    }
}
