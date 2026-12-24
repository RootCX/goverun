use super::{app::App, compose::core_image, operator::BINARY};
use crate::{
    api::hash,
    docker::Docker,
    platform::{capture, capture_output},
};
use anyhow::{Context, Result, ensure};
use std::time::Duration;

const LIMITS: [&str; 3] = [
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--pids-limit=256",
];

pub(super) fn startup(app: &App) -> Result<()> {
    let docker = Docker::local()?;
    println!("Checking container startup with no network or credentials…");
    let error = "Could not build the app. Check Docker and the Dockerfile.";
    let result = capture_output(
        docker.command()?.args(["build", "-q"]).arg(&app.dir),
        None,
        8192,
        Duration::from_secs(600),
    )
    .context(error)?;
    let image = std::str::from_utf8(&result)?.trim();
    ensure!(image.strip_prefix("sha256:").is_some_and(hash), "{error}");
    let core = core_image();
    if docker.output(&["image", "inspect", core], None).is_err() {
        ensure!(
            core.contains("@sha256:"),
            "Build the local Core image before checking from source."
        );
        capture(
            docker.command()?.args(["pull", core]),
            None,
            4 * 1024 * 1024,
            Duration::from_secs(180),
        )
        .context("Docker pull failed during the startup check.")?;
    }
    let mut create = docker.command()?;
    create
        .args(["create", "--network=none"])
        .args(LIMITS)
        .args([
            "--init",
            "-e",
            "PORT=8080",
            "-e",
            &format!("GOVERUN_APP={}", app.id),
        ]);
    if app.sql() {
        create.args([
            "-e",
            "DATABASE_URL=postgresql://app@127.0.0.1:1/goverun?sslmode=disable",
        ]);
    }
    let result = capture(create.arg(image), None, 8192, Duration::from_secs(30))
        .context("Docker create failed during the startup check.")?;
    let id = std::str::from_utf8(&result)?.trim();
    ensure!(hash(id), "Unexpected Docker container ID.");
    let run = || -> Result<()> {
        docker.output(&["start", id], None)?;
        capture(
            docker
                .command()?
                .args(["run", "--rm", &format!("--network=container:{id}")])
                .args(LIMITS)
                .args(["--entrypoint", BINARY, core, "probe"]),
            None,
            8192,
            Duration::from_secs(45),
        )?;
        Ok(())
    };
    let result = run();
    docker
        .output(&["rm", "-fv", id], None)
        .context("Docker rm failed during the startup check.")?;
    result.context("Could not verify startup on 0.0.0.0:8080. Start HTTP before opening SQL connections. Defer pings, migrations and external calls.")?;
    println!("Startup checked · port 8080 · no deployment");
    Ok(())
}
