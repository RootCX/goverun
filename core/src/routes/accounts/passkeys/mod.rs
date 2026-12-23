//! WebAuthn state lives in PostgreSQL so any Core replica can complete a request.
//! The browser and the CLI each hold only one half of the exchange.
mod web;
use super::*;
use axum::http::HeaderMap;
use serde::Serialize;
use webauthn_rs::prelude::{
    DiscoverableAuthentication, Passkey, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential, Url, Webauthn, WebauthnBuilder,
};

pub(crate) fn configured() -> bool {
    std::env::var_os("GOVERUN_PASSKEY_ORIGIN").is_some()
}

pub(super) fn configuration() -> Result<Option<Webauthn>, String> {
    if !configured() {
        return Ok(None);
    }
    let origin = std::env::var("GOVERUN_PASSKEY_ORIGIN").unwrap_or_default();
    build(&origin).map(Some).ok_or_else(|| {
        "GOVERUN_PASSKEY_ORIGIN must be the exact HTTPS Core origin or http://localhost:PORT".into()
    })
}

fn build(origin: &str) -> Option<Webauthn> {
    let url = Url::parse(origin).ok()?;
    let domain = url.domain()?;
    if url.origin().ascii_serialization() != origin
        || !(url.scheme() == "https" && domain.contains('.')
            || url.scheme() == "http" && domain == "localhost" && url.port().is_some())
    {
        return None;
    }
    WebauthnBuilder::new(domain, &url)
        .ok()?
        .rp_name("Goverun")
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .ok()
}

fn relying_party() -> Result<Webauthn, ApiError> {
    configuration()
        .ok()
        .flatten()
        .ok_or_else(|| ApiError::Unavailable("Configure the passkey origin".into()))
}

pub(super) fn routes() -> Router<SharedRuntime> {
    if !configured() {
        return Router::new();
    }
    let pages = Router::new()
        .route("/api/v1/auth/native/passkey", get(web::page))
        .route("/api/v1/auth/native/passkey/options", post(web::options))
        .route("/api/v1/auth/native/passkey/complete", post(web::complete))
        .layer(DefaultBodyLimit::max(32 * 1024));
    let api = Router::new()
        .route("/api/v1/auth/native/passkey/start", post(start))
        .route("/api/v1/auth/native/passkey/finish", post(finish))
        .layer(DefaultBodyLimit::max(4096));
    api.merge(pages).layer(axum::middleware::from_fn(private))
}

pub(crate) async fn required(pool: &PgPool) -> Result<bool, ApiError> {
    Ok(
        sqlx::query_scalar("SELECT passkey_only FROM rootcx_system.native_organization")
            .fetch_optional(pool)
            .await?
            .unwrap_or(false),
    )
}

// Hold the policy lock until the new session or credentials commit.
pub(super) async fn allow_totp(db: &mut PgConnection) -> Result<(), ApiError> {
    if sqlx::query_scalar::<_, bool>(
        "SELECT passkey_only FROM rootcx_system.native_organization FOR SHARE",
    )
    .fetch_optional(db)
    .await?
    .unwrap_or(false)
    {
        return Err(ApiError::Forbidden("Passkey required".into()));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Purpose {
    Login,
    Add,
    PasskeyOnly,
    PasskeyPreferred,
}

#[derive(Serialize, Deserialize)]
enum Ceremony {
    Register {
        proof: EnrollmentProof,
        state: PasskeyRegistration,
    },
    Additional {
        id: Uuid,
        totp: bool,
        state: PasskeyRegistration,
    },
    Authenticate {
        purpose: Purpose,
        state: DiscoverableAuthentication,
    },
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
enum Start {
    Bootstrap {
        email: String,
        organization: String,
        token: String,
    },
    Activate {
        email: String,
        token: String,
    },
    Authenticate {
        purpose: Purpose,
    },
}

async fn start(State(rt): State<SharedRuntime>, headers: HeaderMap, bytes: Bytes) -> Reply {
    if headers.contains_key("origin") {
        return Err(denied());
    }
    let wa = relying_party()?;
    let request = parse::<Start>(&bytes)?;
    let mut db = rt.pool().acquire().await?;
    let proof = match request {
        Start::Bootstrap {
            email,
            organization,
            token,
        } => {
            let proof = EnrollmentProof::new(true, address(&email)?, &token, Some(organization))?;
            if sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM rootcx_system.native_organization)",
            )
            .fetch_one(&mut *db)
            .await?
            {
                return Err(ApiError::Conflict("Already initialized".into()));
            }
            proof
        }
        Start::Activate { email, token } => {
            let proof = EnrollmentProof::new(false, address(&email)?, &token, None)?;
            if !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM rootcx_system.native_invitations
                WHERE email=$1 AND digest=$2 AND expires_at>now())",
            )
            .bind(&proof.email)
            .bind(proof.digest.as_slice())
            .fetch_one(&mut *db)
            .await?
            {
                return Err(denied());
            }
            proof
        }
        Start::Authenticate { purpose } => {
            let (options, state) = wa
                .start_discoverable_authentication()
                .map_err(|_| denied())?;
            return issue(
                &mut db,
                None,
                Ceremony::Authenticate { purpose, state },
                json!(options.public_key),
            )
            .await;
        }
    };
    let (options, state) = registration(&wa, proof.id, &proof.email, None)?;
    issue(&mut db, None, Ceremony::Register { proof, state }, options).await
}

