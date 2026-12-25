use super::{Tracking, build_status, linked_contract, print_tracking, submit, tracking::Receipt};
use crate::{
    accounts,
    api::{Core, HttpError, safe},
    args::Args,
    artifact::{self, Artifact},
    project::{self, Target, app_id, directory_id, origin, policy, project_link},
    prompts::{choose, confirm, with_default},
    remote::{self, Remote},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{env, path::Path};

const CONTACT: &str = "the contact in your invitation or your platform team";

pub(super) fn first() -> Result<()> {
    if env::var("GOVERUN_SERVER").is_ok_and(|s| !s.is_empty()) {
        return company();
    }
    match choose(
        "Where do you want to deploy?",
        &[
            (
                "Your organization",
                "Sign in and build the current Git commit on your company server.",
            ),
            (
                "This computer",
                "Use Docker and your local Goverun installation.",
            ),
        ],
    )? {
        Some(0) => company(),
        Some(1) => super::command(&["--local".into()]),
        _ => Ok(()),
    }
}

fn sign_in(server: &str, activate: bool, totp: bool) -> Result<()> {
    let mut args = vec!["--server".into(), server.to_owned()];
    if totp {
        args.push("--totp".into())
    }
    accounts::command(if activate { "activate" } else { "login" }, &args)
}

pub(crate) fn company() -> Result<()> {
    let dir = env::current_dir()?;
    let linked = project_link(&dir)?;
    let configured = env::var("GOVERUN_SERVER")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| origin(&s))
        .transpose()?;
    let default = configured
        .as_deref()
        .or_else(|| linked.as_ref().map(|t| t.server.as_str()))
        .unwrap_or("");
    let server = loop {
        let input = with_default("Organization URL", default)?;
        if input.is_empty() {
            return Ok(());
        }
        match origin(&input) {
            Ok(server) => break server,
            Err(e) if configured.is_some() => return Err(e),
            Err(_) => {
                eprintln!("Enter the server address, for example https://goverun.example.com.")
            }
        }
    };
    if let Some(selected) = configured {
        ensure!(
            selected == server,
            "GOVERUN_SERVER selects {selected}. You entered {server}. Check the address before continuing."
        );
    }
    if let Some(target) = &linked {
        ensure!(
            target.server == server,
            "This directory is linked to {}. You entered {server}. Check goverun link before switching servers.",
            target.destination()
        );
    }
    if Core::signed_in(&server)?.is_none() {
        let Some(method) = choose(
            "How would you like to connect?",
            &[
                (
                    "Accept an invitation",
                    "Enter the private code in the hidden field.",
                ),
                ("Sign in", "Use your passkey or company sign-in."),
                (
                    "Use an authenticator app",
                    "Sign in with a password and a time-based code.",
                ),
            ],
        )?
        else {
            return Ok(());
        };
        sign_in(&server, method == 0, method == 2)?;
    }
    if let Some(target) = linked {
        return deploy(&target);
    }
    if !dir.join("Dockerfile").is_file() || !artifact::in_checkout(&dir) {
        println!(
            "From a clean Git checkout with a committed Dockerfile for port 8080, run goverun deploy and choose Your organization."
        );
        return Ok(());
    }
    println!("Link this folder on this computer only. Check it later with goverun link.");
    println!("{} → {server}", safe(&dir.to_string_lossy()));
    let name = policy(&dir)?
        .and_then(|v| v["appId"].as_str().map(String::from))
        .unwrap_or_else(|| directory_id(&dir));
    let app = loop {
        let answer = with_default("Confirm the app ID from your team", &name)?;
        match app_id(&answer, false) {
            Ok(id) => break id,
            Err(e) => eprintln!("{e}"),
        }
    };
    project::link(
        "link",
        &[
            "--server".into(),
            server.clone(),
            "--app".into(),
            app.clone(),
        ],
    )?;
    deploy(&Target {
        server,
        app,
        repository: None,
    })
}

fn authenticate(target: &Target) -> Result<Option<Core>> {
    if let Some(api) = Core::signed_in(&target.server)? {
        return Ok(Some(api));
    }
    println!(
        "Sign in to continue with {} on {}.",
        target.app, target.server
    );
    let Some(method) = choose(
        "How would you like to sign in?",
        &[
            ("Passkey or company sign-in", ""),
            ("Authenticator app", ""),
        ],
    )?
    else {
        return Ok(None);
    };
    sign_in(&target.server, false, method == 1)?;
    Ok(Some(Core::authenticated(&target.server, &Args::default())?))
}

fn check_request(target: &Target, receipt: &Receipt) {
    let build = receipt
        .build_id
        .as_ref()
        .map(|id| format!(" (build {id})"))
        .unwrap_or_default();
    eprintln!("Send this to {CONTACT} before retrying:");
    eprintln!(
        "Please check request {} for {} / {} at commit {}{build}. Was a deployment created?",
        receipt.request_id, target.server, target.app, receipt.commit
    );
}

fn published(remote: &Remote) -> Result<()> {
    let app = remote.app;
    let server = &remote.api.server;
    let command = format!("goverun login {app} --server {server}");
    println!("{app} is published on {server}.");
    if confirm(&format!("Open {app} in your browser?"), true)? {
        match remote::web_link(remote.api, app) {
            Ok(url) => {
                if !accounts::browser::open_app(&url) {
                    println!("Open this private, one-time link within 90 seconds.\n{url}");
                }
                return Ok(());
            }
            Err(e)
                if e.downcast_ref::<HttpError>()
                    .is_some_and(|s| s.status == 403) =>
            {
                println!("Ask {CONTACT} for access to use {app} (app:{app}:invoke).")
            }
            Err(e) => bail!("{e} Open without rebuilding: {command}"),
        }
    }
    println!("Open without rebuilding: {command}");
    Ok(())
}

