use super::*;
use crate::{api_error::ApiError, auth::identity::ExpiringIdentity};
use axum::{Json, extract::Path, response::Html};
use serde_json::{Value, json};

pub(crate) async fn launch(
    State(rt): State<SharedRuntime>,
    Path(app): Path<String>,
    caller: ExpiringIdentity,
) -> Result<Json<Value>, ApiError> {
    if crate::mcp_agents::reserved(&app) {
        return Err(ApiError::Forbidden("agent requires a delegated task".into()));
    }
    let code = secure_tokens::generate();
    let issued: Option<bool> = sqlx::query_scalar(
        "WITH opened AS (INSERT INTO pooled.web_sessions(digest, installation, subject, redeem_by, expires, session_id)
         SELECT $1,w.installation,$2,now()+interval '90 seconds',to_timestamp($3),$6
         FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation
         WHERE i.active AND NOT w.agent_only AND i.app_id=$4 AND rootcx_system.has_permission($2,'app:'||i.app_id||':invoke')
         RETURNING installation)
         UPDATE pooled.http_audit a SET actor=$2,installation=i.id,source_app=i.app_id,
             access_allowed=EXISTS(SELECT FROM opened) FROM rootcx_system.app_installations i
         WHERE i.app_id=$4 AND i.active AND a.trace=$5 AND a.finished_at IS NULL RETURNING access_allowed")
        .bind(secure_tokens::hash(&code).as_slice()).bind(caller.identity.user_id)
        .bind(caller.expires_at as f64).bind(&app).bind(crate::governance::audit::trace())
        .bind(caller.session_id)
        .fetch_optional(rt.pool()).await.map_err(|error| {
            if error.as_database_error().and_then(|db| db.constraint()) == Some("web_sessions_session_id_fkey") {
                ApiError::Unauthorized("session revoked or expired".into())
            } else {
                ApiError::from(error)
            }
        })?;
    if issued != Some(true) {
        return Err(ApiError::Forbidden("web access denied".into()));
    }
    let cfg = config()
        .ok()
        .flatten()
        .ok_or_else(|| ApiError::Unavailable("web disabled".into()))?;
    let origin = cfg.origin(&app);
    Ok(Json(
        json!({"url":format!("{origin}/.goverun/login#{code}")}),
    ))
}

pub(super) fn landing() -> Response {
    let mut res = Html(include_str!("login.html")).into_response();
    res.headers_mut().insert("content-security-policy",HeaderValue::from_static("default-src 'none'; script-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'"));
    res
}

pub(super) async fn exchange(
    pool: &PgPool,
    app: &str,
    req: Request,
    trace: Uuid,
    secure: bool,
) -> Result<Response, StatusCode> {
    let bytes = tokio::time::timeout(
        Duration::from_secs(5),
        axum::body::to_bytes(req.into_body(), 64),
    )
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
    .map_err(|_| StatusCode::BAD_REQUEST)?;
    let code = std::str::from_utf8(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
    if !secure_tokens::is_well_formed(code) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let session = secure_tokens::generate();
    let redeemed: Option<bool> = sqlx::query_scalar(
        "WITH candidate AS (SELECT s.subject,s.installation,s.digest,
            (i.active AND NOT w.agent_only AND u.disabled_at IS NULL AND rootcx_system.has_permission(u.id,'app:'||i.app_id||':invoke')) allowed
            FROM pooled.web_sessions s JOIN pooled.workloads w USING(installation)
            JOIN rootcx_system.app_installations i ON i.id=s.installation
            JOIN rootcx_system.users u ON u.id=s.subject
            WHERE s.digest=$2 AND s.redeem_by>now() AND s.expires>now() AND i.app_id=$3),
        accepted AS (UPDATE pooled.web_sessions s SET digest=$1,redeem_by=NULL
            FROM candidate c WHERE c.allowed AND s.digest=c.digest RETURNING s.subject)
        UPDATE pooled.http_audit a SET actor=c.subject,installation=c.installation,
            access_allowed=EXISTS(SELECT FROM accepted) FROM candidate c
        WHERE a.trace=$4 AND a.finished_at IS NULL RETURNING access_allowed",
    )
    .bind(secure_tokens::hash(&session).as_slice())
    .bind(secure_tokens::hash(code).as_slice())
    .bind(app)
    .bind(trace)
    .fetch_optional(pool)
    .await
    .map_err(unavailable)?;
    if redeemed != Some(true) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(cookie_response(&session, secure))
}

