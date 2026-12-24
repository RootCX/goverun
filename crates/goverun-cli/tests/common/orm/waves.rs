use super::super::{
    Directory, Team, Web,
    load::{parallel, sql},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(super) struct Employee {
    pub id: Uuid,
    pub group: usize,
    token: String,
}

pub(super) fn employees(dir: &Directory<'_>, apps: &[(&str, &str)]) -> Vec<Employee> {
    let accounts = dir.provision(|index| {
        let email = format!("orm{index}@example.test");
        let token = dir.activate(&email);
        (index, email, token)
    });
    let ids = dir.identities();
    let mut seed = String::from("BEGIN;");
    for (app, table) in apps {
        assert_eq!(
            sql(dir.team, &format!("SELECT count(*) FROM {app}.{table};")),
            "0",
            "Development rows transferred"
        );
    }
    for group in 0..4 {
        let mut grants = Vec::new();
        for (app, table) in apps {
            grants.push(format!("app:{app}:invoke"));
            if group < 2 {
                grants.push(format!("app:{app}:{table}.read.own"));
            }
            if group == 0 {
                for action in ["create", "update"] {
                    grants.push(format!("app:{app}:{table}.{action}.own"));
                }
            }
        }
        if group == 0 {
            grants.extend([
                "app:claims:receipts.create.own".into(),
                "app:claims:receipts.read.own".into(),
            ]);
        }
        writeln!(
            seed,
            "INSERT INTO rootcx_system.rbac_roles(name,permissions)
            VALUES('orm_{group}',ARRAY['{}']);",
            grants.join("','")
        )
        .unwrap();
    }
    let people=accounts.into_iter().map(|(index,email,token)|{
        let id=Uuid::parse_str(&ids[&email]).unwrap();
        let group=index%4;
        writeln!(seed,"INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES('{id}','orm_{group}');").unwrap();
        for &(app,table) in apps {
            let (columns,fields)=if app=="support"{(",stage,created_at,updated_at",",'NEW',now(),now()")}else{("","")};
            writeln!(seed,"INSERT INTO {app}.{table}(owner_id,reference,tenant{columns})
                VALUES('{id}','{id}','private'{fields});").unwrap();
        }
        Employee{id,group,token}
    }).collect();
    seed.push_str("COMMIT;");
    sql(dir.team, &seed);
    people
}

pub(super) fn connect(dir: &Directory<'_>, person: &Employee, app: &str) -> Web {
    let path = format!("apps/{app}/web-session");
    let session = dir.request(&path, Some(json!({})), Some(&person.token), 200);
    Web::exchange(
        &dir.team.t,
        dir.client.clone(),
        app,
        session["url"].as_str().unwrap(),
        false,
    )
}

pub(super) struct Reply {
    pub trace: Uuid,
    pub data: Value,
    pub status: u16,
    elapsed: u128,
}

pub(super) fn request(web: &Web, op: &str, target: Option<Value>) -> Reply {
    let mut body = json!({"op":op});
    if let Some(value) = target {
        body["target"] = value;
    }
    let start = Instant::now();
    let response = web.submit("/", body);
    let status = response.status().as_u16();
    let trace = Uuid::parse_str(response.headers()["x-goverun-trace"].to_str().unwrap()).unwrap();
    let text = response.text().unwrap();
    let data = if text.starts_with('{') {
        serde_json::from_str(&text).unwrap()
    } else {
        Value::Null
    };
    Reply {
        status,
        trace,
        data,
        elapsed: start.elapsed().as_millis(),
    }
}

#[derive(Default)]
pub(super) struct Audit {
    traces: HashSet<Uuid>,
    values: Vec<String>,
    writes: usize,
}

impl Audit {
    pub fn record(&mut self, app: &str, person: &Employee, reply: &Reply, write: bool) {
        assert!(self.traces.insert(reply.trace), "Repeated audit trace");
        self.values.push(format!(
            "('{}'::uuid,'{}'::uuid,{},'{app}',{write})",
            reply.trace, person.id, reply.status
        ));
        self.writes += usize::from(write);
    }

    pub fn verify(&self, team: &Team) {
        let mut writes = 0;
        for batch in self.values.chunks(500) {
            let query=format!("WITH expected(trace,subject,status,app,written) AS (VALUES {})
                SELECT count(*),count(DISTINCT a.trace),count(l.id),count(*) FILTER(
                WHERE (e.written AND l.actor_uid=e.subject AND l.new_record->>'owner_id'=e.subject::text AND l.table_schema=e.app)
                OR (NOT e.written AND l.id IS NULL))
                FROM expected e JOIN pooled.http_audit a ON a.trace=e.trace AND a.actor=e.subject
                AND a.source_app=e.app AND a.status=e.status AND a.finished_at IS NOT NULL
                AND a.outcome IN ('complete','rejected')
                LEFT JOIN rootcx_system.audit_log l ON l.trigger_ref=e.trace::text;",batch.join(","));
            let start = Instant::now();
            loop {
                let data = sql(team, &query);
                let totals: Vec<usize> = data.split('|').map(|s| s.parse().unwrap()).collect();
                if totals[0] == batch.len() && totals[1] == batch.len() && totals[3] == batch.len()
                {
                    writes += totals[2];
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(8),
                    "Expected {} traces, found {data}",
                    batch.len()
                );
                thread::sleep(Duration::from_millis(250));
            }
        }
        assert_eq!(writes, self.writes);
        println!(
            "Matched {} HTTP audit events and {writes} row changes",
            self.traces.len()
        );
    }
}

pub(super) fn check(
    team: &Team,
    people: &[Employee],
    app: &str,
    table: &str,
    sessions: &[Web],
    audit: &mut Audit,
) {
    let mut reuse: HashMap<i64, HashSet<Uuid>> = HashMap::new();
    let indices: Vec<_> = (0..200).collect();
    for (pass, op) in [
        "read", "cross", "wrong", "unbound", "secret", "rollback", "create", "read",
    ]
    .into_iter()
    .enumerate()
    {
        let replies = parallel(&indices, |&i| {
            let target = matches!(op, "wrong" | "cross")
                .then(|| json!(people[(i + 1) % 200].id.to_string()));
            request(&sessions[i], op, target)
        });
        let mut times = Vec::new();
        let mut denied = 0;
        for (person, reply) in people.iter().zip(replies) {
            let group = person.group;
            let blocked = group == 3
                || matches!(op, "wrong" | "secret")
                || (matches!(op, "rollback" | "create") && group != 0);
            let status = if blocked {
                403
            } else if op == "rollback" {
                409
            } else {
                200
            };
            assert_eq!(reply.status, status, "{app} {op} group {group}");
            times.push(reply.elapsed);
            audit.record(app, person, &reply, !blocked && op == "create");
            if blocked {
                denied += 1;
                continue;
            }
            if op == "rollback" {
                continue;
            }
            if op == "cross" {
                assert_eq!(reply.data["changed"], 0);
                continue;
            }
            let count = if op == "unbound" || group == 2 {
                0
            } else if group == 0 && pass >= 6 {
                2
            } else {
                1
            };
            assert_eq!(
                reply.data["owners"],
                json!(vec![person.id.to_string(); count])
            );
            if op != "unbound" {
                let pid = reply.data["pid"].as_i64().unwrap();
                reuse.entry(pid).or_default().insert(person.id);
            }
        }
        times.sort_unstable();
        println!(
            "{app} {op} n=200 denied={denied} p50={}ms p95={}ms",
            times[99], times[189]
        );
    }
    assert!(reuse.len() <= 8 && reuse.values().any(|ids| ids.len() > 1));
    let query =
        format!("SELECT count(*),count(DISTINCT owner_id),count(status) FROM {app}.{table};");
    assert_eq!(sql(team, &query), "250|200|0");
}
