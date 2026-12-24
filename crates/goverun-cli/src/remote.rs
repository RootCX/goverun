use crate::{
    api::{Core, hash, positive_id, safe, selected_server, uuid},
    args::Args,
    platform::sha256,
    project::{app_id, identifier, origin},
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    thread,
    time::{Duration, Instant},
};
use url::Url;

pub fn web_link(api: &Core, app: &str) -> Result<String> {
    let result = api.private_json(
        &format!("apps/{app}/web-session"),
        Some(json!({})),
        &format!("app:{app}:invoke"),
    )?;
    let message = "Invalid app sign-in link from Core.";
    let text = result["url"].as_str().context(message)?;
    let url = Url::parse(text).context(message)?;
    let host = url.host_str().context(message)?;
    let label = app.replace('_', "-");
    let local = api.server.starts_with("http://")
        && url.scheme() == "http"
        && host == format!("{label}.localhost")
        && url.port().is_some_and(|p| p > 0);
    let secure = url.scheme() == "https"
        && host.starts_with(&format!("{label}."))
        && !host.ends_with(".localhost");
    ensure!(
        (local || secure)
            && url.as_str() == text
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.path() == "/.goverun/login"
            && url.fragment().is_some_and(|s| s.len() == 43
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')),
        "{message}"
    );
    Ok(text.into())
}

pub fn login(raw: &[String]) -> Result<()> {
    let args = Args::parse(raw, &["server", "token-file"], &["json"])?;
    ensure!(args.positional.len() == 1, "Check goverun login --help.");
    let app = app_id(&args.positional[0], true)?;
    let api = Core::authenticated(&selected_server(&args)?, &args)?;
    let link = web_link(&api, &app)?;
    eprintln!("Open this one-time link privately within 90 seconds.");
    println!("{link}");
    Ok(())
}

pub fn batch(file: &str) -> Result<(Vec<u8>, Value)> {
    let mut bytes = Vec::new();
    File::open(file)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 1024 * 1024, "Use a batch up to 1 MiB.");
    let data: Value = serde_json::from_slice(&bytes).context("Invalid adoption JSON.")?;
    let msg = "Use a table and 1 to 500 row objects.";
    let rows = data["rows"].as_array().context(msg)?;
    ensure!(
        data["table"].as_str().is_some_and(identifier)
            && (1..=500).contains(&rows.len())
            && rows.iter().all(Value::is_object)
            && data.as_object().is_some_and(|m| m.len() == 2),
        "{msg}"
    );
    let summary = json!({"table":data["table"],"rows":rows.len(),"sha256":sha256(&bytes)});
    Ok((bytes, summary))
}

pub struct Remote<'a> {
    pub api: &'a Core,
    pub app: &'a str,
}

impl Remote<'_> {
    pub fn send(&self, path: &str, body: Option<Vec<u8>>, action: bool) -> Result<Vec<u8>> {
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let upload = body.is_some() && path.starts_with("/builds/");
        let area = if action { "actions" } else { "deployments" };
        let endpoint = format!("apps/{}/{area}{path}", self.app);
        let response = self
            .api
            .request(method, &endpoint, body, if upload { 65 } else { 15 })?;
        if action
            && let Some(trace) = response
                .headers()
                .get("x-rootcx-trace")
                .and_then(|v| v.to_str().ok())
                .filter(|v| uuid(v))
        {
            eprintln!("Core trace {trace}");
        }
        if !response.status().is_success() {
            let status = response.status().as_u16();
            if upload {
                match status {
                    403 => bail!(
                        "Deployment denied (HTTP 403). Ask your administrator to check deployment access for {} on {}.",
                        self.app,
                        self.api.server
                    ),
                    404 => bail!(
                        "Source builds are unavailable. Ask your platform team to enable builds on this server."
                    ),
                    502 | 504 => bail!(
                        "Upload unconfirmed (HTTP {status}). Share the request ID above with your platform team to check the ingress and deployment access before retrying."
                    ),
                    _ => (),
                }
            }
            let error = response.json::<Value>().unwrap_or_default();
            let detail = error["error"]
                .as_str()
                .map(|s| format!(" · {}", safe(s)))
                .unwrap_or_default();
            bail!("Core request returned HTTP {status}{detail}");
        }
        Ok(response
            .bytes()
            .context("Invalid response from Core.")?
            .to_vec())
    }

    pub fn json(&self, path: &str, body: Option<Vec<u8>>) -> Result<Value> {
        serde_json::from_slice(&self.send(path, body, false)?)
            .context("Invalid response from Core.")
    }

    fn action(&self, args: &Args) -> Result<()> {
        ensure!(
            args.positional.len() == 1 && identifier(&args.positional[0]),
            "Supply one approved action name using lowercase letters, digits and underscores."
        );
        let request = args
            .get("request-id")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let record = args.get("record").unwrap_or_default();
        ensure!(
            uuid(&request) && request != "00000000-0000-0000-0000-000000000000",
            "Supply a non-nil UUID with --request-id."
        );
        ensure!(
            uuid(record) || positive_id(record),
            "Supply a canonical UUID or positive integer with --record."
        );
        let body = json!({"recordId":record,"requestId":request}).to_string();
        let response = self
            .send(
                &format!("/{}", args.positional[0]),
                Some(body.into_bytes()),
                true,
            )
            .map_err(|e| {
                anyhow::anyhow!(
                    "{e}. Check the audit trail for request {request} before trying again."
                )
            })?;
        println!(
            "{}",
            std::str::from_utf8(&response).context("Invalid response from Core.")?
        );
        Ok(())
    }

    pub fn follow(&self, id: &str, mut job: Value, wait: bool, review: bool) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(1200);
        let mut previous = String::new();
        loop {
            ensure!(job["id"] == id, "Deployment ID mismatch.");
            let state = job["state"].as_str().context("Invalid deployment state.")?;
            if state != previous {
                println!("{} {}", safe(id), safe(state));
                if previous.is_empty() && wait && state == "pending" {
                    eprintln!(
                        "{}",
                        if review {
                            "Waiting for independent review and operator rollout."
                        } else {
                            "Waiting for the operator to apply the approved image."
                        }
                    );
                }
            }
            if !wait || !matches!(state, "pending" | "applying") {
                return Ok(job);
            }
            ensure!(
                Instant::now() < deadline,
                "Still waiting. Check the deployment ID with goverun status."
            );
            previous = state.into();
            thread::sleep(Duration::from_secs(3));
            job = self.json(&format!("/{id}"), None)?;
        }
    }
}