fn registration(
    wa: &Webauthn,
    id: Uuid,
    email: &str,
    exclude: Option<Vec<Vec<u8>>>,
) -> Result<(Value, PasskeyRegistration), ApiError> {
    let (options, state) = wa
        .start_passkey_registration(id, email, email, exclude)
        .map_err(|_| bad())?;
    let mut public = json!(options.public_key);
    // Usernameless login requires a discoverable credential.
    public["authenticatorSelection"]["residentKey"] = json!("required");
    public["authenticatorSelection"]["requireResidentKey"] = json!(true);
    Ok((public, state))
}

pub(super) async fn additional(db: &mut PgConnection, id: Uuid, email: &str, totp: bool) -> Reply {
    let keys = sqlx::query_scalar(
        "SELECT credential_id FROM rootcx_system.native_passkeys WHERE user_id=$1",
    )
    .bind(id)
    .fetch_all(&mut *db)
    .await?;
    let (options, state) = registration(&relying_party()?, id, email, Some(keys))?;
    issue(
        db,
        Some(id),
        Ceremony::Additional { id, totp, state },
        options,
    )
    .await
}

async fn issue(
    db: &mut PgConnection,
    subject: Option<Uuid>,
    state: Ceremony,
    options: Value,
) -> Reply {
    let ticket = tokens::generate();
    let verifier = tokens::generate();
    let purpose = match &state {
        Ceremony::Authenticate { purpose, .. } => json!(purpose),
        _ => json!("register"),
    };
    let payload = json!({"purpose":purpose,"publicKey":options});
    sqlx::query("DELETE FROM rootcx_system.native_ceremonies WHERE expires_at<=now()")
        .execute(&mut *db)
        .await?;
    let stored = sqlx::query(
        "INSERT INTO rootcx_system.native_ceremonies(verifier,ticket,subject,state,options)
        SELECT $1,$2,$3,$4,$5 WHERE (SELECT count(*) FROM rootcx_system.native_ceremonies)<4096",
    )
    .bind(tokens::hash(&verifier).as_slice())
    .bind(tokens::hash(&ticket).as_slice())
    .bind(subject)
    .bind(json!(state))
    .bind(payload)
    .execute(&mut *db)
    .await?;
    if stored.rows_affected() != 1 {
        return Err(ApiError::Unavailable("Too many pending requests".into()));
    }
    Ok(Json(
        json!({"ticket":ticket,"verifier":verifier,"origin":std::env::var("GOVERUN_PASSKEY_ORIGIN").map_err(|_|denied())?}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    verifier: String,
    code: String,
}

async fn finish(State(rt): State<SharedRuntime>, headers: HeaderMap, bytes: Bytes) -> Reply {
    if headers.contains_key("origin") {
        return Err(denied());
    }
    let Exchange { verifier, code } = parse(&bytes)?;
    let wa = relying_party()?;
    // Consume outside the account transaction, including on an invalid assertion.
    let (state, response): (Value, Value) = sqlx::query_as(
        "DELETE FROM rootcx_system.native_ceremonies
        WHERE verifier=$1 AND grant_digest=$2 AND expires_at>now() RETURNING state,response",
    )
    .bind(tokens::hash(&verifier).as_slice())
    .bind(tokens::hash(&code).as_slice())
    .fetch_optional(rt.pool())
    .await?
    .ok_or_else(denied)?;
    let result = verify(
        &rt,
        &wa,
        serde_json::from_value(state).map_err(|_| denied())?,
        response,
    )
    .await;
    if result.is_err() {
        let mut db = rt.pool().acquire().await?;
        record(&mut db, None, None, "passkey", false, json!({})).await?;
    }
    result
}

// The OAuth browser flow stores the challenge with the pending consent. It can
// only perform a discoverable login, never enrollment or policy changes.
pub(crate) fn login_challenge() -> Result<(Value, Value), ApiError> {
    let (options, state) = relying_party()?
        .start_discoverable_authentication()
        .map_err(|_| denied())?;
    Ok((json!(options.public_key), json!(state)))
}

pub(crate) async fn login(rt: &SharedRuntime, state: Value, response: Value) -> Reply {
    let ceremony = Ceremony::Authenticate {
        purpose: Purpose::Login,
        state: serde_json::from_value(state).map_err(|_| denied())?,
    };
    let result = verify(rt, &relying_party()?, ceremony, response).await;
    if result.is_err() {
        let mut db = rt.pool().acquire().await?;
        record(&mut db, None, None, "passkey", false, json!({})).await?;
    }
    result
}

async fn verify(rt: &SharedRuntime, wa: &Webauthn, ceremony: Ceremony, response: Value) -> Reply {
    let mut tx = rt.pool().begin().await?;
    let (id, email) = match ceremony {
        Ceremony::Register { proof, state } => {
            let key = registered(wa, state, response)?;
            proof.create(&mut tx, "passkey").await?;
            sqlx::query("INSERT INTO rootcx_system.native_accounts(user_id) VALUES($1)")
                .bind(proof.id)
                .execute(&mut *tx)
                .await?;
            save(&mut tx, proof.id, key).await?;
            (proof.id, proof.email)
        }
        Ceremony::Additional { id, totp, state } => {
            if totp {
                allow_totp(&mut tx).await?
            }
            let key = registered(wa, state, response)?;
            let email = sqlx::query_scalar::<_, String>(
                "SELECT email FROM rootcx_system.users WHERE id=$1
                AND disabled_at IS NULL FOR UPDATE",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(denied)?;
            save(&mut tx, id, key).await?;
            record(&mut tx, Some(id), Some(id), "add-passkey", true, json!({})).await?;
            (id, email)
        }
        Ceremony::Authenticate { purpose, state } => {
            // TOTP issuance takes the organization lock before the user lock.
            if matches!(purpose, Purpose::PasskeyOnly | Purpose::PasskeyPreferred) {
                sqlx::query("SELECT 1 FROM rootcx_system.native_organization FOR UPDATE")
                    .execute(&mut *tx)
                    .await?;
            }
            let credential: PublicKeyCredential =
                serde_json::from_value(response).map_err(|_| denied())?;
            if credential.type_ != "public-key" {
                return Err(denied());
            }
            let (id, raw) = wa
                .identify_discoverable_authentication(&credential)
                .map_err(|_| denied())?;
            let (email,data):(String,Value)=sqlx::query_as("SELECT u.email,p.credential
                FROM rootcx_system.native_passkeys p JOIN rootcx_system.users u ON u.id=p.user_id
                WHERE p.user_id=$1 AND p.credential_id=$2 AND u.disabled_at IS NULL FOR UPDATE OF p,u")
                .bind(id).bind(raw).fetch_optional(&mut *tx).await?.ok_or_else(denied)?;
            let mut key: Passkey = serde_json::from_value(data).map_err(|_| denied())?;
            let auth = wa
                .finish_discoverable_authentication_v2(&credential, state, &key)
                .map_err(|_| denied())?;
            if !auth.user_verified() {
                return Err(denied());
            }
            if key.update_credential(&auth).ok_or_else(denied)? {
                sqlx::query(
                    "UPDATE rootcx_system.native_passkeys SET credential=$1 WHERE credential_id=$2",
                )
                .bind(json!(key))
                .bind(raw)
                .execute(&mut *tx)
                .await?;
            }
            if matches!(purpose, Purpose::Add) {
                let next = additional(&mut tx, id, &email, false).await?;
                tx.commit().await?;
                return Ok(next);
            }
            if matches!(purpose, Purpose::PasskeyOnly | Purpose::PasskeyPreferred) {
                policy(&mut tx, id, matches!(purpose, Purpose::PasskeyOnly)).await?;
            }
            record(
                &mut tx,
                Some(id),
                Some(id),
                "login",
                true,
                json!({"method":"passkey"}),
            )
            .await?;
            (id, email)
        }
    };
    let result = session(rt, &mut tx, id, &email, None).await?;
    tx.commit().await?;
    Ok(result)
}

fn registered(
    wa: &Webauthn,
    state: PasskeyRegistration,
    response: Value,
) -> Result<Passkey, ApiError> {
    let credential: RegisterPublicKeyCredential =
        serde_json::from_value(response).map_err(|_| denied())?;
    if credential.type_ != "public-key" {
        return Err(denied());
    }
    let key = wa
        .finish_passkey_registration(&credential, &state)
        .map_err(|_| denied())?;
    if key.cred_id() != &credential.raw_id {
        return Err(denied());
    }
    Ok(key)
}

async fn save(db: &mut PgConnection, id: Uuid, key: Passkey) -> Result<(), ApiError> {
    let stored = sqlx::query(
        "INSERT INTO rootcx_system.native_passkeys(credential_id,user_id,credential)
          VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(key.cred_id())
    .bind(id)
    .bind(json!(key))
    .execute(db)
    .await?;
    if stored.rows_affected() != 1 {
        return Err(denied());
    }
    Ok(())
}

async fn policy(db: &mut PgConnection, id: Uuid, strict: bool) -> Result<(), ApiError> {
    if !sqlx::query_scalar::<_, bool>("SELECT rootcx_system.has_permission($1,'*')")
        .bind(id)
        .fetch_one(&mut *db)
        .await?
    {
        return Err(ApiError::Forbidden("Administrator required".into()));
    }
    if strict
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM rootcx_system.native_accounts a
        JOIN rootcx_system.users u ON a.user_id=u.id WHERE u.disabled_at IS NULL
        AND NOT EXISTS(SELECT FROM rootcx_system.native_passkeys p WHERE p.user_id=a.user_id))",
        )
        .fetch_one(&mut *db)
        .await?
    {
        return Err(ApiError::Conflict(
            "Active accounts still need a passkey".into(),
        ));
    }
    let changed = sqlx::query(
        "UPDATE rootcx_system.native_organization SET passkey_only=$1 WHERE passkey_only<>$1",
    )
    .bind(strict)
    .execute(&mut *db)
    .await?;
    if strict && changed.rows_affected() != 0 {
        // Existing TOTP sessions cannot outlive a policy change.
        sqlx::query("DELETE FROM rootcx_system.sessions WHERE user_id IN (SELECT user_id FROM rootcx_system.native_accounts)").execute(&mut *db).await?;
        sqlx::query("DELETE FROM pooled.web_sessions WHERE subject IN (SELECT user_id FROM rootcx_system.native_accounts)").execute(&mut *db).await?;
    }
    record(
        db,
        Some(id),
        None,
        "mfa-policy",
        true,
        json!({"operation":if strict {"passkey-only"}else{"passkey-preferred"}}),
    )
    .await
}

#[cfg(test)]
mod tests {
    #[test]
    fn exact_origin() {
        for valid in ["http://localhost:9100", "https://core.company.test"] {
            assert!(super::build(valid).is_some())
        }
        for invalid in [
            "http://core.test",
            "http://127.0.0.1:9100",
            "https://example.com/other",
            "https://user@core.test",
            "https://core.test?origin=x",
        ] {
            assert!(super::build(invalid).is_none());
        }
    }
}
