use crate::{
    api::{Core, hash, safe, uuid},
    args::Args,
    artifact::{Artifact, commit_artifact},
    inspect::{self, source::Source},
    platform::sha256,
    project::{app_id, origin, policy, project_link},
    remote::{Remote, batch},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn adoption(file: &str, tables: &Value) -> Result<Value> {
    let (bytes, summary) = batch(file)?;
    let table = &tables[summary["table"].as_str().unwrap()];
    let mapped = table["scope"] == "mapped";
    if mapped
        && tables
            .as_object()
            .is_some_and(|t| t.values().any(|v| v.get("provision").is_some()))
    {
        bail!(
            "Automatic profiles cannot import mapped rows. Use manual identity links for existing data."
        );
    }
    if table["scope"] == "shared" || (mapped && table["owner"] == "id") {
        return Ok(summary);
    }
    let error = "Adopt only insertable user or mapped rows, a shared catalog or a mapped identity table owned by id.";
    let insert = table["insert"]
        .as_array()
        .filter(|v| !v.is_empty())
        .context(error)?;
    ensure!(
        mapped || table["scope"] == "user" || table.get("scope").is_none(),
        "{error}"
    );
    if mapped {
        let data: Value = serde_json::from_slice(&bytes)?;
        let owner = table["owner"].as_str().context(error)?;
        ensure!(
            insert.iter().any(|v| v == owner)
                && data["rows"].as_array().is_some_and(|rows| rows
                    .iter()
                    .all(|r| r[owner].as_i64().is_some_and(|n| n > 0))),
            "Include {owner} in insert and supply a positive JSON integer linked in Core for each row."
        );
    }
    Ok(summary)
}

fn build(remote: &Remote, request: &str, bytes: Vec<u8>) -> Result<(String, String)> {
    ensure!(
        uuid(request) && request != "00000000-0000-0000-0000-000000000000",
        "Supply a non-nil UUID with --request-id."
    );
    let fingerprint = sha256(&bytes);
    let response = remote.json(&format!("/builds/{request}"), Some(bytes))?;
    let id = response["id"]
        .as_str()
        .filter(|s| uuid(s) && response["sha256"] == fingerprint)
        .context("Build context mismatch.")?;
    eprintln!("Build {id}");
    let deadline = Instant::now() + Duration::from_secs(900);
    let mut previous = String::new();
    loop {
        let job = remote.json(&format!("/builds/{id}"), None)?;
        ensure!(
            job["id"] == id && job["sha256"] == fingerprint,
            "Build context mismatch."
        );
        let state = job["state"].as_str().unwrap_or_default();
        match state {
            "ready" => {
                let image = job["digest"]
                    .as_str()
                    .filter(|d| d.strip_prefix("sha256:").is_some_and(hash))
                    .context("Missing image digest.")?;
                eprintln!("Built {image}");
                return Ok((id.into(), image.into()));
            }
            "denied" | "failed" | "expired" => {
                bail!("Build {state}. Ask your platform team to check build {id} before retrying.")
            }
            "queued" | "building" if Instant::now() < deadline => {
                if state != previous {
                    eprintln!(
                        "{}",
                        if state == "queued" {
                            "Waiting for a build worker…"
                        } else {
                            "Building on Goverun…"
                        }
                    );
                    previous = state.into();
                }
            }
            _ => bail!("Build did not complete. Ask your platform team to check build {id}."),
        }
        thread::sleep(Duration::from_secs(2));
    }
}

fn submit(
    remote: &Remote,
    args: &Args,
    artifact: Artifact,
    mut contract: Option<Value>,
    wait: bool,
) -> Result<()> {
    let request = args
        .get("request-id")
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    eprintln!("Request ID {}", safe(&request));
    let (build_id, digest) = match artifact {
        Artifact::Image(image) => {
            let digest = if let Some((repo, digest)) = image.split_once('@') {
                ensure!(
                    !repo.is_empty()
                        && repo.bytes().all(|c| c.is_ascii_lowercase()
                            || c.is_ascii_digit()
                            || b"._:/-".contains(&c)),
                    "Use --image with an immutable sha256 digest."
                );
                digest.to_owned()
            } else {
                image
            };
            ensure!(
                digest.strip_prefix("sha256:").is_some_and(hash),
                "Use --image with an immutable sha256 digest."
            );
            (None, digest)
        }
        Artifact::Source(bytes) => {
            let (id, digest) = build(remote, &request, bytes)?;
            (Some(id), digest)
        }
    };
    let mut body = json!({"digest":digest,"requestId":request});
    if let Some(id) = &build_id {
        body["buildId"] = json!(id);
    }
    if let Some(file) = args.get("adoption") {
        let policy = contract
            .as_mut()
            .context("Use --adoption with a governed app.")?;
        policy["adoption"] = adoption(file, &policy["tables"])?;
    }
    let review = contract.is_some();
    if let Some(plan) = contract {
        body["contract"] = plan;
    }
    let job = remote.json("", Some(serde_json::to_vec(&body)?))?;
    if let Some(plan) = job["plan"].as_str() {
        println!("Review plan {}", safe(plan));
    }
    let id = job["id"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .context("Missing deployment ID from Core.")?
        .to_owned();
    if build_id.is_some() && uuid(&id) {
        eprintln!(
            "Track this deployment with goverun status {id} --server {} --app {}",
            remote.api.server, remote.app
        );
    }
    let result = remote.follow(&id, job, wait, review)?;
    match result["state"].as_str() {
        Some("failed") => eprintln!(
            "Deployment failed. Share the deployment ID above with your platform team to check approval and rollout."
        ),
        Some("denied") => eprintln!(
            "Ask your platform team to check the approved image digest and your deployment permission."
        ),
        Some("expired") => (),
        _ => return Ok(()),
    }
    bail!(crate::Failed)
}

pub fn command(raw: &[String]) -> Result<()> {
    let args = Args::parse(
        raw,
        &[
            "app",
            "server",
            "token-file",
            "image",
            "adoption",
            "request-id",
        ],
        &["wait", "local"],
    )?;
    ensure!(args.positional.len() <= 1, "Provide one directory.");
    let dir = Path::new(args.positional.first().map_or(".", String::as_str));
    let explicit = args.get("server");
    let company = explicit.is_some() || env::var_os("GOVERUN_SERVER").is_some();
    if args.get("local").is_some() {
        ensure!(
            !company
                && args
                    .options
                    .keys()
                    .all(|k| matches!(k.as_str(), "app" | "local")),
            "Use goverun deploy --local without a server or remote options."
        );
    } else if explicit.is_none()
        && let Some(target) = project_link(dir)?
    {
        ensure!(
            args.options
                .keys()
                .all(|k| matches!(k.as_str(), "app" | "request-id" | "wait"))
                && args
                    .get("app")
                    .map(|s| app_id(s, false))
                    .transpose()?
                    .is_none_or(|app| app == target.app),
            "Use goverun deploy for this link or specify --server, --app and --image together."
        );
        ensure!(
            env::var("GOVERUN_TOKEN").unwrap_or_default().is_empty()
                || env::var_os("GOVERUN_SERVER").is_some(),
            "Set GOVERUN_SERVER for this token or sign in with goverun login."
        );
        eprintln!("Deploying {} to {}", target.app, target.server);
        let api = Core::authenticated(&target.server, &args)?;
        let artifact = commit_artifact(dir, target.repository.as_deref())?;
        let contract = if let Some(config) = policy(dir)? {
            ensure!(
                config["appId"] == target.app,
                "The governance policy belongs to another app."
            );
            let source=Source::local(dir,&target.app)?.0.context("Set GOVERUN_DEV_DATABASE_URL to your migrated development or CI database, or use inspect --compose SERVICE --link.")?;
            let plan = inspect::contract(&config, &source, true)?;
            eprintln!("A second reviewer must approve this database plan before rollout.");
            Some(plan)
        } else {
            None
        };
        return submit(
            &Remote {
                api: &api,
                app: &target.app,
            },
            &args,
            artifact,
            contract,
            true,
        );
    }
    let Some(server) = explicit else {
        ensure!(
            !company,
            "Link this directory with goverun link or pass --server, --app and --image explicitly."
        );
        ensure!(
            args.options
                .keys()
                .all(|key| matches!(key.as_str(), "app" | "local")),
            "Remote deployments require --server and --app."
        );
        return crate::local::deploy(&args);
    };
    let server = origin(server)?;
    let app = app_id(
        args.get("app")
            .context("Remote deployments require --server and --app.")?,
        false,
    )?;
    let contract = if let Some(config) = policy(dir)? {
        ensure!(
            config["appId"] == app,
            "The governance policy belongs to another app."
        );
        Some(inspect::contract(&config, &Source::environment()?, true)?)
    } else {
        ensure!(
            args.positional.is_empty(),
            "Expected governance.json in the supplied directory."
        );
        None
    };
    let api = Core::authenticated(&server, &args)?;
    let image = args
        .get("image")
        .context("Use --image with an immutable sha256 digest.")?;
    submit(
        &Remote {
            api: &api,
            app: &app,
        },
        &args,
        Artifact::Image(image.into()),
        contract,
        args.get("wait").is_some(),
    )
}
