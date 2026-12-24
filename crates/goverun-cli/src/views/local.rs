use super::Filters;
use crate::{args::Args, docker::Docker, platform::profile};
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeMap, env};

pub fn project_name() -> String {
    env::var("GOVERUN_PROJECT")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if env::var("GOVERUN_TEST_FIXTURES").as_deref() == Ok("1") {
                env::var("COMPOSE_PROJECT_NAME")
                    .ok()
                    .filter(|p| p.starts_with("gvrtest"))
            } else {
                None
            }
        })
        .unwrap_or_else(|| "goverun-local".into())
}

pub fn fixtures(project: &str) -> Result<bool> {
    if env::var("GOVERUN_TEST_FIXTURES").as_deref() != Ok("1") {
        return Ok(false);
    }
    // Never switch a fixture invocation to the user's signed-in Core.
    ensure!(
        Regex::new("^gvrtest[a-z0-9_-]*$")?.is_match(project)
            && env::var_os("GOVERUN_HOME").is_some_and(|s| !s.is_empty())
            && !profile()?.join(".goverun/accounts.json").try_exists()?,
        "Use an isolated GOVERUN_HOME and a gvrtest project for test fixtures."
    );
    Ok(true)
}

struct Service {
    id: String,
    state: String,
    ports: String,
    deployment: bool,
}

struct Project {
    docker: Docker,
    services: BTreeMap<String, Service>,
}

impl Project {
    fn open(project: &str) -> Result<Self> {
        ensure!(
            Regex::new("^[a-z0-9][a-z0-9_-]*$")?.is_match(project),
            "Invalid local project name."
        );
        let docker = Docker::local()?;
        let format = "{{.ID}}\t{{.Label \"com.docker.compose.service\"}}\t{{.State}}\t{{.Status}}\t{{.Ports}}\t{{.Label \"io.goverun.deployment\"}}";
        let bytes = docker
            .output(
                &[
                    "ps",
                    "--all",
                    "--no-trunc",
                    "--filter",
                    &format!("label=com.docker.compose.project={project}"),
                    "--format",
                    format,
                ],
                None,
            )
            .context("Could not reach Docker. Start Docker and try again.")?;
        let mut services = BTreeMap::new();
        let valid = Regex::new("^(core|postgres|(web|sql)-[a-z][a-z0-9-]{0,30})$")?;
        for line in std::str::from_utf8(&bytes)?.lines() {
            let mut fields = line.split('\t');
            let id = fields.next().unwrap_or_default();
            let name = fields.next().unwrap_or_default();
            if !valid.is_match(name) {
                continue;
            }
            ensure!(
                crate::api::hash(id) && !services.contains_key(name),
                "Unexpected Docker services in {project}. Check docker ps -a."
            );
            let state = fields.next().unwrap_or_default();
            let status = fields.next().unwrap_or_default();
            let state = if status.contains("(unhealthy)") {
                "unhealthy"
            } else if status.contains("(health: starting)") {
                "starting"
            } else {
                state
            };
            let ports = fields.next().unwrap_or_default().into();
            let deployment = fields.next().is_some_and(|s| !s.is_empty());
            services.insert(
                name.into(),
                Service {
                    id: id.into(),
                    state: state.into(),
                    ports,
                    deployment,
                },
            );
        }
        Ok(Self { docker, services })
    }

    fn apps(&self) -> Vec<Value> {
        let state = |key: &str| {
            self.services
                .get(key)
                .map(|s| s.state.as_str())
                .unwrap_or("missing")
        };
        let port_pattern = Regex::new(r"127\.0\.0\.1:(\d+)->9101/tcp").unwrap();
        let port = self
            .services
            .get("core")
            .and_then(|s| port_pattern.captures(&s.ports))
            .map(|c| c[1].to_owned());
        let mut apps = vec![];
        for (name, web) in &self.services {
            let Some(slug) = name.strip_prefix("web-") else {
                continue;
            };
            let mut components =
                json!({"web":web.state,"core":state("core"),"postgres":state("postgres")});
            let connector = format!("sql-{slug}");
            if web.deployment || self.services.contains_key(&connector) {
                components["connector"] = state(&connector).into()
            }
            let mut states = components.as_object().unwrap().values();
            let status = if matches!(web.state.as_str(), "exited" | "created" | "dead") {
                "stopped"
            } else if states.clone().all(|s| s == "running") {
                "running"
            } else if states.any(|s| s == "starting") {
                "starting"
            } else {
                "degraded"
            };
            let url = port
                .as_ref()
                .map(|p| format!("http://{slug}.localhost:{p}"));
            apps.push(json!({"app":slug.replace('-',"_"),"status":status,"components":components,"url":url}))
        }
        apps
    }

