//! Separate source PostgreSQL cluster. Only schema metadata reaches Goverun.
use crate::Tenant;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const POSTGRES: &str =
    "postgres:16-alpine@sha256:74da1b01945a2d0fa0970e7fdcb172e5b8efc45f87d0ead19be6f95f0c0e663d";

pub(super) struct Source {
    name: String,
    password: String,
    port: u16,
    images: Vec<String>,
}

fn docker(args: &[&str]) -> Command {
    let mut cmd = Command::new("docker");
    cmd.env_remove("COMPOSE_FILE").args(args);
    cmd
}

fn ok(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "Docker failed with {}", out.status);
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn copy(dir: &Path, source: &Path, files: &[&str]) {
    for name in files {
        let file = source.join(name);
        assert!(file.symlink_metadata().unwrap().is_file());
        let target = dir.join(name);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(file, target).unwrap();
    }
}

impl Source {
    pub fn new(t: &Tenant) -> Self {
        let mut db = Self {
            name: format!("{}-schema", t.project),
            password: Uuid::new_v4().simple().to_string(),
            port: 0,
            images: Vec::new(),
        };
        ok(docker(&[
            "run",
            "-d",
            "--name",
            &db.name,
            "-p",
            "127.0.0.1::5432",
            "-e",
            "POSTGRES_PASSWORD",
            POSTGRES,
        ])
        .env("POSTGRES_PASSWORD", &db.password));
        let address = ok(&mut docker(&["port", &db.name, "5432/tcp"]));
        db.port = address.strip_prefix("127.0.0.1:").unwrap().parse().unwrap();
        let start = Instant::now();
        while !docker(&[
            "exec",
            &db.name,
            "pg_isready",
            "-h",
            "127.0.0.1",
            "-U",
            "postgres",
        ])
        .output()
        .unwrap()
        .status
        .success()
        {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "PostgreSQL failed to start"
            );
            thread::sleep(Duration::from_millis(300));
        }
        db
    }

    pub fn sql(&self, query: &str) -> String {
        let mut child = docker(&[
            "exec",
            "-i",
            &self.name,
            "psql",
            "-XqAt",
            "-v",
            "ON_ERROR_STOP=1",
            "-U",
            "postgres",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(query.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    pub fn prepare(&mut self, t: &Tenant, app: &str) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/orm")
            .join(app);
        self.migrate(t, app, app, &source);
    }

    #[cfg(unix)]
    pub fn expenses(&mut self, t: &Tenant) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/orm-expenses");
        self.migrate(t, "claims", "public", &source);
    }

    fn migrate(&mut self, t: &Tenant, app: &str, schema: &str, source: &Path) {
        let dir = t.root.path().join(app);
        let files: &[&str] = match app {
            "claims" | "shop" => &["app.py"],
            "inventory" => &["go.mod", "go.sum", "main.go"],
            "support" => &["Support.java", "pom.xml"],
            "procurement" => &[
                "package.json",
                "package-lock.json",
                "schema.prisma",
                "app/route.js",
            ],
            _ => panic!("Unknown test application"),
        };
        copy(&dir, source, &["Dockerfile"]);
        copy(&dir, source, files);
        if schema != "public" {
            self.sql(&format!("CREATE SCHEMA {schema};"));
        }
        let image = format!("{}-{app}", self.name);
        self.images.push(image.clone());
        let mut build = docker(&["build", "-q", "-t", &image]);
        if app == "procurement" {
            build.args(["--target", "migration"]);
        }
        ok(build.arg(".").current_dir(&dir));
        let mut migrate = docker(&[
            "run",
            "--rm",
            "--network",
            &format!("container:{}", self.name),
            "-e",
            "DATABASE_URL",
            &image,
        ]);
        match app {
            "claims" | "shop" => migrate.args(["python3", "-B", "/app.py", "migrate"]),
            "procurement" => &mut migrate,
            _ => migrate.arg("migrate"),
        };
        ok(migrate.env("DATABASE_URL", self.url("127.0.0.1", 5432, "")));
        let mut command = t.cli();
        let out = command
            .current_dir(&dir)
            .env("PATH", "")
            .env(
                "GOVERUN_DEV_DATABASE_URL",
                self.url("127.0.0.1", self.port, ""),
            )
            .args(["inspect", "--link", "--schema", schema])
            .output()
            .unwrap();
        self.check_output(&out);
        assert!(out.status.success(), "Inspection failed for {app}");
    }

    fn url(&self, host: &str, port: u16, query: &str) -> String {
        format!(
            "postgresql://postgres:{}@{host}:{port}/postgres{query}",
            self.password
        )
    }

    fn check_output(&self, out: &Output) {
        for text in [&out.stdout, &out.stderr] {
            assert!(
                !String::from_utf8_lossy(text).contains(&self.password),
                "Source password in CLI output"
            );
        }
    }

    pub fn inspect(&self, t: &Tenant, host: &str, query: &str, success: bool) {
        let out = t
            .cli()
            .current_dir(t.root.path().join("claims"))
            .env("PATH", "")
            .env("GOVERUN_DEV_DATABASE_URL", self.url(host, self.port, query))
            .args(["inspect", "--catalog", "--schema", "claims"])
            .output()
            .unwrap();
        self.check_output(&out);
        if success {
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .any(|line| line.starts_with("expenses "))
            );
        } else {
            assert_eq!(out.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&out.stderr).contains("Could not inspect"));
        }
    }

    pub fn verify_tls(&self, t: &Tenant) {
        let dir = t.root.path();
        certificates(dir, "IP:127.0.0.1");
        for file in ["server.key", "server.crt"] {
            ok(docker(&["cp", file, &format!("{}:/tmp/{file}", self.name)]).current_dir(dir));
        }
        ok(&mut docker(&[
            "exec",
            &self.name,
            "chown",
            "postgres:postgres",
            "/tmp/server.key",
            "/tmp/server.crt",
        ]));
        ok(&mut docker(&[
            "exec",
            &self.name,
            "chmod",
            "600",
            "/tmp/server.key",
        ]));
        self.sql(
            "ALTER SYSTEM SET ssl_key_file='/tmp/server.key';
            ALTER SYSTEM SET ssl_cert_file='/tmp/server.crt';
            ALTER SYSTEM SET ssl=on;
            SELECT pg_reload_conf();",
        );
        let start = Instant::now();
        while self.sql("SHOW ssl;") != "on" {
            assert!(start.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(250));
        }
        self.inspect(t, "127.0.0.1", "", false);
        let tls = "?sslmode=verify-full&sslrootcert=../ca.crt";
        self.inspect(t, "localhost", tls, false);
        self.inspect(t, "127.0.0.1", tls, true);
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-fv", &self.name]).output();
        for image in &self.images {
            let _ = docker(&["image", "rm", "--no-prune", image]).output();
        }
    }
}

pub(super) fn certificates(dir: &Path, san: &str) {
    let openssl = |args: &[&str]| {
        let result = Command::new("openssl")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "Test certificate generation failed"
        );
    };
    openssl(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-days",
        "1",
        "-subj",
        "/CN=Goverun test CA",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-keyout",
        "ca.key",
        "-out",
        "ca.crt",
    ]);
    openssl(&[
        "req",
        "-new",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-subj",
        "/CN=dev",
        "-keyout",
        "server.key",
        "-out",
        "server.csr",
    ]);
    fs::write(dir.join("server.ext"),format!("basicConstraints=critical,CA:FALSE\nsubjectAltName={san}\nextendedKeyUsage=serverAuth\n")).unwrap();
    openssl(&[
        "x509",
        "-req",
        "-in",
        "server.csr",
        "-CA",
        "ca.crt",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-days",
        "1",
        "-extfile",
        "server.ext",
        "-out",
        "server.crt",
    ]);
}
