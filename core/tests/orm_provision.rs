//! A ticket may create a fresh private profile, never claim an existing one.
mod harness;

use futures::future::join_all;
use harness::TestRuntime;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

// Boot only this test in the required mode. Both cases use the same test binary.
fn in_mode(mode: &str) -> bool {
    let active = |key| std::env::var(key).as_deref() == Ok("1");
    if active("ROOTCX_POOLED_INGRESS")
        && active(mode)
        && active("GOVERUN_DELIVERY") == (mode == "GOVERUN_DELIVERY")
    {
        return true;
    }
    let test = std::thread::current();
    assert!(
        std::process::Command::new(std::env::current_exe().unwrap())
            .env("ROOTCX_POOLED_INGRESS", "1")
            .env_remove("GOVERUN_LOCAL_IMPORT")
            .env_remove("GOVERUN_DELIVERY")
            .env(mode, "1")
            .args(["--exact", test.name().unwrap(), "--nocapture"])
            .status()
            .unwrap()
            .success()
    );
    false
}

fn shop() -> Value {
    let id = json!({"name":"id","type":"integer","required":true,"default":"identity"});
    json!({"version":2,"tables":{
        "customers":{"scope":"mapped","owner":"id","select":["email","full_name"],
            "importOnly":["password_hash","created_at"],
            "provision":{"email":"email","full_name":"displayName","password_hash":"disabled","created_at":"now"},
            "columns":[{"name":"created_at","type":"timestamp with time zone","required":true},
                       {"name":"email","type":"text","required":true},
                       {"name":"full_name","type":"text","required":true},id,
                       {"name":"password_hash","type":"text","required":true}],
            "indexes":[{"unique":true,"columns":["email"]}]},
        "orders":{"scope":"mapped","owner":"customer_id","insert":["customer_id"],
            "columns":[{"name":"customer_id","type":"integer","required":true},id],
            "references":[{"column":"customer_id","table":"customers"}]}
    }})
}

async fn activate(pool: &PgPool, app: &str) -> String {
    sqlx::query_scalar(
        "WITH active AS (INSERT INTO pooled.workloads
            SELECT id,'127.0.0.1'::inet FROM rootcx_system.app_installations WHERE app_id=$1 AND active)
         UPDATE rootcx_system.orm_contracts c SET enabled=true
         FROM rootcx_system.orm_revisions r WHERE c.app_id=$1 AND c.revision=r.id RETURNING r.plan",
    )
    .bind(app)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn employee(pool: &PgPool, email: &str) -> Uuid {
    sqlx::query_scalar(
        "WITH person AS (INSERT INTO rootcx_system.users(email,display_name) VALUES($1,$2) RETURNING id)
         INSERT INTO rootcx_system.rbac_assignments(user_id,role) SELECT id,'shopper' FROM person
         RETURNING user_id",
    )
    .bind(email)
    .bind("Zoë O'Brien")
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn ticket(pool: &PgPool, app: &str, user: Uuid) -> Result<(Uuid, Option<i64>), sqlx::Error> {
    let trace = Uuid::new_v4();
    sqlx::query_as(
        "WITH request AS (INSERT INTO pooled.http_audit(trace,verb,route,actor,installation,source_app)
           SELECT $1,'GET','test',$2,id,app_id FROM rootcx_system.app_installations WHERE app_id=$3 AND active
           RETURNING installation,actor,trace)
         INSERT INTO pooled.requests(digest,installation,subject,trace,expires)
         SELECT sha256(convert_to(trace::text,'UTF8')),installation,actor,trace,now()+interval '60 seconds'
         FROM request RETURNING trace,customer_id",
    )
    .bind(trace)
    .bind(user)
    .bind(app)
    .fetch_one(pool)
    .await
}