    fn logs(&self, app: &str, tail: &str, follow: bool) -> Result<()> {
        let web = &self.services[&format!("web-{}", app.replace('_', "-"))];
        let mut cmd = self.docker.command()?;
        cmd.args(["logs", "--tail", tail]);
        if follow {
            cmd.arg("--follow");
        }
        let status = cmd.arg(&web.id).status()?;
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if status.signal() == Some(2) {
                return Ok(());
            }
        }
        ensure!(status.success(), "Could not read the app logs.");
        Ok(())
    }

    // Only fixed projections on the selected fixture's local database. Pass
    // values as psql variables and use SQL literal quoting inside each query.
    fn query(&self, sql: &str, app: &str, params: &Filters) -> Result<Value> {
        let db = self
            .services
            .get("postgres")
            .filter(|s| s.state == "running")
            .context("The local database is unavailable. Run goverun up and retry.")?;
        let shell = r#"PGPASSWORD="$POSTGRES_PASSWORD" exec psql -X -qAtw -h postgres -U "$POSTGRES_USER" -d "$POSTGRES_DB" -v ON_ERROR_STOP=1 "$@""#;
        let var = format!("app={app}");
        let mut command = vec![
            "exec",
            "-i",
            "-e",
            "PGOPTIONS=-c default_transaction_read_only=on -c statement_timeout=5000",
            &db.id,
            "sh",
            "-c",
            shell,
            "psql",
            "-v",
            &var,
        ];
        let variables: Vec<_> = params
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        for v in &variables {
            command.extend(["-v", v]);
        }
        let input = format!(
            "BEGIN READ ONLY;\nSET LOCAL search_path = pg_catalog, rootcx_system;\n{sql}ROLLBACK;\n"
        );
        let output=self.docker.output(&command,Some(input.into_bytes())).context("Could not read the local governance records. Check the server version and database status.")?;
        serde_json::from_slice(&output).context("Invalid local governance records.")
    }
}

fn extend(data: &mut Value, other: Value) -> Result<()> {
    let Value::Object(object) = other else {
        bail!("Invalid app status.")
    };
    data.as_object_mut()
        .context("Invalid app status.")?
        .extend(object);
    Ok(())
}

pub fn merge(project: &str, data: &mut Value) -> Result<()> {
    let apps = Project::open(project)?.apps();
    let rows = match data {
        Value::Array(list) => list.as_mut_slice(),
        _ => std::slice::from_mut(data),
    };
    for row in rows {
        if let Some(app) = apps.iter().find(|a| a["app"] == row["app"]) {
            extend(row, app.clone())?
        }
    }
    Ok(())
}

pub fn view(project: &str, cmd: &str, app: &str, args: &Args, params: &Filters) -> Result<Value> {
    let project = Project::open(project)?;
    let apps = project.apps();
    if cmd == "ps" {
        return Ok(Value::Array(apps));
    }
    let mut state = apps
        .into_iter()
        .find(|v| v["app"] == app)
        .with_context(|| {
            format!("No local app named {app}. Run goverun ps -a to see available apps.")
        })?;
    match cmd {
        "logs" => {
            project.logs(app, &params["count"], args.has("follow"))?;
            Ok(Value::Null)
        }
        "describe" => {
            let ready = state["components"]["postgres"] == "running";
            state["metadataAvailable"] = ready.into();
            if ready {
                extend(
                    &mut state,
                    project.query(include_str!("description.sql"), app, params)?,
                )?;
            }
            Ok(state)
        }
        "access" => {
            let data = project.query(include_str!("access.sql"), app, params)?;
            if let Some(who) = args.get("user") {
                ensure!(
                    data["users"].as_array().is_some_and(|a| !a.is_empty()),
                    "No local role for {who}. Run goverun access {app}."
                )
            }
            let mut result = json!({"app":app});
            extend(&mut result, data)?;
            Ok(result)
        }
        "audit" => project.query(include_str!("activity.sql"), app, params),
        _ => unreachable!(),
    }
}
