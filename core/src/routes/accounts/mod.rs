//! Self-hosted identity. Enrollment requires either the installation key or
//! a single-use invitation. No public sign-up or email-based account merging.
mod administration;
mod credentials;
pub(crate) mod passkeys;

pub(crate) use administration::account_by_email;
use super::SharedRuntime;
use crate::{
    RuntimeError,
    api_error::ApiError,
    auth::{identity::Identity, jwt, secure_tokens as tokens},
    governance::{audit, authority},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub(crate) fn enabled() -> bool {
    std::env::var("GOVERUN_NATIVE_AUTH").as_deref() == Ok("1")
}

pub(crate) async fn install(pool: &PgPool) -> Result<(), RuntimeError> {
    let native = enabled();
    let mut tx = pool.begin().await.map_err(RuntimeError::Schema)?;
    sqlx::query("SELECT pg_advisory_xact_lock(716202611)")
        .execute(&mut *tx)
        .await
        .map_err(RuntimeError::Schema)?;
    let configured: bool =
        sqlx::query_scalar("SELECT to_regclass('rootcx_system.native_organization') IS NOT NULL")
            .fetch_one(&mut *tx)
            .await
            .map_err(RuntimeError::Schema)?;
    if configured && !native {
        return Err(RuntimeError::Auth(
            "Native accounts require GOVERUN_NATIVE_AUTH=1".into(),
        ));
    }
    if native {
        passkeys::configuration().map_err(RuntimeError::Auth)?;
        if std::env::var("GOVERUN_BOOTSTRAP_SHA256")
            .ok()
            .and_then(|v| hex::decode(v).ok())
            .is_none_or(|v| v.len() != 32)
        {
            return Err(RuntimeError::Auth(
                "Native authentication requires the SHA-256 digest of an installation key".into(),
            ));
        }
        if !crate::governance::pooled::ingress_enabled()
            || crate::extensions::oidc::managed_tenant()
        {
            return Err(RuntimeError::Auth(
                "Native accounts require pooled ingress without managed OIDC".into(),
            ));
        }
        if !configured && sqlx::query_scalar::<_,bool>(
            "SELECT EXISTS(SELECT FROM rootcx_system.users WHERE NOT is_system AND kind='human')"
        ).fetch_one(&mut *tx).await.map_err(RuntimeError::Schema)? {
            return Err(RuntimeError::Auth("Use a fresh tenant for native accounts. Existing identities require an explicit migration.".into()));
        }
        sqlx::raw_sql(include_str!("schema.sql"))
            .execute(&mut *tx)
            .await
            .map_err(RuntimeError::Schema)?;
        if !passkeys::configured()
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM rootcx_system.native_passkeys)",
            )
            .fetch_one(&mut *tx)
            .await
            .map_err(RuntimeError::Schema)?
        {
            return Err(RuntimeError::Auth(
                "Restore GOVERUN_PASSKEY_ORIGIN to sign in with existing passkeys".into(),
            ));
        }
    }
    tx.commit().await.map_err(RuntimeError::Schema)
}

pub(crate) fn register(router: Router<SharedRuntime>) -> Router<SharedRuntime> {
    let router = router.route(
        "/api/v1/console/apps/{app}/grants",
        post(administration::access),
    );
    if !enabled() {
        return router;
    }
    let accounts = Router::new()
        .route("/api/v1/auth/native/status", get(status))
        .route("/api/v1/auth/native/bootstrap", post(bootstrap))
        .route("/api/v1/auth/native/activate", post(activate))
        .route("/api/v1/auth/native/login", post(login))
        .route("/api/v1/auth/native/recover", post(recover))
        .route("/api/v1/auth/native/logout", post(logout))
        .route("/api/v1/accounts", get(administration::list))
        .route("/api/v1/accounts/audit", get(administration::history))
        .route("/api/v1/accounts/{action}", post(administration::manage))
        .layer(DefaultBodyLimit::max(4096))
        .layer(axum::middleware::from_fn(private));
    router.merge(accounts).merge(passkeys::routes())
}

