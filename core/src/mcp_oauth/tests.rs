use super::*;

pub(super) const REVISION: &str = "test-configuration";
pub(super) const RESOURCE: &str = "https://core.test/mcp";

pub(crate) async fn test_grant(pool: &PgPool, user_id: Uuid, policy: &str) -> Grant {
    static INSTALLED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    INSTALLED
        .get_or_init(|| async {
            // Library test databases have no pooled workloads or HTTP tables.
            if !sqlx::query_scalar::<_, bool>(
                "SELECT to_regclass('rootcx_system.governance_evidence') IS NOT NULL",
            )
            .fetch_one(pool)
            .await
            .unwrap()
            {
                let (audit, _) = include_str!("../governance/audit/pooled.sql")
                    .split_once("ALTER TABLE pooled.http_audit")
                    .unwrap();
                sqlx::raw_sql(audit).execute(pool).await.unwrap();
            }
            grant::install(pool, Some(REVISION)).await.unwrap();
        })
        .await;
    let id = Uuid::new_v4();
    sqlx::query("WITH s AS (
        INSERT INTO rootcx_system.sessions(id,user_id,expires_at)
            VALUES(gen_random_uuid(),$1,now()+interval '10 minutes') RETURNING *)
        INSERT INTO rootcx_system.mcp_grants(
            id,session_id,user_id,client_id,policy,revision,resource,scope,redirect_uri,challenge,expires_at)
        SELECT $2,s.id,s.user_id,'client',$3,$4,$5,'mcp:read mcp:write','https://client.test/return','',s.expires_at FROM s")
        .bind(user_id).bind(id).bind(policy).bind(REVISION).bind(RESOURCE).execute(pool).await.unwrap();
    revalidate(pool, id).await.unwrap()
}

pub(super) fn client() -> Client {
    Client {
        client_id: "client".into(),
        name: "Client".into(),
        policy: "staff".into(),
        client_secret_sha256: None,
        metadata_document: false,
        grant_ttl_hours: 720,
        idle_timeout_hours: None,
        scopes: vec!["mcp:read".into()],
        redirect_uris: vec!["https://client.test/return".into()],
    }
}