pub fn command(cmd: &str, raw: &[String]) -> Result<()> {
    let mut values = vec!["app", "server", "token-file"];
    match cmd {
        "action" => values.extend(["record", "request-id"]),
        "link-user" | "unlink-user" | "approve" | "reject" => values.push("plan"),
        _ => (),
    }
    let usage = if cmd == "action" {
        "Use goverun action NAME --app APP --server URL --record ID --request-id UUID."
    } else {
        "Remote deployments require --server and --app."
    };
    let args =
        Args::parse(raw, &values, if cmd == "status" { &["wait"] } else { &[] }).context(usage)?;
    let app = app_id(args.get("app").context(usage)?, false)?;
    let local = matches!(cmd, "link-user" | "unlink-user") && !args.has("server");
    let server = if local {
        ensure!(
            std::env::var_os("GOVERUN_SERVER").is_none(),
            "A company server is selected. Pass --server explicitly for company changes or unset GOVERUN_SERVER for local use."
        );
        ensure!(args.options.len() == 1, "Supply --app APP.");
        crate::api::local_origin()?
    } else {
        origin(args.get("server").context(usage)?)?
    };
    let api = Core::authenticated(&server, &args)?;
    let remote = Remote {
        api: &api,
        app: &app,
    };
    if cmd == "action" {
        return remote.action(&args);
    }
    let pos = &args.positional;
    let plan = args.get("plan").unwrap_or_default();
    if matches!(cmd, "link-user" | "unlink-user") {
        let resolved;
        let (user, plan) = if local {
            resolved = crate::accounts::mapping(&api, &app, &args)?;
            (resolved.0.as_str(), resolved.1.as_str())
        } else {
            (pos.first().map_or("", String::as_str), plan)
        };
        ensure!(
            pos.len() == 2 && uuid(user),
            "Supply the verified Goverun user UUID and customer ID."
        );
        ensure!(
            hash(plan),
            "Supply --plan with the active reviewed plan hash."
        );
        ensure!(
            positive_id(&pos[1]),
            "Supply a positive integer customer ID within PostgreSQL bigint range."
        );
        let body = json!({"action":if cmd=="link-user" {"link"}else{"unlink"},"plan":plan,"user":user,"customerId":pos[1]});
        println!(
            "{}",
            remote.json("/identities", Some(body.to_string().into_bytes()))?
        );
        return Ok(());
    }
    ensure!(
        pos.len() == if cmd == "import" { 2 } else { 1 } && uuid(&pos[0]),
        "Supply a deployment UUID."
    );
    let id = &pos[0];
    match cmd {
        "import" => {
            let (bytes, summary) = batch(&pos[1])?;
            let path = format!("/{id}/import");
            let info = remote.json(&path, None)?;
            ensure!(
                ["sha256", "table", "rows"]
                    .iter()
                    .all(|k| info[*k] == summary[*k]),
                "The local batch does not match this approved release."
            );
            println!("{}", remote.json(&path, Some(bytes))?);
        }
        "review" | "approve" | "reject" => {
            let body = if cmd == "review" {
                None
            } else {
                ensure!(
                    hash(plan),
                    "Supply the exact --plan hash returned by review."
                );
                Some(
                    json!({"plan":plan,"approve":cmd=="approve"})
                        .to_string()
                        .into_bytes(),
                )
            };
            println!("{:#}", remote.json(&format!("/{id}/review"), body)?);
        }
        "status" => {
            let job = remote.json(&format!("/{id}"), None)?;
            let result = remote.follow(id, job, args.get("wait").is_some(), false)?;
            if matches!(
                result["state"].as_str(),
                Some("denied" | "failed" | "expired")
            ) {
                bail!(crate::Failed);
            }
        }
        _ => bail!("Use deploy --image or status <deployment-id>."),
    }
    Ok(())
}
