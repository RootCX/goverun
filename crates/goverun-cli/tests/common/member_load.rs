//! Verify row ownership and evidence under reuse of the SQLAlchemy pool.
//! All 200 employees enroll and receive both web sessions through Core.
use super::{Directory, Team, Web};
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    io::Write as _,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Employee {
    id: Uuid,
    group: usize,
    tasks: Web,
    probe: Web,
}

pub(super) fn sql(team: &Team, query: &str) -> String {
    tenant_sql(&team.t, query)
}

pub(super) fn tenant_sql(tenant: &crate::Tenant, query: &str) -> String {
    let name = format!("{}-postgres-1", tenant.project);
    let script = r#"PGPASSWORD="$POSTGRES_PASSWORD" exec psql -h postgres -XqAt -U goverun -d goverun -v ON_ERROR_STOP=1"#;
    let mut child = Command::new("docker")
        .args(["exec", "-i", &name, "sh", "-ec", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(query.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

pub(super) fn parallel<T: Sync, R: Send>(items: &[T], request: impl Fn(&T) -> R + Sync) -> Vec<R> {
    thread::scope(|s| {
        let request = &request;
        let workers: Vec<_> = items.iter().map(|u| s.spawn(move || request(u))).collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    })
}

fn accounts(dir: &Directory<'_>) -> Vec<Employee> {
    let accounts = dir.provision(|index| {
        let email = format!("load{index}@example.test");
        let token = dir.activate(&email);
        (index, email, token)
    });
    let ids = dir.identities();
    let mut seed = String::from("BEGIN;");
    for (group, grants) in [
        ",'app:probe:tasks.read.own','app:probe:tasks.create.own'",
        ",'app:probe:tasks.read.own'",
        "",
        "",
    ]
    .iter()
    .enumerate()
    {
        writeln!(seed,"INSERT INTO rootcx_system.rbac_roles(name,permissions)
            VALUES('load_{group}',ARRAY['app:tasks:invoke','app:tasks:tasks.read.own','app:probe:invoke'{grants}]);").unwrap();
    }
    for (index, email, _) in &accounts {
        let id = Uuid::parse_str(&ids[email]).unwrap();
        writeln!(
            seed,
            "INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES('{id}','load_{}');",
            index % 4
        )
        .unwrap();
        for app in ["tasks", "probe"] {
            writeln!(
                seed,
                "INSERT INTO {app}.tasks(owner_id,title,done) VALUES('{id}','row-{id}',false);"
            )
            .unwrap();
        }
    }
    seed.push_str("COMMIT;");
    sql(dir.team, &seed);
    let people = parallel(&accounts, |(index, email, token)| {
        let web = |app: &str| {
            let path = format!("apps/{app}/web-session");
            let reply = dir.request(&path, Some(json!({})), Some(token), 200);
            Web::exchange(
                &dir.team.t,
                dir.client.clone(),
                app,
                reply["url"].as_str().unwrap(),
                false,
            )
        };
        Employee {
            id: Uuid::parse_str(&ids[email]).unwrap(),
            group: index % 4,
            tasks: web("tasks"),
            probe: web("probe"),
        }
    });
    assert_eq!(people.len(), 200);
    sql(
        dir.team,
        "UPDATE rootcx_system.rbac_roles SET permissions=array_remove(permissions,'app:probe:invoke') WHERE name='load_3';",
    );
    people
}

#[test]
#[ignore = "requires local Docker, Compose and the Core and SQL images"]
fn reconcile_800_requests_across_two_apps() {
    let team = Team::start(true);
    team.t.success(&["init", "tasks"], None);
    team.t.sqlalchemy();
    team.t.success(&["deploy", "probe"], None);
    let users = accounts(&Directory::new(&team));
    let mut traces = Vec::new();
    let mut seen: HashMap<i64, HashSet<Uuid>> = HashMap::new();
    let rows = regex::Regex::new("row-[a-f0-9-]{36}").unwrap();
    for (label, method, browser, after) in [
        ("SSR", Method::GET, true, false),
        ("SQL read", Method::GET, false, false),
        ("SQL insert", Method::POST, false, true),
        ("SQL read after reuse", Method::GET, false, true),
    ] {
        let results = parallel(&users, |person| {
            let start = Instant::now();
            let response = if browser {
                person.tasks.visit(Method::GET, "/")
            } else {
                person.probe.visit(method.clone(), "/tasks")
            };
            let trace =
                Uuid::parse_str(response.headers()["x-goverun-trace"].to_str().unwrap()).unwrap();
            let status = response.status().as_u16();
            let body = response.text().unwrap();
            (trace, status, body, start.elapsed().as_millis())
        });
        let mut times = Vec::new();
        let mut denied = 0;
        for (person, (trace, status, body, elapsed)) in users.iter().zip(results) {
            let group = person.group;
            let id = person.id;
            let blocked = !browser && (group == 3 || (method == Method::POST && group != 0));
            assert_eq!(
                status,
                if blocked { 403 } else { 200 },
                "{label} group {group}"
            );
            traces.push(format!("('{trace}'::uuid,'{id}'::uuid,{status})"));
            times.push(elapsed);
            if blocked {
                denied += 1;
            } else if browser {
                let found: HashSet<_> = rows
                    .find_iter(&body)
                    .map(|m| m.as_str().to_owned())
                    .collect();
                assert_eq!(found, HashSet::from([format!("row-{id}")]));
            } else {
                let data: Value = serde_json::from_str(&body).unwrap();
                let count = match group {
                    2 => 0,
                    0 if after => 2,
                    _ => 1,
                };
                assert_eq!(data["owners"], json!(vec![id.to_string(); count]));
                seen.entry(data["pid"].as_i64().unwrap())
                    .or_default()
                    .insert(id);
            }
        }
        times.sort_unstable();
        println!(
            "{label} n=200 denied={denied} p50={}ms p95={}ms",
            times[99], times[189]
        );
    }
    assert!(seen.len() <= 8 && seen.values().any(|ids| ids.len() > 1));
    let reconcile=format!("WITH expected(trace,subject,status) AS (VALUES {})
        SELECT count(*), count(*) FILTER(WHERE a.status=403), count(l.id),
        count(l.id) FILTER(WHERE l.actor_uid=e.subject AND l.new_record->>'owner_id'=e.subject::text)
        FROM expected e JOIN pooled.http_audit a ON a.trace=e.trace AND a.actor=e.subject
        AND a.status=e.status AND a.finished_at IS NOT NULL AND a.outcome IN ('complete','rejected')
        LEFT JOIN rootcx_system.audit_log l ON l.trigger_ref=e.trace::text AND l.table_schema='probe';",traces.join(","));
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let result = sql(&team, &reconcile);
        if result == "800|250|50|50" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Incomplete audit reconciliation {result}"
        );
        thread::sleep(Duration::from_millis(250));
    }
    // A real user must still be able to write after the burst of SSR reads.
    let email = super::super::MEMBER;
    team.t.success(&["access", "tasks", "editor", email], None);
    let link = team.member(&["login", "tasks"], None, 0);
    let web = Web::exchange(&team.t, super::client(), "tasks", &link, true);
    assert!(!web.page().contains("row-"));
    assert_eq!(web.post(json!({"title":"After load"})).status(), 200);
    assert!(web.page().contains("After load"));
}
