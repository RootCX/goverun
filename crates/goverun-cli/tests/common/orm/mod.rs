//! Exercise schema import, development migrations and isolated deployments.
mod actions;
mod contracts;
mod customers;
#[cfg(unix)]
mod expenses;
mod policy;
mod recipient;
mod shop;
mod source;
mod waves;

use super::Team;
use crate::Tenant;
use source::Source;
use std::process::Command;

fn rejected(t: &Tenant, errors: &[&str]) {
    let out = t.run(&["deploy", "claims"], None);
    assert_eq!(out.status.code(), Some(1));
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(
        errors.iter().any(|e| message.contains(e)),
        "Expected {errors:?} during schema validation"
    );
}

fn changes(t: &Tenant, db: &Source) {
    db.sql("INSERT INTO claims.expenses(owner_id,reference) VALUES (gen_random_uuid(),'development-only');
            CREATE UNIQUE INDEX unsafe ON claims.expenses(reference);");
    rejected(t, &["unique keys must include"]);
    db.sql("DROP INDEX claims.unsafe;
        ALTER TABLE claims.expenses ADD COLUMN generated text GENERATED ALWAYS AS (upper(reference)) STORED;");
    rejected(t, &["requires review"]);
    db.sql("ALTER TABLE claims.expenses DROP COLUMN generated;
        ALTER TABLE claims.receipts ADD CONSTRAINT dangerous FOREIGN KEY(expense_id) REFERENCES claims.expenses(id) ON DELETE CASCADE;");
    rejected(t, &["requires review"]);
    db.sql("ALTER TABLE claims.receipts DROP CONSTRAINT dangerous;");
}

fn deployed(t: &Tenant, app: &str) -> String {
    let output = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{.Id}}",
            &format!("{}-web-{app}-1", t.project),
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
#[ignore = "requires local Docker, PostgreSQL and OpenSSL"]
fn verified_connection_and_private_ca() {
    let t = Tenant::new();
    let db = Source::new(&t);
    std::fs::create_dir(t.root.path().join("claims")).unwrap();
    db.sql("CREATE SCHEMA claims;
        CREATE TABLE claims.expenses (id serial PRIMARY KEY, owner_id uuid NOT NULL, reference text);");
    db.inspect(&t, "127.0.0.1", "?sslmode=require", false);
    db.verify_tls(&t);
}

#[test]
#[ignore = "requires local Docker, Core, SQL, development applications and OpenSSL"]
fn review_schema_updates_and_verified_source() {
    let team = Team::start(true);
    let t = &team.t;
    let mut db = Source::new(t);
    let mut apps = vec![
        ("claims", "expenses"),
        ("support", "tickets"),
        ("inventory", "items"),
    ];
    if std::env::var("GOVERUN_TEST_PRISMA").as_deref() == Ok("1") {
        apps.push(("procurement", "requests"));
    }
    for (app, table) in &apps {
        db.prepare(t, app);
        policy::configure(t, app, table);
    }
    db.inspect(t, "127.0.0.1", "?sslmode=require", false);
    changes(t, &db);
    for (app, _) in &apps {
        t.success(&["deploy", app], None);
    }
    let dir = super::Directory::new(&team);
    let editor = contracts::exercise(&dir, &apps);
    let before = deployed(t, "claims");
    let other = deployed(t, "support");
    db.sql(
        "ALTER TABLE claims.expenses ADD COLUMN unpublished text;
        UPDATE claims.expenses SET unpublished='dev-data';",
    );
    t.success(&["deploy", "claims"], None);
    assert_ne!(before, deployed(t, "claims"));
    assert_eq!(other, deployed(t, "support"));
    contracts::evolution(&dir, &editor, true);
    db.sql("ALTER TABLE claims.expenses DROP COLUMN unpublished;");
    rejected(t, &["400", "409", "destructive", "altered column"]);
    contracts::evolution(&dir, &editor, false);
    db.sql("ALTER TABLE claims.expenses ADD COLUMN unpublished text;");
    t.success(&["deploy", "claims"], None);
    contracts::evolution(&dir, &editor, true);
    assert_eq!(
        t.run(&["audit", "claims", "--raw"], None).status.code(),
        Some(1)
    );
}
