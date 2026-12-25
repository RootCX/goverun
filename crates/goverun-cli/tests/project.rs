use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};

struct Project(TempDir);

#[test]
fn application_commands_reject_inspection_options_before_reading_any_file() {
    let project = Project::new();
    for command in ["deploy", "check", "create", "init", "stop"] {
        for option in ["--sample=private.json", "--catalog", "--compose=db"] {
            let out = project.cli(&[command, option]);
            assert_eq!(out.status.code(), Some(1), "{command} {option}");
            assert!(out.stdout.is_empty());
            assert_eq!(
                String::from_utf8_lossy(&out.stderr).trim(),
                "These options require goverun inspect."
            );
        }
    }
    assert_eq!(fs::read_dir(project.dir()).unwrap().count(), 0);
}

impl Project {
    fn new() -> Self {
        let project = Self(tempdir().unwrap());
        fs::create_dir(project.dir()).unwrap();
        project
    }
    fn dir(&self) -> std::path::PathBuf {
        self.0.path().join("Job-Tracker")
    }
    fn cli(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_goverun"));
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GOVERUN_")
            {
                cmd.env_remove(k);
            }
        }
        cmd.current_dir(self.dir())
            .env("GOVERUN_HOME", self.0.path().join("Private & local"))
            .args(args)
            .output()
            .unwrap()
    }
    fn git(&self, args: &[&str]) -> String {
        let result = Command::new("git")
            .current_dir(self.dir())
            .args([
                "-c",
                "user.name=Local",
                "-c",
                "user.email=test@example.org",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    }
    fn commit(&self) {
        self.git(&["add", "-f", "."]);
        self.git(&["commit", "-qm", "fixture"]);
    }
}

fn stdout(result: Output) -> String {
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap().trim().to_owned()
}
fn rejected(result: Output, reason: &str) {
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains(reason),
        "{result:?}"
    );
}

#[test]
fn operator_errors_and_help_keep_the_public_exit_status() {
    // The historical launcher translated its helper's argument errors to
    // status 1. Scripts see the status of goverun itself.
    let p = Project::new();
    for args in [
        &["operator"][..],
        &["operator", "bootstrap"],
        &["operator", "recover"],
        &["operator", "inventory"],
        &["operator", "deploy"],
        &["operator", "sync"],
        &["operator", "revoke"],
    ] {
        let out = p.cli(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        rejected(out, "Usage: goverun operator");
        let mut help = args.to_vec();
        help.push("--help");
        let out = p.cli(&help);
        assert!(out.stderr.is_empty(), "{help:?}");
        assert!(stdout(out).contains("Usage: goverun operator"));
    }
    assert_eq!(fs::read_dir(p.dir()).unwrap().count(), 0);
}

#[test]
fn standalone_rust_template_has_no_external_tool_requirement_and_never_overwrites() {
    let p = Project::new();
    let create = || {
        Command::new(env!("CARGO_BIN_EXE_goverun"))
            .current_dir(p.dir())
            .env("PATH", "")
            .env("GOVERUN_HOME", p.0.path().join("unused"))
            .arg("create")
            .output()
            .unwrap()
    };
    assert!(stdout(create()).contains("Created "));
    let dir = p.dir().join("tasks");
    assert!(!p.0.path().join("unused").exists());
    for name in [
        "Cargo.toml",
        "Cargo.lock",
        "src/main.rs",
        "src/page.rs",
        "src/index.html",
        "src/style.css",
        "src/browser.js",
        ".dockerignore",
        ".gitignore",
    ] {
        assert!(dir.join(name).is_file(), "{name}");
    }
    assert!(!dir.join("package.json").exists() && !dir.join("target").exists());
    let build = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        build.contains("cargo build --locked") && !build.contains("node") && !build.contains("npm")
    );
    let file = dir.join("manifest.json");
    let expected = include_str!("../../../next/manifest.json").replace("__APP_ID__", "tasks");
    assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    fs::write(&file, "edited").unwrap();
    rejected(create(), "already exists");
    assert_eq!(fs::read_to_string(file).unwrap(), "edited");
}

