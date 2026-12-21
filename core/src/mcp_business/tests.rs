use super::*;
use crate::{
    auth::identity::Identity,
    governance::{authority, row_access},
    mcp_oauth::test_grant,
};

const RULES: &str = r#"[
    {"policy":"pilot","operation":"expenses","appId":"mcp_expenses","entity":"expense",
     "fields":["amount"],"createFields":["amount"]},
    {"policy":"pilot","operation":"reimbursement","appId":"mcp_expenses","entity":"reimbursement",
     "fields":["amount"],"createFields":["amount"],"approvalRequired":true}
]"#;

#[test]
fn rejects_ambiguous_destinations_and_unapproved_shapes() {
    let rules = policy::parse(RULES).unwrap();
    let config: Value = serde_json::from_str(RULES).unwrap();
    for (field, value) in [
        ("appId", json!("rootcx_system")),
        ("entity", json!("expense;")),
        ("fields", json!(["amount", "amount"])),
        ("maxRows", json!(0)),
        ("maxRows", json!(1001)),
        ("maxRows", Value::Null),
        ("createFields", json!(["id"])),
        ("sql", json!("SELECT 1")),
        ("operation", json!("expenses")),
        ("entity", json!("expense")),
    ] {
        let mut bad = config.clone();
        bad[1][field] = value;
        assert!(policy::parse(&bad.to_string()).is_err(), "{field}");
    }
    let entity = serde_json::from_value(json!({
        "entityName":"expense","fields":[
            {"name":"owner_id","type":"uuid","owner":true},
            {"name":"amount","type":"decimal","precision":12,"scale":2},
            {"name":"memo","type":"text"},{"name":"receipt","type":"text","sensitive":true},
            {"name":"document","type":"json"}
        ]
    }))
    .unwrap();
    let rule = &rules[0];
    assert!(rule.contract(&entity).is_ok());
    for name in ["owner_id", "receipt", "document", "unknown"] {
        let mut bad = policy::parse(RULES).unwrap();
        bad[0].fields.push(name.into());
        assert!(bad[0].contract(&entity).is_err());
    }
    for bad in [
        json!({"amount":"1.001"}),
        json!({"amount":"1e9999"}),
        json!({"amount":42}),
        json!({"amount":"42","owner_id":"spoof"}),
        json!({"amount":null}),
        json!({}),
    ] {
        assert!(
            rule.check_values(&entity, bad.as_object().unwrap())
                .is_err()
        );
    }
    assert!(
        serde_json::from_value::<ListOwnInput>(json!({"operation":"expenses","userId":"someone"}))
            .is_err()
    );
    assert!(
        serde_json::from_value::<ListOwnInput>(json!({"operation":"expenses","maxRows":1}))
            .is_err()
    );
    assert!(serde_json::from_value::<CreateOwnInput>(json!({
        "operation":"expenses","requestId":Uuid::new_v4(),"values":{"amount":"42"},"approve":true
    })).is_err());
    let schema = serde_json::to_value(schemars::schema_for!(CreateOwnInput)).unwrap();
    assert_eq!(schema["properties"]["values"]["type"], "object");
    assert_eq!(schema["additionalProperties"], false);
}

fn request(name: &str, amount: &str) -> CreateOwnInput {
    CreateOwnInput {
        operation: name.into(),
        request_id: Uuid::new_v4(),
        values: Map::from_iter([("amount".into(), json!(amount))]),
    }
}

fn approve(grant: &Grant, req: &CreateOwnInput) -> Decision {
    Decision {
        mandate_id: grant.id,
        request_id: req.request_id,
        operation: req.operation.clone(),
        values: req.values.clone(),
        approve: true,
    }
}

struct Fixture {
    pool: PgPool,
    app: String,
    rules: Vec<Operation>,
    lea: Grant,
    paul: Grant,
    sarah: ExpiringIdentity,
}

