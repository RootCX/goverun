//! Load approved actions into an isolated Core. All accounts are native MFA enrollments.
use super::super::{Directory, Team, Web, load::sql};
use super::{recipient::Recipient, shop, source::Source, waves::request};
use reqwest::blocking::{RequestBuilder, Response};
use serde_json::{Value, json};
use std::fs;
use uuid::Uuid;

const EMAIL: &str = "statements@example.test";

fn provision(team: &Team, db: &mut Source) -> String {
    let t = &team.t;
    shop::configure(t, db);
    db.sql("CREATE TABLE shop.statements(id serial PRIMARY KEY, balance integer NOT NULL);");
    let path = t.root.path().join("shop/governance.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    policy["tables"]["statements"] = json!({"scope":"mapped","owner":"id","protectedRead":true,
        "select":["balance"],"insert":[],"update":[],"delete":false});
    fs::write(path, policy.to_string()).unwrap();
    t.success(&["deploy", "shop"], None);
    sql(team,"INSERT INTO shop.users(id,name,email,password,is_oauth_user,created_at)
        OVERRIDING SYSTEM VALUE SELECT i,'Customer '||i,'customer'||i||'@example.test','!disabled',false,now()
        FROM (VALUES(1),(42)) AS customers(i);
        INSERT INTO shop.statements(id,balance) OVERRIDING SYSTEM VALUE VALUES (1,17),(42,89);");
    let plan = sql(
        team,
        "SELECT plan FROM rootcx_system.orm_revisions r JOIN rootcx_system.orm_contracts c
        ON c.revision=r.id WHERE c.app_id='shop';",
    );
    assert_eq!(hex::decode(&plan).unwrap().len(), 32);
    plan
}

struct Actor<'a> {
    dir: Directory<'a>,
    origin: String,
    id: Uuid,
    token: String,
}

