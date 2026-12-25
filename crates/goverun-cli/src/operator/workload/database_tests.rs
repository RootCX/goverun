use super::super::package::Callback;
use super::*;
use serde_json::json;
use std::fs;

#[test]
fn decision_matches_the_exact_build_and_live_authorization() -> Result<()> {
    let id = Uuid::new_v4();
    let pin = format!("registry.example.com/apps/portal@sha256:{}", "a".repeat(64));
    let sql = decision("portal", &pin, id, true)?;
    for required in [
        "b.id=d.build_id",
        "b.actor=d.actor",
        "b.request_id=d.request_id",
        "b.app_id=d.app_id",
        "b.digest=d.digest",
        "b.state='ready'",
        "d.actor<>d.reviewer",
        "admin:workloads.identities",
        "$.tables.*.provision",
        "u.disabled_at IS NULL",
        "d.state",
        "FOR UPDATE",
        "state='pending'",
    ] {
        assert!(sql.contains(required), "{required}");
    }
    assert!(sql.contains(&id.to_string()));
    assert!(
        decision(
            "portal",
            "registry.example.com/apps/portal:latest",
            id,
            true
        )
        .is_err()
    );
    assert!(
        decision(
            "portal",
            "registry.example.com/apps/portal@sha256:abc",
            id,
            false
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn persistent_application_requires_reviewed_identities_and_the_current_plan() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("tickets");
    fs::create_dir(&dir)?;
    fs::write(dir.join("workload.json"), r#"{"image":"qa:1"}"#)?;
    let mut pkg = Package::load(&dir, None)?;
    let id = Uuid::new_v4();
    let ip = "127.0.0.1".parse()?;
    let http = activation(&pkg, None, ip, false, Some(id))?;
    assert!(http.contains("deployment_id") && http.contains("active installation required"));
    assert!(!http.contains("CREATE ROLE"));
    let accepted = json!({
        "revision":id.to_string(),"appId":"tickets",
        "dataContract":[{"entityName":"issues","fields":[{"name":"owner_id","type":"number","required":true},{"name":"Title","type":"text"}]}],
        "collections":[{"entity":"issues","scope":"mapped","owner":"owner_id",
            "select":["id","owner_id","Title"],"insert":["Title","owner_id"],"update":["Title"]}]
    });
    assert!(pkg.reviewed(&accepted, Uuid::new_v4()).is_err());
    pkg.reviewed(&accepted, id)?;
    let secret = "b".repeat(64);
    let query = activation(&pkg, Some(&secret), ip, true, Some(id))?;
    for required in [
        "pooled.target()) IS NULL",
        "Unexpected workload role or membership",
        "orm_customer_id(text)",
        "rootcx_system.delivery_allowed(d.id)",
        "r.plan=d.plan",
        "r.executor=d.operator_id",
        "\"Title\"",
        "canonical row policy required",
        "GRANT INSERT",
        "GRANT UPDATE",
        "enabled=true",
    ] {
        assert!(query.contains(required), "{required}");
    }
    assert!(query.starts_with("BEGIN;") && query.ends_with("COMMIT;"));
    assert!(!query.contains("OR id=(SELECT pooled.target())"));
    pkg.workload.callbacks.push(Callback {
        method: "write".into(),
        entity: "issues".into(),
        field: "Title".into(),
    });
    assert!(activation(&pkg, Some(&secret), ip, true, Some(id)).is_err());
    let plain = activation(&pkg, Some(&secret), ip, false, None)?;
    assert!(plain.contains("OR id=(SELECT pooled.target())"));
    assert!(plain.contains("incompatible callback registration"));
    Ok(())
}
