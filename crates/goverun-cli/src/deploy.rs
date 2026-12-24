mod interactive;
pub(crate) use interactive::company;
mod tracking;

use crate::{
    api::{Core, HttpError, hash, safe, uuid},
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
use tracking::Tracking;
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

fn post(
    remote: &Remote,
    path: &str,
    data: Vec<u8>,
    tracking: Option<&mut Tracking>,
) -> Result<Value> {
    let reply = remote.json(path, Some(data));
    if let Err(e) = &reply
        && let Some(tracker) = tracking
        && e.downcast_ref::<HttpError>()
            .is_some_and(|s| matches!(s.status, 400 | 401 | 403 | 404 | 409 | 413 | 422))
    {
        tracker.clear()?;
    }
    reply
}

fn build_status(remote: &Remote, id: &str, fingerprint: &str) -> Result<Value> {
    let job = remote.json(&format!("/builds/{id}"), None)?;
    ensure!(
        job["id"] == id && job["sha256"] == fingerprint,
        "Build context mismatch."
    );
    Ok(job)
}

fn build(
    remote: &Remote,
    request: &str,
    bytes: Vec<u8>,
    mut tracking: Option<&mut Tracking>,
) -> Result<(String, String)> {
    ensure!(
        uuid(request) && request != "00000000-0000-0000-0000-000000000000",
        "Supply a non-nil UUID with --request-id."
    );
    let fingerprint = sha256(&bytes);
    let response = post(
        remote,
        &format!("/builds/{request}"),
        bytes,
        tracking.as_deref_mut(),
    )?;
    let id = response["id"]
        .as_str()
        .filter(|s| uuid(s) && response["sha256"] == fingerprint)
        .context("Build context mismatch.")?;
    if let Some(tracker) = tracking.as_deref_mut() {
        tracker.build(id, &fingerprint)?;
    }
    eprintln!("Build {id}");
    let deadline = Instant::now() + Duration::from_secs(900);
    let mut previous = String::new();
    loop {
        let job = build_status(remote, id, &fingerprint)?;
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
                if let Some(tracker) = tracking {
                    tracker.clear()?;
                }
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
    mut tracking: Option<&mut Tracking>,
) -> Result<Value> {
    let request = tracking
        .as_ref()
        .and_then(|t| t.saved.as_ref())
        .map(|r| r.request_id.as_str())
        .or_else(|| args.get("request-id"))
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
            let (id, digest) = build(remote, &request, bytes, tracking.as_deref_mut())?;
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
    let job = post(
        remote,
        "",
        serde_json::to_vec(&body)?,
        tracking.as_deref_mut(),
    )?;
    if let Some(tracker) = tracking.as_deref_mut() {
        let id = job["id"]
            .as_str()
            .filter(|s| uuid(s))
            .context("Missing deployment ID from Core.")?;
        tracker.deployment(id)?;
    }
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
    if (build_id.is_some() || tracking.is_some()) && uuid(&id) {
        print_tracking(remote, &id, &job, tracking.is_some());
    }
    remote.follow(&id, job, wait, review)
}

fn print_tracking(remote: &Remote, id: &str, job: &Value, interactive: bool) {
    eprintln!(
        "Track this deployment with goverun status {id} --server {} --app {}",
        remote.api.server, remote.app
    );
    if interactive && job["state"] == "applying" {
        eprintln!("Your operator is rolling out this deployment.");
    }
}

fn script_result(result: Value) -> Result<()> {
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

fn linked_contract(dir: &Path, app: &str) -> Result<Option<Value>> {
    let Some(config) = policy(dir)? else {
        return Ok(None);
    };
    ensure!(
        config["appId"] == app,
        "The governance policy belongs to another app."
    );
    let source=Source::local(dir,app)?.0.context(
        "Set GOVERUN_DEV_DATABASE_URL to your migrated development or CI database, or use inspect --compose SERVICE --link."
    )?;
    Ok(Some(inspect::contract(&config, &source, true)?))
}

pub fn command(raw: &[String]) -> Result<()> {
    let args = Args::application(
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
    let guided = raw.is_empty()
        && crate::prompts::interactive()
        && env::var("GOVERUN_TOKEN").unwrap_or_default().is_empty()
        && !crate::local::fixtures(&crate::local::project_name())?;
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
        if guided {
            return interactive::deploy(&target);
        }
        eprintln!("Deploying {} to {}", target.app, target.server);
        let api = Core::authenticated(&target.server, &args)?;
        let artifact = commit_artifact(dir, target.repository.as_deref())?;
        let contract = linked_contract(dir, &target.app)?;
        if contract.is_some() {
            eprintln!("A second reviewer must approve this database plan before rollout.");
        }
        return submit(
            &Remote {
                api: &api,
                app: &target.app,
            },
            &args,
            artifact,
            contract,
            true,
            None,
        )
        .and_then(script_result);
    }
    let Some(server) = explicit else {
        if guided {
            return interactive::first();
        }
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
        None,
    )
    .and_then(script_result)
}
