use super::{
    Installation, Local,
    operator::{BINARY, Operator},
    profile::{directory, regular},
};
use crate::{
    api::{Core, access_token},
    args::Args,
    inspect::{self, source::Source},
    platform::{atomic_write, capture, capture_output, private_dir, random},
    project::{app_id, directory_id, policy},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

pub(super) struct App {
    pub dir: PathBuf,
    pub id: String,
    pub schema: Option<Value>,
    manifest: Option<Vec<u8>>,
    archive: bool,
}

fn outside(project: &Path, home: &Path) -> Result<()> {
    let mut existing = home;
    while !existing.try_exists()? {
        existing = existing.parent().context("Missing profile path.")?
    }
    ensure!(
        !crate::platform::within(project, home)
            && !crate::platform::within(project, &dunce::canonicalize(existing)?),
        "Keep Goverun state outside the build context."
    );
    Ok(())
}

impl App {
    pub(super) fn load(args: &Args, local: &Local, checking: bool) -> Result<Self> {
        ensure!(args.positional.len() <= 1, "Provide one directory.");
        let dir = dunce::canonicalize(args.positional.first().map_or(".", String::as_str))?;
        let config = policy(&dir)?;
        let file = dir.join("manifest.json");
        let manifest = regular(&file)?.then(|| fs::read(&file)).transpose()?;
        let value: Option<Value> = manifest
            .as_deref()
            .map(serde_json::from_slice)
            .transpose()?;
        let declared = config
            .as_ref()
            .or(value.as_ref())
            .and_then(|c| c.get("appId"))
            .filter(|v| !v.is_null())
            .map(|v| v.as_str().context("Invalid app ID."))
            .transpose()?;
        let id = app_id(
            args.get("app").or(declared).unwrap_or(&directory_id(&dir)),
            false,
        )?;
        ensure!(
            declared.is_none_or(|name| name == id),
            "App ID must match the project configuration."
        );
        ensure!(
            dir.join("Dockerfile").is_file(),
            "Add a Dockerfile listening on 0.0.0.0:8080."
        );
        outside(&dir, &local.home)?;
        if crate::checkout::root().is_some() {
            outside(&dir, &crate::platform::profile()?)?;
        }
        ensure!(
            !args.has("trial") || env::var_os("GOVERUN_DEV_DATABASE_URL").is_none(),
            "Run the trial without GOVERUN_DEV_DATABASE_URL. It needs the saved development link."
        );
        let schema = if let Some(config) = config {
            let (source, samples) = Source::local(&dir, &id)?;
            let source=source.context("No saved development link for this app in the current profile. Ask the Goverun skill to reconnect this app, or run goverun inspect --compose SERVICE --link for local PostgreSQL.")?;
            let mut plan = inspect::contract(&config, &source, checking)?;
            if !checking {
                let n = plan["tables"]
                    .as_object()
                    .context("Missing policy tables.")?
                    .len();
                println!(
                    "Policy checked · {n} table{}",
                    if n == 1 { "" } else { "s" }
                );
            }
            if let Some(data) = samples.filter(|_| local.fixture || args.has("trial")) {
                inspect::samples::validate(&data, &plan)?;
                if checking {
                    let names = data
                        .as_object()
                        .unwrap()
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ");
                    println!("Temporary trial data · {names}")
                }
                plan["localSamples"] = data;
            }
            Some(plan)
        } else {
            None
        };
        let archive = regular(&dir.join(".goverun-static"))?;
        Ok(Self {
            dir,
            id,
            schema,
            manifest,
            archive,
        })
    }
    pub fn sql(&self) -> bool {
        self.schema.is_some() || self.manifest.is_some()
    }
}

fn services(app: &str, image: &str, secret: Option<&str>) -> Result<Value> {
    let slug = app.replace('_', "-");
    let network = format!("net-{slug}");
    let web = format!("web-{slug}");
    let mut services = json!({
        "core":{"networks":{(&network):{}}},
        (&web):{
            "image":image,"pull_policy":"never","networks":[network],"cap_drop":["ALL"],
            "security_opt":["no-new-privileges:true"],"pids_limit":256,"init":true,
            "environment":{"PORT":"8080","GOVERUN_APP":app}
        }
    });
    if let Some(password) = secret {
        let sql = option_env!("GOVERUN_BUILD_SQL_IMAGE").unwrap_or("goverun-sql:local");
        let connector = format!("sql-{slug}");
        services[&connector] = json!({
            "image":sql,"pull_policy":if sql.contains("@sha256:"){"missing"}else{"never"},
            "networks":[network,"database"],"environment":{"APP":app,"PASSWORD":password},
            "cap_drop":["ALL"],"security_opt":["no-new-privileges:true"],"read_only":true,"tmpfs":["/tmp"],
            "depends_on":{"postgres":{"condition":"service_healthy"}}
        });
        services[&web]["depends_on"] = json!([connector]);
        services[&web]["environment"]["DATABASE_URL"] = json!(format!(
            "postgresql://app@{connector}:6432/goverun?sslmode=disable"
        ));
        services[&web]["labels"] = json!({"io.goverun.deployment":hex::encode(random::<16>()?)});
    }
    Ok(json!({"services":services,"networks":{network:{"internal":true}}}))
}

impl Installation {
    pub(super) fn administrator(&self) -> Result<Option<String>> {
        if self.local.fixture {
            return Ok(None);
        }
        ensure!(
            env::var("GOVERUN_TOKEN").unwrap_or_default().is_empty(),
            "Unset GOVERUN_TOKEN and sign in locally with goverun login."
        );
        let origin = self.local.origin();
        let token = access_token(&origin, None)?;
        Core::new(&origin, Some(token.clone()))?.get("accounts")?;
        Ok(Some(token))
    }

    pub(super) fn deploy(&self, app: &App) -> Result<String> {
        let token = self.administrator()?;
        self.start(true, false)?;
        self.deploy_running(app, token)
    }

    pub(super) fn deploy_running(&self, app: &App, token: Option<String>) -> Result<String> {
        let local = &self.local;
        let op = Operator {
            installation: self,
            token,
        };
        let id = &app.id;
        local.networks(Some(id))?;
        let mut build = self.command()?;
        build.arg("build");
        if local.trial {
            build.stderr(Stdio::null());
        }
        if app.archive {
            let temp = tempfile::Builder::new()
                .prefix("goverun-static-")
                .tempdir()?;
            outside(&app.dir, temp.path())?;
            let output = format!("type=local,dest={}", temp.path().display());
            capture_output(
                build
                    .args(["--progress=quiet", "--output", &output])
                    .arg(&app.dir),
                None,
                8 * 1024 * 1024,
                Duration::from_secs(600),
            )
            .context("Docker build failed.")?;
            let release = temp.path().join("release.tar");
            ensure!(regular(&release)?, "Missing release.tar.");
            return op.run(&["deploy", id], fs::read(release)?, None, false)
                .context("Static archive upload failed. Core blocks frontend archives when apps use isolated origins. For a new local project, use goverun create --template static.");
        }
        let state = local.state.join(id);
        directory(&state)?;
        let password = state.join("password");
        let overlay = state.join("app.yaml");
        regular(&overlay)?;
        ensure!(
            !regular(&password)? || app.sql(),
            "This app has a data contract. Restore governance.json or manifest.json before redeploying."
        );
        let image = format!("{}-app-{id}:local", local.project);
        if !local.trial {
            println!("Building {id}…")
        }
        capture_output(
            build.args(["-q", "-t", &image]).arg(&app.dir),
            None,
            8 * 1024 * 1024,
            Duration::from_secs(600),
        )
        .context("Docker build failed.")?;
        private_dir(&state)?;
        let secret = app
            .sql()
            .then(|| random::<32>().map(hex::encode))
            .transpose()?;
        let config = services(id, &image, secret.as_deref())?;
        if let Some(secret) = &secret {
            op.run(&["close", id], vec![], None, true)?;
            atomic_write(&password, format!("{secret}\n"))?;
        }
        atomic_write(&overlay, serde_json::to_vec(&config)?)?;
        let mut cmd = self.compose()?;
        cmd.args(["up", "-d", "--wait", "--no-build"])
            .args(config["services"].as_object().unwrap().keys());
        self.logged(&mut cmd, &state)?;
        capture(
            self.compose()?
                .args(["exec", "-T", "core", BINARY, "probe", id]),
            None,
            8192,
            Duration::from_secs(65),
        )
        .with_context(|| {
            format!("Expected {id} to listen on 0.0.0.0:8080. See goverun logs {id}.")
        })?;
        let (cmd, body) = if let Some(schema) = &app.schema {
            ("import", serde_json::to_vec(schema)?)
        } else {
            ("deploy", app.manifest.clone().unwrap_or_default())
        };
        op.run(&[cmd, id], body, secret.as_deref(), true)
    }
}

pub fn deploy(args: &Args) -> Result<()> {
    let local = Local::current()?;
    let app = App::load(args, &local, false)?;
    ensure!(
        local.fixture || regular(&local.account_file())?,
        "Run goverun up to create your organization first."
    );
    let install = local.open()?;
    print!("{}", install.deploy(&app)?);
    if !install.local.fixture {
        next_steps(&app.id);
    }
    Ok(())
}

pub(super) fn next_steps(id: &str) {
    println!(
        "Open this app     goverun login {id}\nInspect access    goverun access {id}\nView activity     goverun audit {id}"
    );
}

pub fn check(raw: &[String]) -> Result<()> {
    let args = Args::application(raw, &["app", "probe"], &["trial"])?;
    if args.has("trial") || args.has("probe") {
        ensure!(
            args.has("trial") && args.positional.is_empty(),
            "Run goverun check --trial [--app ID] [--probe PATH] from the app directory."
        );
        super::trial::validate(args.get("probe").unwrap_or("/"))?;
    }
    let local = Local::current()?;
    let app = App::load(&args, &local, true)?;
    if args.has("trial") {
        return super::trial::run(local, app, args.get("probe").unwrap_or("/"));
    }
    super::check::startup(&app)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_pins_are_shared_by_compose_and_the_exported_manifest() {
        let pins: Value =
            serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/images.json"))).unwrap();
        if pins.is_null() {
            return;
        }
        let config = services("shop", "shop:local", Some("test")).unwrap();
        let connector = &config["services"]["sql-shop"];
        assert_eq!(connector["image"], pins["sql"]);
        assert_eq!(connector["pull_policy"], "missing");
        assert_eq!(crate::local::compose::core_image(), pins["core"]);
    }
    #[test]
    fn only_connector_joins_database_network_and_receives_password() {
        let config = services("my_shop", "shop:local", Some("not-for-web")).unwrap();
        let web = &config["services"]["web-my-shop"];
        assert_eq!(web["networks"], json!(["net-my-shop"]));
        assert_eq!(web["cap_drop"], json!(["ALL"]));
        assert!(!web.to_string().contains("not-for-web"));
        assert_eq!(config["networks"]["net-my-shop"]["internal"], true);
        assert_eq!(
            config["services"]["sql-my-shop"]["environment"]["PASSWORD"],
            "not-for-web"
        );
        assert_eq!(
            config["services"]["sql-my-shop"]["networks"],
            json!(["net-my-shop", "database"])
        );
        let other = services("my_shop", "shop:local", Some("new")).unwrap();
        assert_ne!(web["labels"], other["services"]["web-my-shop"]["labels"]);
    }
}
