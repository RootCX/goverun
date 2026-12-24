use sha2::{Digest, Sha256};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};

struct Project(TempDir);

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
