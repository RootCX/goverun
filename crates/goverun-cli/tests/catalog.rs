//! The CLI launches its own PostgreSQL reader. Exercise the boundary between
//! the two processes with synthetic settings and no running database.
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_goverun"));
    cmd.env_clear();
    #[cfg(windows)]
    for key in ["SystemRoot", "USERPROFILE", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.current_dir(root.join("app"))
        .env("GOVERUN_HOME", root.join("profile"))
        .env("PATH", root)
        .env("PGOPTIONS", "untrusted")
        .env("PGPASSWORD", "untrusted");
    cmd
}

fn denied(out: Output, reason: &str) {
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    let text = String::from_utf8_lossy(&out.stdout);
    for marker in ["synthetic-value", "postgresql:", "untrusted"] {
        assert!(!err.contains(marker) && !text.contains(marker));
    }
    assert!(err.contains(reason), "expected {reason:?}, got {err}");
}

#[test]
fn direct_inspection_errors_are_specific_and_do_not_echo_the_source() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("app")).unwrap();
    for (url, reason) in [
        ("db.example.org/app?sslmode=disable", "verified TLS"),
        (
            "127.0.0.1/app?channel_binding=require",
            "channel_binding=require",
        ),
        (
            "127.0.0.1/app?sslmode=require&sslmode=disable",
            "Invalid PostgreSQL",
        ),
        ("127.0.0.1/app?sslmode=no-verify", "Invalid PostgreSQL"),
        ("127.0.0.1/app?options=untrusted", "Invalid PostgreSQL"),
        ("127.0.0.1/app?sslcert=missing", "Invalid PostgreSQL"),
    ] {
        let out = command(root)
            .env(
                "GOVERUN_DEV_DATABASE_URL",
                format!("postgresql://dev:synthetic-value@{url}"),
            )
            .args(["inspect", "--app", "claims", "--schema", "dev"])
            .output()
            .unwrap();
        denied(out, reason);
    }
    denied(
        command(root)
            .env(
                "GOVERUN_DEV_DATABASE_URL",
                "postgresql://dev@prod.invalid/db",
            )
            .args(["inspect", "--link"])
            .output()
            .unwrap(),
        "Only link",
    );
    assert!(!root.join("app/governance.json").exists());
}

#[test]
fn previous_plain_and_json_source_links_are_private_and_bound_to_one_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = root.join("app");
    let other = root.join("other");
    for folder in [&app, &other] {
        fs::create_dir(folder).unwrap();
        fs::write(folder.join("Dockerfile"), "FROM scratch\n").unwrap();
        fs::write(
            folder.join("governance.json"),
            r#"{"appId":"claims","tables":{}}"#,
        )
        .unwrap();
    }
    let deploy = || command(root).arg("deploy").output().unwrap();
    denied(deploy(), "No saved development link");
    let sources = root.join("profile/sources");
    fs::create_dir_all(&sources).unwrap();
    let old_name = json!([dunce::canonicalize(&app).unwrap(), "claims"]).to_string();
    let file = sources.join(format!("{:x}", Sha256::digest(old_name)));
    // An unsupported setting distinguishes a recognized source from a missing
    // link without opening a network connection.
    let url = "postgresql://dev:synthetic-value@127.0.0.1/app?channel_binding=require";
    for contents in [url.to_owned(), json!({"url":url}).to_string()] {
        fs::write(&file, &contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        denied(deploy(), "channel_binding=require");
        denied(
            command(root)
                .current_dir(&other)
                .arg("deploy")
                .output()
                .unwrap(),
            "No saved development link",
        );
        denied(
            command(root)
                .env("GOVERUN_DEV_DATABASE_URL", "invalid")
                .arg("deploy")
                .output()
                .unwrap(),
            "Set GOVERUN_DEV_DATABASE_URL",
        );
        denied(
            command(root)
                .args([
                    "deploy",
                    ".",
                    "--app",
                    "claims",
                    "--server",
                    "https://team.invalid",
                ])
                .output()
                .unwrap(),
            "Set GOVERUN_DEV_DATABASE_URL",
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), contents);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        denied(deploy(), "Unsafe development link");
    }
}

