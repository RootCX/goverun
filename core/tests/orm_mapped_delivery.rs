//! Reviewed v2 imports resolve each writable row through the identity directory.
mod harness;

use harness::TestRuntime;
use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

async fn participant(rt: &TestRuntime, app: &str, role: &str, grants: &[&str]) -> (String, Uuid) {
    let email = format!("{role}@example.invalid");
    let token = rt.create_user(&email).await;
    let mut permissions = vec![format!("app:{app}:invoke")];
    permissions.extend(grants.iter().map(|g| format!("admin:workloads.{g}:{app}")));
    let id = sqlx::query_scalar(
        "WITH r AS (INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES($1,$2) RETURNING name)
         INSERT INTO rootcx_system.rbac_assignments(user_id,role)
         SELECT id,r.name FROM rootcx_system.users,r WHERE email=$3 RETURNING user_id",
    )
    .bind(role).bind(permissions).bind(email).fetch_one(rt.pool()).await.unwrap();
    (token, id)
}

async fn deploy(
    rt: &TestRuntime,
    app: &str,
    author: &str,
    reviewer: &str,
    batch: &Value,
) -> (String, Value) {
    let id = json!({"name":"id","type":"integer","required":true,"default":"identity"});
    let checksum = hex::encode(Sha256::digest(serde_json::to_vec(batch).unwrap()));
    let contract = json!({"version":2, "tables":{
        "products":{"scope":"shared","select":["sku"],
            "columns":[id,{"name":"sku","type":"text","required":true}]},
        "orders":{"scope":"mapped","owner":"customer_id","select":["product_id"],
            "insert":["customer_id","product_id"],
            "columns":[{"name":"customer_id","type":"integer","required":true},id,
                       {"name":"product_id","type":"integer","required":true}],
            "references":[{"column":"product_id","table":"products"}]}
    }, "adoption":{"table":batch["table"],"sha256":checksum,"rows":batch["rows"].as_array().unwrap().len()}});
    let digest = format!("sha256:{}", "a".repeat(64));
    let input = json!({"digest":digest,"requestId":Uuid::new_v4(),"contract":contract});
    let url = format!("/api/v1/apps/{app}/deployments");
    let (status, proposal) = rt
        .request_as(Method::POST, &url, author, Some(&input))
        .await;
    assert_eq!(status, 202, "{proposal}");
    let revision = proposal["id"].as_str().unwrap();
    let release = format!("{url}/{revision}");
    let decision = json!({"plan":proposal["plan"],"approve":true});
    let (status, reply) = rt
        .request_as(
            Method::POST,
            &format!("{release}/review"),
            reviewer,
            Some(&decision),
        )
        .await;
    assert_eq!(status, 200, "{reply}");

    // Simulate only the operator's rollout state transitions.
    sqlx::query("UPDATE rootcx_system.oci_deployments SET state='applying' WHERE id=$1::uuid")
        .bind(revision)
        .execute(rt.pool())
        .await
        .unwrap();
    let (status, reply) = rt
        .post_json(&format!("{release}/apply"), &json!({"digest":digest}))
        .await;
    assert_eq!(status, 200, "{reply}");
    sqlx::query("WITH d AS (UPDATE rootcx_system.oci_deployments SET state='deployed' WHERE id=$1::uuid RETURNING id)
        UPDATE rootcx_system.orm_contracts SET enabled=true FROM d WHERE revision=d.id")
        .bind(revision).execute(rt.pool()).await.unwrap();
    (format!("{release}/import"), proposal["plan"].clone())
}

#[tokio::test]
async fn mapped_import_requires_independent_links_and_commits_once() {
    if std::env::var("GOVERUN_DELIVERY").as_deref() != Ok("1")
        || std::env::var("ROOTCX_POOLED_INGRESS").as_deref() != Ok("1")
    {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .env("GOVERUN_DELIVERY", "1")
                .env("ROOTCX_POOLED_INGRESS", "1")
                .arg("--nocapture")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let rt = TestRuntime::boot().await;
    let app = format!("shop_{}", &Uuid::new_v4().simple().to_string()[..10]);
    let (author, lea) =
        participant(&rt, &app, "developer", &["deploy", "import", "identities"]).await;
    let (reviewer, lou) = participant(&rt, &app, "reviewer", &["approve", "import"]).await;
    let operator: Uuid =
        sqlx::query_scalar("SELECT id FROM rootcx_system.users WHERE email='admin@test.local'")
            .fetch_one(rt.pool())
            .await
            .unwrap();

    let catalog = json!({"table":"products","rows":[{"id":7,"sku":"pen"}]});
    let (import, previous) = deploy(&rt, &app, &author, &reviewer, &catalog).await;
    let (status, report) = rt.post_json(&import, &catalog).await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["imported"], 1);

    let orders = json!({"table":"orders","rows":[
        {"customer_id":42,"product_id":7},{"customer_id":9,"product_id":7}
    ]});
    let (import, plan) = deploy(&rt, &app, &author, &reviewer, &orders).await;
    let identities = format!("/api/v1/apps/{app}/deployments/identities");
    let link = |user: Uuid, customer: &str| json!({"plan":plan,"user":user,"action":"link","customerId":customer});
    let mut stale = link(lea, "42");
    stale["plan"] = previous;
    assert_eq!(rt.post_json(&identities, &stale).await.0, 403);
    assert_eq!(
        rt.post_json(&identities, &link(operator, "42")).await.0,
        403
    );
    for token in [&author, &reviewer] {
        assert_eq!(
            rt.request_as(Method::POST, &identities, token, Some(&link(lou, "9")))
                .await
                .0,
            403
        );
        assert_eq!(
            rt.request_as(Method::POST, &import, token, Some(&orders))
                .await
                .0,
            409
        );
    }
    // Both failures occur on the second row. The importer cannot lend that
    // customer either the first customer's or the operator's create permission.
    let grant_create = async |role: &str| {
        sqlx::query("UPDATE rootcx_system.rbac_roles SET permissions=array_append(permissions,$1) WHERE name=$2")
            .bind(format!("app:{app}:orders.create.own")).bind(role).execute(rt.pool()).await.unwrap();
    };
    grant_create("developer").await;
    for (request, reason) in [
        (link(lea, "42"), "no active identity link"),
        (link(lou, "9"), "row refused by policy"),
    ] {
        assert_eq!(rt.post_json(&identities, &request).await.0, 200);
        let (status, error) = rt.post_json(&import, &orders).await;
        assert_eq!(status, 400, "{error}");
        assert!(error["error"].as_str().unwrap().contains(reason), "{error}");
        let rolled_back: bool = sqlx::query_scalar(&format!(
            "SELECT NOT EXISTS(SELECT FROM {app}.orders)
                AND NOT EXISTS(SELECT FROM rootcx_system.audit_log WHERE table_schema=$1 AND table_name='orders')
                AND (SELECT count(*) FROM rootcx_system.orm_imports WHERE app_id=$1)=1"))
            .bind(&app).fetch_one(rt.pool()).await.unwrap();
        assert!(rolled_back);
    }

    grant_create("reviewer").await;
    let (status, report) = rt.post_json(&import, &orders).await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["imported"], 2);
    assert_eq!(rt.post_json(&import, &orders).await.0, 409);
    let (next, _) = deploy(&rt, &app, &author, &reviewer, &orders).await;
    assert_eq!(rt.post_json(&next, &orders).await.0, 409);
    let rows: Vec<(i32, String)> = sqlx::query_as(&format!(
        "SELECT customer_id,sku FROM {app}.orders o
         JOIN {app}.products p ON p.id=o.product_id ORDER BY customer_id"
    ))
    .fetch_all(rt.pool())
    .await
    .unwrap();
    assert_eq!(rows, [(9, "pen".into()), (42, "pen".into())]);
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM rootcx_system.audit_log WHERE table_schema=$1 AND table_name='orders'
         AND actor_uid=$2 AND trigger_ref=$3",
    )
    .bind(&app)
    .bind(operator)
    .bind(report["trace"].as_str().unwrap())
    .fetch_one(rt.pool())
    .await
    .unwrap();
    assert_eq!(audited, 2);
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM rootcx_system.governance_evidence e
         JOIN rootcx_system.orm_identities m ON m.user_id=e.subject AND m.app_id=e.app_id
         WHERE e.kind='write' AND e.app_id=$1 AND e.actor=$2 AND e.trace::text=$3
           AND e.delegator IS NULL AND e.authority->'subject'->>'id'=e.subject::text
           AND (e.authority->>'customer_id')::bigint=m.customer_id",
    )
    .bind(&app)
    .bind(operator)
    .bind(report["trace"].as_str().unwrap())
    .fetch_one(rt.pool())
    .await
    .unwrap();
    assert_eq!(linked, 2);
    rt.shutdown().await;
}