fn resume(
    target: &Target,
    remote: &Remote,
    tracking: &mut Tracking,
    receipt: &Receipt,
) -> Result<Option<Value>> {
    if let Some(id) = &receipt.deployment_id {
        let job = remote.json(&format!("/{id}"), None)?;
        ensure!(job["id"] == *id, "Deployment ID mismatch.");
        print_tracking(remote, id, &job, true);
        return Ok(Some(remote.follow(id, job, true, receipt.review)?));
    }
    if let (Some(build), Some(hash)) = (&receipt.build_id, &receipt.hash) {
        let job = build_status(remote, build, hash)?;
        let state = job["state"].as_str().context("Missing build state.")?;
        println!("Build {build} · {}", safe(state));
        match state {
            "building" | "queued" => {
                println!("Waiting for the build worker. Check again with goverun deploy.");
                return Ok(None);
            }
            "denied" | "failed" => {
                tracking.clear()?;
                bail!("Build {state}. Ask {CONTACT} to check build {build} before retrying.")
            }
            _ => {}
        }
    }
    // A build can expire after Core accepted the proposal. Missing evidence
    // of a deployment must never cause another upload or submission.
    check_request(target, receipt);
    if confirm(
        "Has your team confirmed this request is closed? Stop tracking it here?",
        false,
    )? {
        tracking.clear()?
    }
    Ok(None)
}

fn send(target: &Target, remote: &Remote, tracking: &mut Tracking) -> Result<Option<Value>> {
    let dir = Path::new(".");
    let contract = linked_contract(dir, &target.app)?;
    let commit = artifact::prepare(dir, target.repository.as_deref())?;
    let question = match &commit.artifact {
        Artifact::Source(_) => {
            println!(
                "{} tracked files, including files filtered later by .dockerignore:",
                commit.files.len()
            );
            for file in &commit.files {
                println!("  {}", safe(file))
            }
            "Send these files for build and deployment?"
        }
        Artifact::Image(digest) => {
            println!(
                "Image {}@{digest}",
                target.repository.as_deref().unwrap_or_default()
            );
            "Submit this image for deployment?"
        }
    };
    if contract.is_some() {
        println!("An independent reviewer must approve the database plan before rollout.")
    }
    println!(
        "{} / {} · commit {}",
        target.server, target.app, commit.commit
    );
    if !confirm(question, false)? {
        println!("Nothing sent. When ready, run goverun deploy.");
        return Ok(None);
    }
    tracking.begin(target, commit.commit, contract.is_some())?;
    Ok(Some(submit(
        remote,
        &Args::default(),
        commit.artifact,
        contract,
        true,
        Some(tracking),
    )?))
}

pub(super) fn deploy(target: &Target) -> Result<()> {
    let mut tracking = Tracking::open(target)?;
    if let Some(r) = &tracking.saved {
        println!(
            "Resuming {} / {} · commit {} · request {}",
            target.server, target.app, r.commit, r.request_id
        );
    }
    let Some(api) = authenticate(target)? else {
        return Ok(());
    };
    let app = &target.app;
    let permission = format!("admin:workloads.deploy:{app}");
    let grants = api.get("permissions")?;
    let grants = grants["permissions"].as_array().with_context(|| {
        format!("Could not verify access. Ask {CONTACT} to check the server version.")
    })?;
    ensure!(
        grants.iter().any(|grant| grant == &permission
            || matches!(
                grant.as_str(),
                Some("*" | "admin:*" | "admin:workloads.deploy" | "admin:workloads.deploy:*")
            )),
        "No files sent. Ask {CONTACT} for {permission} on {}. Then run goverun deploy.",
        target.server
    );
    let remote = Remote { api: &api, app };
    let result = if let Some(receipt) = tracking.saved.clone() {
        resume(target, &remote, &mut tracking, &receipt)
    } else {
        send(target, &remote, &mut tracking)
    };
    let job = match result {
        Ok(None) => return Ok(()),
        Ok(Some(job)) => job,
        Err(e) => {
            if let Some(r) = &tracking.saved {
                if r.deployment_id.is_some() || r.build_id.is_some() {
                    eprintln!("Resume tracking with goverun deploy. No files will be resent.");
                } else {
                    check_request(target, r)
                }
            }
            return Err(e);
        }
    };
    let hint = match job["state"].as_str() {
        Some("deployed") => {
            tracking.clear()?;
            return published(&remote);
        }
        Some("failed") => "rollout and logs",
        Some("expired") => "the approval window",
        Some("denied") => "image approval and review",
        _ => bail!("Unknown deployment state. Check goverun deploy before retrying."),
    };
    tracking.clear()?;
    if let Some(reason) = job["reason"].as_str() {
        eprintln!("{}", safe(reason))
    }
    let id = job["id"]
        .as_str()
        .context("Missing deployment ID from Core.")?;
    eprintln!("Ask {CONTACT} to check {hint} for deployment {id} before retrying.");
    bail!(crate::Failed)
}
