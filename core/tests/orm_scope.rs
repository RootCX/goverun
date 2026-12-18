//! Exercise the reviewed column grants and mandatory RLS with a real, privileged
//! human and an ordinary .own holder, using only synthetic rows.
mod harness;

use harness::TestRuntime;
use reqwest::StatusCode;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

fn shop() -> Value {
    let id = json!({"name":"id","type":"integer","required":true,"default":"identity"});
    let customer = json!({"name":"customer_id","type":"integer","required":true});
    let order = json!({"name":"order_id","type":"integer","required":true});
    let product = json!({"name":"productId","type":"integer","required":true});
    json!({"version":2,"tables":{
        "customers":{"scope":"mapped","owner":"id","select":["email"],
            "columns":[{"name":"email","type":"text","required":true},id],
            "indexes":[{"unique":true,"columns":["email"]}]},
        "balances":{"scope":"mapped","owner":"id","select":["amount"],"protectedRead":true,
            "columns":[{"name":"amount","type":"integer","required":true},id]},
        "products":{"scope":"shared","select":["sku"],
            "columns":[id,{"name":"privateCost","type":"integer","required":false},{"name":"sku","type":"text","required":true}],
            "indexes":[{"unique":true,"columns":["sku"]}]},
        "orders":{"scope":"mapped","owner":"customer_id","select":["state"],
            "insert":["customer_id"],"update":["state"],
            "columns":[customer,id,{"name":"state","type":"enum","enumName":"OrderState",
                "enumValues":["open","paid"],"required":true,"default":"open"}],
            "references":[{"column":"customer_id","table":"customers"}]},
        "lines":{"scope":"parent","owner":"order_id","select":["productId"],
            "insert":["order_id","productId"],"columns":[id,order,product],
            "references":[{"column":"order_id","table":"orders"},{"column":"productId","table":"products"}]},
        "cart":{"scope":"mapped","owner":"customer_id","select":["order_id"],
            "insert":["customer_id","order_id"],"columns":[customer,id,order],
            "references":[{"column":"order_id","table":"orders"}]}
    }})
}

