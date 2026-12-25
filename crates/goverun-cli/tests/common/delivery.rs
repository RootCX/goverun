use super::{
    common::{Call, Fixture},
    terminal::{Terminal, Transcript},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::Command,
};

const BUILD: &str = "11223344-5566-7788-99aa-bbccddeeff00";
const DEPLOY: &str = "00112233-4455-6677-8899-aabbccddeeff";
const REQUEST: &str = "12233445-5667-7889-9aab-bccddeeff001";
const SEND: &str = "Send these files for build and deployment? [y/N]";
const OPEN: &str = "Open dispatch in your browser? [Y/n]";
const CLOSE: &str = "Stop tracking it here?";
const PRIVATE: &str = "private fixture data";

fn hash(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

struct Checkout {
    f: Fixture,
    dir: PathBuf,
    link: PathBuf,
    receipt: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

impl Checkout {
    fn new(linked: bool) -> Self {
        let f = Fixture::new();
        let dir = f.root.path().join("dispatch");
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("Dockerfile"),
            "FROM scratch\nCOPY dispatch /dispatch\n",
        )
        .unwrap();
        fs::write(dir.join("dispatch"), "test").unwrap();
        fs::write(dir.join(".dockerignore"), "internal.txt\n").unwrap();
        fs::write(dir.join("internal.txt"), PRIVATE).unwrap();
        git(&dir, &["init", "-q"]);
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-qm", "Dispatch"]);
        let project = hash(dir.canonicalize().unwrap().to_str().unwrap());
        let target = hash(format!("{} / dispatch", f.origin));
        let folder = f.root.path().join("home/projects");
        let link = folder.join(&project);
        let receipt = folder.join(format!("{project}.{target}.request"));
        if linked {
            let result = f
                .cli()
                .current_dir(&dir)
                .args(["link", "--server", &f.origin, "--app", "dispatch"])
                .output()
                .unwrap();
            assert!(result.status.success(), "{result:?}");
            assert!(link.is_file());
        }
        Self {
            f,
            dir,
            link,
            receipt,
        }
    }

    fn terminal(&self) -> Terminal {
        let mut cmd = self.f.cli();
        let root = self.f.root.path();
        let mut paths = vec![root.to_path_buf()];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        cmd.env("PATH", std::env::join_paths(paths).unwrap())
            .env("HOME", root)
            .current_dir(&self.dir)
            .arg("deploy");
        Terminal::new(cmd)
    }

    fn run(&self, state: &mut Server, terminal: Terminal) -> (Transcript, Vec<Call>) {
        let (output, calls) = self
            .f
            .serve_with(move || terminal.run(), |_, call| state.reply(self, call));
        assert!(!output.text.contains(PRIVATE) && !output.text.contains("private-test-session"));
        (output, calls)
    }

    fn record(&self) -> Value {
        let text = fs::read_to_string(&self.receipt).unwrap();
        assert_eq!(fs::metadata(&self.receipt).unwrap().mode() & 0o777, 0o600);
        assert!(
            ["private-test-session", PRIVATE, "tables", "Dockerfile"]
                .iter()
                .all(|s| !text.contains(s))
        );
        serde_json::from_str(&text).unwrap()
    }
    fn save(&self, v: Value) {
        fs::write(&self.receipt, v.to_string()).unwrap();
        fs::set_permissions(&self.receipt, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

struct Server {
    permission: &'static str,
    upload: u16,
    build: u16,
    build_state: &'static str,
    proposal: u16,
    state: &'static str,
    hash: String,
    invited: bool,
    wrong_id: bool,
    before: Value,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            permission: "admin:workloads.deploy:dispatch",
            upload: 200,
            build: 200,
            build_state: "ready",
            proposal: 200,
            state: "deployed",
            hash: String::new(),
            invited: false,
            wrong_id: false,
            before: Value::Null,
        }
    }
}
impl Server {
    fn reply(&mut self, c: &Checkout, request: &Call) -> (u16, String) {
        let ok = |data: Value| (200, data.to_string());
        let route = request.route.as_str();
        if self.invited {
            match route {
                "GET /api/v1/auth/native/status" => {
                    return ok(json!({"passkeys":true,"policy":"passkey-preferred"}));
                }
                "POST /api/v1/auth/native/passkey/start" => {
                    assert_eq!(
                        request.body(),
                        json!({"action":"activate","token":"fixture-invitation","email":"developer@example.org"})
                    );
                    return ok(
                        json!({"ticket":"a".repeat(43),"verifier":"b".repeat(43),"origin":c.f.origin.replace("127.0.0.1","localhost")}),
                    );
                }
                "POST /api/v1/auth/native/passkey/finish" => {
                    assert_eq!(request.body()["code"], "c".repeat(43));
                    return ok(
                        json!({"accessToken":"private-test-session","email":"developer@example.org"}),
                    );
                }
                _ => {}
            }
        }
        assert_eq!(request.authorization, "Bearer private-test-session");
        let base = "/api/v1/apps/dispatch/deployments";
        match route {
            "GET /api/v1/auth/me" => return ok(json!({"email":"developer@example.org"})),
            "GET /api/v1/permissions" => return ok(json!({"permissions":[self.permission]})),
            "POST /api/v1/apps/dispatch/web-session" if self.invited => {
                return ok(
                    json!({"url":format!("http://dispatch.localhost:9100/.goverun/login#{}","d".repeat(43))}),
                );
            }
            "POST /api/v1/apps/dispatch/web-session" => {
                return (403, "private-test-session".into());
            }
            _ => {}
        }
        if route.starts_with(&format!("POST {base}/builds/")) {
            self.before = c.record();
            assert_eq!(
                route,
                format!(
                    "POST {base}/builds/{}",
                    self.before["requestId"].as_str().unwrap()
                )
            );
            assert_eq!(self.before["commit"], request.body()["commit"]);
            assert!(
                request.body()["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|entry| entry[0] == "internal.txt")
            );
            self.hash = hash(&request.bytes);
            return (
                self.upload,
                json!({"id":BUILD,"sha256":self.hash}).to_string(),
            );
        }
        if route == format!("GET {base}/builds/{BUILD}") {
            return (self.build,json!({"id":BUILD,"state":self.build_state,"sha256":self.hash,"digest":format!("sha256:{}","1".repeat(64))}).to_string());
        }
        if route == format!("POST {base}") {
            assert_eq!(request.body()["requestId"], self.before["requestId"]);
            assert_eq!(request.body()["buildId"], BUILD);
            assert_eq!(c.record()["buildId"], BUILD);
            if self.proposal != 200 {
                return (self.proposal, "{}".into());
            }
        } else {
            assert_eq!(route, format!("GET {base}/{DEPLOY}"))
        }
        ok(
            json!({"id":if self.wrong_id{BUILD}else{DEPLOY},"state":self.state,"reason":"Requested image was declined"}),
        )
    }
}

#[test]
fn permissions_and_git_preview_precede_the_only_upload() {
    let c = Checkout::new(true);
    let mut server = Server {
        permission: "admin:workloads.deploy:other",
        ..Server::default()
    };
    let (out, calls) = c.run(&mut server, c.terminal());
    out.failed("admin:workloads.deploy:dispatch");
    assert!(
        calls.iter().all(|call| call.route.starts_with("GET "))
            && !out.text.contains("internal.txt")
    );
    server.permission = "admin:workloads.deploy:*";
    let (out, calls) = c.run(&mut server, c.terminal().answer(SEND, "\n"));
    out.success();
    assert!(out.text.contains(&format!(
        "{} / dispatch · commit {}",
        c.f.origin,
        git(&c.dir, &["rev-parse", "HEAD"])
    )));
    assert!(
        out.text.contains(".dockerignore")
            && out.text.find("internal.txt").unwrap() < out.text.find(SEND).unwrap()
    );
    assert!(!c.receipt.exists() && calls.iter().all(|call| call.route.starts_with("GET ")));
    let (out, calls) = c.run(
        &mut server,
        c.terminal().answer(SEND, "yes\n").answer(OPEN, "\n"),
    );
    out.success();
    assert_eq!(
        calls
            .iter()
            .filter(|r| r.route.starts_with("POST ") && r.route.contains("/builds/"))
            .count(),
        1
    );
    assert!(!c.receipt.exists());
    assert!(
        out.text.contains("published")
            && out.text.contains("app:dispatch:invoke")
            && out.text.contains("login dispatch --server")
    );
}

#[test]
fn competing_terminal_cannot_take_over_an_active_request() {
    let c = Checkout::new(true);
    c.save(json!({"requestId":REQUEST,"commit":"a".repeat(40),"deploymentId":DEPLOY}));
    let lock = fs::File::create(c.receipt.with_extension("request.lock")).unwrap();
    lock.set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    lock.try_lock().unwrap();
    let (out, calls) = c.run(&mut Server::default(), c.terminal());
    out.failed("changed in another terminal");
    assert!(calls.is_empty());
    assert_eq!(c.record()["deploymentId"], DEPLOY);
}

#[test]
fn registry_link_tracks_the_approved_digest_without_uploading_source() {
    let mut c = Checkout::new(true);
    let repo = "registry.example.com/team/dispatch";
    let target = hash(format!("{} / dispatch · {repo}", c.f.origin));
    c.receipt = c.link.with_extension(format!("{target}.request"));
    fs::write(
        &c.link,
        json!({"server":c.f.origin,"app":"dispatch","repository":repo}).to_string(),
    )
    .unwrap();
    let sha = git(&c.dir, &["rev-parse", "HEAD"]);
    let digest = format!("sha256:{}", "d".repeat(64));
    let docker = c.f.root.path().join("docker");
    fs::write(
        &docker,
        format!(
            r#"#!/bin/sh
set -eu
test "$1 $2 $3 $4" = "buildx imagetools inspect {repo}:{sha}"
echo '{{"digest":"{digest}"}}'
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    let terminal = c
        .terminal()
        .answer("Submit this image for deployment?", "y\n")
        .answer(OPEN, "n\n");
    let mut server = Server::default();
    let (out, calls) = c.f.serve_with(
        move || terminal.run(),
        |_, request| {
            if request.route == "POST /api/v1/apps/dispatch/deployments" {
                let receipt = c.record();
                assert_eq!(receipt["commit"], sha);
                assert_eq!(
                    request.body(),
                    json!({"digest":digest,"requestId":receipt["requestId"]})
                );
                return (200, json!({"id":DEPLOY,"state":"deployed"}).to_string());
            }
            server.reply(&c, request)
        },
    );
    out.success();
    assert!(out.text.contains(&digest) && !out.text.contains("internal.txt"));
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.route.starts_with("POST "))
            .count(),
        1
    );
    assert!(!c.receipt.exists());
}

#[test]
fn changed_destination_cancels_the_upload() {
    let c = Checkout::new(true);
    let file = c.link.clone();
    let origin = c.f.origin.clone();
    let terminal = c
        .terminal()
        .action("tracked files", move || {
            fs::write(file, json!({"server":origin,"app":"other"}).to_string()).unwrap()
        })
        .answer(SEND, "y\n");
    let (out, calls) = c.run(&mut Server::default(), terminal);
    out.failed("target changed");
    assert!(calls.iter().all(|r| r.route.starts_with("GET ")) && !c.receipt.exists());
}

#[test]
fn interrupted_submission_resumes_with_get_even_after_checkout_changes() {
    let c = Checkout::new(true);
    let original = git(&c.dir, &["rev-parse", "HEAD"]);
    let mut server = Server {
        state: "pending",
        ..Server::default()
    };
    let (out, _) = c.run(
        &mut server,
        c.terminal()
            .answer(SEND, "y\n")
            .interrupt("Waiting for the operator"),
    );
    assert_eq!(out.status.signal(), Some(libc::SIGINT), "{}", out.text);
    assert!(out.text.contains(&format!(
        "status {DEPLOY} --server {} --app dispatch",
        c.f.origin
    )));
    let mut receipt = c.record();
    assert_eq!(receipt["deploymentId"], DEPLOY);
    fs::write(c.dir.join("dispatch"), "next commit").unwrap();
    git(&c.dir, &["commit", "-qam", "Next"]);
    fs::write(c.dir.join("governance.json"), "unfinished changes").unwrap();
    assert_ne!(original, git(&c.dir, &["rev-parse", "HEAD"]));
    receipt["review"] = true.into();
    c.save(receipt);
    let (out, calls) = c.run(
        &mut server,
        c.terminal()
            .interrupt("independent review and operator rollout"),
    );
    assert_eq!(out.status.signal(), Some(libc::SIGINT));
    assert!(calls.iter().all(|r| r.route.starts_with("GET ")));
    server.state = "deployed";
    let (out, calls) = c.run(&mut server, c.terminal().answer(OPEN, "n\n"));
    out.success();
    assert!(out.text.contains(&original) && !c.receipt.exists());
    assert!(calls.iter().all(|r| r.route.starts_with("GET ")));
    assert!(calls.last().unwrap().route.ends_with(DEPLOY));
}

#[test]
fn known_build_or_lost_proposal_never_silently_submits_again() {
    let c = Checkout::new(true);
    let mut server = Server {
        build: 503,
        ..Server::default()
    };
    let (out, _) = c.run(&mut server, c.terminal().answer(SEND, "y\n"));
    out.failed("503");
    server.build = 200;
    assert_eq!(c.record()["hash"], server.hash);
    for state in ["building", "ready", "expired"] {
        server.build_state = state;
        let mut cmd = c.terminal();
        if state != "building" {
            cmd = cmd.answer(CLOSE, "n\n")
        }
        let (out, calls) = c.run(&mut server, cmd);
        out.success();
        assert!(calls.last().unwrap().route.ends_with(BUILD));
        assert!(calls.iter().all(|r| r.route.starts_with("GET ")) && c.receipt.exists());
        if state == "building" {
            assert!(out.text.contains("Waiting for the build worker"))
        }
    }
    server.build_state = "failed";
    c.run(&mut server, c.terminal()).0.failed("Build failed");
    assert!(!c.receipt.exists());
    server.build_state = "ready";
    server.proposal = 502;
    c.run(&mut server, c.terminal().answer(SEND, "y\n"))
        .0
        .failed("502");
    assert!(c.record()["deploymentId"].is_null());
    let (out, calls) = c.run(&mut server, c.terminal().answer(CLOSE, "y\n"));
    out.success();
    assert!(calls.iter().all(|r| r.route.starts_with("GET ")) && !c.receipt.exists());
}

#[test]
fn ambiguous_upload_retains_only_the_original_request_and_commit() {
    let c = Checkout::new(true);
    let mut server = Server {
        upload: 502,
        ..Server::default()
    };
    c.run(&mut server, c.terminal().answer(SEND, "y\n"))
        .0
        .failed("Upload unconfirmed");
    let receipt = c.record();
    assert_eq!(receipt.as_object().unwrap().len(), 3);
    for answer in ["n\n", "y\n"] {
        let (out, calls) = c.run(&mut server, c.terminal().answer(CLOSE, answer));
        out.success();
        assert!(out.text.contains(&format!(
            "Please check request {} for {} / dispatch at commit {}",
            receipt["requestId"].as_str().unwrap(),
            c.f.origin,
            receipt["commit"].as_str().unwrap()
        )));
        assert!(calls.iter().all(|r| r.route.starts_with("GET ")));
        assert_eq!(c.receipt.exists(), answer == "n\n");
    }
    server.upload = 403;
    c.run(&mut server, c.terminal().answer(SEND, "y\n"))
        .0
        .failed("Deployment denied");
    assert!(!c.receipt.exists());
}

#[test]
fn final_denial_ends_tracking_but_a_mismatched_response_does_not() {
    let c = Checkout::new(true);
    let mut s = Server {
        state: "denied",
        ..Server::default()
    };
    let (out, _) = c.run(&mut s, c.terminal().answer(SEND, "y\n"));
    out.failed("image approval and review");
    assert!(out.text.contains("Requested image was declined") && !c.receipt.exists());
    c.save(json!({"requestId":REQUEST,"commit":"a".repeat(40),"deploymentId":DEPLOY}));
    s.wrong_id = true;
    c.run(&mut s, c.terminal())
        .0
        .failed("Deployment ID mismatch");
    assert!(c.receipt.exists());
}

#[test]
fn refuses_unsafe_or_corrupt_preexisting_receipts_before_network() {
    let c = Checkout::new(true);
    c.save(json!({"requestId":REQUEST,"commit":"a".repeat(40),"buildId":BUILD}));
    let (out, calls) = c.run(&mut Server::default(), c.terminal());
    out.failed("Invalid deployment record");
    assert!(calls.is_empty());
    fs::set_permissions(&c.receipt, fs::Permissions::from_mode(0o644)).unwrap();
    let (out, calls) = c.run(&mut Server::default(), c.terminal());
    out.failed("Keep deployment records private");
    assert!(calls.is_empty());
}

#[test]
fn interactive_invitation_to_published_app_with_private_callbacks() {
    let c = Checkout::new(false);
    let root = c.f.root.path();
    fs::remove_file(root.join("home/sessions").join(hash(&c.f.origin))).unwrap();
    let opener = root.join(if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    fs::write(&opener,r#"#!/bin/sh
set -eu
test -z "${GOVERUN_HOME:-}${ROOTCX_SECRET:-}"
case "$1" in
    http://dispatch.localhost:9100/.goverun/login#*) echo yes > "$HOME/opened" ;;
    http://localhost:*/api/v1/auth/native/passkey#*)
        fragment=${1#*#}
        callback=${fragment#*.}
        port=${callback%%.*}
        path=${callback#*.}
        curl -q --noproxy '*' -fsS "http://127.0.0.1:$port/$path?code=ccccccccccccccccccccccccccccccccccccccccccc" ;;
    *) exit 5 ;;
esac
"#).unwrap();
    fs::set_permissions(&opener, fs::Permissions::from_mode(0o700)).unwrap();
    let terminal = c
        .terminal()
        .answer("This computer", "1")
        .answer("Organization URL", &format!("{}\n", c.f.origin))
        .answer("Use an authenticator app", "1")
        .answer("Email: ", "developer@example.org\n")
        .answer("Invitation code [hidden]: ", "fixture-invitation\n")
        .answer("Confirm the app ID", "dispatch\n")
        .answer(SEND, "y\n")
        .answer(OPEN, "\n");
    let (out, calls) = c.run(
        &mut Server {
            invited: true,
            ..Server::default()
        },
        terminal,
    );
    out.success();
    assert!(!out.text.contains("fixture-invitation") && !out.text.contains(&"d".repeat(43)));
    assert!(root.join("opened").is_file() && c.link.is_file() && !c.receipt.exists());
    assert_eq!(
        calls
            .iter()
            .filter(|r| r.route.starts_with("POST ") && r.route.contains("/builds/"))
            .count(),
        1
    );
}
