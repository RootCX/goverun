//! Opt-in on-prem dispatch of a registered, record-scoped native operation.
//! Only Core mints the opaque ticket. Its consumption commits with the ORM write.
use super::execution::AgentAuthority;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// Use the same tenant CA and workload identity as the web ingress.
pub(crate) fn agent_request(app: &str, address: &str) -> Result<reqwest::RequestBuilder, crate::api_error::ApiError> {
    let (client, host) = super::native_ingress::upstream(&format!("pool_{app}"), address, true)?;
    Ok(client.post(format!("https://{host}:8443/v1/responses")))
}

pub(crate) fn ingress_enabled() -> bool {
    std::env::var("ROOTCX_POOLED_INGRESS").as_deref() == Ok("1")
}

pub(crate) async fn bootstrap(pool: &PgPool) -> Result<(), sqlx::Error> {
    if !ingress_enabled() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('rootcx.pooled.bootstrap'))")
        .execute(&mut *tx).await?;
    let installed: bool = sqlx::query_scalar("SELECT to_regclass('pooled.version') IS NOT NULL")
        .fetch_one(&mut *tx).await?;
    if !installed {
        sqlx::raw_sql(include_str!("sql/pooled_requests.sql")).execute(&mut *tx).await?;
        sqlx::raw_sql(include_str!("sql/pooled_callbacks.sql")).execute(&mut *tx).await?;
        sqlx::raw_sql("INSERT INTO pooled.version VALUES(1);
            SELECT cron.schedule('rootcx-expire-orm-context','* * * * *',
            'DELETE FROM pooled.requests WHERE expires < now(); DELETE FROM pooled.context WHERE expires < now()')").execute(&mut *tx).await?;
    }
    let version: Option<i32> = sqlx::query_scalar("SELECT max(version) FROM pooled.version")
        .fetch_one(&mut *tx).await?;
    if version != Some(1) { return Err(sqlx::Error::Protocol("unsupported pooled schema revision".into())); }
    // A replacement outside reviewed delivery has no deployment pin.
    sqlx::query("ALTER TABLE pooled.workloads ADD COLUMN IF NOT EXISTS deployment_id uuid,
        ADD COLUMN IF NOT EXISTS agent_only boolean NOT NULL DEFAULT false")
        .execute(&mut *tx).await?;
    sqlx::raw_sql("CREATE TABLE IF NOT EXISTS pooled.http_audit (
        trace uuid PRIMARY KEY, started_at timestamptz NOT NULL DEFAULT clock_timestamp(), finished_at timestamptz,
        verb text NOT NULL, route text NOT NULL, actor uuid, status integer);
        CREATE INDEX IF NOT EXISTS http_audit_started ON pooled.http_audit(started_at);
        ALTER TABLE pooled.http_audit ADD COLUMN IF NOT EXISTS parent_trace uuid,
            ADD COLUMN IF NOT EXISTS installation uuid, ADD COLUMN IF NOT EXISTS target text,
            ADD COLUMN IF NOT EXISTS source_app text, ADD COLUMN IF NOT EXISTS execution uuid;
        CREATE INDEX IF NOT EXISTS direct_parent ON pooled.http_audit(parent_trace) WHERE parent_trace IS NOT NULL;
        CREATE TABLE IF NOT EXISTS pooled.action_requests (
            installation uuid NOT NULL, subject uuid NOT NULL, request_id uuid NOT NULL,
            trace uuid UNIQUE NOT NULL, PRIMARY KEY(installation,subject,request_id));
        REVOKE ALL ON pooled.action_requests FROM PUBLIC;
        CREATE TABLE IF NOT EXISTS pooled.direct_policies (
            installation uuid PRIMARY KEY REFERENCES pooled.workloads ON DELETE CASCADE,
            revision uuid NOT NULL DEFAULT gen_random_uuid(), routes jsonb NOT NULL)").execute(&mut *tx).await?;
    sqlx::raw_sql(include_str!("sql/provision_profile.sql")).execute(&mut *tx).await?;
    sqlx::raw_sql(include_str!("sql/request_lifetime.sql")).execute(&mut *tx).await?;
    if crate::replica::enabled() {
        sqlx::raw_sql(include_str!("sql/direct_leases.sql")).execute(&mut *tx).await?;
    }
    if super::web::config().map_err(sqlx::Error::Io)?.is_some() {
        sqlx::raw_sql(include_str!("sql/web.sql")).execute(&mut *tx).await?;
    }
    sqlx::raw_sql(include_str!("audit/pooled.sql")).execute(&mut *tx).await?;
    tx.commit().await
}

pub(crate) struct Caller<'a> {
    pub subject: Uuid,
    pub agent: Option<&'a AgentAuthority>,
    pub ceiling: Option<&'a [String]>,
}

