//! See tests/distribution/native-identity.sh. Run the native CLI without a
//! browser, JS, Cargo, developer profile, proxy or inherited credentials.
#![cfg(unix)]
use reqwest::{
    blocking::{Client, Response},
    header::LOCATION,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read},
    net::{Ipv4Addr, SocketAddrV4},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use url::Url;

fn local(name: &str) -> String {
    let addr: SocketAddrV4 = env::var(name).unwrap().parse().unwrap();
    assert_eq!(addr.ip(), &Ipv4Addr::LOCALHOST);
    assert_ne!(addr.port(), 0);
    format!("http://{addr}")
}

// Match each absolute origin *before* translating the private Docker port.
// Never pass a redirect path to join(), where a leading // could change hosts.
fn redirect(response: Response, expected: &str, local: &str) -> Url {
    assert!(
        matches!(response.status().as_u16(), 302 | 303 | 307),
        "Expected redirect, got {}",
        response.status()
    );
    let mut url = Url::parse(response.headers()[LOCATION].to_str().unwrap()).unwrap();
    assert_eq!(url.origin().ascii_serialization(), expected);
    assert!(url.username().is_empty() && url.password().is_none() && url.fragment().is_none());
    let target = Url::parse(local).unwrap();
    url.set_host(target.host_str()).unwrap();
    url.set_port(target.port()).unwrap();
    assert_eq!(url.origin(), target.origin());
    url
}

struct Login(Child);
impl Drop for Login {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Login {
    fn link(&mut self, core: &str) -> Url {
        let stderr = self.0.stderr.take().unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        let prefix = format!("{core}/api/v1/auth/oidc/");
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if line.starts_with(&prefix) {
                    let _ = tx.try_send(line);
                }
            }
        });
        let link = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("No authorization URL from login");
        let url = Url::parse(&link).unwrap();
        assert_eq!(url.origin().ascii_serialization(), core);
        url
    }

    fn session(&mut self) -> PathBuf {
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.0.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "Sign-in timed out");
            thread::sleep(Duration::from_millis(20));
        }
        assert!(self.0.wait().unwrap().success());
        let mut path = String::new();
        self.0
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut path)
            .unwrap();
        PathBuf::from(path.trim())
    }
}

struct Tenant {
    root: TempDir,
    client: Client,
    core: String,
    issuer: String,
}
impl Tenant {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            core: local("GOVERUN_TEST_CORE"),
            issuer: local("GOVERUN_TEST_ISSUER"),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
        }
    }

    fn cli(&self) -> Command {
        let path = PathBuf::from(
            env::var_os("GOVERUN_TEST_BINARY")
                .unwrap_or_else(|| env!("CARGO_BIN_EXE_goverun").into()),
        );
        assert!(path.is_absolute());
        let mut cmd = Command::new(path);
        cmd.env_clear()
            .env("PATH", "")
            .env("GOVERUN_SERVER", &self.core)
            .env("HOME", self.root.path())
            .env("GOVERUN_HOME", self.root.path())
            .current_dir(self.root.path())
            .stdin(Stdio::null());
        cmd
    }

    fn run(&self, args: &[&str], code: i32) -> Output {
        let output = self.cli().args(args).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "Unexpected exit for {args:?}"
        );
        output
    }

    fn sign_in(&self, subject: &str, denial: Option<u16>) -> Option<Session<'_>> {
        let mut cmd = self.cli();
        cmd.arg("login");
        if subject != "director" {
            cmd.args(["--server", &self.core]);
        }
        let mut login = Login(
            cmd.stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let link = login.link(&self.core);
        let (_, uri) = link
            .query_pairs()
            .find(|(k, _)| k == "redirect_uri")
            .unwrap();
        let expected = Url::parse(&uri).unwrap();
        assert_eq!(expected.scheme(), "http");
        assert_eq!(expected.host_str(), Some("127.0.0.1"));
        assert!(expected.port().is_some() && expected.path().starts_with("/callback/"));
        let consent = redirect(
            self.client.get(link).send().unwrap(),
            "http://identity:9340",
            &self.issuer,
        );
        let callback = redirect(
            self.client
                .get(consent)
                .header("x-test-user", subject)
                .send()
                .unwrap(),
            "http://control:9100",
            &self.core,
        );
        let response = self.client.get(callback).send().unwrap();
        if let Some(status) = denial {
            assert_eq!(
                response.status(),
                status,
                "Unexpected login status for {subject}"
            );
            return None;
        }
        let origin = expected.origin().ascii_serialization();
        let listener = redirect(response, &origin, &origin);
        assert_eq!(listener.path(), expected.path());
        assert_eq!(listener.query_pairs().count(), 1);
        let (key, nonce) = listener.query_pairs().next().unwrap();
        assert_eq!(key, "auth_nonce");
        assert!(!nonce.is_empty());
        assert_eq!(
            self.client.get(listener.clone()).send().unwrap().status(),
            200
        );
        let path = login.session();
        let filename = hex::encode(Sha256::digest(&self.core));
        assert_eq!(path, self.root.path().join("sessions").join(filename));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let token = fs::read_to_string(path).unwrap();
        let replay = self
            .client
            .post(format!("{}/api/v1/auth/nonce-exchange", self.core))
            .json(&json!({"nonce":nonce}))
            .send()
            .unwrap();
        assert_eq!(replay.status(), 401);
        let session = Session {
            tenant: self,
            token,
        };
        assert_eq!(
            session.get("auth/me")["email"],
            format!("{subject}@trial.invalid")
        );
        Some(session)
    }
}