#[cfg(unix)]
#[test]
fn compose_source_follows_one_service_in_the_original_project() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = root.join("app");
    fs::create_dir(&app).unwrap();
    let client = root.join("docker");
    // All operations use a private, simulated Docker command with no global
    // tools available on PATH. An unexpected operation fails the check.
    fs::write(
        &client,
        r#"#!/bin/sh
set -eu
test -z "${GOVERUN_TOKEN:-}${GOVERUN_DEV_DATABASE_URL:-}${PGOPTIONS:-}${PGPASSWORD:-}"
case "$1" in
    context) echo 'unix:///test.sock' ;;
    ps)
        test "$DOCKER_HOST" = 'unix:///test.sock'
        test "$4" = 'label=com.docker.compose.service=storage'
        /bin/cat running ;;
    exec)
        test "$3" = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
        test "$8" = 'dev'
        IFS= read -r line
        test "$line" = 'BEGIN READ ONLY;'
        /bin/cat >/dev/null
        /bin/cat catalog.json ;;
    *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(client, fs::Permissions::from_mode(0o700)).unwrap();
    let paths = app.join("running");
    let service = format!("{}\tlocalshop\t{}\n", "a".repeat(64), app.display());
    let other = format!("{}\tother\t{}\n", "b".repeat(64), root.display());
    fs::write(&paths, format!("{other}{service}")).unwrap();
    fs::write(app.join("Dockerfile"), "FROM scratch\n").unwrap();
    fs::write(
        app.join("catalog.json"),
        json!({"expenses":{"columns":[
            {"name":"id","type":"uuid","required":true,"default":"uuid"},
            {"name":"employee_id","type":"uuid","required":true,"default":null},
            {"name":"title","type":"text","required":true,"default":null}
        ]}})
        .to_string(),
    )
    .unwrap();
    let policy = app.join("governance.json");
    let mut draft =
        json!({"appId":"claims","schema":"dev","tables":{"expenses":{"owner":"","select":[]}}});
    fs::write(&policy, draft.to_string()).unwrap();
    let run = |args: &[&str]| {
        command(root)
            .env("GOVERUN_TOKEN", "synthetic-value")
            .args(args)
            .output()
            .unwrap()
    };
    let select = ["inspect", "--compose", "storage", "--link"];
    let catalog = run(&["inspect", "--compose", "storage", "--catalog"]);
    assert!(catalog.status.success(), "{catalog:?}");
    assert!(String::from_utf8_lossy(&catalog.stdout).contains("employee_id"));
    assert!(!root.join("profile").exists());
    denied(run(&select), "owner");
    assert_eq!(fs::read_to_string(&policy).unwrap(), draft.to_string());
    draft["version"] = json!(2);
    draft["tables"]["expenses"] = json!({"scope":"user","owner":"employee_id","select":["title"]});
    fs::write(&policy, draft.to_string()).unwrap();
    for args in [&select[..], &["inspect"]] {
        let out = run(args);
        assert!(out.status.success(), "{out:?}");
    }
    let files = fs::read_dir(root.join("profile/sources"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(files.len(), 1);
    let saved = &files[0];
    assert_eq!(
        saved.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    let link: serde_json::Value = serde_json::from_slice(&fs::read(saved.path()).unwrap()).unwrap();
    assert_eq!(link, json!({"service":"storage","project":"localshop"}));
    for running in [
        format!("{other}{service}{service}"),
        service.replace("localshop", "different"),
        other,
    ] {
        fs::write(&paths, running).unwrap();
        denied(run(&["deploy"]), "exactly one");
        denied(run(&["inspect"]), "exactly one");
    }
    denied(
        command(root)
            .env("DOCKER_HOST", "tcp://remote.invalid")
            .args(select)
            .output()
            .unwrap(),
        "local Docker socket",
    );
    for args in [
        &["inspect", "--compose", "--bad"][..],
        &["deploy", "--compose", "storage"],
        &["inspect", "--link", "--catalog"],
        &[
            "inspect",
            "--compose",
            "storage",
            "--server",
            "https://invalid.invalid",
        ],
    ] {
        assert_eq!(run(args).status.code(), Some(1));
    }
}

#[cfg(unix)]
#[test]
fn failed_startup_probe_removes_the_isolated_container() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = root.join("app");
    fs::create_dir(&app).unwrap();
    fs::write(app.join("Dockerfile"), "FROM scratch\n").unwrap();
    fs::write(app.join("manifest.json"), r#"{"appId":"claims"}"#).unwrap();
    let docker = root.join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
set -eu
test -z "${GOVERUN_DEV_DATABASE_URL:-}${PGOPTIONS:-}${PGPASSWORD:-}"
printf '%s\n' "$*" >> checks
case "$1" in
    context) echo 'unix:///test.sock' ;;
    build) echo 'sha256:1111111111111111111111111111111111111111111111111111111111111111' ;;
    create) echo 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc' ;;
    image|start|rm) ;;
    run) exit 1 ;;
    *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
    let out = command(root)
        .env(
            "GOVERUN_DEV_DATABASE_URL",
            "postgresql://dev:synthetic-value@127.0.0.1:5533/app",
        )
        .arg("check")
        .output()
        .unwrap();
    denied(out, "Start HTTP");
    let checks = fs::read_to_string(app.join("checks")).unwrap();
    let calls: Vec<_> = checks.lines().collect();
    let verbs: Vec<_> = calls
        .iter()
        .map(|line| line.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(
        verbs,
        ["context", "build", "image", "create", "start", "run", "rm"]
    );
    let id = "c".repeat(64);
    assert!(calls[3].contains("--network=none"));
    assert!(calls[3].contains("postgresql://app@127.0.0.1:1/"));
    assert!(calls[5].contains(&format!("--network=container:{id}")));
    assert_eq!(calls[6], format!("rm -fv {id}"));
    for marker in ["synthetic-value", "5533", "untrusted"] {
        assert!(!checks.contains(marker));
    }
}