async fn fixture() -> Fixture {
    let pool = crate::extensions::test_db::pool().await;
    let app = format!("test_{}", Uuid::new_v4().simple());
    let mut setup = include_str!("fixture.sql")
        .replace("mcp_expenses", &app)
        .replace("@example.test", &format!("@{app}.test"));
    let [lea, paul, sarah] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    for (index, id) in [lea, paul, sarah].iter().enumerate() {
        setup = setup.replace(
            &format!("10000000-0000-4000-8000-00000000000{}", index + 1),
            &id.to_string(),
        );
    }
    sqlx::raw_sql(&setup).execute(&pool).await.unwrap();
    row_access::govern_schema_tables(&pool, Some(&app))
        .await
        .unwrap();
    let session_id = sqlx::query_scalar(
        "INSERT INTO rootcx_system.sessions(id,user_id,expires_at)
         VALUES(gen_random_uuid(),$1,now()+interval '10 minutes') RETURNING id",
    )
    .bind(sarah)
    .fetch_one(&pool)
    .await
    .unwrap();
    let rules = policy::parse(&RULES.replace("mcp_expenses", &app)).unwrap();
    let lea = test_grant(&pool, lea, "pilot").await;
    let paul = test_grant(&pool, paul, "pilot").await;
    let sarah = ExpiringIdentity {
        identity: Identity {
            user_id: sarah,
            email: String::new(),
        },
        session_id: Some(session_id),
        expires_at: chrono::Utc::now().timestamp() + 600,
    };
    Fixture {
        pool,
        app,
        rules,
        lea,
        paul,
        sarah,
    }
}

impl Fixture {
    async fn create(&self, grant: &Grant, req: &CreateOwnInput) -> Reply {
        Call::Create(grant, req).run(&self.pool, &self.rules).await
    }

    async fn review(&self, req: &Decision) -> Reply {
        Call::Decision(&self.sarah, req)
            .run(&self.pool, &self.rules)
            .await
    }