struct Session<'a> {
    tenant: &'a Tenant,
    token: String,
}

impl Session<'_> {
    fn request(&self, path: &str, body: Option<Value>) -> Response {
        let url = format!("{}/api/v1/{path}", self.tenant.core);
        let client = &self.tenant.client;
        match body {
            Some(data) => client.post(url).json(&data),
            None => client.get(url),
        }
        .bearer_auth(&self.token)
        .send()
        .unwrap()
    }
    fn get(&self, path: &str) -> Value {
        let response = self.request(path, None);
        assert_eq!(response.status(), 200);
        response.json().unwrap()
    }
    fn post(&self, path: &str, body: Value) -> reqwest::StatusCode {
        self.request(path, Some(body)).status()
    }
}

#[test]
#[ignore = "run tests/distribution/native-identity.sh against a fresh tenant and a synthetic issuer"]
fn managed_sign_in_roles_and_local_logout() {
    let t = Tenant::new();
    t.sign_in("paul", Some(403));
    let director = t.sign_in("director", None).unwrap();
    assert_eq!(director.get("users").as_array().unwrap().len(), 1);
    let list = ["ps", "--json"];
    assert_eq!(
        serde_json::from_slice::<Value>(&t.run(&list, 0).stdout).unwrap(),
        json!([])
    );
    assert_eq!(
        director.post(
            "auth/magic-link/generate",
            json!({"email":"paul@trial.invalid"})
        ),
        404
    );
    let paul = t.sign_in("paul", None).unwrap();
    assert_eq!(paul.request("users", None).status(), 403);
    let denied = t.run(&list, 1);
    assert!(denied.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&denied.stderr)
            .split_once("403")
            .is_some_and(|(_, reason)| reason.contains("admin:workloads.read"))
    );
    t.sign_in("replacement", Some(400));
    assert_eq!(director.get("users").as_array().unwrap().len(), 2);
    assert!(director.post("roles",json!({"name":"reviewmarker","description":"No permissions","inherits":[],"permissions":[]})).is_success());

    let role = |action, email, code| t.run(&["roles", action, "reviewmarker", email], code);
    t.sign_in("Renard", None).unwrap();
    t.sign_in("director", None).unwrap();
    role("assign", "renard@trial.invalid", 0);
    role("revoke", "Renard@trial.invalid", 0);
    t.sign_in("renard", None).unwrap();
    t.sign_in("director", None).unwrap();
    for email in ["Renard@trial.invalid", "renard@trial.invalid"] {
        for action in ["assign", "revoke"] {
            assert!(String::from_utf8_lossy(&role(action, email, 1).stderr).contains("409"));
        }
        assert_eq!(
            director.post(
                "console/apps/portal/grants",
                json!({"email":email,"role":"viewer"})
            ),
            409
        );
    }
    assert!(
        director
            .get("roles/assignments")
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["role"] != "reviewmarker")
    );
    let users = director.get("users");
    let id = &users
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["email"] == "Renard@trial.invalid")
        .unwrap()["id"];
    assert!(id.is_string());
    assert_eq!(
        director.post(
            "roles/assign",
            json!({"role":"reviewmarker","userId":id,"email":"renard@trial.invalid"})
        ),
        400
    );
    for action in ["assign", "revoke"] {
        assert!(
            director
                .post(
                    &format!("roles/{action}"),
                    json!({"role":"reviewmarker","userId":id})
                )
                .is_success()
        );
    }
    t.run(&["logout"], 0);
    t.run(&list, 1);
}
