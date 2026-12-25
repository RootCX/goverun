//! Two isolated browsers use the documented SQLAlchemy example unchanged.
use super::Source;
use crate::{Tenant, browser::Browser};
use serde_json::{Value, json};
use std::{ffi::OsStr, fs, thread};
use uuid::Uuid;

fn open(t: &Tenant, chrome: &OsStr, employee: &str) -> Browser {
    t.success(&["access", "claims", "editor", employee], None);
    let response = t.success(&["login", "claims", employee], None);
    let prefix = format!("http://claims.localhost:{}/.goverun/login#", t.web);
    let link = response
        .lines()
        .find(|line| line.starts_with(&prefix))
        .unwrap();
    let mut browser = Browser::launch(chrome);
    browser.call("Page.navigate", json!({"url":link}));
    browser.wait("location.hostname==='claims.localhost' && location.pathname==='/' && document.readyState==='complete' && document.body?.innerText.includes('rows')");
    browser.wait("localStorage.length + sessionStorage.length === 0 && document.cookie === ''");
    let cookies = browser.call("Network.getCookies", json!({}));
    assert!(
        cookies["cookies"].as_array().unwrap().iter().any(|c| {
            c["name"] == "goverun" && c["httpOnly"] == true && c["sameSite"] == "Strict"
        })
    );
    browser
}

fn request(browser: &mut Browser, data: Value, expected: u16) -> Value {
    let script = format!(
        r#"(async () => {{
        const reply = await fetch("/", {{
            method:"POST", headers:{{"Content-Type":"application/json"}},
            body: JSON.stringify({data}), mode:"same-origin", redirect:"error"
        }});
        return [reply.status, reply.ok ? await reply.json() : null];
    }})()"#
    );
    let result = browser.call(
        "Runtime.evaluate",
        json!({"expression":script,"awaitPromise":true,"returnByValue":true}),
    );
    assert!(
        result["exceptionDetails"].is_null(),
        "The example failed to respond"
    );
    let reply = &result["result"]["value"];
    assert_eq!(reply[0], expected);
    reply[1].clone()
}

#[test]
#[ignore = "requires Docker, SQLAlchemy and Chromium"]
fn browser_row_permissions_and_audit() {
    let chrome = std::env::var_os("GOVERUN_TEST_CHROMIUM").expect("Set GOVERUN_TEST_CHROMIUM");
    let mut t = Tenant::new();
    t.fixture = true;
    t.project = format!("gvrtest{}", &Uuid::new_v4().simple().to_string()[..12]);
    let mut db = Source::new(&t);
    db.expenses(&t);
    let file = t.root.path().join("claims/governance.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let table = &mut policy["tables"]["expenses"];
    assert_eq!(table["owner"], "employee_id");
    table["select"] = json!(["title"]);
    table["insert"] = json!(["employee_id", "title"]);
    table["update"] = json!(["title"]);
    fs::write(file, policy.to_string()).unwrap();
    t.success(&["deploy", "claims"], None);

    let mut lea = open(&t, &chrome, "lea");
    let mut paul = open(&t, &chrome, "paul");
    let a = request(&mut lea, json!({"op":"create","title":"train"}), 200);
    let b = request(&mut paul, json!({"op":"create","title":"taxi"}), 200);
    let (a, b) = (a["id"].as_str().unwrap(), b["id"].as_str().unwrap());
    assert_ne!(a, b);
    let rename = |id: &str, title: &str| json!({"op":"rename","id":id,"title":title});
    assert_eq!(
        request(&mut lea, rename(b, "wrong"), 200),
        json!({"changed":0})
    );
    assert_eq!(
        request(&mut lea, rename(a, "TGV"), 200),
        json!({"changed":1})
    );
    for _ in 0..40 {
        thread::scope(|s| {
            let first = s.spawn(|| request(&mut lea, json!({"op":"list"}), 200));
            assert_eq!(
                request(&mut paul, json!({"op":"list"}), 200),
                json!({"rows":["taxi"]})
            );
            assert_eq!(first.join().unwrap(), json!({"rows":["TGV"]}));
        });
    }
    t.success(&["access", "claims", "viewer", "paul"], None);
    assert_eq!(
        request(&mut paul, rename(b, "wrong"), 200),
        json!({"changed":0})
    );
    request(&mut paul, json!({"op":"create","title":"wrong"}), 403);
    t.success(&["access", "claims", "none", "paul"], None);
    request(&mut paul, json!({"op":"list"}), 403);
    let changes: Vec<Value> =
        serde_json::from_str(&t.success(&["audit", "claims", "--changes", "--json"], None))
            .unwrap();
    let log = t.success(&["audit", "claims", "--raw"], None);
    for id in [a, b] {
        assert!(
            changes
                .iter()
                .any(|entry| entry["details"]["record_id"] == id)
        );
        assert!(log.contains(id));
    }
    assert!(log.contains("Schema") && !log.contains("internal_note") && !log.contains("wrong"));
}