async fn bind(pool: &PgPool, app: &str, ticket: Uuid) -> Transaction<'static, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(&format!("SET LOCAL SESSION AUTHORIZATION pool_{app}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT pooled.bind($1)")
        .bind(ticket.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn ids(tx: &mut PgConnection, query: &str) -> Vec<i64> {
    sqlx::query_scalar(query).fetch_all(tx).await.unwrap()
}

async fn ineligible_principals(pool: &PgPool, app: &str) {
    let user = employee(pool, "excluded@example.invalid").await;
    let expired = sqlx::query(
        "INSERT INTO pooled.requests(digest,installation,subject,trace,expires)
        SELECT sha256('expired'),installation,$1,gen_random_uuid(),now()-interval '1 second'
        FROM pooled.workloads",
    )
    .bind(user)
    .execute(pool)
    .await
    .unwrap_err();
    assert_eq!(
        expired.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );
    for change in [
        "UPDATE rootcx_system.rbac_assignments SET role='invoke_only' WHERE user_id=$1",
        "UPDATE rootcx_system.rbac_assignments SET role='profile_only' WHERE user_id=$1",
        "WITH reset AS (UPDATE rootcx_system.rbac_assignments SET role='shopper' WHERE user_id=$1)
            UPDATE rootcx_system.users SET kind='agent' WHERE id=$1",
        "UPDATE rootcx_system.users SET kind='service' WHERE id=$1",
        "UPDATE rootcx_system.users SET kind='human',is_system=true WHERE id=$1",
        "UPDATE rootcx_system.users SET is_system=false,disabled_at=now() WHERE id=$1",
        "WITH person AS (UPDATE rootcx_system.users SET disabled_at=NULL WHERE id=$1 RETURNING id)
            INSERT INTO rootcx_system.public_execution_principals(installation_id,user_id)
            SELECT w.installation,p.id FROM person p,pooled.workloads w",
        "WITH reset AS (DELETE FROM rootcx_system.public_execution_principals WHERE user_id=$1)
            DELETE FROM rootcx_system.rbac_assignments WHERE user_id=$1",
    ] {
        sqlx::query(change).bind(user).execute(pool).await.unwrap();
        assert_eq!(ticket(pool, app, user).await.unwrap().1, None, "{change}");
        let clean: bool = sqlx::query_scalar(&format!(
            "SELECT NOT EXISTS(SELECT FROM {app}.customers)
            AND NOT EXISTS(SELECT FROM rootcx_system.orm_identities WHERE app_id=$1)"
        ))
        .bind(app)
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(clean, "{change}");
    }
}

#[tokio::test]
async fn a_first_request_can_only_allocate_a_new_private_profile() {
    if !in_mode("GOVERUN_LOCAL_IMPORT") {
        return;
    }
    let rt = TestRuntime::boot().await;
    let pool = rt.pool();
    let app = format!("shop_{}", &Uuid::new_v4().simple().to_string()[..10]);
    let schema = format!("/api/v1/apps/{app}/development-schema");
    let identities = format!("/api/v1/apps/{app}/deployments/identities");
    let (status, result) = rt.post_json(&schema, &shop()).await;
    assert_eq!(status, 200, "{result}");
    let profile = result["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["entity"] == "customers")
        .unwrap();
    assert_eq!(
        profile["provision"],
        shop()["tables"]["customers"]["provision"]
    );
    let plan = activate(pool, &app).await;
    sqlx::raw_sql(&format!(
        "CREATE ROLE pool_{app} NOLOGIN;
         GRANT USAGE ON SCHEMA pooled,rootcx_system,{app} TO pool_{app};
         GRANT EXECUTE ON FUNCTION pooled.bind(text),pooled.live(),rootcx_system.orm_customer_id(text),
            rootcx_system.orm_enabled(text),rootcx_system.check_access(text),rootcx_system.check_cross_app_access(text),
            rootcx_system.check_publication_access(text),rootcx_system.check_approved_action_access(text) TO pool_{app};
         GRANT SELECT(id,email,full_name) ON {app}.customers TO pool_{app};
         GRANT SELECT(id,customer_id), INSERT(customer_id) ON {app}.orders TO pool_{app};
         INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES
            ('invoke_only',ARRAY['app:{app}:invoke']),
            ('profile_only',ARRAY['app:{app}:customers.read.own']),
            ('shopper',
            ARRAY['app:{app}:invoke','app:{app}:customers.read.own','app:{app}:orders.read.own','app:{app}:orders.create.own']);"
    )).execute(pool).await.unwrap();
    let seed = json!({"table":"customers","rows":[{"id":42,"email":"a@example.invalid",
        "full_name":"Impostor","password_hash":"!","created_at":"2020-01-01T00:00:00Z"}]});
    assert!(
        rt.post_json(&format!("/api/v1/apps/{app}/development-seed"), &seed)
            .await
            .0
            .is_client_error()
    );
    ineligible_principals(pool, &app).await;

    let a = employee(pool, "a@example.invalid").await;
    let b = employee(pool, "b@example.invalid").await;
    let link = |plan: &str, user: Uuid, customer: i64, action: &str| json!({"user":user,"customerId":customer.to_string(),"action":action,"plan":plan});
    assert!(
        rt.post_json(&identities, &link(&plan, a, 42, "link"))
            .await
            .0
            .is_client_error()
    );
    let issued = join_all((0..8).map(|_| ticket(pool, &app, a))).await;
    let (first, owner) = *issued[0].as_ref().unwrap();
    let owner = owner.unwrap();
    for result in issued {
        assert_eq!(result.unwrap().1, Some(owner));
    }
    let profiles: Vec<(i64, String, String, String, bool)> = sqlx::query_as(&format!(
        "SELECT id::bigint,email,full_name,password_hash,created_at<=now() FROM {app}.customers"
    ))
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        profiles,
        [(
            owner,
            "a@example.invalid".into(),
            "Zoë O'Brien".into(),
            "!".into(),
            true
        )]
    );
    let evidence: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM rootcx_system.audit_log a
         JOIN pooled.requests r ON r.trace::text=a.trigger_ref
         JOIN rootcx_system.governance_evidence e ON e.trace=r.trace AND e.kind='identity'
         JOIN rootcx_system.governance_evidence w ON w.trace=r.trace AND w.kind='write'
         WHERE a.table_schema=$1 AND a.table_name='customers' AND a.actor_uid=$2
           AND NOT a.new_record ? 'password_hash' AND a.record_id=r.customer_id::text
           AND e.app_id=$1 AND e.actor=$2 AND w.subject=$2 AND e.revision=r.revision AND w.revision=r.revision")
        .bind(&app).bind(a).fetch_one(pool).await.unwrap();
    assert_eq!(evidence, 1);

    let (second, other) = ticket(pool, &app, b).await.unwrap();
    let other = other.unwrap();
    assert_ne!(other, owner);
    let visible = format!("SELECT id::bigint FROM {app}.customers");
    let orders = format!("SELECT customer_id::bigint FROM {app}.orders");
    let create =
        format!("INSERT INTO {app}.orders(customer_id) VALUES(rootcx_system.orm_customer_id($1))");
    for (token, expected) in [(first, owner), (second, other)] {
        let mut tx = bind(pool, &app, token).await;
        assert_eq!(ids(&mut tx, &visible).await, [expected]);
        sqlx::query(&create)
            .bind(&app)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(ids(&mut tx, &orders).await, [expected]);
        tx.commit().await.unwrap();
    }
    let mut tx = bind(pool, &app, ticket(pool, &app, b).await.unwrap().0).await;
    sqlx::query("DELETE FROM rootcx_system.rbac_assignments WHERE user_id=$1")
        .bind(b)
        .execute(pool)
        .await
        .unwrap();
    assert!(ids(&mut tx, &visible).await.is_empty());
    assert!(tx.commit().await.is_err());
    sqlx::query("INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES($1,'shopper')")
        .bind(b)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(ticket(pool, &app, b).await.unwrap().1, Some(other));

    let mut tx = bind(pool, &app, ticket(pool, &app, a).await.unwrap().0).await;
    assert_eq!(
        rt.post_json(&identities, &link(&plan, a, owner, "unlink"))
            .await
            .0,
        200
    );
    assert!(ids(&mut tx, &orders).await.is_empty());
    assert!(tx.commit().await.is_err());
    assert!(
        rt.post_json(&identities, &link(&plan, a, 42, "link"))
            .await
            .0
            .is_client_error()
    );
    // A failed attempt to restore the exact pair must leave the hold intact.
    sqlx::query("UPDATE rootcx_system.users SET disabled_at=now() WHERE id=$1")
        .bind(a)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        rt.post_json(&identities, &link(&plan, a, owner, "link"))
            .await
            .0,
        409
    );
    // A changed email lets a mistaken recreation evade the unique profile index.
    sqlx::query(
        "UPDATE rootcx_system.users SET email='new@example.invalid',disabled_at=NULL WHERE id=$1",
    )
    .bind(a)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(ticket(pool, &app, a).await.unwrap().1, None);
    let (status, result) = rt.post_json(&schema, &shop()).await;
    assert_eq!(status, 200, "{result}");
    let next = activate(pool, &app).await;
    let (unlinked, customer) = ticket(pool, &app, a).await.unwrap();
    assert_eq!(customer, None);
    let mut tx = bind(pool, &app, unlinked).await;
    assert!(ids(&mut tx, &orders).await.is_empty());
    tx.commit().await.unwrap();
    assert_eq!(ticket(pool, &app, b).await.unwrap().1, Some(other));
    let replacement = employee(pool, "a@example.invalid").await;
    assert!(
        rt.post_json(&identities, &link(&next, replacement, owner, "link"))
            .await
            .0
            .is_client_error()
    );
    let failure = ticket(pool, &app, replacement).await.unwrap_err();
    let failure = failure.as_database_error().unwrap();
    assert_eq!(failure.code().as_deref(), Some("42501"));
    assert!(!failure.message().contains("a@example.invalid"));
    let preserved: bool = sqlx::query_scalar(&format!(
        "SELECT (SELECT count(*) FROM {app}.customers)=2
          AND EXISTS(SELECT FROM {app}.customers WHERE id=$1 AND email='a@example.invalid')
          AND EXISTS(SELECT FROM {app}.orders WHERE customer_id=$1)
          AND NOT EXISTS(SELECT FROM rootcx_system.orm_identities WHERE app_id=$2 AND user_id IN ($3,$4))"))
        .bind(owner).bind(&app).bind(a).bind(replacement).fetch_one(pool).await.unwrap();
    assert!(preserved);
    assert_eq!(
        rt.post_json(&identities, &link(&plan, a, owner, "link"))
            .await
            .0,
        403
    );
    assert_eq!(
        rt.post_json(&identities, &link(&next, a, owner, "link"))
            .await
            .0,
        200
    );
    let (restored, customer) = ticket(pool, &app, a).await.unwrap();
    assert_eq!(customer, Some(owner));
    let mut tx = bind(pool, &app, restored).await;
    assert_eq!(ids(&mut tx, &orders).await, [owner]);
    tx.commit().await.unwrap();
    parallel_first_visits(pool, &app).await;
    rt.shutdown().await;
}

async fn parallel_first_visits(pool: &PgPool, app: &str) {
    sqlx::query(
        "INSERT INTO rootcx_system.rbac_roles(name,permissions)
        VALUES ('jit_reader',ARRAY[$1::text,$2::text,$3::text])",
    )
    .bind(format!("app:{app}:invoke"))
    .bind(format!("app:{app}:customers.read.own"))
    .bind(format!("app:{app}:orders.read.own"))
    .execute(pool)
    .await
    .unwrap();
    let people: Vec<(Uuid, String)> = sqlx::query_as(
        "WITH people AS (INSERT INTO rootcx_system.users(email)
          SELECT n||'@visits.invalid' FROM generate_series(1,200) n RETURNING id,email)
         INSERT INTO rootcx_system.rbac_assignments(user_id,role)
          SELECT id,CASE WHEN split_part(email,'@',1)::int<=100 THEN 'jit_reader' ELSE 'shopper' END
          FROM people RETURNING user_id,role",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(people.len(), 200);
    let profiles = join_all(people.into_iter().map(|(person, role)| async move {
        let (first, owner) = ticket(pool, app, person).await.unwrap();
        let id = owner.unwrap();
        let mut tx = bind(pool, app, first).await;
        assert_eq!(
            ids(&mut tx, &format!("SELECT id::bigint FROM {app}.customers")).await,
            [id]
        );
        let result = sqlx::query(&format!("INSERT INTO {app}.orders(customer_id) VALUES($1)"))
            .bind(id)
            .execute(&mut *tx)
            .await;
        if role == "jit_reader" {
            assert_eq!(
                result
                    .unwrap_err()
                    .as_database_error()
                    .unwrap()
                    .code()
                    .as_deref(),
                Some("42501")
            );
            tx.rollback().await.unwrap();
        } else {
            result.unwrap();
            tx.commit().await.unwrap();
        }
        let (again, existing) = ticket(pool, app, person).await.unwrap();
        assert_eq!(existing, Some(id));
        let mut tx = bind(pool, app, again).await;
        let rows = ids(
            &mut tx,
            &format!("SELECT customer_id::bigint FROM {app}.orders"),
        )
        .await;
        if role == "jit_reader" {
            assert!(rows.is_empty());
        } else {
            assert_eq!(rows, [id]);
        }
        tx.commit().await.unwrap();
        id
    }))
    .await;
    assert_eq!(
        profiles
            .into_iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        200
    );
}

#[tokio::test]
async fn provisioning_requires_independent_identity_authority_at_review_and_apply() {
    if !in_mode("GOVERUN_DELIVERY") {
        return;
    }
    let rt = TestRuntime::boot().await;
    let pool = rt.pool();
    let app = format!("shop_{}", &Uuid::new_v4().simple().to_string()[..10]);
    let releases = format!("/api/v1/apps/{app}/deployments");
    let author = rt.create_user("author@example.invalid").await;
    let reviewer = rt.create_user("reviewer@example.invalid").await;
    sqlx::raw_sql(&format!(
        "INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES
            ('author',ARRAY['admin:workloads.deploy:{app}','admin:workloads.approve:{app}','admin:workloads.identities:{app}']),
            ('reviewer',ARRAY['admin:workloads.approve:{app}','admin:workloads.identities:elsewhere']);
         INSERT INTO rootcx_system.rbac_assignments(user_id,role)
            SELECT id,split_part(email,'@',1) FROM rootcx_system.users
            WHERE email IN ('author@example.invalid','reviewer@example.invalid');"
    )).execute(pool).await.unwrap();
    let digest = format!("sha256:{}", "a".repeat(64));
    let proposal = json!({"requestId":Uuid::new_v4(),"digest":digest,"contract":shop()});
    for table in ["customers", "orders"] {
        let mut with_rows = proposal.clone();
        with_rows["contract"]["adoption"] = json!({"table":table,"rows":1,"sha256":"a".repeat(64)});
        let (status, reply) = rt
            .request_as(Method::POST, &releases, &author, Some(&with_rows))
            .await;
        assert_eq!(status, 400, "{table}: {reply}");
    }
    let (status, reply) = rt
        .request_as(Method::POST, &releases, &author, Some(&proposal))
        .await;
    assert_eq!(status, 202, "{reply}");
    let id = reply["id"].as_str().unwrap();
    let review = format!("{releases}/{id}/review");
    let apply = format!("{releases}/{id}/apply");
    let decision = json!({"plan":reply["plan"],"approve":true});
    let release = json!({"digest":digest});
    let (status, report) = rt.request_as(Method::GET, &review, &reviewer, None).await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["plan"], reply["plan"]);
    assert_eq!(
        report["proposed"]["tables"]["customers"]["provision"],
        shop()["tables"]["customers"]["provision"]
    );
    for (who, token) in [
        ("author", &author),
        ("reviewer without identity authority", &reviewer),
    ] {
        let (status, reply) = rt
            .request_as(Method::POST, &review, token, Some(&decision))
            .await;
        assert_eq!(status, 409, "{who}: {reply}");
    }

    let authority = format!("admin:workloads.identities:{app}");
    let grant = || {
        sqlx::query(
            "UPDATE rootcx_system.rbac_roles SET permissions=array_append(permissions,$1)
        WHERE name='reviewer'",
        )
        .bind(&authority)
        .execute(pool)
    };
    grant().await.unwrap();
    let (status, reply) = rt
        .request_as(Method::POST, &review, &reviewer, Some(&decision))
        .await;
    assert_eq!(status, 200, "{reply}");
    sqlx::query("UPDATE rootcx_system.oci_deployments SET state='applying' WHERE id=$1::uuid")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE rootcx_system.rbac_roles SET permissions=array_remove(permissions,$1)
        WHERE name='reviewer'",
    )
    .bind(&authority)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(rt.post_json(&apply, &release).await.0, 403);
    let installed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM rootcx_system.orm_contracts WHERE app_id=$1)",
    )
    .bind(&app)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!installed);
    grant().await.unwrap();
    let (status, reply) = rt.post_json(&apply, &release).await;
    assert_eq!(status, 200, "{reply}");
    rt.shutdown().await;
}