impl<'a> Actor<'a> {
    fn new(team: &'a Team) -> Self {
        let t = &team.t;
        let dir = Directory::new(team);
        let token = dir.activate(EMAIL);
        let id = Uuid::parse_str(&dir.identities()[EMAIL]).unwrap();
        t.success(&["access", "shop", "editor-delete", EMAIL], None);
        t.success(&["link-user", "--app", "shop", EMAIL, "1"], None);
        Self {
            dir,
            token,
            id,
            origin: format!("http://127.0.0.1:{}", t.port),
        }
    }
    fn cli(&self, args: &[&str], status: i32) -> String {
        let t = &self.dir.team.t;
        let mut cmd = t.cli();
        cmd.env("GOVERUN_SERVER", &self.origin)
            .env("GOVERUN_TOKEN", &self.token)
            .env("GOVERUN_HOME", t.root.path().join("statement-user"))
            .args(args)
            .args(["--server", &self.origin]);
        let out = t.run_with(cmd, &[], None);
        assert_eq!(out.status.code(), Some(status), "{args:?}");
        String::from_utf8(if status == 0 { out.stdout } else { out.stderr }).unwrap()
    }
    fn request(&self, name: &str, changes: Value) -> RequestBuilder {
        let mut body = json!({"recordId":"1","requestId":Uuid::new_v4().to_string()});
        body.as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        self.dir
            .client
            .post(format!("{}/api/v1/apps/shop/actions/{name}", self.origin))
            .json(&body)
    }
    fn call(&self, name: &str, changes: Value, status: u16) -> Response {
        let response = self
            .request(name, changes)
            .bearer_auth(&self.token)
            .send()
            .unwrap();
        assert_eq!(response.status(), status, "{name}");
        response
    }
    fn authorize(&self, recipient: &Recipient, plan: &str) {
        let team = self.dir.team;
        let link = self.cli(&["login", "shop"], 0);
        let web = Web::exchange(&team.t, self.dir.client.clone(), "shop", &link, true);
        assert_eq!(request(&web, "statement", None).status, 403);
        assert!(self.cli(&["audit", "--app", "shop"], 1).contains("403"));
        assert_eq!(
            self.request("statement", json!({}))
                .send()
                .unwrap()
                .status(),
            401
        );
        let browser = self
            .request("statement", json!({}))
            .bearer_auth(&self.token)
            .header("Origin", format!("http://shop.localhost:{}", team.t.web))
            .send()
            .unwrap();
        assert!(matches!(browser.status().as_u16(), 403 | 400));
        recipient.allow(plan);
        self.call("statement", json!({}), 403);
        sql(team,&format!("INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES('shop_actions',
          ARRAY['app:shop:action:statement','app:shop:action:finance','app:shop:statements.read.own',
           'app:shop:action:redirect','app:shop:action:drop','app:shop:action:stale','app:shop:action:hidden']);
           INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES('{}','shop_actions');",self.id));
        assert_eq!(request(&web, "statement", None).status, 403);
    }
    fn read(&self) -> Uuid {
        let read = self.call("statement", json!({}), 200);
        let trace = trace(&read);
        assert_eq!(read.json::<Value>().unwrap(), json!({"balance":17}));
        let cli = self.cli(
            &[
                "action",
                "statement",
                "--app",
                "shop",
                "--record",
                "1",
                "--request-id",
                &Uuid::new_v4().to_string(),
            ],
            0,
        );
        assert_eq!(
            serde_json::from_str::<Value>(&cli).unwrap(),
            json!({"balance":17})
        );
        for (name, fields, status) in [
            ("statement", json!({"recordId":"42"}), 403),
            (
                "statement",
                json!({"recordId":Uuid::new_v4().to_string()}),
                403,
            ),
            ("statement", json!({"fields":["password"]}), 400),
            ("stale", json!({}), 403),
            ("hidden", json!({}), 403),
            ("finance", json!({"recordId":"42"}), 403),
            ("finance", json!({"url":"https://recipient/other"}), 400),
        ] {
            self.call(name, fields, status);
        }
        trace
    }
    fn audit(&self, send: Uuid, request: Uuid) {
        let team = self.dir.team;
        sql(
            team,
            &format!(
                "DELETE FROM rootcx_system.rbac_assignments WHERE user_id='{}' AND role='shop_actions';",
                self.id
            ),
        );
        self.call("finance", json!({}), 403);
        sql(team,&format!("INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES('shop_auditor',ARRAY['admin:audit.read']);
        INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES('{}','shop_auditor');",self.id));
        let out = self.cli(&["audit", "--app", "shop", "--trace", &send.to_string()], 0);
        let events: Vec<Value> = serde_json::from_str(&out).unwrap();
        let transfers: Vec<_> = events
            .iter()
            .filter(|e| e["action"].as_str().unwrap().starts_with("transfer."))
            .collect();
        assert_eq!(transfers.len(), 2);
        for (event, action) in transfers
            .iter()
            .zip(["transfer.authorized", "transfer.accepted"])
        {
            assert_eq!(event["action"], action);
            assert_eq!(event["details"]["request_id"], request.to_string());
        }
        let receipt = &transfers[1]["details"];
        assert_eq!(receipt["fields"], json!(["balance"]));
        assert_eq!(
            hex::decode(receipt["sha256"].as_str().unwrap())
                .unwrap()
                .len(),
            32
        );
        assert!(
            !serde_json::to_string(&events)
                .unwrap()
                .contains(r#""balance":17"#)
        );
    }
}

fn trace(response: &Response) -> Uuid {
    Uuid::parse_str(response.headers()["x-rootcx-trace"].to_str().unwrap()).unwrap()
}

#[test]
#[ignore = "requires local Docker, Core, SQL and OpenSSL"]
fn protected_reads_and_transfer_receipts() {
    let team = Team::start(true);
    let mut db = Source::new(&team.t);
    let recipient = Recipient::configure(&team);
    let plan = provision(&team, &mut db);
    recipient.start(&team);
    let actor = Actor::new(&team);
    actor.authorize(&recipient, &plan);
    let read = actor.read();
    let request = Uuid::new_v4();
    let response = actor.call("finance", json!({"requestId":request.to_string()}), 200);
    let send = trace(&response);
    assert_eq!(
        response.json::<Value>().unwrap(),
        json!({"accepted":true,"trace":send.to_string()})
    );
    actor.call("finance", json!({"requestId":request.to_string()}), 409);
    let redirect = trace(&actor.call("redirect", json!({}), 502));
    let drop = trace(&actor.call("drop", json!({}), 502));
    for (trace, expected) in [
        (read, "record.read"),
        (send, "transfer.authorized\ntransfer.accepted"),
        (redirect, "transfer.authorized\ntransfer.rejected"),
        (drop, "transfer.authorized\ntransfer.unknown"),
    ] {
        let evidence = sql(
            &team,
            &format!(
                "SELECT action FROM rootcx_system.governance_evidence WHERE trace='{trace}'
          AND actor='{}' AND plan='{plan}' AND details->>'record_id'='1'
          AND details->'fields'='[\"balance\"]'::jsonb AND details ? 'sha256' ORDER BY id;",
                actor.id
            ),
        );
        assert_eq!(evidence, expected);
    }
    assert_eq!(
        recipient.log(),
        vec![
            json!(["/send",send.to_string(),{"balance":17}]),
            json!(["/redirect",redirect.to_string(),{"balance":17}]),
            json!(["/drop",drop.to_string(),{"balance":17}])
        ]
    );
    actor.audit(send, request);
}
