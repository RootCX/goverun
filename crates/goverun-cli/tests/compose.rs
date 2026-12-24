//! Opt-in full-stack checks. Only the randomly named project and its private
//! test profile are ever handed to lifecycle commands, including cleanup.
#[cfg(unix)]
#[path = "common/browser.rs"]
mod browser;
#[path = "common/members.rs"]
mod members;
#[cfg(unix)]
#[path = "common/onboarding.rs"]
mod onboarding;
#[path = "common/package.rs"]
mod package;
#[path = "common/enrollment.rs"]
mod registration;
#[path = "common/tasks.rs"]
mod tasks;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "common/terminal.rs"]
mod terminal;
use registration::{authenticate_enrollment, enrollment};
use serde_json::{Value, json};

use std::{
    fs,
    io::Write,
    net::TcpListener,
    path::PathBuf,
    process::{Command, Output, Stdio},
};
use tempfile::{TempDir, tempdir};
use uuid::Uuid;

struct Tenant {
    root: TempDir,
    project: String,
    port: u16,
    web: u16,
    fixture: bool,
}

impl Tenant {
    fn new() -> Self {
        let host = if let Ok(host) = std::env::var("DOCKER_HOST")
            && !host.is_empty()
            && std::env::var_os("DOCKER_CONTEXT").is_none()
        {
            host
        } else {
            let inspect = Command::new("docker")
                .args([
                    "context",
                    "inspect",
                    "--format",
                    "{{.Endpoints.docker.Host}}",
                ])
                .output()
                .unwrap();
            assert!(inspect.status.success());
            String::from_utf8(inspect.stdout).unwrap().trim().to_owned()
        };
        assert!(
            host.starts_with("unix:///")
                || matches!(
                    host.as_str(),
                    "npipe:////./pipe/docker_engine"
                        | "npipe:////./pipe/dockerDesktopLinuxEngine"
                        | "npipe:////./pipe/docker_engine_linux"
                ),
            "Use a local Docker socket."
        );
        let core = TcpListener::bind("127.0.0.1:0").unwrap();
        let web = TcpListener::bind("127.0.0.1:0").unwrap();
        let root = tempdir().unwrap();
        // A separate Cargo invocation can replace the binary on disk with
        // different image pins. Keep one snapshot for the entire test run.
        static BINARY: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        let executable = root.path().join(if cfg!(windows) {
            "goverun.exe"
        } else {
            "goverun"
        });
        let binary = BINARY.get_or_init(|| {
            let path = PathBuf::from(
                std::env::var_os("GOVERUN_TEST_BINARY")
                    .unwrap_or_else(|| env!("CARGO_BIN_EXE_goverun").into()),
            );
            assert!(path.is_absolute());
            fs::read(path).unwrap()
        });
        fs::write(&executable, binary).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self {
            root,
            fixture: false,
            project: format!("gvnative{}", &Uuid::new_v4().simple().to_string()[..12]),
            port: core.local_addr().unwrap().port(),
            web: web.local_addr().unwrap().port(),
        }
    }

    fn app(&self, manifest: bool) -> PathBuf {
        let dir = self.root.path().join("probe");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("Dockerfile"),r#"FROM nginx:alpine@sha256:25a0ee122bb000ec1286aa01f6dd34c8e01fb1a2c730e723398c513093cdc2c8
RUN printf '%s\n' 'worker_processes 1; pid /tmp/server.pid; error_log stderr; events {}' 'http { access_log off; client_body_temp_path /tmp/body; proxy_temp_path /tmp/proxy; fastcgi_temp_path /tmp/fastcgi; uwsgi_temp_path /tmp/uwsgi; scgi_temp_path /tmp/scgi; server { listen 8080; location / { return 200 "Goverun native test"; } } }' > /etc/nginx/nginx.conf
USER 65532:65532
ENTRYPOINT ["nginx","-g","daemon off;"]
"#).unwrap();
        if manifest {
            fs::write(
                dir.join("manifest.json"),
                include_str!("../../../tests/web/fixture/manifest.json"),
            )
            .unwrap()
        }
        dir
    }

