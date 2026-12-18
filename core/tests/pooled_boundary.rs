//! Synthetic two-connection regression for an upgraded tenant's pooled SQL gates.
mod harness;

use reqwest::StatusCode;
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
async fn pooled_authority_requires_a_live_binding_on_every_statement() {
    if std::env::var("ROOTCX_POOLED_INGRESS").as_deref() != Ok("1")
        || std::env::var_os("GOVERUN_WEB_DOMAIN").is_some()
    {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .env("ROOTCX_POOLED_INGRESS", "1")
                .env_remove("GOVERUN_WEB_DOMAIN")
                .arg("--nocapture")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let rt = harness::TestRuntime::boot().await;
    let staff = rt.create_user("employee@directory.invalid").await;
    for (path, status) in [
        ("/api/v1/auth/me", StatusCode::OK),
        ("/api/v1/users", StatusCode::FORBIDDEN),
    ] {
        assert_eq!(
            rt.request_as(reqwest::Method::GET, path, &staff, None).await.0,
            status
        );
    }
    assert_eq!(rt.get_json("/api/v1/users").await.0, StatusCode::OK);
    assert_eq!(
        rt.post_json("/api/v1/db/query", &json!({"sql":"SELECT 1"}))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let pool = rt.pool();
    let app = format!("fixture_{}", &Uuid::new_v4().simple().to_string()[..10]);
    let install = Uuid::new_v4();
    let trace = Uuid::new_v4();
    let user: Uuid =
        sqlx::query_scalar("SELECT id FROM rootcx_system.users WHERE email='admin@test.local'")
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::raw_sql(&format!(
        "CREATE ROLE pool_{app} NOLOGIN;
         GRANT USAGE ON SCHEMA pooled,rootcx_system TO pool_{app};
         GRANT EXECUTE ON FUNCTION pooled.bind(text),pooled.live(),
           rootcx_system.check_access(text) TO pool_{app};
         INSERT INTO rootcx_system.app_installations(id,app_id,generation) VALUES('{install}','{app}',1);
         INSERT INTO pooled.workloads VALUES('{install}','127.0.0.1');
         CREATE TABLE notes(id uuid PRIMARY KEY);
         INSERT INTO notes VALUES(gen_random_uuid());
         ALTER TABLE notes ENABLE ROW LEVEL SECURITY;
         GRANT SELECT ON notes TO pool_{app};
         CREATE POLICY read_notes ON notes FOR SELECT USING
           ((SELECT pooled.live()) AND (SELECT rootcx_system.check_access('app:{app}:notes.read')));"
    ))
    .execute(pool)
    .await
    .unwrap();
    // Replay the upgrade after grants and policies already reference the functions.
    sqlx::raw_sql(include_str!("../src/governance/sql/request_lifetime.sql"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../src/governance/sql/web.sql"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql(&format!(
        "INSERT INTO pooled.http_audit(trace,verb,route,actor,installation)
           VALUES('{trace}','GET','web','{user}','{install}');
         INSERT INTO pooled.web_sessions(digest,subject,installation,expires)
           VALUES(sha256('session'),'{user}','{install}',now()+interval '1 minute');
         INSERT INTO pooled.web_tickets VALUES('{trace}',sha256('session'));
         INSERT INTO pooled.requests(digest,installation,subject,trace,expires)
           VALUES(sha256('ticket'),'{install}','{user}','{trace}',now()+interval '1 minute');
         INSERT INTO pooled.routes(installation,method,entity,write_field,address)
           VALUES('{install}','edit','notes','body','127.0.0.1');
         INSERT INTO pooled.commands(trace,digest,installation,method,subject,actor,chain,agent_apps,
           ceiling,target,deadline,input_value)
           SELECT gen_random_uuid(),sha256('cmd:fixture'),'{install}','edit','{user}','{user}','{{}}','{{}}',
             ARRAY['app:{app}:invoke','app:{app}:notes.update'],id,now()+interval '1 minute','value' FROM notes;"
    ))
    .execute(pool)
    .await
    .unwrap();

    let role = format!("SET LOCAL SESSION AUTHORIZATION pool_{app}");
    let permissions = format!(
        "SELECT pooled.live(),rootcx_system.check_access('app:{app}:notes.read'),
            rootcx_system.check_access('app:{app}:notes.update'),EXISTS(SELECT FROM notes)"
    );
    let probe = || sqlx::query_as::<_, (bool, bool, bool, bool)>(&permissions);
    let denied = (false, false, false, false);
    let mut web = pool.begin().await.unwrap();
    sqlx::raw_sql(&format!(
        "{role}; SET LOCAL rootcx.app_id='{app}'; SET LOCAL rootcx.user_id='{user}'"
    ))
    .execute(&mut *web)
    .await
    .unwrap();
    assert_eq!(probe().fetch_one(&mut *web).await.unwrap(), denied);
    sqlx::query("SELECT pooled.bind('ticket')")
        .execute(&mut *web)
        .await
        .unwrap();
    assert_eq!(
        probe().fetch_one(&mut *web).await.unwrap(),
        (true, true, true, true)
    );
    // Clear the session on another connection while the HTTP trace remains open.
    sqlx::query("DELETE FROM pooled.web_sessions WHERE digest=sha256('session')")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(probe().fetch_one(&mut *web).await.unwrap(), denied);
    assert!(web.commit().await.is_err());

    let mut callback = pool.begin().await.unwrap();
    sqlx::raw_sql(&format!("{role}; SELECT pooled.bind('cmd:fixture')"))
        .execute(&mut *callback)
        .await
        .unwrap();
    assert_eq!(
        probe().fetch_one(&mut *callback).await.unwrap(),
        (true, false, true, false)
    );
    sqlx::raw_sql(&format!(
        "SET LOCAL rootcx.agent_collection_read_key='app:{app}:notes.read';
         SET LOCAL rootcx.agent_collection_mutation='update'"
    ))
    .execute(&mut *callback)
    .await
    .unwrap();
    assert_eq!(probe().fetch_one(&mut *callback).await.unwrap(), denied);
    callback.rollback().await.unwrap();
}
