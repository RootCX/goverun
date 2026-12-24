//! Private HTTPS service. The test publishes no recipient ports or secret keys.
use super::{Team, source::certificates};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) struct Recipient {
    name: String,
    rules: PathBuf,
}

fn public(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

impl Recipient {
    pub fn configure(team: &Team) -> Self {
        let t = &team.t;
        let root = t.root.path();
        let rules = root.join("rules");
        let fixture = root.join("recipient");
        fs::create_dir(&rules).unwrap();
        fs::create_dir(&fixture).unwrap();
        certificates(root, "DNS:recipient");
        fs::copy(root.join("server.crt"), fixture.join("ca.pem")).unwrap();
        fs::copy(root.join("server.key"), fixture.join("recipient.key")).unwrap();
        fs::write(
            fixture.join("receiver.py"),
            include_bytes!("../../../../../tests/orm/receiver.py"),
        )
        .unwrap();
        fs::copy(root.join("ca.crt"), rules.join("ca.pem")).unwrap();
        public(&rules, 0o755);
        public(&rules.join("ca.pem"), 0o644);
        let receiver = Self {
            name: format!("{}-recipient", t.project),
            rules,
        };
        receiver.save(json!([]));
        t.success(&["down"], None);
        let path = t.home().join(".goverun/accounts.json");
        let mut profile: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let core = &mut profile["services"]["core"];
        core["volumes"] = json!([format!("{}:/actions:ro", receiver.rules.display())]);
        core["environment"]["GOVERUN_ACTIONS_FILE"] = "/actions/actions.json".into();
        core["environment"]["SSL_CERT_FILE"] = "/actions/ca.pem".into();
        fs::write(path, profile.to_string()).unwrap();
        t.success(&["up"], None);
        receiver
    }

    pub fn start(&self, team: &Team) {
        let t = &team.t;
        let result = Command::new("docker")
            .args([
                "run",
                "-d",
                "--name",
                &self.name,
                "--network",
                &format!("{}_default", t.project),
                "--network-alias",
                "recipient",
                "--user",
                "0",
                "-v",
                &format!("{}:/fixture:ro", t.root.path().join("recipient").display()),
                &format!("{}-schema-shop", t.project),
                "python3",
                "-B",
                "/fixture/receiver.py",
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    fn save(&self, rules: Value) {
        let mut file = tempfile::NamedTempFile::new_in(&self.rules).unwrap();
        serde_json::to_writer(&mut file, &rules).unwrap();
        public(file.path(), 0o644);
        file.persist(self.rules.join("actions.json")).unwrap();
    }

    pub fn allow(&self, plan: &str) {
        let read = json!({"app":"shop","name":"statement","plan":plan,"table":"statements",
            "fields":["balance"],"destination":{"type":"read"}});
        let mut stale = read.clone();
        stale["name"] = "stale".into();
        stale["plan"] = "b".repeat(64).into();
        let mut hidden = read.clone();
        hidden["name"] = "hidden".into();
        hidden["fields"] = json!(["id"]);
        let send = |name: &str, path: &str| {
            let mut action = read.clone();
            action["name"] = name.into();
            action["destination"] =
                json!({"type":"https","url":format!("https://recipient/{path}")});
            action
        };
        self.save(json!([
            read,
            stale,
            hidden,
            send("finance", "send"),
            send("redirect", "redirect"),
            send("drop", "drop")
        ]));
    }

    pub fn log(&self) -> Vec<Value> {
        let out = Command::new("docker")
            .args(["logs", &self.name])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Recipient {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-fv", &self.name])
            .output();
    }
}