    fn sqlalchemy(&self) {
        // A third-party SQLAlchemy application. This fixture runs only in its
        // own application container and never in the CLI or its test driver.
        let dir = self.root.path().join("probe");
        fs::create_dir(&dir).unwrap();
        let source =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/web/fixture");
        for name in ["manifest.json", "server.py", "Dockerfile"] {
            fs::copy(source.join(name), dir.join(name)).unwrap();
        }
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("private home")
    }
    fn cli(&self) -> Command {
        let mut cmd = Command::new(self.root.path().join(if cfg!(windows) {
            "goverun.exe"
        } else {
            "goverun"
        }));
        for (k, _) in std::env::vars_os() {
            let name = k.to_string_lossy().to_ascii_uppercase();
            if name.starts_with("GOVERUN_") || name.starts_with("COMPOSE_") {
                cmd.env_remove(k);
            }
        }
        if self.fixture {
            cmd.env("GOVERUN_TEST_FIXTURES", "1");
        }
        cmd.env("GOVERUN_HOME", self.home())
            .env("GOVERUN_PROJECT", &self.project)
            .env("GOVERUN_CORE_PORT", self.port.to_string())
            .env("GOVERUN_WEB_PORT", self.web.to_string())
            .current_dir(self.root.path());
        cmd
    }

