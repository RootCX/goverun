use super::super::{
    Directory, Team, Web,
    load::{parallel, sql},
};
use super::waves::{self, Audit, Employee, connect, request};
use serde_json::json;
use uuid::Uuid;

pub(super) fn exercise(dir: &Directory<'_>, apps: &[(&str, &str)]) -> Employee {
    let team = dir.team;
    let mut people = waves::employees(dir, apps);
    let mut audit = Audit::default();
    let sessions: Vec<Vec<_>> = apps
        .iter()
        .map(|(app, _)| parallel(&people, |person| connect(dir, person, app)))
        .collect();
    sql(
        team,
        "UPDATE rootcx_system.rbac_roles SET permissions='{}' WHERE name='orm_3';",
    );
    for (&(app, table), users) in apps.iter().zip(sessions) {
        waves::check(team, &people, app, table, &users, &mut audit);
        if app == "support" {
            timeline(team, &people[0], &users[0], &mut audit);
        }
        if app == "claims" {
            receipts(team, &people, &users[0], &mut audit);
        }
    }
    audit.verify(team);
    startup(team);
    people.remove(0)
}

// Use the application's own database driver, inside its running container.
fn startup(team: &Team) {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut child = Command::new("docker")
        .args([
            "exec",
            "-i",
            &format!("{}-web-claims-1", team.t.project),
            "python3",
            "-B",
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(include_bytes!("../../../../../tests/orm/claims/startup.py"))
        .unwrap();
    assert!(child.wait().unwrap().success());
}

fn receipts(team: &Team, people: &[Employee], web: &Web, audit: &mut Audit) {
    let user = &people[0];
    let expense = |u: &Employee| {
        let id = sql(
            team,
            &format!("SELECT id FROM claims.expenses WHERE reference='{}';", u.id),
        );
        Uuid::parse_str(&id).unwrap().to_string()
    };
    for (owner, status) in [(&people[1], 409), (user, 200)] {
        let reply = request(web, "link", Some(json!(expense(owner))));
        assert_eq!(reply.status, status);
        audit.record("claims", user, &reply, status == 200);
        if status == 409 {
            assert_eq!(reply.data["code"], "23503");
        }
    }
    assert_eq!(sql(team, "SELECT count(*) FROM claims.receipts;"), "1");
}

fn timeline(team: &Team, editor: &Employee, web: &Web, audit: &mut Audit) {
    let advance = request(web, "advance", None);
    assert_eq!(advance.status, 200);
    assert_eq!(advance.data["changed"], 1);
    audit.record("support", editor, &advance, true);
    let update = format!(
        "SELECT count(*) FROM rootcx_system.audit_log
        WHERE table_schema='support' AND table_name='tickets' AND operation='UPDATE'
        AND trigger_ref='{}' AND new_record->>'stage'='ASSIGNED'
        AND (new_record->>'created_at')::timestamptz='2001-01-01 00:00:00Z'
        AND (new_record->>'updated_at')::timestamptz='2001-01-02 00:00:00Z'
        AND changed_at>now()-interval '1 hour';",
        advance.trace
    );
    assert_eq!(sql(team, &update), "1");
    assert_eq!(sql(team,"SELECT count(*) FROM rootcx_system.audit_log
        WHERE table_schema='support' AND table_name='tickets' AND operation='INSERT'
        AND new_record->>'stage'='NEW' AND (new_record->>'created_at')::timestamptz='2001-01-01 00:00:00Z'
        AND changed_at>now()-interval '1 hour';"),"50");
    sql(
        team,
        "DO $$ BEGIN
        UPDATE support.tickets SET stage='UNKNOWN' WHERE id=(SELECT min(id) FROM support.tickets);
        RAISE EXCEPTION 'missing check';
        EXCEPTION WHEN check_violation THEN NULL;
    END $$;",
    );
    assert_eq!(
        sql(
            team,
            "SELECT has_column_privilege('pool_support','support.tickets','created_at','UPDATE');"
        ),
        "f"
    );
}

pub(super) fn evolution(dir: &Directory<'_>, editor: &Employee, active: bool) {
    let team = dir.team;
    let status = sql(
        team,
        "SELECT enabled,(SELECT count(*) FROM claims.expenses),
        (SELECT count(*) FROM claims.expenses WHERE unpublished IS NOT NULL)
        FROM rootcx_system.orm_contracts WHERE app_id='claims';",
    );
    if !active {
        assert_eq!(status, "f|250|0");
        assert_eq!(
            sql(
                team,
                "SELECT rolcanlogin FROM pg_roles WHERE rolname='pool_claims';"
            ),
            "f"
        );
        return;
    }
    assert_eq!(status, "t|250|0");
    let web = connect(dir, editor, "claims");
    let mut audit = Audit::default();
    let restricted = request(&web, "private", None);
    assert_eq!(restricted.status, 403);
    assert_eq!(restricted.data["code"], "42501");
    audit.record("claims", editor, &restricted, false);
    let read = request(&web, "read", None);
    assert_eq!(read.status, 200);
    assert_eq!(read.data["owners"], json!(vec![editor.id.to_string(); 2]));
    audit.record("claims", editor, &read, false);
    audit.verify(team);
}
