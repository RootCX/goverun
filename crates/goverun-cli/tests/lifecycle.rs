//! Migration and failure cases for local profiles. No Docker daemon is used.
#![cfg(unix)]
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};

struct Profile {
    root: TempDir,
    home: PathBuf,
    account: PathBuf,
    session: PathBuf,
}

impl Profile {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let home = root.path().join("old profile");
        let account = home.join(".goverun/accounts.json");
        let session = home
            .join("sessions")
            .join(format!("{:x}", Sha256::digest("http://127.0.0.1:9100")));
        fs::create_dir_all(home.join(".goverun/shop")).unwrap();
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::create_dir(root.path().join("shop")).unwrap();
        fs::write(root.path().join("shop/Dockerfile"), "FROM scratch\n").unwrap();
        fs::write(&account, "{}").unwrap();
        fs::write(&session, "local").unwrap();
        for file in [
            "sessions/company",
            ".goverun/shop/app.yaml",
            ".goverun/shop/password",
            ".goverun/other.txt",
            ".goverun/bootstrap.key",
            ".goverun/start.log",
        ] {
            fs::write(home.join(file), "test").unwrap();
        }
        let path = root.path().join("docker");
        fs::write(
            &path,
            r#"#!/bin/sh
set -eu
cd "$HOME"
test "$DOCKER_HOST" = unix:///test.sock
test -z "${GOVERUN_TOKEN:-}${GOVERUN_DEV_DATABASE_URL:-}${COMPOSE_FILE:-}"
case "$1" in
    ps) if test -f containers; then cat containers; fi;;
    volume) if test -f db; then cat db; fi;;
    compose)
        case " $* " in
            *" -p gvrtest "*" down "*) ;;
            *) exit 3;;
        esac
        case "$*" in *app.yaml*|*accounts.json*) exit 4;; esac
        cat > overlay
        echo "$*" > called
        test ! -f fail
        rm -f containers
        case "$*" in *--volumes*) if test ! -f busy; then rm -f db; fi;; esac
        ;;
    *) exit 5;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        let profile = Self {
            root,
            home,
            account,
            session,
        };
        profile.write("containers", &format!("id {}", profile.account.display()));
        profile.write("db", "gvrtest_postgres-data gvrtest postgres-data");
        profile
    }

    fn write(&self, file: &str, data: &str) {
        fs::write(self.home.join(file), data).unwrap()
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_goverun"));
        cmd.env_clear()
            .env(
                "PATH",
                format!("{}:/bin:/usr/bin", self.root.path().display()),
            )
            .env("HOME", &self.home)
            .env("GOVERUN_HOME", &self.home)
            .env("DOCKER_HOST", "unix:///test.sock")
            .env("GOVERUN_PROJECT", "gvrtest")
            .env("GOVERUN_TOKEN", "private")
            .env("GOVERUN_DEV_DATABASE_URL", "private")
            .env("COMPOSE_FILE", "invalid")
            .current_dir(self.root.path().join("shop"))
            .args(args);
        cmd
    }
    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }
    fn down(&self, args: &[&str]) -> String {
        let out = self.cmd(&["down"]).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
    fn kept(&self) {
        assert_eq!(fs::read_to_string(&self.account).unwrap(), "{}");
        assert_eq!(fs::read_to_string(&self.session).unwrap(), "local");
    }
}
const RESET: &[&str] = &["down", "-v", "--yes"];
fn error(output: Output, reason: &str) {
    assert_eq!(output.status.code(), Some(1));
    let msg = String::from_utf8(output.stderr).unwrap();
    assert!(msg.contains(reason), "{msg}");
    assert!(!msg.contains("invalid-private-key"));
}

