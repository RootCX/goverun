//! Native account lifecycle against fresh, isolated Compose projects.
use super::{Tenant, authenticate_enrollment, enrollment, registration::code};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

#[path = "member_apps.rs"]
mod apps;
#[path = "member_recovery.rs"]
mod recovery;
#[path = "member_scale.rs"]
mod scale;

const ADMIN: &str = "admin@example.test";
const MEMBER: &str = "member@example.test";

fn new_identity(email: &str) -> Value {
    let mut account = enrollment(email);
    authenticate_enrollment(&mut account);
    account
}

fn next_code(account: &Value) -> String {
    code(&hex::decode(account["seed"].as_str().unwrap()).unwrap(), 1)
}

fn private(path: impl AsRef<Path>) {
    let meta = fs::symlink_metadata(path).unwrap();
    assert!(meta.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }
}

fn last(text: &str) -> Value {
    serde_json::from_str(text.lines().last().unwrap()).unwrap()
}

struct Team {
    t: Tenant,
    account: Value,
    recovery: Value,
    session: std::path::PathBuf,
}

impl Team {
    fn member(&self, args: &[&str], data: Option<Value>, status: i32) -> String {
        let mut command = self.t.cli();
        command
            .env("GOVERUN_HOME", self.t.root.path().join("employee"))
            .env(
                "GOVERUN_SERVER",
                format!("http://127.0.0.1:{}", self.t.port),
            );
        let out = self.t.run_with(command, args, data);
        assert_eq!(out.status.code(), Some(status), "Employee command {args:?}");
        String::from_utf8(if status == 0 { out.stdout } else { out.stderr }).unwrap()
    }

    fn deny(&self, args: &[&str]) {
        assert_eq!(
            self.t.run(args, None).status.code(),
            Some(1),
            "Unexpected success for {args:?}"
        );
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.t.success(args, None)).unwrap()
    }

    fn start(web: bool) -> Self {
        let t = Tenant::new();
        let state = t.home().join(".goverun");
        if !web {
            // Interrupt before enrollment. Use Compose's unset syntax in our
            // own temporary overlay to start Core without a web domain.
            assert_eq!(t.run(&["up", "--stdin"], None).status.code(), Some(1));
            t.success(&["down"], None);
            let path = state.join("accounts.json");
            let mut profile: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            profile["services"]["core"]["environment"]["GOVERUN_WEB_DOMAIN"] = Value::Null;
            fs::write(path, profile.to_string()).unwrap();
        }
        let mut initial = enrollment(ADMIN);
        initial["organization"] = "CLI Accounts".into();
        let setup = last(&t.success(&["up", "--stdin"], Some(initial)));
        assert!(setup["recovery"].is_string() && !state.join("bootstrap.key").exists());
        let session = std::path::PathBuf::from(setup["session"].as_str().unwrap());
        private(&session);
        if !web {
            assert!(
                Command::new("docker")
                    .args([
                        "exec",
                        &format!("{}-core-1", t.project),
                        "sh",
                        "-ec",
                        "test -z \"$GOVERUN_WEB_DOMAIN\""
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let mut team = Self {
            t,
            account: Value::Null,
            recovery: Value::Null,
            session,
        };
        let identity = team.json(&["whoami", "--json"]);
        assert_eq!(identity["email"], ADMIN);
        assert_eq!(identity["canDeployLocally"], true);
        assert_eq!(
            team.json(&["users", "--json"])["users"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        team.deny(&["login", "portal", "member"]);
        let mut duplicate = new_identity(ADMIN);
        duplicate["token"] = "invalid-test-setup".into();
        duplicate["organization"] = "Unchanged".into();
        assert_eq!(
            team.t
                .run(&["setup", "--stdin"], Some(duplicate))
                .status
                .code(),
            Some(1)
        );
        team.activate();
        team
    }

    fn activate(&mut self) {
        let invite = || self.json(&["users", "invite", MEMBER, "--json"])["invitation"].clone();
        let mut cancelled = new_identity(MEMBER);
        cancelled["token"] = invite();
        self.t.success(&["users", "cancel", MEMBER], None);
        let activate = ["activate", "--stdin"];
        self.member(&activate, Some(cancelled), 1);
        let mut account = new_identity(MEMBER);
        account["token"] = invite();
        assert!(account["token"].is_string());
        let mut short = account.clone();
        short["password"] = "short".into();
        assert!(self.member(&activate, Some(short), 1).contains("400"));
        let mut invalid = account.clone();
        invalid["code"] = "invalid".into();
        assert!(self.member(&activate, Some(invalid), 1).contains("401"));
        let receipt = last(&self.member(&activate, Some(account.clone()), 0));
        assert!(receipt["recovery"].is_string());
        self.member(&activate, Some(account.clone()), 1);
        self.member(&["users", "audit"], None, 1);
        for args in [&["users"][..], &["users", "invite", "other@example.test"]] {
            assert!(self.member(args, None, 1).contains("403"));
        }
        let mut login = json!({"email":MEMBER,"password":account["password"],"code":"invalid"});
        let args = ["login", "--stdin"];
        self.member(&args, Some(login.clone()), 1);
        login["code"] = next_code(&account).into();
        self.member(&args, Some(login.clone()), 0);
        self.member(&args, Some(login), 1);
        let identity = last(&self.member(&["whoami", "--json"], None, 0));
        assert_eq!(identity["email"], MEMBER);
        assert_eq!(identity["canDeployLocally"], false);
        self.account = account;
        self.recovery = receipt["recovery"].clone();
    }

    fn disable(&self) {
        self.t.success(&["users", "disable", MEMBER], None);
        self.member(&["whoami"], None, 1);
        self.t.success(&["users", "enable", MEMBER], None);
        self.member(&["whoami"], None, 1);
    }
}

#[test]
#[ignore = "requires local Docker, Compose and the Core and SQL images"]
fn permissions_recovery_and_persistence() {
    let team = Team::start(true);
    team.portal();
    let web = team.probe();
    team.roles(web);
    let account = team.recover();
    let scale = std::env::var("GOVERUN_TEST_SCALE").as_deref() == Ok("1");
    if scale {
        scale::check(&team);
    }
    let t = &team.t;
    t.success(&["stop"], None);
    t.success(&["up"], None);
    assert_eq!(
        team.json(&["users", "--json"])["users"]
            .as_array()
            .unwrap()
            .len(),
        if scale { 202 } else { 2 }
    );
    assert_eq!(
        last(&team.member(&["whoami", "--json"], None, 0))["email"],
        MEMBER
    );
    team.check_lockout(&account);
    let state = t.home().join(".goverun");
    t.success(&["down"], None);
    assert!(state.join("accounts.json").is_file());
    t.success(&["down", "--volumes", "--yes"], None);
    for name in [
        "accounts.json",
        "networks.json",
        "start.log",
        "portal",
        "probe",
    ] {
        assert!(!state.join(name).exists());
    }
    for source in ["portal/src/main.rs", "probe/server.py"] {
        assert!(t.root.path().join(source).is_file());
    }
}

#[test]
#[ignore = "requires local Docker, Compose and a built Core image"]
fn accounts_without_web_domain() {
    let team = Team::start(false);
    team.disable();
    team.t.success(&["logout"], None);
    assert!(!team.session.exists());
    team.deny(&["whoami"]);
}
