use super::{ADMIN, MEMBER, Team, private};
use crate::tasks::Web;
use reqwest::{Method, blocking::Client, redirect, retry};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

pub(super) fn client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap()
}

impl Team {
    fn open(&self, app: &str) -> Web {
        let link = self.member(&["login", app], None, 0);
        Web::exchange(&self.t, client(), app, &link, true)
    }

    // Verify the cascading foreign key without changing the disposable session.
    fn session_lifetime(&self) {
        let mut child=Command::new("docker")
            .args(["exec","-i",&format!("{}-postgres-1",self.t.project),"sh","-ec",
                r#"PGPASSWORD="$POSTGRES_PASSWORD" exec psql -h postgres -XqAt -U goverun -d goverun -v ON_ERROR_STOP=1"#])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        writeln!(child.stdin.take().unwrap(),"BEGIN;
            SELECT count(*) FROM pooled.web_sessions;
            DELETE FROM rootcx_system.sessions WHERE user_id=(SELECT id FROM rootcx_system.users WHERE email='{MEMBER}');
            SELECT count(*) FROM pooled.web_sessions;
            ROLLBACK;").unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), "1\n0");
    }

    pub(super) fn portal(&self) {
        let t = &self.t;
        assert!(t.success(&["create", "starter"], None).contains("Created "));
        let manifest: Value =
            serde_json::from_slice(&fs::read(t.root.path().join("starter/manifest.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["appId"], "starter");
        t.success(&["create", "portal", "--template", "hello"], None);
        assert!(
            t.success(&["check", "portal"], None)
                .contains("Startup checked")
        );
        t.success(&["deploy", "portal"], None);
        t.success(&["ps"], None);
        t.success(&["describe", "portal"], None);
        let state = t.home().join(".goverun/portal");
        assert!(!state.join("password").exists());
        assert!(
            !fs::read_to_string(state.join("app.yaml"))
                .unwrap()
                .contains("DATABASE_URL")
        );
        self.member(&["login", "portal"], None, 1);
        self.member(&["access", "portal", "viewer", MEMBER], None, 1);
        let server = format!("http://127.0.0.1:{}", t.port);
        t.success(
            &["access", "--server", &server, "portal", "viewer", MEMBER],
            None,
        );
        t.success(&["access", "portal", "--user", MEMBER], None);
        let web = self.open("portal");
        assert_eq!(web.page().trim(), format!("Hello, {MEMBER}!"));
        self.session_lifetime();
        t.success(&["access", "portal", "editor", MEMBER], None);
        t.success(&["access", "portal", "none", MEMBER], None);
        assert!(matches!(
            web.visit(Method::GET, "/").status().as_u16(),
            401 | 403
        ));
        self.member(&["login", "portal"], None, 1);
        assert!(
            !self
                .json(&["audit", "portal", "--denied", "--json"])
                .as_array()
                .unwrap()
                .is_empty()
        );
        let changes = self.json(&["audit", "portal", "--user", MEMBER, "--json"]);
        assert!(
            changes
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kind"] == "account"
                    && e["email"] == ADMIN
                    && e["details"]["operation"] == "none")
        );
    }

    pub(super) fn probe(&self) -> Web {
        let t = &self.t;
        // A third-party SQLAlchemy application. This fixture runs only in its
        // own application container and never in the CLI or its test driver.
        let dir = t.root.path().join("probe");
        fs::create_dir(&dir).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/web/fixture");
        for name in ["manifest.json", "server.py", "Dockerfile"] {
            fs::copy(source.join(name), dir.join(name)).unwrap();
        }
        t.success(&["deploy", "probe"], None);
        let state = t.home().join(".goverun/probe");
        let file = state.join("password");
        private(&file);
        private(state.join("app.yaml"));
        let previous = fs::read_to_string(&file).unwrap();
        assert!(
            previous.trim().len() == 64
                && previous
                    .trim()
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        t.success(&["deploy", "probe"], None);
        assert!(previous.trim() != fs::read_to_string(&file).unwrap().trim());
        t.success(&["access", "probe", "viewer", MEMBER], None);
        self.deny(&["access", "probe", "editor-delete", MEMBER]);
        let web = self.open("probe");
        let tasks = || web.visit(Method::POST, "/tasks");
        assert_eq!(tasks().status(), 403);
        t.success(&["access", "probe", "editor", MEMBER], None);
        let response = tasks();
        assert_eq!(response.status(), 200);
        let result: Value = response.json().unwrap();
        assert_eq!(result["owners"].as_array().unwrap().len(), 1);
        t.success(&["access", "probe", "viewer", MEMBER], None);
        assert_eq!(tasks().status(), 403);
        let writes = self.json(&["audit", "probe", "--changes", "--user", MEMBER, "--json"]);
        assert!(
            writes
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["email"] == MEMBER && e["details"]["table"] == "tasks")
        );
        web
    }

    pub(super) fn roles(&self, web: Web) {
        let t = &self.t;
        self.deny(&["roles", "revoke", "admin", ADMIN]);
        t.success(&["roles", "create", "reviewers", "app:portal:invoke"], None);
        t.success(&["roles", "assign", "reviewers", MEMBER], None);
        self.member(&["login", "portal"], None, 0);
        self.deny(&["access", "portal", "none", MEMBER]);
        t.success(&["roles", "revoke", "reviewers", MEMBER], None);
        self.member(&["login", "portal"], None, 1);
        t.success(&["roles"], None);
        self.disable();
        assert!(matches!(
            web.visit(Method::GET, "/tasks").status().as_u16(),
            401 | 403
        ));
    }
}
