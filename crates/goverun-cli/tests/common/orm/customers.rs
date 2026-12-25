//! Exercise live links and customer-scoped SQL over a reused application pool.
use super::super::{
    Directory, Team, Web,
    load::{parallel, sql},
};
use super::{
    shop,
    source::Source,
    waves::{Reply, request},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Customer {
    id: Uuid,
    number: usize,
    web: Web,
}

fn access(team: &Team, role: &str) {
    team.t
        .success(&["access", "shop", role, "customer42@example.test"], None);
}
fn link(team: &Team, command: &str, number: &str, valid: bool) {
    let out = team.t.run(
        &[command, "--app", "shop", "customer42@example.test", number],
        None,
    );
    if valid {
        assert!(
            out.status.success(),
            "Failed {command}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    } else {
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("409"));
    }
}

fn customers(dir: &Directory<'_>) -> Vec<Customer> {
    let team = dir.team;
    sql(team,"INSERT INTO shop.users(id,name,email,password,is_oauth_user,created_at) OVERRIDING SYSTEM VALUE
        SELECT i,'Customer '||i,'customer'||i||'@example.test','!disabled',false,now() FROM generate_series(1,200) i;
        INSERT INTO shop.product_information(id,product_name,product_info,product_category,product_img_url,discount_product_price,mrp_product_price) OVERRIDING SYSTEM VALUE
        SELECT i,'Product '||i,'Synthetic','Stationery','/fixture.png',10+i,12+i FROM generate_series(1,2) i;");
    let plan = sql(
        team,
        "SELECT plan FROM rootcx_system.orm_revisions r JOIN rootcx_system.orm_contracts c
        ON c.revision=r.id WHERE c.app_id='shop';",
    );
    let mut users = dir.provision(|index| {
        let number = index + 1;
        let email = format!("customer{number}@example.test");
        let token = dir.activate(&email);
        (number, email, token)
    });
    users.sort_by_key(|u| u.0);
    let ids = dir.identities();
    access(team, "editor-delete");
    link(team, "link-user", "42", true);
    for (number, email, _) in &users {
        if *number == 42 {
            continue;
        }
        dir.request(
            "console/apps/shop/grants",
            Some(json!({"email":email,"role":"editor-delete"})),
            Some(&dir.admin),
            200,
        );
        dir.request("apps/shop/deployments/identities",Some(json!({"action":"link","plan":plan,"user":ids[email],"customerId":number.to_string()})),Some(&dir.admin),200);
    }
    parallel(&users, |(number, email, token)| {
        let session = dir.request("apps/shop/web-session", Some(json!({})), Some(token), 200);
        let web = Web::exchange(
            &team.t,
            dir.client.clone(),
            "shop",
            session["url"].as_str().unwrap(),
            false,
        );
        Customer {
            id: Uuid::parse_str(&ids[email]).unwrap(),
            number: *number,
            web,
        }
    })
}

fn visible(reply: &Reply, number: Option<usize>, bound: bool) {
    assert_eq!(reply.status, 200);
    let data = &reply.data;
    assert_eq!(data["customer"], json!(number));
    assert_eq!(
        data["products"],
        if bound { json!([1, 2]) } else { json!([]) }
    );
    for key in ["users", "cart", "orders", "wishlist", "shipping"] {
        assert_eq!(
            data[key],
            json!(number.into_iter().collect::<Vec<_>>()),
            "{key}"
        );
    }
    assert_eq!(
        data["statuses"],
        if number.is_some() {
            json!(["PLACED"])
        } else {
            json!([])
        }
    );
    assert_eq!(
        data["names"],
        if let Some(n) = number {
            json!([format!("Customer {n}")])
        } else {
            json!([])
        }
    );
    assert_eq!(
        data["orderIds"].as_array().unwrap().len(),
        usize::from(number.is_some())
    );
    assert_eq!(data["items"], data["orderIds"]);
}

#[derive(Default)]
struct Log {
    rows: Vec<String>,
    traces: HashSet<Uuid>,
    writes: usize,
}

impl Log {
    fn record(&mut self, person: &Customer, reply: &Reply, effects: usize) {
        assert!(self.traces.insert(reply.trace));
        self.rows.push(format!(
            "('{}'::uuid,'{}'::uuid,{},{},{effects})",
            reply.trace, person.id, reply.status, person.number
        ));
        self.writes += effects;
    }

    fn verify(&self, team: &Team) {
        assert_eq!(self.writes, 1001);
        for entries in self.rows.chunks(500) {
            let query=format!("WITH expected(trace,subject,status,customer,effects) AS (VALUES {})
                SELECT count(*) FROM (
                    SELECT e.trace FROM expected e
                    JOIN pooled.http_audit a ON a.trace=e.trace AND a.actor=e.subject
                      AND a.source_app='shop' AND a.status=e.status AND a.finished_at IS NOT NULL
                    LEFT JOIN rootcx_system.governance_evidence w ON w.trace=e.trace AND w.kind='write'
                    LEFT JOIN rootcx_system.audit_log l ON l.id=(w.details->>'audit_id')::bigint
                      AND l.trigger_ref=e.trace::text AND l.actor_uid=e.subject AND l.table_schema='shop'
                    GROUP BY e.trace,e.effects HAVING count(w.id)=e.effects AND count(l.id) FILTER (
                      WHERE w.actor=e.subject AND w.authority->>'customer_id'=e.customer::text AND w.plan IS NOT NULL
                    )=e.effects) checked;",entries.join(","));
            let start = Instant::now();
            while sql(team, &query) != entries.len().to_string() {
                assert!(
                    start.elapsed() < Duration::from_secs(8),
                    "Unreconciled shop audit entries"
                );
                thread::sleep(Duration::from_millis(250));
            }
        }
        println!(
            "Shop verified {} requests, {} writes",
            self.rows.len(),
            self.writes
        );
    }
}

fn revoke(team: &Team, people: &[Customer], order: &Value, log: &mut Log) {
    let person = &people[41];
    let mut send = |op: &str, target: Option<Value>| {
        let reply = request(&person.web, op, target);
        log.record(
            person,
            &reply,
            usize::from(op == "delete" && reply.data["changed"] == 1),
        );
        reply
    };
    for (op, target) in [
        ("secret", None),
        ("catalog", None),
        ("link", Some(order.clone())),
    ] {
        let denied = send(op, target);
        assert_eq!(denied.status, 403, "{op}");
        assert_eq!(denied.data["code"], "42501");
    }
    assert_eq!(send("rollback", None).status, 409);
    link(team, "unlink-user", "1", false);
    visible(&send("read", None), Some(42), true);
    link(team, "unlink-user", "42", true);
    visible(&send("read", None), None, true);
    assert_eq!(send("wrong", Some(json!(42))).status, 403);
    link(team, "link-user", "1", false);
    link(team, "link-user", "42", true);
    access(team, "viewer");
    visible(&send("read", None), Some(42), true);
    assert_eq!(send("create", None).status, 403);
    access(team, "editor");
    assert_eq!(send("delete", None).data["changed"], 0);
    access(team, "editor-delete");
    assert_eq!(send("delete", None).data["changed"], 1);
    access(team, "none");
    assert_eq!(send("read", None).status, 403);
    let other = request(&people[0].web, "read", None);
    log.record(&people[0], &other, 0);
    visible(&other, Some(1), true);
    assert_eq!(sql(team, "SELECT count(*) FROM shop.cart;"), "199");
    assert_eq!(
        sql(team, "SELECT count(DISTINCT customer_id) FROM shop.orders;"),
        "200"
    );
    assert_eq!(sql(team, "SELECT count(*) FROM shop.order_item;"), "200");
}

#[test]
#[ignore = "requires local Docker, Core, SQL and the SQLAlchemy shop"]
fn live_customer_mapping_and_parent_rows() {
    let team = Team::start(true);
    let mut db = Source::new(&team.t);
    shop::configure(&team.t, &mut db);
    let people = customers(&Directory::new(&team));
    let mut log = Log::default();
    let mut orders = vec![Value::Null; 200];
    for op in ["create", "read", "cross", "wrong", "unbound"] {
        let replies = parallel(&people, |user| {
            request(&user.web, op, Some(json!(user.number % 200 + 1)))
        });
        let mut backends = HashSet::new();
        for (i, (user, reply)) in people.iter().zip(replies).enumerate() {
            log.record(user, &reply, if op == "create" { 5 } else { 0 });
            assert_eq!(
                reply.status,
                if op == "wrong" { 403 } else { 200 },
                "shop {op} customer {}",
                user.number
            );
            match op {
                "wrong" => assert_eq!(reply.data["code"], "42501"),
                "cross" => assert_eq!(reply.data["changed"], 0),
                _ => {
                    visible(
                        &reply,
                        (op != "unbound").then_some(user.number),
                        op != "unbound",
                    );
                    backends.insert(reply.data["pid"].as_i64().unwrap());
                    if op == "create" {
                        orders[i] = reply.data["orderIds"][0].clone();
                    }
                    if op == "read" {
                        assert_eq!(orders[i], reply.data["orderIds"][0]);
                    }
                }
            }
        }
        assert!(backends.len() <= 8);
    }
    revoke(&team, &people, &orders[0], &mut log);
    log.verify(&team);
}
