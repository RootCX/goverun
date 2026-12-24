use crate::{
    args::Args,
    platform::{atomic_write, private, private_dir, profile, sha256},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use url::Url;

pub fn origin(value: &str) -> Result<String> {
    let server = Url::parse(value).context("Specify your Goverun server URL.")?;
    let local = matches!(server.host_str(), Some("127.0.0.1" | "[::1]"));
    ensure!(
        (server.scheme() == "https" || (local && server.scheme() == "http"))
            && server.username().is_empty()
            && server.password().is_none()
            && server.path() == "/"
            && server.query().is_none()
            && server.fragment().is_none(),
        "Use an HTTPS Core origin. HTTP is allowed only on loopback."
    );
    Ok(server.origin().ascii_serialization())
}

pub fn identifier(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

pub fn app_id(name: &str, company: bool) -> Result<String> {
    let id = name.replace('-', "_");
    ensure!(
        identifier(&id)
            && id.len() <= if company { 41 } else { 31 }
            && !id.starts_with("pg_")
            && !matches!(
                id.as_str(),
                "core"
                    | "postgres"
                    | "rootcx"
                    | "pooled"
                    | "public"
                    | "information_schema"
                    | "rootcx_system"
                    | "rootcx_ext"
                    | "pgmq"
                    | "cron"
                    | "control"
                    | "operator"
            ),
        "Use a lowercase app name starting with a letter, or pass --app <name>."
    );
    Ok(id)
}

pub fn directory_id(dir: &Path) -> String {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let lower = name.to_lowercase();
    if let Ok(id) = app_id(&lower, false) {
        return id;
    }
    let label = regex::Regex::new("[^a-z0-9]+")
        .unwrap()
        .replace_all(&lower, "_");
    let label = label[..15.min(label.len())].trim_matches('_');
    ["app", label, &sha256(name.as_bytes())[..10]]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("_")
}

pub fn policy(dir: &Path) -> Result<Option<Value>> {
    let path = dir.join("governance.json");
    if !path.try_exists()? {
        return Ok(None);
    }
    ensure!(
        !dir.join("manifest.json").try_exists()?,
        "Use either manifest.json or governance.json."
    );
    let input: Value = serde_json::from_slice(&fs::read(path)?)?;
    ensure!(
        input["appId"].as_str().is_some_and(identifier)
            && input["tables"].is_object()
            && input.as_object().is_some_and(|o| o
                .keys()
                .all(|k| matches!(k.as_str(), "version" | "appId" | "schema" | "tables"))),
        "Invalid governance.json. Use goverun inspect to start a policy."
    );
    if let Some(v) = input.get("version") {
        ensure!(
            matches!(v.as_u64(), Some(1 | 2)),
            "Use version 1 or 2 in governance.json."
        );
    }
    Ok(Some(input))
}

fn location(dir: &Path, create: bool) -> Result<PathBuf> {
    let root = dunce::canonicalize(dir)?;
    let parent = profile()?.join("projects");
    if create {
        private_dir(&parent)?;
    }
    match fs::symlink_metadata(&parent) {
        Ok(meta) => ensure!(
            meta.is_dir()
                && private(&meta)
                && !crate::platform::within(&root, &dunce::canonicalize(&parent)?),
            "Keep the projects directory private and outside the app."
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(parent.join(sha256(root.to_str().context("Use a UTF-8 project path.")?)))
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub struct Target {
    pub server: String,
    pub app: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

impl Target {
    fn validate(mut self) -> Result<Self> {
        self.server = origin(&self.server)?;
        self.app = app_id(&self.app, false)?;
        if let Ok(value) = env::var("GOVERUN_SERVER") {
            let other = origin(&value)?;
            ensure!(
                other == self.server,
                "GOVERUN_SERVER {other} differs from {} / {}. Check goverun link before deploying.",
                self.server,
                self.app
            );
        }
        if let Some(repo) = &self.repository {
            ensure!(
                regex::Regex::new(
                    r"^[a-z0-9][a-z0-9.-]*(?::[0-9]{1,5})?(?:/[a-z0-9][a-z0-9._-]*)+$"
                )
                .unwrap()
                .is_match(repo),
                "Use a repository without a scheme, tag or digest, such as registry.example.com/team/portal."
            );
        }
        Ok(self)
    }
    pub fn destination(&self) -> String {
        let mut text = format!("{} / {}", self.server, self.app);
        if let Some(repo) = &self.repository {
            text.push_str(&format!(" · {repo}"));
        }
        text
    }
}

// Keep compatibility with deployment records created by pre-native versions.
pub fn delivery_path(target: &Target) -> Result<PathBuf> {
    let dir = Path::new(".");
    ensure!(
        project_link(dir)?.as_ref() == Some(target),
        "The deployment target changed. Check goverun link before sending."
    );
    let mut path = location(dir, false)?.into_os_string();
    path.push(format!(".{}.request", sha256(target.destination())));
    Ok(path.into())
}

pub fn project_link(dir: &Path) -> Result<Option<Target>> {
    let file = location(dir, false)?;
    let meta = match fs::symlink_metadata(&file) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        meta.is_file() && private(&meta),
        "Unsafe project link. Run goverun unlink and keep GOVERUN_HOME outside your app."
    );
    let target: Target = serde_json::from_slice(&fs::read(file)?)?;
    Ok(Some(target.validate()?))
}

pub fn link(cmd: &str, raw: &[String]) -> Result<()> {
    let dir = env::current_dir()?;
    if cmd == "unlink" {
        ensure!(raw.is_empty(), "Run goverun unlink from the app directory.");
        match fs::remove_file(location(&dir, false)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => (),
        }
        println!("Removed the local deployment link. The server and app are unchanged.");
    } else if raw.is_empty() {
        match project_link(&dir)? {
            Some(t) => println!(
                "{} · {} · {}",
                t.app,
                t.server,
                t.repository.as_deref().unwrap_or("Goverun build")
            ),
            None => println!("No company deployment link."),
        }
    } else {
        let args = Args::parse(raw, &["server", "app", "repository"], &[])?;
        ensure!(
            args.positional.is_empty(),
            "Use goverun link --server URL [--app ID] [--repository REGISTRY/REPO]."
        );
        let policy = policy(&dir)?;
        let declared = policy.as_ref().and_then(|v| v["appId"].as_str());
        let target = Target {
            server: args
                .get("server")
                .context("Specify your Goverun server URL.")?
                .into(),
            app: args
                .get("app")
                .or(declared)
                .map(str::to_owned)
                .unwrap_or_else(|| directory_id(&dir)),
            repository: args.get("repository").map(str::to_owned),
        }
        .validate()?;
        if let Some(id) = declared
            && target.app != id
        {
            bail!(
                "The governance policy belongs to {id}. You selected {}.",
                target.destination()
            );
        }
        let file = location(&dir, true)?;
        if let Some(current) = project_link(&dir)?
            && target != current
        {
            bail!(
                "This directory is already linked to {}. You selected {}. Check goverun link and run goverun unlink before switching targets.",
                current.destination(),
                target.destination()
            );
        }
        atomic_write(&file, serde_json::to_vec(&target)?)?;
        println!("Linked {} to {}.", target.app, target.server);
    }
    Ok(())
}

#[test]
fn only_inferred_directory_names_are_normalized() {
    let inferred = |name: &str| directory_id(&Path::new("projects").join(name));
    assert_eq!(inferred("Job-Tracker"), "job_tracker");
    assert_eq!(inferred("valid_id"), "valid_id");
    assert!(app_id("Job-Tracker", false).is_err());
    for name in ["9-app", "core", "PG_Demo", "東京", &"x".repeat(32)] {
        let id = inferred(name);
        assert_eq!(app_id(&id, false).unwrap(), id);
        assert_eq!(directory_id(&Path::new("other").join(name)), id);
        assert!(app_id(name, false).is_err());
    }
    assert_ne!(inferred("App 1"), inferred("App.1"));
}