async fn as_user<'a>(pool: &'a PgPool, app: &str, user: Uuid) -> Transaction<'a, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "SELECT set_config('rootcx.app_id',$1,true),set_config('rootcx.user_id',$2,true),
        set_config('rootcx.actor_uid',$2,true),set_config('rootcx.is_delegated','0',true)",
    )
    .bind(app)
    .bind(user.to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("SET LOCAL ROLE rootcx_app_executor")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[tokio::test]
async fn shop_links_are_operator_owned_and_isolate_private_rows() {
    if std::env::var("GOVERUN_LOCAL_IMPORT").as_deref() != Ok("1")
        || std::env::var("ROOTCX_POOLED_INGRESS").as_deref() != Ok("1")
        || std::env::var("GOVERUN_DELIVERY").as_deref() == Ok("1")
    {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .env("ROOTCX_POOLED_INGRESS", "1")
                .env("GOVERUN_LOCAL_IMPORT", "1")
                .env_remove("GOVERUN_DELIVERY")
                .arg("--nocapture")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let rt = TestRuntime::boot().await;
    let pool = rt.pool();
    let app = format!("shop_{}", &Uuid::new_v4().simple().to_string()[..10]);
    let schema = format!("/api/v1/apps/{app}/development-schema");
    let seed = format!("/api/v1/apps/{app}/development-seed");
    let mapping = format!("/api/v1/apps/{app}/deployments/identities");
    let (status, result) = rt.post_json(&schema, &shop()).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let activate = || {
        sqlx::query_scalar::<_, String>(
            "UPDATE rootcx_system.orm_contracts c SET enabled=true
        FROM rootcx_system.orm_revisions r WHERE c.revision=r.id AND c.app_id=$1 RETURNING r.plan",
        )
        .bind(&app)
        .fetch_one(pool)
    };
    let plan = activate().await.unwrap();
    let paul: Uuid =
        sqlx::query_scalar("SELECT id FROM rootcx_system.users WHERE email='admin@test.local'")
            .fetch_one(pool)
            .await
            .unwrap();
    let token = rt.create_user("lou@example.invalid").await;
    let lou: Uuid =
        sqlx::query_scalar("SELECT id FROM rootcx_system.users WHERE email='lou@example.invalid'")
            .fetch_one(pool)
            .await
            .unwrap();
    let perms = [
        "invoke",
        "customers.read.own",
        "products.read",
        "orders.read.own",
        "orders.create.own",
        "lines.read.own",
        "lines.create.own",
    ]
    .map(|s| format!("app:{app}:{s}"));
    sqlx::query("INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES('shopper',$1)")
        .bind(perms.as_slice())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES($1,'shopper')")
        .bind(lou)
        .execute(pool)
        .await
        .unwrap();

    let blocked = json!({"table":"products","rows":[{"id":7,"sku":"pen"},{"id":8,"sku":"book","privateCost":99}]});
    assert_eq!(rt.post_json(&seed, &blocked).await.0, 400);
    for batch in [
        json!({"table":"customers","rows":[{"id":42,"email":"paul@example.invalid"},{"id":9,"email":"lou@example.invalid"}]}),
        json!({"table":"balances","rows":[{"id":42,"amount":315},{"id":9,"amount":47}]}),
        json!({"table":"products","rows":[{"id":7,"sku":"pen"}]}),
    ] {
        let (status, result) = rt.post_json(&seed, &batch).await;
        assert_eq!(status, 200, "{result}");
    }
    assert_eq!(
        rt.post_json(
            &seed,
            &json!({"table":"orders","rows":[{"customer_id":42}]})
        )
        .await
        .0,
        400
    );
    let link = |user: Uuid, id: &str, action: &str| json!({"plan":plan,"user":user,"action":action,"customerId":id});
    assert_eq!(
        rt.request_as(
            reqwest::Method::POST,
            &mapping,
            &token,
            Some(&link(lou, "42", "link"))
        )
        .await
        .0,
        403
    );
    let mut ids = Vec::new();
    for (user, id) in [(paul, 42), (lou, 9)] {
        let (status, result) = rt
            .post_json(&mapping, &link(user, &id.to_string(), "link"))
            .await;
        assert_eq!(status, 200, "{result}");
        let mut tx = as_user(pool, &app, user).await;
        let customer: i64 = sqlx::query_scalar("SELECT rootcx_system.orm_customer_id($1)")
            .bind(&app)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(customer, i64::from(id));
        let order: i32 = sqlx::query_scalar(&format!(
            "INSERT INTO {app}.orders(customer_id) VALUES($1) RETURNING id"
        ))
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        sqlx::query(&format!(
            "INSERT INTO {app}.lines(order_id,\"productId\") VALUES ($1,7)"
        ))
        .bind(order)
        .execute(&mut *tx)
        .await
        .unwrap();
        ids.push(order);
        tx.commit().await.unwrap();
    }
    assert_eq!(
        rt.post_json(&mapping, &link(lou, "42", "link")).await.0,
        409
    );
    for (user, id) in [(paul, 42), (lou, 9)] {
        let mut tx = as_user(pool, &app, user).await;
        let rows: Vec<(i32, String, String)> = sqlx::query_as(&format!(
            "SELECT c.id,o.state::text,p.sku
            FROM {app}.customers c JOIN {app}.orders o ON c.id=o.customer_id
            JOIN {app}.lines l ON l.order_id=o.id JOIN {app}.products p ON p.id=l.\"productId\""
        ))
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        assert_eq!(rows, [(id, "open".to_string(), "pen".to_string())]);
        for table in ["customers", "orders", "lines"] {
            let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {app}.{table}"))
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            assert_eq!(count, 1, "{table}");
        }
    }
    for (sql, code) in [
        (
            format!("INSERT INTO {app}.orders(customer_id) VALUES(9)"),
            "42501",
        ),
        (
            format!(
                "INSERT INTO {app}.lines(order_id,\"productId\") VALUES({},7)",
                ids[1]
            ),
            "42501",
        ),
        (format!("UPDATE {app}.orders SET customer_id=9"), "42501"),
        (format!("UPDATE {app}.products SET sku='changed'"), "42501"),
        (
            format!("SELECT \"privateCost\" FROM {app}.products"),
            "42501",
        ),
        (
            format!(
                "INSERT INTO {app}.cart(customer_id,order_id) VALUES(42,{})",
                ids[1]
            ),
            "23503",
        ),
        ("SELECT * FROM rootcx_system.orm_identities".into(), "42501"),
        (format!("SELECT amount FROM {app}.balances"), "42501"),
    ] {
        let mut tx = as_user(pool, &app, paul).await;
        let err = sqlx::query(&sql).execute(&mut *tx).await.expect_err(&sql);
        assert_eq!(
            err.as_database_error().unwrap().code().as_deref(),
            Some(code),
            "{sql} {err}"
        );
    }
    let mut tx = as_user(pool, &app, paul).await;
    sqlx::query("SET LOCAL ROLE goverun_protected_reader")
        .execute(&mut *tx)
        .await
        .unwrap();
    let amounts: Vec<i32> = sqlx::query_scalar(&format!("SELECT amount FROM {app}.balances"))
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    assert_eq!(amounts, [315]);
    tx.commit().await.unwrap();
    let redacted: i64 = sqlx::query_scalar("SELECT count(*) FROM rootcx_system.audit_log
        WHERE table_schema=$1 AND table_name='balances' AND record_id IS NOT NULL AND NOT new_record ? 'amount'")
        .bind(&app).fetch_one(pool).await.unwrap();
    assert_eq!(redacted, 2);

    // The connector may set arbitrary request-like strings, but cannot mint
    // the transaction-local binding. A valid binding dies on unlink too.
    sqlx::raw_sql(&format!("CREATE ROLE pool_{app} NOLOGIN;
        GRANT USAGE ON SCHEMA rootcx_system, pooled TO pool_{app};
        GRANT EXECUTE ON FUNCTION rootcx_system.orm_customer_id(text),pooled.bind(text) TO pool_{app};
        INSERT INTO pooled.workloads SELECT id,'127.0.0.1'::inet FROM rootcx_system.app_installations WHERE app_id='{app}' AND active;"))
        .execute(pool).await.unwrap();
    let ticket = Uuid::new_v4().to_string();
    sqlx::query("WITH r AS (INSERT INTO pooled.requests(digest,installation,subject,trace,expires)
        SELECT sha256(convert_to($1,'UTF8')),installation,$2,gen_random_uuid(),now()+interval '60 seconds'
        FROM pooled.workloads RETURNING installation,trace,subject)
        INSERT INTO pooled.http_audit(trace,verb,route,actor,installation,source_app)
        SELECT trace,'GET','test',subject,installation,$3 FROM r")
        .bind(&ticket).bind(paul).bind(&app).execute(pool).await.unwrap();
    let mut bound = pool.begin().await.unwrap();
    sqlx::raw_sql(&format!(
        "SET LOCAL SESSION AUTHORIZATION pool_{app};
        SET LOCAL rootcx.app_id='{app}'; SET LOCAL rootcx.user_id='{paul}';"
    ))
    .execute(&mut *bound)
    .await
    .unwrap();
    let sql = format!("SELECT rootcx_system.orm_customer_id('{app}')");
    let lookup = || sqlx::query_scalar::<_, Option<i64>>(&sql);
    assert_eq!(lookup().fetch_one(&mut *bound).await.unwrap(), None);
    sqlx::query("SELECT pooled.bind($1)")
        .bind(ticket)
        .execute(&mut *bound)
        .await
        .unwrap();
    assert_eq!(lookup().fetch_one(&mut *bound).await.unwrap(), Some(42));
    assert_eq!(
        rt.post_json(&mapping, &link(paul, "42", "unlink")).await.0,
        200
    );
    assert_eq!(lookup().fetch_one(&mut *bound).await.unwrap(), None);
    assert!(bound.commit().await.is_err());
    let mut tx = as_user(pool, &app, paul).await;
    let empty: bool = sqlx::query_scalar(&format!(
        "SELECT NOT EXISTS(SELECT FROM {app}.orders)
        AND NOT EXISTS(SELECT FROM {app}.lines) AND EXISTS(SELECT FROM {app}.products)"
    ))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert!(empty);
    tx.commit().await.unwrap();
    let (status, result) = rt.post_json(&schema, &shop()).await;
    assert_eq!(status, 200, "{result}");
    sqlx::query(&format!(
        "ALTER TYPE {app}.\"OrderState\" ADD VALUE 'drift'"
    ))
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(rt.post_json(&schema, &shop()).await.0, 400);
    rt.shutdown().await;
}