    async fn count(&self, entity: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT count(*) FROM {}.{entity}", self.app))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn read_projects_only_owned_rows_for_each_principal_even_with_full_read() {
    let f = fixture().await;
    let input = ListOwnInput {
        operation: "expenses".into(),
    };
    sqlx::query(
        "UPDATE rootcx_system.rbac_roles SET permissions=array_append(permissions,$1)
        WHERE name=$2",
    )
    .bind(format!("app:{}:expense.read", f.app))
    .bind(format!("{}_reader", f.app))
    .execute(&f.pool)
    .await
    .unwrap();
    let read = Call::List(&f.lea, &input, None);
    let read_paul = Call::List(&f.paul, &input, None);
    let (a, b) = tokio::join!(
        read.run(&f.pool, &f.rules),
        read_paul.run(&f.pool, &f.rules)
    );
    assert_eq!(a.unwrap(), json!({"records":[{"amount":"42.00"}]}));
    assert_eq!(b.unwrap(), json!({"records":[{"amount":"15.50"}]}));
    let rule = &f.rules[0];
    let ceiling = [rule.permission("read"), rule.own_key("read"), rule.invoke()];
    for partial in [&ceiling[..2], &ceiling[1..], &ceiling[..1]] {
        assert!(
            Call::List(&f.lea, &input, Some(partial))
                .run(&f.pool, &f.rules)
                .await
                .is_err()
        );
    }
    let ok = Call::List(&f.lea, &input, Some(&ceiling))
        .run(&f.pool, &f.rules)
        .await
        .unwrap();
    assert_eq!(ok, json!({"records":[{"amount":"42.00"}]}));
    let (_, permissions) = authority::resolve_permissions(&f.pool, f.paul.identity.user_id)
        .await
        .unwrap();
    assert_eq!(
        rule.describe(&f.paul.policy, true, &permissions).unwrap()["createFields"],
        json!([])
    );
    let mut wrong_policy = f.paul.clone();
    wrong_policy.policy = "unlisted".into();
    assert!(
        rule.describe(&wrong_policy.policy, true, &permissions)
            .is_none()
    );
    assert!(
        Call::List(&wrong_policy, &input, None)
            .run(&f.pool, &f.rules)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn operator_row_limit_refuses_ambiguous_results_instead_of_truncating() {
    let mut f = fixture().await;
    let input = ListOwnInput {
        operation: "expenses".into(),
    };
    let (_, permissions) = authority::resolve_permissions(&f.pool, f.lea.identity.user_id)
        .await
        .unwrap();
    f.rules[0].max_rows = Some(1);
    let rule = &f.rules[0];
    let ceiling = [rule.permission("read"), rule.own_key("read"), rule.invoke()];
    let listed = available(&f.pool, &f.lea, &permissions, &f.rules)
        .await
        .unwrap();
    assert_eq!(listed[0]["maxRows"], 1);
    let read = Call::List(&f.lea, &input, Some(&ceiling));
    assert_eq!(
        read.run(&f.pool, &f.rules).await.unwrap(),
        json!({"records":[{"amount":"42.00"}]})
    );
    f.create(&f.lea, &request("expenses", "9.99"))
        .await
        .unwrap();
    let trace = Uuid::new_v4();
    assert!(
        audit::in_request(trace, read.run(&f.pool, &f.rules))
            .await
            .is_err()
    );
    assert!(
        Call::List(&f.lea, &input, None)
            .run(&f.pool, &f.rules)
            .await
            .is_err()
    );
    let denied: Value = sqlx::query_scalar(
        "SELECT details FROM rootcx_system.governance_evidence
         WHERE kind='mcp.business' AND trace=$1 AND NOT allowed",
    )
    .bind(trace)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(denied["max_rows"], 1);
    assert_eq!(denied["outcome"], "denied");
    assert!(!denied.to_string().contains("9.99"));
    f.rules[0].max_rows = Some(2);
    let result = read.run(&f.pool, &f.rules).await.unwrap();
    assert_eq!(result["records"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn writes_need_scope_and_live_rbac_and_commit_only_once() {
    let f = fixture().await;
    let mut input = request("expenses", "10.25");
    assert!(f.create(&f.paul, &input).await.is_err());
    sqlx::query("INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES($1,$2)")
        .bind(f.paul.identity.user_id)
        .bind(format!("{}_writer", f.app))
        .execute(&f.pool)
        .await
        .unwrap();
    let mut read_only = f.paul.clone();
    read_only.scopes.remove("mcp:write");
    assert!(f.create(&read_only, &input).await.is_err());
    input
        .values
        .insert("owner_id".into(), json!(f.lea.identity.user_id));
    assert!(f.create(&f.paul, &input).await.is_err());
    input.values.remove("owner_id");
    assert_eq!(f.count("expense").await, 2);
    let (a, b) = tokio::join!(f.create(&f.paul, &input), f.create(&f.paul, &input));
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(
        f.create(&f.paul, &input).await.unwrap()["status"],
        "created"
    );
    input.values.insert("amount".into(), json!("333.00"));
    assert!(f.create(&f.paul, &input).await.is_err());
    let invalid = request("expenses", "-100.99");
    let err = f.create(&f.paul, &invalid).await.unwrap_err();
    assert!(!err.contains("100.99"));
    let failed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM rootcx_system.mcp_writes WHERE request_id=$1")
            .bind(invalid.request_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(failed, 0);
    assert_eq!(f.count("expense").await, 3);
}

#[tokio::test]
async fn approval_binds_mandate_target_and_parameters_under_an_independent_signer() {
    let f = fixture().await;
    let req = request("reimbursement", "67.89");
    assert_eq!(f.create(&f.lea, &req).await.unwrap()["status"], "pending");
    let mut decision = approve(&f.lea, &req);
    let self_signer = ExpiringIdentity {
        identity: f.lea.identity.clone(),
        expires_at: f.sarah.expires_at,
        session_id: None,
    };
    assert!(
        Call::Decision(&self_signer, &decision)
            .run(&f.pool, &f.rules)
            .await
            .is_err()
    );
    decision.values.insert("amount".into(), json!("999.99"));
    assert!(f.review(&decision).await.is_err());
    decision = approve(&f.lea, &req);
    decision.mandate_id = f.paul.id;
    assert!(f.review(&decision).await.is_err());
    decision = approve(&f.lea, &req);
    sqlx::query("UPDATE rootcx_system.users SET disabled_at=now() WHERE id=$1")
        .bind(f.sarah.identity.user_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.review(&decision).await.is_err());
    sqlx::query("UPDATE rootcx_system.users SET disabled_at=NULL WHERE id=$1")
        .bind(f.sarah.identity.user_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.count("reimbursement").await, 0);
    let (a, b) = tokio::join!(f.review(&decision), f.review(&decision));
    assert_eq!(a.unwrap(), b.unwrap());
    assert_eq!(f.create(&f.lea, &req).await.unwrap()["status"], "created");
    decision.approve = false;
    assert!(f.review(&decision).await.is_err());
    let metadata: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM rootcx_system.governance_evidence
        WHERE kind='mcp.business' AND details->>'request_id'=$1 AND actor=$2 AND subject=$3
          AND action='approve' AND details->>'outcome'='created'",
    )
    .bind(req.request_id.to_string())
    .bind(f.sarah.identity.user_id)
    .bind(f.lea.identity.user_id)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(metadata.len(), 1);
    assert!(!metadata[0].to_string().contains("67.89"));
    assert!(metadata[0]["effect_id"].is_string());
    assert_eq!(f.count("reimbursement").await, 1);

    let reject = request("reimbursement", "23");
    f.create(&f.lea, &reject).await.unwrap();
    let mut denied = approve(&f.lea, &reject);
    denied.approve = false;
    assert_eq!(f.review(&denied).await.unwrap()["status"], "rejected");
    assert!(f.review(&approve(&f.lea, &reject)).await.is_err());
    assert_eq!(f.count("reimbursement").await, 1);
}

#[tokio::test]
async fn approval_rolls_back_if_the_database_changes_the_approved_value() {
    let f = fixture().await;
    let app = &f.app;
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION {app}.adjust() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN NEW.amount := NEW.amount + 1; RETURN NEW; END $$;
         CREATE TRIGGER adjust BEFORE INSERT ON {app}.reimbursement
         FOR EACH ROW EXECUTE FUNCTION {app}.adjust();"
    ))
    .execute(&f.pool)
    .await
    .unwrap();
    let req = request("reimbursement", "25.00");
    f.create(&f.lea, &req).await.unwrap();
    let decision = approve(&f.lea, &req);
    assert!(f.review(&decision).await.is_err());
    assert_eq!(f.create(&f.lea, &req).await.unwrap()["status"], "pending");
    assert_eq!(f.count("reimbursement").await, 0);
    sqlx::query(&format!("DROP TRIGGER adjust ON {app}.reimbursement"))
        .execute(&f.pool)
        .await
        .unwrap();
    assert_eq!(f.review(&decision).await.unwrap()["status"], "created");
    assert_eq!(f.count("reimbursement").await, 1);
}

#[tokio::test]
async fn decisions_require_a_live_session_owned_by_the_independent_signer() {
    let mut f = fixture().await;
    let req = request("reimbursement", "25.00");
    f.create(&f.lea, &req).await.unwrap();
    let decision = approve(&f.lea, &req);
    let session = f.sarah.session_id.take().unwrap();
    assert!(f.review(&decision).await.is_err());
    f.sarah.session_id =
        sqlx::query_scalar("SELECT session_id FROM rootcx_system.mcp_grants WHERE id=$1")
            .bind(f.lea.id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(f.review(&decision).await.is_err());
    f.sarah.session_id = Some(session);
    let expires_at = f.sarah.expires_at;
    f.sarah.expires_at = 0;
    assert!(f.review(&decision).await.is_err());
    f.sarah.expires_at = expires_at;
    sqlx::query("DELETE FROM rootcx_system.sessions WHERE id=$1")
        .bind(session)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.review(&decision).await.is_err());
    assert_eq!(f.create(&f.lea, &req).await.unwrap()["status"], "pending");
    assert_eq!(f.count("reimbursement").await, 0);
}

#[tokio::test]
async fn waiting_rechecks_expiry_roles_contract_and_original_grant() {
    let f = fixture().await;
    let timed_out = request("reimbursement", "1.00");
    f.create(&f.lea, &timed_out).await.unwrap();
    sqlx::query("UPDATE rootcx_system.mcp_writes SET expires_at=now() WHERE request_id=$1")
        .bind(timed_out.request_id)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.review(&approve(&f.lea, &timed_out)).await.is_err());

    let old = request("reimbursement", "2.00");
    f.create(&f.lea, &old).await.unwrap();
    sqlx::query("UPDATE rootcx_system.apps SET manifest=manifest||'{\"version\":\"0.0.2\"}'::jsonb WHERE id=$1")
        .bind(&f.app).execute(&f.pool).await.unwrap();
    assert!(f.review(&approve(&f.lea, &old)).await.is_err());

    let req = request("reimbursement", "3.00");
    f.create(&f.lea, &req).await.unwrap();
    let id = f.lea.identity.user_id;
    sqlx::query("DELETE FROM rootcx_system.rbac_assignments WHERE user_id=$1 AND role=$2")
        .bind(id)
        .bind(format!("{}_writer", f.app))
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(f.review(&approve(&f.lea, &req)).await.is_err());
    sqlx::query("INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES($1,$2)")
        .bind(id)
        .bind(format!("{}_writer", f.app))
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE rootcx_system.mcp_grants SET revoked_at=now() WHERE id=$1")
        .bind(f.lea.id)
        .execute(&f.pool)
        .await
        .unwrap();
    let replacement = test_grant(&f.pool, id, "pilot").await;
    assert!(f.review(&approve(&f.lea, &req)).await.is_err());
    assert!(f.review(&approve(&replacement, &req)).await.is_err());
    assert!(f.create(&replacement, &req).await.is_err());
    assert_eq!(f.count("reimbursement").await, 0);
}

#[tokio::test]
async fn fixture_separates_requests_from_durable_decisions() {
    let f = fixture().await;
    let subject = f.lea.identity.user_id;
    let state = ContextState {
        user_id: Some(subject),
        ..Default::default()
    };
    let access = DataAccess::human(&f.app, &state, "api", TIMEOUT_INTERACTIVE_MS);
    let insert = format!(
        "INSERT INTO {}.reimbursement(owner_id,amount) VALUES($1, 1)",
        f.app
    );
    // REST creation uses RETURNING. The requesting role has no read access to
    // this entity, so even a direct REST caller cannot return the new row.
    let mut tx = access.begin(&f.pool).await.unwrap();
    let err = sqlx::query(&format!("{insert} RETURNING id"))
        .bind(subject)
        .execute(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("42501")
    );
    tx.rollback().await.unwrap();

    // A separate application with direct INSERT authority can still file a
    // request. Its row is not a decision, and it cannot forge the Core ledger.
    let mut tx = DataAccess::app(&f.app, &state, "app", TIMEOUT_INTERACTIVE_MS)
        .begin(&f.pool)
        .await
        .unwrap();
    sqlx::query(&insert)
        .bind(subject)
        .execute(&mut *tx)
        .await
        .unwrap();
    let allowed: bool =
        sqlx::query_scalar("SELECT has_table_privilege('rootcx_system.mcp_writes','INSERT')")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert!(!allowed);
    tx.rollback().await.unwrap();
    assert_eq!(f.count("reimbursement").await, 0);
}

#[tokio::test]
async fn orm_v2_enforces_activation_column_acl_and_invoke_in_the_same_transaction() {
    use crate::extensions::{RuntimeExtension, hooks::HooksExtension};

    let f = fixture().await;
    HooksExtension.bootstrap(&f.pool).await.unwrap();
    let app = format!("orm_{}", &Uuid::new_v4().simple().to_string()[..16]);
    let owner = f.lea.identity.user_id;
    let id = Uuid::new_v4();
    let base = json!({
        "scope":"user","owner":"employeeId","select":["lineAmount","memo"],
        "columns":[
            {"name":"employeeId","type":"uuid","required":true},
            {"name":"id","type":"uuid","required":true},
            {"name":"lineAmount","type":"numeric(12,2)","required":true},
            {"name":"memo","type":"text","required":false},
            {"name":"privateReceipt","type":"text","required":false}
        ]
    });
    let mut regular = base.clone();
    regular["insert"] = json!(["employeeId", "lineAmount"]);
    let mut protected = base;
    protected["protectedRead"] = json!(true);
    let contract: orm::Contract = serde_json::from_value(json!({
        "version":2,"tables":{"items":regular,"protected":protected}
    }))
    .unwrap();
    let plan = contract.hash(&app, "local", None, id, owner);
    orm::apply(
        &f.pool,
        &app,
        &contract,
        orm::Change {
            id,
            parent: None,
            actor: owner,
            reviewer: None,
            executor: owner,
            executor_expires_at: f.lea.expires_at,
            digest: "local".into(),
            plan,
        },
    )
    .await
    .unwrap();
    // Wildcard RBAC must not override ORM activation or its column policy.
    sqlx::query(
        "UPDATE rootcx_system.rbac_roles SET permissions=array_append(permissions,$1)
        WHERE name=$2",
    )
    .bind(format!("app:{app}:*"))
    .bind(format!("{}_reader", f.app))
    .execute(&f.pool)
    .await
    .unwrap();
    let mut rules = policy::parse(
        &json!([{
            "policy":"pilot","operation":"items","appId":app,"entity":"items",
            "fields":["lineAmount"],"createFields":["lineAmount"]
        }])
        .to_string(),
    )
    .unwrap();
    let input = ListOwnInput {
        operation: "items".into(),
    };
    let read = Call::List(&f.lea, &input, None);
    let mut req = request("items", "42.00");
    req.values = Map::from_iter([("lineAmount".into(), json!("42.00"))]);
    let create = Call::Create(&f.lea, &req);
    let all = ["*".to_string()];
    assert!(
        available(&f.pool, &f.lea, &all, &rules)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(read.run(&f.pool, &rules).await.is_err());
    assert!(create.run(&f.pool, &rules).await.is_err());
    sqlx::query("UPDATE rootcx_system.orm_contracts SET enabled=true WHERE app_id=$1")
        .bind(&app)
        .execute(&f.pool)
        .await
        .unwrap();
    let trace = Uuid::new_v4();
    let visible = audit::in_request(trace, available(&f.pool, &f.lea, &all, &rules))
        .await
        .unwrap();
    let evidence: Value = sqlx::query_scalar(
        "SELECT details FROM rootcx_system.governance_evidence
        WHERE trace=$1 AND kind='mcp.business' AND action='catalogue' AND allowed",
    )
    .bind(trace)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(evidence["operations"], json!(visible));
    assert!(!evidence.to_string().contains("privateReceipt"));
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0]["createFields"], json!(["lineAmount"]));
    assert_eq!(
        create.run(&f.pool, &rules).await.unwrap()["status"],
        "created"
    );
    assert_eq!(
        read.run(&f.pool, &rules).await.unwrap(),
        json!({"records":[{"lineAmount":"42.00"}]})
    );
    let paul = Call::List(&f.paul, &input, None);
    assert_eq!(
        paul.run(&f.pool, &rules).await.unwrap(),
        json!({"records":[]})
    );
    let limited = [rules[0].permission("read"), rules[0].own_key("read")];
    assert!(
        Call::List(&f.lea, &input, Some(&limited))
            .run(&f.pool, &rules)
            .await
            .is_err()
    );

    rules[0].create_fields = vec!["lineAmount".into(), "memo".into()];
    req.request_id = Uuid::new_v4();
    req.values.insert("memo".into(), json!("not writable"));
    assert!(
        Call::Create(&f.lea, &req)
            .run(&f.pool, &rules)
            .await
            .is_err()
    );
    rules[0].create_fields.clear();
    for field in ["privateReceipt", "id", "created_at"] {
        rules[0].fields = vec![field.into()];
        assert!(
            available(&f.pool, &f.lea, &all, &rules)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(read.run(&f.pool, &rules).await.is_err());
    }
    rules[0].entity = "protected".into();
    rules[0].fields = vec!["lineAmount".into()];
    assert!(
        available(&f.pool, &f.lea, &all, &rules)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(read.run(&f.pool, &rules).await.is_err());
}