#[test]
fn reset_only_removes_the_selected_legacy_installation() {
    let p = Profile::new();
    p.down(&[]);
    p.kept();
    assert!(
        !fs::read_to_string(p.home.join("called"))
            .unwrap()
            .contains("--volumes")
    );
    assert!(p.down(&["--volumes", "--yes"]).contains("goverun up"));
    assert!(
        fs::read_to_string(p.home.join("called"))
            .unwrap()
            .contains("--volumes")
    );
    assert!(
        fs::read_to_string(p.home.join("overlay"))
            .unwrap()
            .contains("net-shop")
    );
    for file in [".goverun/other.txt", "sessions/company"] {
        assert!(p.home.join(file).exists());
    }
    assert!(!p.account.exists() && !p.session.exists() && !p.home.join(".goverun/shop").exists());
    assert_eq!(
        fs::read_to_string(p.root.path().join("shop/Dockerfile")).unwrap(),
        "FROM scratch\n"
    );
    assert!(p.down(&["-v", "-y"]).contains("No local installation"));
    assert!(p.down(&["-vy"]).contains("No local installation"));
}

#[test]
fn reset_requires_consent_and_matching_data() {
    let p = Profile::new();
    error(p.run(&["down", "-v"]), "confirmation");
    for flags in [
        &["--yes"][..],
        &["-v", "--force"],
        &["-vyx"],
        &["-v", "shop"],
        &["--server", "https://example.test", "-v", "--yes"],
    ] {
        error(p.cmd(&["down"]).args(flags).output().unwrap(), "");
    }
    error(
        p.cmd(RESET)
            .env("GOVERUN_SERVER", "https://example.test")
            .output()
            .unwrap(),
        "locally",
    );
    for args in [RESET, &["up"], &["stop"], &["deploy"]] {
        error(
            p.cmd(args)
                .env("DOCKER_HOST", "ssh://remote")
                .output()
                .unwrap(),
            "local Docker socket",
        );
    }
    p.write("containers", "id /unrelated/compose.yaml");
    error(p.run(RESET), "does not match");
    p.write("containers", "");
    p.write(
        "db",
        "gvrtest_postgres-data gvrtest postgres-data another-profile",
    );
    error(p.run(RESET), "does not match");
    p.write(
        ".goverun/accounts.json",
        r#"{"x-goverun":{"project":"other","origin":"http://127.0.0.1:9100"}}"#,
    );
    for args in [RESET, &["up"], &["stop"]] {
        error(p.run(args), "does not match");
    }
    p.write(".goverun/accounts.json", "{invalid-private-key}");
    error(p.run(RESET), "accounts.json");
    assert_eq!(
        fs::read_to_string(&p.account).unwrap(),
        "{invalid-private-key}"
    );
    assert!(!p.home.join("called").exists());
}

#[test]
fn empty_engine_cannot_replace_an_initialized_profile() {
    let p = Profile::new();
    p.write("containers", "");
    p.write("db", "");
    fs::remove_file(p.home.join(".goverun/bootstrap.key")).unwrap();
    error(p.run(RESET), "does not match");
    error(p.run(&["up"]), "does not match");
    p.kept();
    assert!(!p.home.join("called").exists());
}

#[test]
fn interrupted_setup_is_resettable() {
    let p = Profile::new();
    p.write("containers", "");
    p.write("db", "");
    p.down(&["-v", "--yes"]);
    assert!(!p.account.exists());
}

#[test]
fn failed_shutdown_or_busy_volume_keeps_credentials() {
    let p = Profile::new();
    for file in ["fail", "busy"] {
        p.write(file, "");
        error(p.run(RESET), "credentials were kept");
        p.kept();
        fs::remove_file(p.home.join(file)).unwrap();
    }
    p.down(&["-v", "--yes"]);
}

#[test]
fn profile_links_cannot_be_followed_during_teardown() {
    let p = Profile::new();
    let file = p.home.join(".goverun/shop/password");
    let other = p.home.join("sessions/company");
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&other, &file).unwrap();
    error(p.run(RESET), "Refusing to follow a link");
    assert!(other.exists());
    assert!(!p.home.join("called").exists());
    p.kept()
}