async fn private(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut response = next.run(req).await;
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

type Reply = Result<Json<Value>, ApiError>;
fn bad() -> ApiError {
    ApiError::BadRequest("Invalid account details".into())
}
fn denied() -> ApiError {
    ApiError::Unauthorized("Invalid or expired credentials".into())
}
fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiError> {
    // Serde diagnostics can quote a submitted credential.
    serde_json::from_slice(bytes).map_err(|_| bad())
}
fn address(email: &str) -> Result<String, ApiError> {
    let email = email.trim().to_ascii_lowercase();
    let (name, domain) = email.split_once('@').ok_or_else(bad)?;
    if email.len() > 254
        || name.is_empty()
        || name.len() > 64
        || !domain.contains('.')
        || domain.split('.').any(|s| {
            s.is_empty()
                || s.starts_with('-')
                || s.ends_with('-')
                || !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
    {
        return Err(bad());
    }
    Ok(email)
}

async fn record(
    db: &mut PgConnection,
    actor: Option<Uuid>,
    subject: Option<Uuid>,
    action: &str,
    allowed: bool,
    details: Value,
) -> Result<(), ApiError> {
    sqlx::query("SELECT rootcx_system.append_evidence('account',$1,$2,$3,$4,$5,NULL,$6)")
        .bind(audit::trace())
        .bind(actor)
        .bind(subject)
        .bind(action)
        .bind(allowed)
        .bind(details)
        .execute(db)
        .await?;
    Ok(())
}

async fn status(State(rt): State<SharedRuntime>) -> Reply {
    let ready: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM rootcx_system.native_organization)")
            .fetch_one(rt.pool())
            .await?;
    let strict = passkeys::required(rt.pool()).await?;
    Ok(Json(
        json!({"initialized":ready, "passkeys":passkeys::configured(),
        "policy":if strict {"passkey-only"} else {"passkey-preferred"}}),
    ))
}

// Limit memory spent on Argon2 independently of the size of the SQL pool.
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
fn slot() -> Result<tokio::sync::SemaphorePermit<'static>, ApiError> {
    SLOTS
        .try_acquire()
        .map_err(|_| ApiError::Unavailable("Authentication busy".into()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    email: String,
    password: String,
    seed: String,
    code: String,
    token: String,
    organization: Option<String>,
}

async fn bootstrap(State(rt): State<SharedRuntime>, bytes: Bytes) -> Reply {
    enroll(rt, parse(&bytes)?, true).await
}
async fn activate(State(rt): State<SharedRuntime>, bytes: Bytes) -> Reply {
    enroll(rt, parse(&bytes)?, false).await
}

async fn enroll(rt: SharedRuntime, input: Enrollment, first: bool) -> Reply {
    let _slot = slot()?;
    let email = address(&input.email)?;
    let proof = EnrollmentProof::new(first, email.clone(), &input.token, input.organization)?;
    let id = proof.id;
    let mut tx = rt.pool().begin().await?;
    passkeys::allow_totp(&mut tx).await?;
    proof.create(&mut tx, "totp").await?;
    let recovery =
        set_credentials(&rt, &mut tx, id, input.password, &input.seed, &input.code).await?;
    let response = session(&rt, &mut tx, id, &email, Some(recovery)).await?;
    tx.commit().await?;
    Ok(response)
}

#[derive(serde::Serialize, Deserialize)]
struct EnrollmentProof {
    id: Uuid,
    email: String,
    digest: [u8; 32],
    organization: Option<String>,
}

impl EnrollmentProof {
    fn new(
        first: bool,
        email: String,
        token: &str,
        organization: Option<String>,
    ) -> Result<Self, ApiError> {
        if !tokens::is_well_formed(token) {
            return Err(denied());
        }
        if first != organization.is_some() {
            return Err(bad());
        }
        let proof = Self {
            id: Uuid::new_v4(),
            email,
            digest: tokens::hash(token),
            organization,
        };
        proof.validate()?;
        Ok(proof)
    }

    fn validate(&self) -> Result<(), ApiError> {
        if let Some(org) = &self.organization {
            let expected = std::env::var("GOVERUN_BOOTSTRAP_SHA256")
                .ok()
                .and_then(|v| hex::decode(v).ok())
                .ok_or_else(denied)?;
            if !tokens::verify(&expected, &self.digest) {
                return Err(denied());
            }
            if org.trim().is_empty() || org.len() > 120 || org.chars().any(char::is_control) {
                return Err(bad());
            }
        }
        Ok(())
    }

    // Consume the invitation or initialize the tenant only after the ceremony succeeds.
    async fn create(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        method: &str,
    ) -> Result<(), ApiError> {
        self.validate()?;
        let Self {
            id,
            email,
            digest,
            organization,
        } = self;
        let id = *id;
        let first = organization.is_some();
        let issuer = if let Some(org) = organization {
            let created = sqlx::query(
                "INSERT INTO rootcx_system.native_organization(name) VALUES($1)
                 ON CONFLICT DO NOTHING",
            )
            .bind(org.trim())
            .execute(&mut **tx)
            .await?;
            if created.rows_affected() != 1 {
                return Err(ApiError::Conflict(
                    "Organization already initialized".into(),
                ));
            }
            None
        } else {
            let uid:Uuid=sqlx::query_scalar("DELETE FROM rootcx_system.native_invitations i USING rootcx_system.users u
            WHERE i.email=$1 AND i.digest=$2 AND i.expires_at>now() AND u.id=i.issuer
            AND u.disabled_at IS NULL AND rootcx_system.has_permission(u.id,'*') RETURNING i.issuer")
            .bind(email).bind(digest.as_slice()).fetch_optional(&mut **tx).await?.ok_or_else(denied)?;
            Some(uid)
        };
        let created = sqlx::query(
            "INSERT INTO rootcx_system.users(id,email) VALUES($1,$2) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(email)
        .execute(&mut **tx)
        .await?;
        if created.rows_affected() != 1 {
            return Err(denied());
        }
        audit::set_context(tx, Some(issuer.unwrap_or(id)), None, "").await?;
        sqlx::query("INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES($1,$2)")
            .bind(id)
            .bind(if first { "admin" } else { "base" })
            .execute(&mut **tx)
            .await?;
        record(
            tx,
            Some(id),
            Some(id),
            if first { "bootstrap" } else { "activate" },
            true,
            json!({"issuer":issuer,"method":method}),
        )
        .await?;
        Ok(())
    }
}

async fn set_credentials(
    rt: &SharedRuntime,
    db: &mut PgConnection,
    id: Uuid,
    password: String,
    seed: &str,
    code: &str,
) -> Result<String, ApiError> {
    let step = credentials::verify(seed, code, -1)?;
    let phc = credentials::hash(password).await?;
    let recovery = tokens::generate();
    let (nonce, cipher) = rt.secret_manager().encrypt(&format!("totp:{id}:{seed}"))?;
    sqlx::query("INSERT INTO rootcx_system.native_accounts(user_id,password_hash,nonce,encrypted_seed,last_step,recovery_hash)
       VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(user_id) DO UPDATE SET password_hash=$2,nonce=$3,
       encrypted_seed=$4,last_step=$5,recovery_hash=$6,failures=0,locked_until=NULL")
        .bind(id).bind(phc).bind(nonce).bind(cipher).bind(step).bind(tokens::hash(&recovery).as_slice())
        .execute(db).await?;
    Ok(recovery)
}

async fn session(
    rt: &SharedRuntime,
    db: &mut PgConnection,
    id: Uuid,
    email: &str,
    recovery: Option<String>,
) -> Reply {
    let sid = Uuid::new_v4();
    let token = jwt::encode_session(rt.auth_config(), id, email, Some(sid))?;
    sqlx::query("INSERT INTO rootcx_system.sessions(id,user_id,expires_at) VALUES($1,$2,now()+make_interval(secs=>$3))")
        .bind(sid).bind(id).bind(rt.auth_config().access_ttl.as_secs() as f64).execute(db).await?;
    Ok(Json(
        json!({"accessToken":token,"email":email,"recovery":recovery}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    #[serde(default, rename = "addPasskey")]
    add_passkey: bool,
    email: String,
    password: String,
    code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Recovery {
    email: String,
    recovery: String,
    current_password: Option<String>,
    current_code: Option<String>,
    password: String,
    seed: String,
    code: String,
}

pub(crate) async fn login(State(rt): State<SharedRuntime>, bytes: Bytes) -> Reply {
    let request: Login = parse(&bytes)?;
    authenticate(rt, request, None).await
}
async fn recover(State(rt): State<SharedRuntime>, bytes: Bytes) -> Reply {
    let r: Recovery = parse(&bytes)?;
    if r.current_password.is_some() == r.current_code.is_some() {
        return Err(bad());
    }
    let request = Login {
        add_passkey: false,
        email: r.email.clone(),
        password: r.current_password.clone().unwrap_or_default(),
        code: r.current_code.clone().unwrap_or_default(),
    };
    authenticate(rt, request, Some(r)).await
}

async fn authenticate(rt: SharedRuntime, input: Login, reset: Option<Recovery>) -> Reply {
    let _slot = slot()?;
    let email = address(&input.email)?;
    let mut tx = rt.pool().begin().await?;
    passkeys::allow_totp(&mut tx).await?;
    type TotpAccount = (Uuid, String, Vec<u8>, Vec<u8>, i64, Vec<u8>, bool);
    let row: Option<TotpAccount> = sqlx::query_as(
        "SELECT u.id,a.password_hash,a.nonce,a.encrypted_seed,a.last_step,a.recovery_hash,
            coalesce(a.locked_until>now(),false)
         FROM rootcx_system.native_accounts a JOIN rootcx_system.users u ON u.id=a.user_id
         WHERE u.email=$1 AND u.disabled_at IS NULL AND a.password_hash IS NOT NULL FOR UPDATE OF a,u",
    )
    .bind(&email)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, phc, nonce, cipher, previous, recovery, locked)) = row else {
        drop(tx);
        credentials::hash(tokens::generate()).await?;
        return Err(denied());
    };
    if locked {
        return Err(denied());
    }
    let stored = rt.secret_manager().decrypt(&nonce, &cipher)?;
    let seed = stored
        .strip_prefix(&format!("totp:{id}:"))
        .ok_or(ApiError::NotReady)?;
    let step = credentials::verify(seed, &input.code, previous).ok();
    let password_ok = credentials::matches(input.password, phc).await?;
    let valid = match reset.as_ref() {
        Some(r) => {
            tokens::verify(&recovery, &tokens::hash(&r.recovery))
                && (if r.current_password.is_some() {
                    password_ok
                } else {
                    step.is_some()
                })
        }
        None => password_ok && step.is_some(),
    };
    let action = if reset.is_some() { "recover" } else { "login" };
    if !valid {
        sqlx::query(
            "UPDATE rootcx_system.native_accounts SET
            locked_until=CASE WHEN failures>=4 THEN now()+interval '5 minutes' END,
            failures=CASE WHEN failures>=4 THEN 0 ELSE failures+1 END WHERE user_id=$1",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        record(
            &mut tx,
            None,
            Some(id),
            action,
            false,
            json!({"method":"totp"}),
        )
        .await?;
        tx.commit().await?;
        return Err(denied());
    }
    let replacement = if let Some(r) = reset {
        revoke(&mut tx, id).await?;
        Some(set_credentials(&rt, &mut tx, id, r.password, &r.seed, &r.code).await?)
    } else {
        sqlx::query("UPDATE rootcx_system.native_accounts SET failures=0,locked_until=NULL,last_step=$2 WHERE user_id=$1")
            .bind(id).bind(step).execute(&mut *tx).await?;
        None
    };
    record(
        &mut tx,
        Some(id),
        Some(id),
        action,
        true,
        json!({"method":"totp"}),
    )
    .await?;
    let result = if input.add_passkey {
        passkeys::additional(&mut tx, id, &email, true).await?
    } else {
        session(&rt, &mut tx, id, &email, replacement).await?
    };
    tx.commit().await?;
    Ok(result)
}

// Serialize changes to admin eligibility with passkey policy updates. Acquire
// this before any user or assignment lock, then recheck the caller.
pub(crate) async fn lock_admin_change(db: &mut PgConnection, actor: Uuid) -> Result<(), ApiError> {
    sqlx::query("SELECT 1 FROM rootcx_system.native_organization FOR UPDATE")
        .fetch_one(&mut *db)
        .await?;
    let allowed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM rootcx_system.users WHERE id=$1 AND disabled_at IS NULL
            AND rootcx_system.has_permission(id,'*'))",
    )
    .bind(actor)
    .fetch_one(db)
    .await?;
    if !allowed {
        return Err(ApiError::Forbidden("Administrator required".into()));
    }
    Ok(())
}

async fn revoke(db: &mut PgConnection, id: Uuid) -> Result<(), ApiError> {
    sqlx::query("DELETE FROM rootcx_system.native_ceremonies WHERE subject=$1")
        .bind(id)
        .execute(&mut *db)
        .await?;
    sqlx::query("DELETE FROM rootcx_system.sessions WHERE user_id=$1")
        .bind(id)
        .execute(&mut *db)
        .await?;
    sqlx::query("DELETE FROM pooled.web_sessions WHERE subject=$1")
        .bind(id)
        .execute(&mut *db)
        .await?;
    Ok(())
}

async fn logout(State(rt): State<SharedRuntime>, identity: Identity) -> Reply {
    let mut tx = rt.pool().begin().await?;
    let id = identity.user_id;
    revoke(&mut tx, id).await?;
    record(&mut tx, Some(id), Some(id), "logout", true, json!({})).await?;
    tx.commit().await?;
    Ok(Json(json!({"signedOut":true})))
}