#[test]
fn create_supports_custom_ids_and_optional_application_sources() {
    let p = Project::new();
    let dir = p.dir();
    rejected(p.cli(&["create", "Bad name"]), "lowercase");
    rejected(p.cli(&["create", "bad", "--app", "public"]), "lowercase");
    rejected(
        p.cli(&["create", "bad", "--template", "unknown"]),
        "Choose tasks or hello",
    );
    rejected(
        p.cli(&["init", "bad", "--template", "next"]),
        "optional Next.js",
    );
    assert!(!dir.join("Bad name").exists() && !dir.join("bad").exists());
    stdout(p.cli(&["create", "Team space", "--app", "team-tasks"]));
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("Team space/manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["appId"], "team_tasks");
    stdout(p.cli(&["create", "--template=hello"]));
    assert!(dir.join("hello/src/main.rs").is_file() && !dir.join("hello/manifest.json").exists());
    stdout(p.cli(&["create", "legacy", "--template", "next"]));
    for name in [
        "legacy/app/Tasks.tsx",
        "legacy/manifest.json",
        "legacy/package-lock.json",
    ] {
        assert!(dir.join(name).is_file());
    }
    assert!(!dir.join("legacy/node_modules").exists());
    stdout(p.cli(&["create", "notebook", "--template", "static"]));
    assert!(dir.join("notebook/src/page.rs").is_file());
    assert!(!dir.join("notebook/package.json").exists());
    assert!(
        fs::read_to_string(dir.join("notebook/src/index.html"))
            .unwrap()
            .contains("My tasks · notebook")
    );
    stdout(p.cli(&["create", "previous", "--template", "vite"]));
    assert!(dir.join("previous/.goverun-static").is_file());
    assert!(dir.join("previous/src/App.tsx").is_file());
    assert!(!dir.join("previous/node_modules").exists());
}

#[cfg(unix)]
#[test]
fn create_rejects_a_symlink_in_place_of_the_destination() {
    let p = Project::new();
    let original = tempdir().unwrap();
    std::os::unix::fs::symlink(original.path(), p.dir().join("tasks")).unwrap();
    rejected(p.cli(&["create"]), "already exists");
    assert_eq!(fs::read_dir(original.path()).unwrap().count(), 0);
}

#[test]
fn guide_and_example_require_local_consent_and_leave_existing_files_intact() {
    let p = Project::new();
    let help = stdout(p.cli(&[]));
    assert!(help.contains("goverun up") && !help.contains("Where do you want"));
    let hint = stdout(p.cli(&["guide"]));
    assert!(hint.contains("goverun example expenses") && !hint.contains("What would you like"));
    for args in [&["guide"][..], &["example", "expenses"][..]] {
        for (key, value) in [
            ("GOVERUN_SERVER", "https://example.test"),
            ("GOVERUN_TOKEN", "test-only"),
        ] {
            let out = Command::new(env!("CARGO_BIN_EXE_goverun"))
                .current_dir(p.dir())
                .env(key, value)
                .args(args)
                .output()
                .unwrap();
            rejected(out, "local administrator");
        }
        let mut explicit = args.to_vec();
        explicit.extend(["--server", "https://example.test"]);
        rejected(p.cli(&explicit), "local administrator");
    }
    rejected(
        p.cli(&["guide", "expenses"]),
        "Unexpected argument 'expenses'. This command does not take positional arguments",
    );
    let unknown = p.cli(&["demo", "reset", "tasks"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(unknown.stdout.is_empty());
    let help = p.cli(&["--help"]);
    assert!(help.status.success() && help.stderr.is_empty());
    assert!(!help.stdout.contains(&b'\r'));
    assert_eq!(
        String::from_utf8(unknown.stderr).unwrap(),
        String::from_utf8(help.stdout).unwrap()
    );
    for args in [
        &["example"][..],
        &["example", "../expenses"][..],
        &["example", "expenses", "--app", "other"][..],
    ] {
        rejected(p.cli(args), "goverun guide");
    }
    rejected(
        p.cli(&["example", "expenses"]),
        "Set up your local organization",
    );
    assert_eq!(fs::read_dir(p.dir()).unwrap().count(), 0);
    let dir = p.dir().join("expenses");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("app.py"), "original").unwrap();
    rejected(p.cli(&["example", "expenses"]), "already exists");
    rejected(p.cli(&["init", "expenses"]), "already exists");
    assert_eq!(fs::read_to_string(dir.join("app.py")).unwrap(), "original");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
}

#[test]
fn resources_and_skill_are_self_contained_and_never_clobber_existing_data() {
    let p = Project::new();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_goverun"))
            .current_dir(p.dir())
            .env("PATH", "")
            .env("GOVERUN_HOME", p.0.path().join("unused"))
            .args(args)
            .output()
            .unwrap()
    };
    let export = ["resources", "Portable files"];
    stdout(run(&export));
    let out = p.dir().join("Portable files");
    for name in ["goverun", "goverun-database", "goverun-workload"] {
        let data = fs::read(out.join(format!("{name}-{}.tgz", env!("CARGO_PKG_VERSION")))).unwrap();
        assert_eq!(&data[..2], &[0x1f, 0x8b]);
    }
    for file in ["NOTICE", "LICENSE.md"] {
        assert!(out.join(file).is_file())
    }
    let args = ["skill", "install", "Agent skill"];
    stdout(run(&args));
    let skill = p.dir().join("Agent skill");
    for name in [
        "SKILL.md",
        "agents/openai.yaml",
        "references/assistants.md",
        "references/operations.md",
        "references/postgresql.md",
    ] {
        assert_eq!(
            fs::read(skill.join(name)).unwrap(),
            fs::read(out.join("skills/goverun").join(name)).unwrap()
        );
    }
    assert!(
        fs::read_to_string(skill.join("SKILL.md"))
            .unwrap()
            .contains("goverun ready")
    );
    assert!(!skill.join("scripts").exists() && !p.0.path().join("unused").exists());
    fs::write(skill.join("SKILL.md"), "custom").unwrap();
    rejected(run(&args), "already exists");
    rejected(run(&export), "already exists");
    assert_eq!(
        fs::read_to_string(skill.join("SKILL.md")).unwrap(),
        "custom"
    );
}

#[test]
fn existing_project_link_is_private_and_bound_to_the_checkout() {
    let p = Project::new();
    let server = "https://team.example.org";
    let args = ["link", "--server", server];
    assert_eq!(
        stdout(p.cli(&args)),
        "Linked job_tracker to https://team.example.org."
    );
    let dir = dunce::canonicalize(p.dir()).unwrap();
    let id = format!("{:x}", Sha256::digest(dir.to_str().unwrap()));
    let file = p.0.path().join("Private & local/projects").join(id);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        r#"{"server":"https://team.example.org","app":"job_tracker"}"#
    );
    assert_eq!(
        stdout(p.cli(&["link"])),
        "job_tracker · https://team.example.org · Goverun build"
    );
    assert_eq!(fs::read_dir(p.dir()).unwrap().count(), 0);
    rejected(
        p.cli(&["link", "--server", "https://elsewhere.example.org"]),
        "already linked",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        rejected(p.cli(&["link"]), "Unsafe project link");
    }
    stdout(p.cli(&["unlink"]));
    assert!(!file.exists());
    assert_eq!(stdout(p.cli(&["link"])), "No company deployment link.");
}