    fn run(&self, args: &[&str], data: Option<Value>) -> Output {
        self.run_with(self.cli(), args, data)
    }
    fn run_with(&self, mut cmd: Command, args: &[&str], data: Option<Value>) -> Output {
        let mut child = cmd
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(mut data) = data {
            if args == ["up", "--stdin"] {
                // Image downloads, database initialization and health checks
                // can take longer than the authenticator's validity window.
                let client = reqwest::blocking::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(std::time::Duration::from_secs(1))
                    .build()
                    .unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
                while std::time::Instant::now() < deadline {
                    if child.try_wait().unwrap().is_some() {
                        return child.wait_with_output().unwrap();
                    }
                    if client
                        .get(format!("http://127.0.0.1:{}/ready", self.port))
                        .send()
                        .is_ok_and(|r| r.status().is_success())
                    {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                authenticate_enrollment(&mut data);
            }
            child
                .stdin
                .take()
                .unwrap()
                .write_all(data.to_string().as_bytes())
                .unwrap()
        }
        child.wait_with_output().unwrap()
    }

    fn success(&self, args: &[&str], data: Option<Value>) -> String {
        let output = self.run(args, data);
        if !output.status.success() {
            for name in ["start.log", "probe/start.log"] {
                if let Ok(log) = fs::read_to_string(self.home().join(".goverun").join(name)) {
                    for line in log.lines().rev().take(6) {
                        eprintln!("{line}")
                    }
                }
            }
        }
        assert!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
}

impl Drop for Tenant {
    fn drop(&mut self) {
        if !self.home().join(".goverun").is_dir() {
            return;
        }
        let result = self.cli().args(["down", "-v", "--yes"]).output();
        for id in [
            "probe",
            "notebook",
            "expenses",
            "portal",
            "tasks",
            "inventory",
            "support",
            "procurement",
            "claims",
            "shop",
        ] {
            let image = format!("{}-app-{id}:local", self.project);
            let _ = Command::new("docker")
                .args(["image", "rm", "--no-prune", &image])
                .output();
        }
        if !result.is_ok_and(|s| s.status.success()) {
            self.root.disable_cleanup(true);
            eprintln!(
                "Cleanup incomplete for {} at {}",
                self.project,
                self.home().display()
            )
        }
    }
}

#[test]
#[ignore = "requires local Docker, Compose and a built Core image"]
fn real_local_organization_survives_stop_and_recreation() {
    let t = Tenant::new();
    let state = t.home().join(".goverun");
    let email = "admin@example.test";
    let mut data = enrollment(email);
    data["organization"] = "CLI lifecycle".into();
    let setup = t.success(&["up", "--stdin"], Some(data));
    let receipt: Value = serde_json::from_str(setup.lines().last().unwrap()).unwrap();
    assert!(receipt["recovery"].is_string());
    let session = PathBuf::from(receipt["session"].as_str().unwrap());
    assert!(session.is_file() && !state.join("bootstrap.key").exists());
    let account = fs::read(state.join("accounts.json")).unwrap();
    let verify = || {
        let who: Value = serde_json::from_str(&t.success(&["whoami", "--json"], None)).unwrap();
        assert_eq!(who["email"], email);
        assert_eq!(who["canDeployLocally"], true);
        assert!(fs::read(state.join("accounts.json")).unwrap() == account);
    };
    verify();
    assert_eq!(t.success(&["ps", "--json"], None).trim(), "[]");
    t.success(&["stop"], None);
    t.success(&["up"], None);
    verify();
    t.success(&["down"], None);
    assert!(session.exists());
    t.success(&["up"], None);
    verify();
    fs::write(t.home().join("sessions/company"), "unrelated").unwrap();
    fs::write(state.join("manual.txt"), "unrelated").unwrap();
    t.success(&["down", "--volumes", "--yes"], None);
    assert!(!session.exists() && !state.join("accounts.json").exists());
    assert!(t.home().join("sessions/company").exists() && state.join("manual.txt").exists());
    assert!(
        t.success(&["down", "-v", "-y"], None)
            .contains("No local installation")
    );
}

#[test]
#[ignore = "requires local Docker, Compose and the Core and SQL images"]
fn signed_deployment_and_redeployment() {
    let t = Tenant::new();
    let dir = t.app(true);
    assert!(t.success(&["check", "probe"], None).contains("port 8080"));
    assert!(!t.home().join(".goverun").exists());
    let mut admin = enrollment("admin@example.test");
    admin["organization"] = "CLI deployment".into();
    t.success(&["up", "--stdin"], Some(admin));
    let state = t.home().join(".goverun/probe");
    let output = t.success(&["deploy", "--local", "probe"], None);
    assert!(output.contains("Deployed probe") && !output.contains("/.goverun/login#"));
    let first = fs::read(state.join("password")).unwrap();
    let apps = t.success(&["ps", "--json"], None);
    assert!(apps.contains("probe"));
    let url = t.success(&["login", "probe"], None);
    assert!(url.contains(&format!("http://probe.localhost:{}/.goverun/login#", t.web)));
    let denied = t
        .cli()
        .env("GOVERUN_TOKEN", "test-only")
        .args(["deploy", "probe"])
        .output()
        .unwrap();
    assert!(
        !denied.status.success()
            && String::from_utf8_lossy(&denied.stderr).contains("Unset GOVERUN_TOKEN")
    );
    t.success(&["deploy", "probe"], None);
    let next = fs::read(state.join("password")).unwrap();
    assert!(first != next);
    fs::remove_file(dir.join("manifest.json")).unwrap();
    let refused = t.run(&["deploy", "probe"], None);
    assert!(
        !refused.status.success()
            && String::from_utf8_lossy(&refused.stderr)
                .contains("Restore governance.json or manifest.json")
    );
    assert!(next == fs::read(state.join("password")).unwrap());
}

#[test]
#[ignore = "requires local Docker, Compose and a built Core image"]
fn fixture_access_stays_revoked_across_deployments() {
    let mut t = Tenant::new();
    t.fixture = true;
    t.project = format!("gvrtest{}", &Uuid::new_v4().simple().to_string()[..12]);
    t.app(false);
    let deployed = t.success(&["deploy", "probe"], None);
    assert!(deployed.contains("dev@probe.test") && deployed.contains("/.goverun/login#"));
    t.success(&["access", "probe", "viewer", "guest"], None);
    assert!(
        t.success(&["login", "probe", "guest"], None)
            .contains("guest@probe.test")
    );
    t.success(&["access", "probe", "none", "dev"], None);
    let again = t.success(&["deploy", "probe"], None);
    assert!(again.contains("Access is disabled") && !again.contains("/.goverun/login#"));
    assert!(!t.run(&["login", "probe", "dev"], None).status.success());
    t.success(&["audit", "probe", "--raw"], None);
    assert!(!t.home().join(".goverun/accounts.json").exists());
}

#[test]
#[ignore = "requires local Docker, Compose and a built Core image"]
fn trial_requires_authenticated_get_and_leaves_no_profile() {
    let t = Tenant::new();
    let dir = t.app(false);
    let response = t
        .cli()
        .current_dir(dir)
        .args(["check", "--trial", "--probe", "/account"])
        .output()
        .unwrap();
    assert!(
        response.status.success(),
        "{}",
        String::from_utf8_lossy(&response.stderr)
    );
    let out = String::from_utf8(response.stdout).unwrap();
    assert!(out.contains("GET /account succeeded") && out.contains("temporary project removed"));
    assert!(!out.contains("/.goverun/login#") && !out.contains("dev@probe.test"));
    assert!(!t.home().exists());
}

#[test]
#[ignore = "requires local Docker, Compose and a built Core image"]
fn rust_hello_uses_the_web_identity_and_needs_no_database() {
    let t = Tenant::new();
    t.success(&["create", "--template", "hello"], None);
    let response = t
        .cli()
        .current_dir(t.root.path().join("hello"))
        .args(["check", "--trial"])
        .output()
        .unwrap();
    assert!(
        response.status.success(),
        "{}",
        String::from_utf8_lossy(&response.stderr)
    );
    assert!(
        String::from_utf8(response.stdout)
            .unwrap()
            .contains("GET / succeeded")
    );
    assert!(!t.home().exists());
}

struct Development {
    dir: PathBuf,
    project: String,
}

impl Development {
    fn docker(&self) -> Command {
        let mut cmd = Command::new("docker");
        cmd.current_dir(&self.dir)
            .env_remove("COMPOSE_FILE")
            .env("COMPOSE_DISABLE_ENV_FILE", "1")
            .args(["compose", "-p", &self.project, "-f", "compose.yaml"]);
        cmd
    }
    fn start(t: &Tenant) -> Self {
        let dir = t.root.path().join("probe");
        fs::create_dir(&dir).unwrap();
        let db = Self {
            dir,
            project: format!("{}-dev", t.project),
        };
        fs::write(
            db.dir.join("Dockerfile"),
            include_str!("../../../tests/web/fixture/Dockerfile"),
        )
        .unwrap();
        fs::write(
            db.dir.join("server.py"),
            include_str!("../../../tests/web/fixture/server.py"),
        )
        .unwrap();
        fs::write(db.dir.join(".dockerignore"), "compose.yaml\n").unwrap();
        fs::write(
            db.dir.join("compose.yaml"),
            r#"services:
  development:
    image: postgres:16-alpine@sha256:74da1b01945a2d0fa0970e7fdcb172e5b8efc45f87d0ead19be6f95f0c0e663d
    environment:
      POSTGRES_USER: dev
      POSTGRES_PASSWORD: local
      POSTGRES_DB: example
    volumes: [local-db:/var/lib/postgresql/data]
    healthcheck:
      test: ["CMD", "pg_isready", "-h", "/var/run/postgresql", "-U", "dev", "-d", "example"]
      interval: 2s
      timeout: 5s
      retries: 30
volumes:
  local-db:
networks:
  default:
    internal: true
"#,
        )
        .unwrap();
        let result = db.docker().args(["up", "--wait", "-d"]).output().unwrap();
        if !result.status.success() {
            let logs = db
                .docker()
                .args(["logs", "--tail", "10", "development"])
                .output()
                .unwrap();
            eprintln!("{}", String::from_utf8_lossy(&logs.stdout));
        }
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let schema = "CREATE TABLE tasks(
            id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
            owner_id uuid NOT NULL, title text NOT NULL, done boolean NOT NULL DEFAULT false);";
        let result = db
            .docker()
            .args([
                "exec",
                "-T",
                "-e",
                "PGPASSWORD=local",
                "development",
                "psql",
                "-X",
                "-U",
                "dev",
                "-d",
                "example",
                "-v",
                "ON_ERROR_STOP=1",
                "-c",
                schema,
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let policy = json!({"version":2,"appId":"probe","tables":{"tasks":{"scope":"user","owner":"owner_id","select":["title","done"],"insert":["owner_id","title","done"],"update":["title"],"delete":true}}});
        fs::write(db.dir.join("governance.json"), policy.to_string()).unwrap();
        db
    }
}

impl Drop for Development {
    fn drop(&mut self) {
        let _ = self.docker().args(["down", "-v"]).output();
    }
}

#[test]
#[ignore = "requires local Docker, Compose and the Core and SQL images"]
fn real_schema_link_binding_and_scoped_redeployment() {
    let mut t = Tenant::new();
    t.fixture = true;
    t.project = format!("gvrtest{}", &Uuid::new_v4().simple().to_string()[..12]);
    let db = Development::start(&t);
    t.success(
        &["inspect", "probe", "--compose", "development", "--link"],
        None,
    );
    let output = t.success(&["deploy", "probe"], None);
    assert!(output.contains("Policy checked · 1 table") && output.contains("dev@probe.test"));
    t.success(&["access", "probe", "editor-delete", "dev"], None);
    let trial = |route: &str| {
        t.cli()
            .current_dir(&db.dir)
            .args(["check", "--trial", "--probe", route])
            .output()
            .unwrap()
    };
    let real = trial("/tasks");
    assert!(
        real.status.success(),
        "{}",
        String::from_utf8_lossy(&real.stderr)
    );
    assert!(String::from_utf8_lossy(&real.stdout).contains("Committed SQL binding verified"));
    let no_sql = trial("/");
    assert!(
        !no_sql.status.success()
            && String::from_utf8_lossy(&no_sql.stderr).contains("committed SQL binding")
    );
    let reduced = json!({"version":2,"appId":"probe","tables":{"tasks":{"scope":"user","owner":"owner_id","select":["done"]}}});
    fs::write(db.dir.join("governance.json"), reduced.to_string()).unwrap();
    t.success(&["deploy", "probe"], None);
    assert!(
        !t.run(&["access", "probe", "editor-delete", "guest"], None)
            .status
            .success()
    );
    let base = fs::read_dir(t.home().join("runtime"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("compose.yaml");
    let privileges = "SELECT has_column_privilege('pool_probe','probe.tasks','title','SELECT'),
        has_column_privilege('pool_probe','probe.tasks','title','UPDATE'),
        has_table_privilege('pool_probe','probe.tasks','DELETE'),
        has_column_privilege('pool_probe','probe.tasks','done','SELECT');";
    let query = |sql: &str| {
        Command::new("docker")
            .current_dir(&db.dir)
            .args(["compose", "-p", &t.project, "-f"])
            .arg(&base)
            .args([
                "exec",
                "-T",
                "-e",
                "PGPASSWORD=local",
                "postgres",
                "psql",
                "-XqAtw",
                "-h",
                "postgres",
                "-U",
                "goverun",
                "-d",
                "goverun",
                "-c",
                sql,
            ])
            .output()
            .unwrap()
    };
    let result = query(privileges);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&result.stdout).trim(), "f|f|f|t");
    let result = query(include_str!("../src/operator/inventory.sql"));
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let registration: Value = serde_json::from_slice(&result.stdout).unwrap();
    let app = registration["apps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|app| app["appId"] == "probe")
        .expect("registered probe");
    assert_eq!(app["active"], true);
    assert_eq!(app["workloadRegistered"], true);
    assert!(registration["pending"].is_array() && registration["agents"].is_array());
}