pub(crate) async fn dispatch(
    pool: &PgPool,
    app: &str,
    method: &str,
    input: &Value,
    caller: Caller<'_>,
    queue_id: Option<i64>,
) -> Result<Option<Value>, String> {
    if std::env::var("ROOTCX_POOLED_CALLBACKS").as_deref() != Ok("1") {
        return Ok(None);
    }
    let route: Option<(Uuid,String)> = sqlx::query_as(
        "SELECT i.id, host(r.address) FROM pooled.routes r JOIN rootcx_system.app_installations i ON i.id=r.installation
         WHERE i.app_id=$1 AND i.active AND r.method=$2 AND r.enabled")
        .bind(app).bind(method).fetch_optional(pool).await.map_err(|_| "native callback registry unavailable")?;
    let Some((installation, address)) = route else {
        return Ok(None);
    };
    // Authority-bearing actions must use the dedicated approval executor and SQL ACL role.
    let approved: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM rootcx_system.apps a,
        jsonb_array_elements(coalesce(a.manifest->'actions','[]')) action WHERE a.id=$1 AND action->>'id'=$2
        AND action->'authority' IS NOT NULL AND action->'authority' <> 'null'::jsonb)")
        .bind(app).bind(method).fetch_one(pool).await.map_err(|_| "cannot verify action declaration")?;
    if approved {
        return Err("native callback requires ordinary caller authority".into());
    }
    let target: Uuid = input
        .get("target")
        .and_then(Value::as_str)
        .ok_or("missing target")?
        .parse()
        .map_err(|_| "invalid callback target")?;
    let value = input
        .get("value")
        .and_then(Value::as_str)
        .filter(|v| v.len() <= 1024)
        .ok_or("invalid callback value")?;
    let subject = caller.subject;
    let mut agents = Vec::new();
    let mut ids = Vec::new();
    let mut ceiling = caller.ceiling.map(<[String]>::to_vec);
    if let Some(authority) = caller.agent {
        if authority.human() != subject {
            return Err("native callback subject mismatch".into());
        }
        if authority.owner().origin.is_some() {
            return Err("this origin requires the Core executor".into());
        }
        let live = authority.revalidate(pool).await?;
        ceiling = Some(match ceiling {
            Some(original) => super::authority::intersect_permissions(&original, &live),
            None => live,
        });
        agents = authority.lineage().to_vec();
        ids = agents
            .iter()
            .map(|app| crate::extensions::agents::agent_user_id(app))
            .collect();
    }
    let actor = ids.last().copied().unwrap_or(subject);
    let ticket = format!("cmd:{}", Uuid::new_v4());
    let trace = Uuid::new_v4();
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO pooled.commands(trace,digest,installation,method,subject,actor,chain,agent_apps,ceiling,target,deadline,queue_id,input_value,parent_trace)
         VALUES ($1,sha256(convert_to($2,'UTF8')),$3,$4,$5,$6,$7,$8,$9,$10,clock_timestamp()+interval '10 seconds',$11,$12,$13)
         ON CONFLICT(installation,queue_id) DO UPDATE SET digest=EXCLUDED.digest,deadline=EXCLUDED.deadline, parent_trace=EXCLUDED.parent_trace
         WHERE pooled.commands.xid IS NULL AND pooled.commands.deadline<=clock_timestamp()
           AND (pooled.commands.method,pooled.commands.subject,pooled.commands.target,pooled.commands.input_value)=
               (EXCLUDED.method,EXCLUDED.subject,EXCLUDED.target,EXCLUDED.input_value)
         RETURNING trace")
        .bind(trace).bind(&ticket).bind(installation).bind(method).bind(subject).bind(actor)
        .bind(&ids).bind(&agents).bind(ceiling).bind(target).bind(queue_id).bind(value).bind(super::audit::trace())
        .fetch_optional(pool).await.map_err(|_| "cannot issue native callback")?;
    let Some(trace) = inserted else {
        let committed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM pooled.commands WHERE installation=$1
            AND queue_id=$2 AND pooled.applied(trace) AND subject=$3 AND target=$4 AND input_value=$5)")
            .bind(installation).bind(queue_id).bind(subject).bind(target).bind(value).fetch_one(pool).await
            .map_err(|_| "cannot check callback completion")?;
        return if committed {
            Ok(Some(json!({"committed":true})))
        } else {
            Err("callback delivery still pending".into())
        };
    };
    let (client, host) = super::native_ingress::client(&format!("pool_{app}"), &address)
        .map_err(|_| "callback TLS unavailable")?;
    let response = client
        .post(format!("https://{host}:8443/op"))
        .json(&json!({"op":"write","ticket":ticket,"target":target,"value":value}))
        .send()
        .await
        .map_err(|_| "native callback unavailable")?;
    if !response.status().is_success() {
        return Err("native callback refused".into());
    }
    // A native app's own claim of success cannot complete a delivery.
    let applied: bool = sqlx::query_scalar("SELECT pooled.applied($1)")
        .bind(trace)
        .fetch_one(pool)
        .await
        .map_err(|_| "cannot verify callback audit")?;
    if !applied {
        return Err("native row mutation was denied".into());
    }
    Ok(Some(json!({"changed":1,"trace":trace})))
}