#[test]
fn invalid_destinations_and_reserved_names_are_rejected() {
    let p = Project::new();
    for origin in [
        "http://team.example.org",
        "https://foo@company.example.org",
        "https://example.org/a",
        "https://example.org/?test=1",
    ] {
        rejected(p.cli(&["link", "--server", origin]), "HTTPS Core origin");
    }
    for id in [
        "9-app",
        "postgres",
        "core",
        "pg_demo",
        "Job-Tracker",
        "東京",
        &"x".repeat(32),
    ] {
        rejected(
            p.cli(&["link", "--server", "http://[::1]:9100", "--app", id]),
            "lowercase app name",
        );
    }
    rejected(
        p.cli(&[
            "link",
            "--server",
            "https://example.org",
            "--repository",
            "registry.example.org/team/portal:latest",
        ]),
        "repository without",
    );
    fs::write(
        p.dir().join("governance.json"),
        r#"{"appId":"demo","tables":{}}"#,
    )
    .unwrap();
    rejected(
        p.cli(&["link", "--server", "https://example.org", "--app", "other"]),
        "belongs to demo",
    );
}

#[test]
fn approval_hash_covers_only_committed_blobs_in_git_order() {
    let p = Project::new();
    p.git(&["init", "-q"]);
    fs::write(p.dir().join("Dockerfile"), "FROM scratch\n").unwrap();
    fs::write(p.dir().join("data"), [0, 1, 255]).unwrap();
    p.commit();
    let head = p.git(&["rev-parse", "HEAD"]);
    let expected = format!(
        r#"{{"commit":"{head}","files":[["Dockerfile",false,"RlJPTSBzY3JhdGNoCg=="],["data",false,"AAH/"]]}}"#
    );
    assert_eq!(
        stdout(p.cli(&["source-hash"])),
        format!("{:x}", Sha256::digest(expected))
    );
    fs::write(p.dir().join("data"), "changed").unwrap();
    rejected(p.cli(&["source-hash"]), "local changes");
    let file = p.dir().join(Path::new(".env"));
    fs::write(&file, "fixture").unwrap();
    p.commit();
    rejected(p.cli(&["source-hash"]), "sensitive tracked path");
    fs::remove_file(file).unwrap();
    fs::write(p.dir().join("test.txt"), "-----BEGIN PRIVATE KEY-----").unwrap();
    p.commit();
    rejected(p.cli(&["source-hash"]), "private key");
}

#[cfg(windows)]
#[test]
fn remote_docker_cannot_initialize_a_windows_profile() {
    let p = Project::new();
    let home = p.0.path().join("test profile");
    let mut command = Command::new(env!("CARGO_BIN_EXE_goverun"));
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy().to_ascii_uppercase();
        if ["GOVERUN_", "DOCKER_", "COMPOSE_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            command.env_remove(key);
        }
    }
    fs::write(p.dir().join("docker.exe"), "local placeholder").unwrap();
    let out = command
        .current_dir(p.dir())
        .env("GOVERUN_HOME", &home)
        .env("DOCKER_HOST", "npipe:////remote/pipe/docker_engine")
        .env("PATH", p.dir())
        .arg("up")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("local Docker socket"));
    assert!(!home.join(".goverun/accounts.json").exists());
}
