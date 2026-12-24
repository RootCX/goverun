//! Exercise the shipped application templates and proxy from an empty
//! working directory. Every command uses a private copy of the binary.
use super::Tenant;
use serde_json::Value;
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
};
use uuid::Uuid;

fn inside(t: &Tenant, directory: &str, args: &[&str]) -> String {
    let output = t
        .cli()
        .current_dir(t.root.path().join(directory))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "Failed in {directory} on {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn package(t: &Tenant) {
    let root = t.root.path();
    let state = t.home().join(".goverun");
    assert!(
        t.success(&["--version"], None)
            .contains(env!("CARGO_PKG_VERSION"))
    );
    for mode in ["bootstrap", "recover"] {
        t.success(&["operator", mode, "--help"], None);
    }
    t.success(&["operator", "--help"], None);
    t.success(&["resources", "bundled"], None);
    for file in ["SKILL.md", "references/assistants.md"] {
        assert!(
            root.join("bundled/skills/goverun")
                .join(file)
                .metadata()
                .unwrap()
                .len()
                > 0
        );
    }
    t.success(&["init", "tasks"], None);
    for file in ["Cargo.toml", "Cargo.lock", ".dockerignore", "src/main.rs"] {
        assert!(root.join("tasks").join(file).is_file());
    }
    for (directory, args) in [
        ("Job-Tracker", &["check", "--trial", "--app", "portal"][..]),
        ("portal", &["check", "--trial"][..]),
    ] {
        t.success(
            &[
                "create",
                directory,
                "--template",
                "hello",
                "--app",
                "portal",
            ],
            None,
        );
        for file in [
            "Dockerfile",
            ".dockerignore",
            "Cargo.toml",
            "Cargo.lock",
            "src/main.rs",
        ] {
            let original = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../examples/hello-rust")
                .join(file);
            assert!(
                fs::read(original).unwrap() == fs::read(root.join(directory).join(file)).unwrap()
            );
        }
        let out = inside(t, directory, args);
        assert!(out.contains("temporary project removed") && !out.contains("/.goverun/login#"));
        assert!(!state.join("job_tracker").exists() && !state.join("portal").exists());
    }
    inside(t, "portal", &["deploy"]);
    let list: Vec<Value> = serde_json::from_str(&t.success(&["ps", "--json"], None)).unwrap();
    for app in ["portal", "tasks"] {
        assert!(
            list.iter()
                .any(|entry| entry["app"] == app && entry["status"] == "running")
        );
    }
    let portal: Value =
        serde_json::from_str(&inside(t, "portal", &["describe", "--json"])).unwrap();
    assert_eq!(portal["registered"], true);
    assert_ne!(portal["components"]["connector"], true);
    assert!(portal["tables"].as_array().unwrap().is_empty());
    let access: Value =
        serde_json::from_str(&t.success(&["access", "portal", "--user", "dev", "--json"], None))
            .unwrap();
    assert_eq!(access["users"][0]["invoke"], true);
    assert_ne!(access["needsLink"], true);
    assert!(!state.join("portal/password").exists());
    assert!(
        !fs::read_to_string(state.join("portal/app.yaml"))
            .unwrap()
            .contains("DATABASE_URL")
    );
    t.success(&["stop"], None);
    t.success(&["up"], None);
    inside(t, "tasks", &["deploy"]);
    t.sqlalchemy();
    inside(t, "probe", &["deploy"]);
    // The SQLAlchemy workload runs its own integration check in the app image.
    let mut child = Command::new("docker")
        .args([
            "exec",
            "-i",
            &format!("{}-web-probe-1", t.project),
            "python3",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(include_bytes!("../../../../tests/web/isolation.py"))
        .unwrap();
    assert!(child.wait().unwrap().success());
    t.success(&["audit", "portal"], None);
}

#[test]
#[ignore = "requires local Docker, Compose and the Core and SQL images"]
fn isolated_binary_and_packaged_examples() {
    let mut t = Tenant::new();
    t.fixture = true;
    t.project = format!("gvrtest{}", &Uuid::new_v4().simple().to_string()[..12]);
    package(&t);
    #[cfg(unix)]
    if let Some(chrome) = std::env::var_os("GOVERUN_TEST_CHROMIUM") {
        super::tasks::transport::check(&t, &chrome);
    }
}

#[test]
#[ignore = "requires local Docker, Core and the standalone static template"]
fn static_release_keeps_legacy_archives_off_the_core_origin() {
    let mut t = Tenant::new();
    t.fixture = true;
    t.project = format!("gvrtest{}", &Uuid::new_v4().simple().to_string()[..12]);
    let dir = t.root.path().join("archive");
    fs::create_dir(&dir).unwrap();
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/distribution/archive");
    for name in ["Dockerfile", ".dockerignore"] {
        fs::copy(fixture.join(name), dir.join(name)).unwrap();
    }
    fs::write(dir.join(".goverun-static"), "").unwrap();
    fs::write(
        dir.join("manifest.json"),
        include_str!("../../../../starter/manifest.json").replace("__APP_ID__", "archive"),
    )
    .unwrap();
    let result = t.run(&["deploy", "archive", "--local"], None);
    assert_eq!(result.status.code(), Some(1));
    let err = String::from_utf8_lossy(&result.stderr);
    assert!(
        err.contains("HTTP 404") && err.contains("isolated origins"),
        "{err}"
    );
    let status = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{}/apps/archive/", t.port))
        .send()
        .unwrap()
        .status();
    assert_eq!(status, 404);
}

#[test]
#[ignore = "requires local Docker, Core and the standalone static template"]
fn static_release_and_browser_task_list() {
    let mut t = Tenant::new();
    t.fixture = true;
    t.project = format!("gvrtest{}", &Uuid::new_v4().simple().to_string()[..12]);
    let root = t.root.path().join("notebook");
    t.success(&["create", "notebook", "--template", "static"], None);
    assert!(!root.join("package.json").exists());
    let deploy = || t.success(&["deploy", "notebook", "--local"], None);
    let output = deploy();
    let base = format!("http://notebook.localhost:{}/.goverun/login#", t.web);
    let link = |text: &str| {
        text.lines()
            .find(|line| line.starts_with(&base))
            .unwrap()
            .to_string()
    };
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let open =
        |out: &str| super::tasks::Web::exchange(&t, client.clone(), "notebook", &link(out), true);
    let web = open(&output);
    let original = web.page();
    assert!(original.contains("My tasks · notebook") && !original.contains("__APP_ID__"));
    #[cfg(unix)]
    if let Some(chrome) = std::env::var_os("GOVERUN_TEST_CHROMIUM") {
        let link = link(&t.success(&["login", "notebook", "dev"], None));
        let mut b = super::browser::Browser::launch(&chrome);
        b.call("Page.navigate", serde_json::json!({"url":link}));
        b.wait("document.querySelector('small')?.textContent.endsWith('@notebook.test') && !document.querySelector('input').disabled && location.search === ''");
        b.run("const field = document.querySelector('input'); field.value='Test a static release'; field.dispatchEvent(new Event('input')); document.querySelector('button').click()");
        b.wait("document.querySelector('li span')?.textContent==='Test a static release' && !document.querySelector('li input').disabled");
        b.run("document.querySelector('li input').click()");
        b.wait("document.querySelector('output').textContent==='0 open' && !document.querySelector('li input').disabled");
        b.call("Page.reload", serde_json::json!({}));
        b.wait("document.querySelector('li input')?.checked && document.querySelector('li span')?.textContent==='Test a static release'");
    }
    let file = root.join("src/index.html");
    fs::write(
        &file,
        fs::read_to_string(&file)
            .unwrap()
            .replace("My tasks", "New list"),
    )
    .unwrap();
    let updated = deploy();
    assert_eq!(web.visit(reqwest::Method::GET, "/").status(), 401);
    let next = open(&updated);
    assert!(next.page().contains("New list · notebook"));
    #[cfg(unix)]
    if std::env::var_os("GOVERUN_TEST_CHROMIUM").is_some() {
        let data: Value = next.visit(reqwest::Method::GET, "/tasks").json().unwrap();
        assert_eq!(data["rows"][0]["title"], "Test a static release");
        assert_eq!(data["rows"][0]["done"], true);
    }
}
