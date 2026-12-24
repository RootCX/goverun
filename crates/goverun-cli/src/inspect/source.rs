use super::{BEGIN, CATALOG, postgres};
use crate::{
    api::hash,
    docker::Docker,
    platform::{atomic_write, private, private_dir, profile, sha256},
    project::identifier,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub enum Source {
    Url(String),
    Service {
        service: String,
        project: String,
        container: String,
        docker: Docker,
    },
}

fn location(dir: &Path, app: &str, create: bool) -> Result<PathBuf> {
    let root = dunce::canonicalize(dir)?;
    let parent = profile()?.join("sources");
    let msg = "Keep GOVERUN_HOME outside the application directory.";
    ensure!(!crate::platform::within(&root, &parent), "{msg}");
    if create {
        private_dir(&parent)?;
    }
    if parent.try_exists()? {
        ensure!(
            !crate::platform::within(&root, &dunce::canonicalize(&parent)?),
            "{msg}"
        );
    }
    let id = sha256(serde_json::to_vec(&(root, app))?);
    Ok(parent.join(id))
}

impl Source {
    pub fn environment() -> Result<Self> {
        let text=env::var("GOVERUN_DEV_DATABASE_URL").context("Set GOVERUN_DEV_DATABASE_URL to your migrated development or CI database, or use inspect --compose SERVICE --link.")?;
        Ok(Source::Url(text))
    }

    pub fn local(dir: &Path, app: &str) -> Result<(Option<Self>, Option<Value>)> {
        if env::var_os("GOVERUN_DEV_DATABASE_URL").is_some() {
            return Ok((Some(Self::environment()?), None));
        }
        let file = location(dir, app, false)?;
        let meta = match fs::symlink_metadata(&file) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
            Err(e) => return Err(e.into()),
        };
        ensure!(
            meta.is_file() && private(&meta),
            "Unsafe development link. Run goverun inspect --link to replace it."
        );
        let raw = fs::read_to_string(file)?;
        if !raw.starts_with('{') {
            return Ok((Some(Self::Url(postgres::loopback_link(&raw)?.into())), None));
        }
        let data: Value = serde_json::from_str(&raw).context("Invalid development link.")?;
        let source = if let Some(service) = data["service"].as_str() {
            let project = data["project"]
                .as_str()
                .filter(|s| !s.is_empty())
                .context("Missing Compose project. Link the development service again.")?;
            Self::compose(dir, service, Some(project))?
        } else {
            Self::Url(postgres::loopback_link(data["url"].as_str().unwrap_or_default())?.into())
        };
        Ok((Some(source), data.get("samples").cloned()))
    }

    pub fn save(&self, dir: &Path, app: &str, samples: Option<Value>) -> Result<()> {
        let mut data = match self {
            Self::Url(url) => json!({"url":postgres::loopback_link(url)?}),
            Self::Service {
                service, project, ..
            } => json!({"service":service,"project":project}),
        };
        if let Some(s) = samples {
            data["samples"] = s;
        }
        atomic_write(&location(dir, app, true)?, serde_json::to_vec(&data)?)?;
        println!("Linked local development database. Local deploys will inspect its schema again.");
        Ok(())
    }

    pub fn compose(dir: &Path, service: &str, expected: Option<&str>) -> Result<Self> {
        ensure!(
            regex::Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}$")?.is_match(service),
            "Supply the PostgreSQL Compose service name."
        );
        let docker = Docker::local()?;
        let root = dunce::canonicalize(dir)?;
        let fmt = "{{.ID}}\t{{.Label \"com.docker.compose.project\"}}\t{{.Label \"com.docker.compose.project.working_dir\"}}";
        let result = docker
            .output(
                &[
                    "ps",
                    "--no-trunc",
                    "--filter",
                    &format!("label=com.docker.compose.service={service}"),
                    "--format",
                    fmt,
                ],
                None,
            )
            .context(
                "Cannot locate the local Compose service. Check Docker Desktop and Docker access.",
            )?;
        let project_pattern = regex::Regex::new("^[a-z0-9][a-z0-9_-]*$")?;
        let text = std::str::from_utf8(&result)?;
        let mut found = text.lines().filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let (id, project, dir) = (parts.next()?, parts.next()?, Path::new(parts.next()?));
            (hash(id)
                && project_pattern.is_match(project)
                && expected.is_none_or(|p| p == project)
                && dir.is_absolute()
                && dunce::canonicalize(dir).ok()? == root)
                .then_some((id, project))
        });
        let message = format!(
            "Expected exactly one running {service} service in this project. Check the project directory and local development stack."
        );
        let (container, project) = found.next().context(message.clone())?;
        ensure!(found.next().is_none(), "{message}");
        Ok(Self::Service {
            service: service.into(),
            project: project.into(),
            container: container.into(),
            docker,
        })
    }

    pub fn read(&self, schema: &str) -> Result<Value> {
        ensure!(identifier(schema), "Invalid source schema.");
        match self {
            Self::Url(url) => postgres::read(url, schema),
            Self::Service {
                container, docker, ..
            } => {
                let cmd = r#"user=${POSTGRES_USER:-postgres}
database=${POSTGRES_DB:-$user}
case "$user$database" in *[!A-Za-z0-9_.-]*) exit 1 ;; esac
exec env -i PATH="$PATH" PGPASSWORD="${POSTGRES_PASSWORD:-}" PGCONNECT_TIMEOUT=5 psql -XqAtw -h /var/run/postgresql -U "$user" -d "$database" -v ON_ERROR_STOP=1 -v "source=$1""#;
                let query = format!("{BEGIN}{}COMMIT;\n", CATALOG.replace("$1", ":'source'"));
                let bytes=docker.output(&["exec","-i",container,"sh","-ec",cmd,"goverun",schema],Some(query.into_bytes()))
                    .context("Cannot inspect PostgreSQL through its local socket. Check the running service, psql and catalog access.")?;
                serde_json::from_slice(&bytes).context("Invalid PostgreSQL catalog.")
            }
        }
    }
}