pub(super) fn cookie_response(value: &str, secure: bool) -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    let name = if secure { "__Host-goverun" } else { "goverun" };
    let suffix = if secure { "; Secure" } else { "" };
    let expiry = if value.is_empty() { "; Max-Age=0" } else { "" };
    let cookie = format!("{name}={value}; HttpOnly; Path=/; SameSite=Strict{suffix}{expiry}");
    res.headers_mut()
        .insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    res
}

pub(super) struct Principal {
    pub id: Uuid,
    pub installation: Uuid,
    pub email: String,
    pub address: String,
    pub expires: i64,
    pub digest: [u8; 32],
    issuer: Option<Uuid>,
}

impl Principal {
    pub async fn identify(
        pool: &PgPool,
        app: &str,
        digest: [u8; 32],
        trace: Uuid,
    ) -> Result<Self, StatusCode> {
        let issuer = crate::replica::issuer().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let row:Option<(Uuid,Uuid,String,String,i64,bool)>=sqlx::query_as(
        "WITH person AS (SELECT s.subject,s.installation,u.email,host(w.address) address,
            floor(extract(epoch from s.expires))::bigint expires,
            (i.active AND NOT w.agent_only AND u.disabled_at IS NULL AND rootcx_system.has_permission(u.id,'app:'||i.app_id||':invoke')) allowed
            FROM pooled.web_sessions s JOIN pooled.workloads w USING(installation)
            JOIN rootcx_system.app_installations i ON i.id=w.installation JOIN rootcx_system.users u ON u.id=s.subject
            WHERE i.app_id=$1 AND s.digest=$2 AND s.redeem_by IS NULL AND s.expires>clock_timestamp())
        UPDATE pooled.http_audit a SET actor=p.subject,installation=p.installation,issuer=$4,access_allowed=p.allowed
        FROM person p WHERE a.trace=$3 AND a.finished_at IS NULL RETURNING p.subject,p.installation,p.email,p.address,p.expires,p.allowed")
        .bind(app).bind(digest.as_slice()).bind(trace)
        .bind(issuer).fetch_optional(pool).await.map_err(unavailable)?;
        let (id, installation, email, address, expires, allowed) =
            row.ok_or(StatusCode::UNAUTHORIZED)?;
        if !allowed {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(Self {
            id,
            installation,
            email,
            address,
            expires,
            digest,
            issuer,
        })
    }

    pub async fn check_live(&self, pool: &PgPool) -> Result<(), StatusCode> {
        if crate::replica::owner() != self.issuer {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let allowed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM pooled.web_sessions s JOIN pooled.workloads w USING(installation)
            JOIN rootcx_system.app_installations i ON i.id=w.installation JOIN rootcx_system.users u ON u.id=s.subject
            WHERE s.digest=$1 AND s.installation=$2 AND s.subject=$3 AND host(w.address)=$4 AND i.active AND NOT w.agent_only
            AND s.redeem_by IS NULL AND s.expires>clock_timestamp() AND u.disabled_at IS NULL
            AND rootcx_system.has_permission(u.id,'app:'||i.app_id||':invoke'))")
            .bind(self.digest.as_slice()).bind(self.installation).bind(self.id).bind(&self.address)
            .fetch_one(pool).await.map_err(unavailable)?;
        allowed.then_some(()).ok_or(StatusCode::FORBIDDEN)
    }

    pub async fn ticket(&self, pool: &PgPool, trace: Uuid) -> Result<String, StatusCode> {
        let raw = secure_tokens::generate();
        let issued = sqlx::query(
            "WITH issued AS (INSERT INTO pooled.requests(digest,installation,subject,trace,expires)
             SELECT $1,$2,$3,$4,least(clock_timestamp()+interval '30 seconds',to_timestamp($5))
             FROM pooled.web_sessions WHERE digest=$6 AND installation=$2 AND subject=$3
               AND redeem_by IS NULL AND expires>clock_timestamp()
               AND EXISTS(SELECT FROM pooled.workloads WHERE installation=$2 AND NOT agent_only)
               FOR SHARE RETURNING trace)
             INSERT INTO pooled.web_tickets(trace,session_digest) SELECT trace,$6 FROM issued",
        )
        .bind(secure_tokens::hash(&raw).as_slice())
        .bind(self.installation)
        .bind(self.id)
        .bind(trace)
        .bind(self.expires as f64)
        .bind(self.digest.as_slice())
        .execute(pool)
        .await
        .map_err(|error| {
            if error.as_database_error().and_then(|e| e.code()).as_deref() == Some("42501") {
                StatusCode::FORBIDDEN
            } else {
                unavailable(error)
            }
        })?;
        if issued.rows_affected() != 1 {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(raw)
    }
}
