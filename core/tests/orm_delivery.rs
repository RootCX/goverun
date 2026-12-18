//! Exercise the real HTTP routes with three principals and an isolated PG database.
mod harness;

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

#[tokio::test]
async fn reviewed_schema_changes_are_atomic_and_fail_closed() {
    // Environment switches are process-wide. Start an isolated test binary
    // instead of changing them under other threads.
    if std::env::var("GOVERUN_DELIVERY").as_deref() != Ok("1")
        || std::env::var("ROOTCX_POOLED_INGRESS").as_deref() != Ok("1")
        || std::env::var("ROOTCX_OIDC_ISSUER").as_deref() != Ok("https://id.example.invalid")
    {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .env("ROOTCX_POOLED_INGRESS", "1")
                .env("GOVERUN_DELIVERY", "1")
                .env("GOVERUN_LOCAL_IMPORT", "1")
                .env("ROOTCX_OIDC_ISSUER", "https://id.example.invalid")
                .env("ROOTCX_OIDC_CLIENT_ID", "goverun-tests")
                .env("ROOTCX_OIDC_CLIENT_SECRET", "synthetic")
                .env("ROOTCX_OIDC_BOOTSTRAP_SUB", "test-operator")
                .env("ROOTCX_PUBLIC_URL", "https://core.example.invalid")
                .arg("--nocapture")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let rt = harness::TestRuntime::boot().await;
    let pool = rt.pool();
    let app = format!("claims_{}", &Uuid::new_v4().simple().to_string()[..10]);
    let url = format!("/api/v1/apps/{app}/deployments");
    let (status, mode) = rt.get_json("/api/v1/auth/mode").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mode["magicLinkEnabled"], false);
    assert_eq!(mode["providers"][0]["id"], "rootcx");
    assert_eq!(
        rt.client
            .post(rt.url("/api/v1/auth/magic-link/generate"))
            .bearer_auth(&rt.token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        rt.get_json("/api/v1/auth/oidc/rootcx/authorize?redirect_uri=https://core.example.invalid/apps/claims").await.0,
        StatusCode::BAD_REQUEST
    );
    // Tenant frontends cannot be uploaded to or served from Core's identity origin.
    for path in ["frontend", "releases", "releases/rollback"] {
        assert_eq!(
            rt.client
                .post(rt.url(&format!("/api/v1/apps/{app}/{path}")))
                .bearer_auth(&rt.token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    let actor = rt.create_user("lea@example.invalid").await;
    let reviewer = rt.create_user("reviewer@example.invalid").await;
    for (email, role, permissions) in [
        (
            "lea@example.invalid",
            "developer",
            vec![
                format!("admin:workloads.deploy:{app}"),
                format!("admin:workloads.approve:{app}"),
            ],
        ),
        (
            "reviewer@example.invalid",
            "approver",
            vec![format!("admin:workloads.approve:{app}")],
        ),
    ] {
        sqlx::query("INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES($1,$2)")
            .bind(role)
            .bind(permissions)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO rootcx_system.rbac_assignments(user_id,role) SELECT id,$1 FROM rootcx_system.users WHERE email=$2")
            .bind(role).bind(email).execute(pool).await.unwrap();
    }
    let mut contract = json!({"version":1,"tables":{"notes":{"owner":"employee_id","select":["title"],
      "update":["title"],"insert":["employee_id","title"],"columns":[
       {"name":"employee_id","type":"uuid","required":true},{"name":"id","type":"uuid","required":true},
       {"name":"title","type":"text","required":true}]}}});
    let digest = format!("sha256:{}", "a".repeat(64));
    let propose =
        |schema: &Value| json!({"digest":digest,"requestId":Uuid::new_v4(),"contract":schema});
    assert!(
        !rt.post_json(&format!("/api/v1/apps/{app}/development-schema"), &contract)
            .await
            .0
            .is_success()
    );
    let lea: Uuid =
        sqlx::query_scalar("SELECT id FROM rootcx_system.users WHERE email='lea@example.invalid'")
            .fetch_one(pool)
            .await
            .unwrap();
    let paul: Uuid = sqlx::query_scalar(
        "SELECT id FROM rootcx_system.users WHERE email='reviewer@example.invalid'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let batch = json!({"table":"notes","rows":[{"employee_id":lea,"title":"train"},{"employee_id":paul,"title":"taxi"}]});
    let checksum = hex::encode(Sha256::digest(serde_json::to_vec(&batch).unwrap()));
    contract["adoption"] = json!({"table":"notes","sha256":checksum,"rows":2});
    for iteration in 0..4 {
        if iteration == 1 {
            contract.as_object_mut().unwrap().remove("adoption");
            contract["tables"]["notes"]["columns"]
                .as_array_mut()
                .unwrap()
                .push(json!({"name":"unpublished","type":"text","required":false}));
            // The new table references already populated, FORCE RLS protected data.
            contract["tables"]["receipts"] = json!({
                "owner":"employee_id", "select":["note_id","reference"],
                "insert":["employee_id","note_id","reference"],
                "columns":[
                    {"name":"employee_id","type":"uuid","required":true},
                    {"name":"id","type":"bigint","default":"identity","required":true},
                    {"name":"note_id","type":"uuid","required":true},
                    {"name":"reference","type":"character varying(96)","required":true}
                ],
                "indexes":[{"unique":true,"columns":["employee_id","reference"]}],
                "references":[{"column":"note_id","table":"notes"}]
            });
        }
        let input = propose(&contract);
        if iteration == 0 {
            sqlx::query("UPDATE rootcx_system.users SET kind='service' WHERE id=$1")
                .bind(lea)
                .execute(pool)
                .await
                .unwrap();
            assert_eq!(
                rt.request_as(Method::POST, &url, &actor, Some(&input))
                    .await
                    .0,
                403
            );
            sqlx::query("UPDATE rootcx_system.users SET kind='human' WHERE id=$1")
                .bind(lea)
                .execute(pool)
                .await
                .unwrap();
        }
        let (status, result) = rt
            .request_as(Method::POST, &url, &actor, Some(&input))
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{result}");
        assert_eq!(
            rt.request_as(Method::POST, &url, &actor, Some(&input))
                .await
                .1,
            result
        );
        let id = result["id"].as_str().unwrap();
        let review = format!("{url}/{id}/review");
        let apply = format!("{url}/{id}/apply");
        let decision = json!({"plan":result["plan"],"approve":true});
        let release = json!({"digest":digest});
        if iteration == 0 {
            sqlx::query("UPDATE rootcx_system.users SET kind='agent' WHERE id=$1")
                .bind(paul)
                .execute(pool)
                .await
                .unwrap();
            assert_eq!(
                rt.request_as(Method::POST, &review, &reviewer, Some(&decision))
                    .await
                    .0,
                403
            );
            sqlx::query("UPDATE rootcx_system.users SET kind='human' WHERE id=$1")
                .bind(paul)
                .execute(pool)
                .await
                .unwrap();
        }
        let (status, detail) = rt.request_as(Method::GET, &review, &reviewer, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["plan"], result["plan"]);
        assert_eq!(
            rt.request_as(Method::POST, &review, &actor, Some(&decision))
                .await
                .0,
            409
        );
        assert_eq!(
            rt.request_as(
                Method::POST,
                &review,
                &reviewer,
                Some(&json!({"plan":"stale","approve":true}))
            )
            .await
            .0,
            409
        );
        assert_eq!(rt.post_json(&apply, &release).await.0, 409);
        assert_eq!(
            rt.request_as(Method::POST, &review, &reviewer, Some(&decision))
                .await
                .0,
            200
        );
        assert_eq!(
            rt.request_as(Method::POST, &review, &reviewer, Some(&decision))
                .await
                .0,
            409
        );
        sqlx::query("UPDATE rootcx_system.oci_deployments SET state='applying' WHERE id=$1::uuid")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(
            rt.request_as(Method::POST, &apply, &actor, Some(&release))
                .await
                .0,
            403
        );
        if iteration == 2 {
            sqlx::query(
                "UPDATE rootcx_system.users SET is_system=true WHERE email='admin@test.local'",
            )
            .execute(pool)
            .await
            .unwrap();
            assert_eq!(rt.post_json(&apply, &release).await.0, 403);
            sqlx::query(
                "UPDATE rootcx_system.users SET is_system=false WHERE email='admin@test.local'",
            )
            .execute(pool)
            .await
            .unwrap();
            sqlx::query("UPDATE rootcx_system.users SET disabled_at=now() WHERE email='reviewer@example.invalid'").execute(pool).await.unwrap();
            assert_eq!(rt.post_json(&apply, &release).await.0, 403);
            sqlx::query("UPDATE rootcx_system.users SET disabled_at=NULL WHERE email='reviewer@example.invalid'").execute(pool).await.unwrap();
        }
        if iteration == 3 {
            sqlx::query(&format!("ALTER TABLE {app}.notes ADD COLUMN drift text"))
                .execute(pool)
                .await
                .unwrap();
            assert_eq!(rt.post_json(&apply, &release).await.0, 400);
            sqlx::query(&format!("ALTER TABLE {app}.notes DROP COLUMN drift"))
                .execute(pool)
                .await
                .unwrap();
            break;
        }
        if iteration == 1 {
            // The on-prem operator leaves a deferred guard on writable tables.
            // A disabled guard with the right name must still block the revision.
            sqlx::raw_sql(&format!(
                "CREATE CONSTRAINT TRIGGER rootcx_native_effect AFTER UPDATE ON {app}.notes
                DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION pooled.check_effect();
                ALTER TABLE {app}.notes DISABLE TRIGGER rootcx_native_effect"
            ))
            .execute(pool)
            .await
            .unwrap();
            assert_eq!(rt.post_json(&apply, &release).await.0, 400);
            sqlx::query(&format!(
                "ALTER TABLE {app}.notes ENABLE TRIGGER rootcx_native_effect"
            ))
            .execute(pool)
            .await
            .unwrap();
            // Simulate a failure after ALTER TABLE inside the transaction.
            sqlx::query(
                "ALTER FUNCTION rootcx_system.enable_hooks(regclass) RENAME TO paused_hooks",
            )
            .execute(pool)
            .await
            .unwrap();
            assert_eq!(rt.post_json(&apply, &release).await.0, 500);
            let unchanged:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM information_schema.columns WHERE table_schema=$1 AND column_name='unpublished')")
                .bind(&app).fetch_one(pool).await.unwrap();
            assert!(unchanged);
            sqlx::query(
                "ALTER FUNCTION rootcx_system.paused_hooks(regclass) RENAME TO enable_hooks",
            )
            .execute(pool)
            .await
            .unwrap();
        }
        let (status, reply) = rt.post_json(&apply, &release).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert_eq!(reply["revision"], id);
        assert_eq!(rt.post_json(&apply, &release).await.0, 409);
        let active: bool =
            sqlx::query_scalar("SELECT enabled FROM rootcx_system.orm_contracts WHERE app_id=$1")
                .bind(&app)
                .fetch_one(pool)
                .await
                .unwrap();
        assert!(!active);
        sqlx::query("UPDATE rootcx_system.oci_deployments SET state='deployed' WHERE id=$1::uuid")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        if iteration == 0 {
            let import = format!("{url}/{id}/import");
            assert_eq!(rt.post_json(&import, &batch).await.0, 409);
            sqlx::query("UPDATE rootcx_system.orm_contracts SET enabled=true WHERE app_id=$1")
                .bind(&app)
                .execute(pool)
                .await
                .unwrap();
            assert_eq!(
                rt.request_as(Method::POST, &import, &actor, Some(&batch))
                    .await
                    .0,
                403
            );
            let plan = rt.request_as(Method::GET, &import, &rt.token, None).await;
            assert_eq!(plan.0, 200, "{:?}", plan.1);
            assert_eq!(plan.1["sha256"], checksum);
            assert_eq!(
                rt.post_json(&import, &json!({"table":"notes","rows":[]}))
                    .await
                    .0,
                409
            );
            for (i, role) in ["developer", "approver"].iter().enumerate() {
                sqlx::query("UPDATE rootcx_system.rbac_roles SET permissions=permissions || $1::text[] WHERE name=$2")
                    .bind(vec![format!("app:{app}:invoke"),format!("app:{app}:notes.create.own")])
                    .bind(role).execute(pool).await.unwrap();
                if i == 0 {
                    assert_eq!(rt.post_json(&import, &batch).await.0, 400);
                    let empty: bool =
                        sqlx::query_scalar(&format!("SELECT NOT EXISTS(SELECT FROM {app}.notes)"))
                            .fetch_one(pool)
                            .await
                            .unwrap();
                    assert!(empty);
                }
            }
            let (out, report) = rt.post_json(&import, &batch).await;
            assert_eq!(out, 200, "{report}");
            assert_eq!(report["imported"], 2);
            assert_eq!(rt.post_json(&import, &batch).await.0, 409);
            let logged:i64=sqlx::query_scalar("SELECT count(*) FROM rootcx_system.audit_log l JOIN rootcx_system.orm_imports i ON l.trigger_ref=i.trace::text AND l.actor_uid=i.actor WHERE i.app_id=$1")
                .bind(&app).fetch_one(pool).await.unwrap();
            assert_eq!(logged, 2);

            sqlx::query(&format!(
                "INSERT INTO {app}.notes(employee_id,title) VALUES(gen_random_uuid(),'retained')"
            ))
            .execute(pool)
            .await
            .unwrap();
        } else {
            let protected:bool=sqlx::query_scalar(&format!("SELECT NOT has_column_privilege('rootcx_app_executor','{app}.notes','unpublished','SELECT')
                AND NOT has_column_privilege('rootcx_app_executor','{app}.notes','employee_id','UPDATE')
                AND EXISTS (SELECT FROM {app}.notes WHERE title='retained' AND unpublished IS NULL)"))
                .fetch_one(pool).await.unwrap();
            let guarded: bool = sqlx::query_scalar(&format!(
                "SELECT EXISTS(SELECT FROM pg_constraint WHERE conrelid='{app}.receipts'::regclass
                 AND confrelid='{app}.notes'::regclass AND contype='f' AND convalidated
                 AND cardinality(conkey)=2 AND cardinality(confkey)=2)
                 AND NOT has_function_privilege('gv_owner_{app}','rootcx_system.orm_enabled(text)','execute')"
            ))
            .fetch_one(pool)
            .await
            .unwrap();
            assert!(guarded);
            assert!(protected);
        }
    }
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM rootcx_system.orm_revisions WHERE app_id=$1")
            .bind(&app)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(count, 3);
    rt.shutdown().await;
}
