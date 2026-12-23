use super::*;
use crate::{
    api_error::ApiError,
    auth::jwt,
    extensions::oidc,
    routes::accounts::{self, passkeys},
};
use axum::{
    body::Bytes,
    extract::{RawQuery, State},
    response::Redirect,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Row, types::Json as DbJson};

#[derive(Serialize, Deserialize)]
struct Authorization {
    client_id: String,
    redirect: String,
    state: Option<String>,
    scope: String,
    challenge: String,
}

fn request(client: &Client, resource: &str, f: &Fields) -> Result<Authorization, Error> {
    if f.required("response_type")? != "code" {
        return Err(Error("unsupported_response_type"));
    }
    if f.get("resource") != Some(resource) {
        return Err(Error("invalid_target"));
    }
    let challenge = f.required("code_challenge")?;
    if f.get("code_challenge_method") != Some("S256")
        || !tokens::is_well_formed(challenge)
        || URL_SAFE_NO_PAD.decode(challenge).is_err()
        || f.get("response_mode").is_some_and(|mode| mode != "query")
    {
        return Err(INVALID);
    }
    let requested = f.get("scope").unwrap_or("mcp:read");
    if requested
        .split(' ')
        .any(|s| !client.scopes.iter().any(|allowed| allowed == s))
        || !requested.split(' ').any(|s| s == "mcp:read")
    {
        return Err(Error("invalid_scope"));
    }
    let write = requested.split(' ').any(|s| s == "mcp:write");
    Ok(Authorization {
        client_id: client.client_id.clone(),
        redirect: f.required("redirect_uri")?.to_owned(),
        state: f.get("state").map(str::to_owned),
        scope: if write {
            "mcp:read mcp:write"
        } else {
            "mcp:read"
        }
        .into(),
        challenge: challenge.to_owned(),
    })
}

fn redirect(origin: &str, uri: &str, state: Option<&str>, result: Result<&str, Error>) -> Reply {
    let mut url = url::Url::parse(uri).map_err(|_| INVALID)?;
    {
        let mut query = url.query_pairs_mut();
        match result {
            Ok(code) => query.append_pair("code", code),
            Err(err) => query.append_pair("error", err.0),
        };
        query.append_pair("iss", origin);
        if let Some(state) = state {
            query.append_pair("state", state);
        }
    }
    Ok(Redirect::to(url.as_str()).into_response())
}

fn cookie_name(conf: &Config) -> &'static str {
    if conf.origin.starts_with("https://") {
        "__Host-goverun-mcp"
    } else {
        "goverun-mcp"
    }
}

fn cookie(conf: &Config, headers: &HeaderMap) -> Result<[u8; 32], Error> {
    let mut cookies = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|v| v.trim().split_once('='))
        .filter(|(k, _)| *k == cookie_name(conf));
    let (_, value) = cookies.next().ok_or(DENIED)?;
    if cookies.next().is_some() || !tokens::is_well_formed(value) {
        return Err(DENIED);
    }
    Ok(tokens::hash(value))
}

fn browser(conf: &Config, headers: &HeaderMap, f: &Fields) -> Result<([u8; 32], [u8; 32]), Error> {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    if origins.next().and_then(|v| v.to_str().ok()) != Some(conf.origin.as_str())
        || origins.next().is_some()
    {
        return Err(DENIED);
    }
    Ok((cookie(conf, headers)?, tokens::hash(f.required("csrf")?)))
}

pub(super) async fn authorize(
    State(rt): State<SharedRuntime>,
    axum::Extension(conf): Settings,
    RawQuery(raw): RawQuery,
) -> Reply {
    let raw = raw.filter(|v| v.len() <= 8192).ok_or(INVALID)?;
    let fields = Fields::parse(raw.as_bytes())?;
    let client = conf.client(fields.required("client_id")?).ok_or(INVALID)?;
    let uri = fields.required("redirect_uri")?;
    if !client.accepts_redirect(uri) {
        return Err(INVALID);
    }
    let auth = match request(client, &conf.resource, &fields) {
        Ok(auth) => auth,
        Err(err) => return redirect(&conf.origin, uri, fields.get("state"), Err(err)),
    };
    let browser = tokens::generate();
    let csrf = tokens::generate();
    let native = accounts::enabled();
    let totp = native && !passkeys::required(rt.pool()).await.map_err(|_| INTERNAL)?;
    let passkey = (native && passkeys::configured())
        .then(passkeys::login_challenge)
        .transpose()
        .map_err(|_| INTERNAL)?;
    let mut tx = rt.pool().begin().await?;
    sqlx::query("DELETE FROM rootcx_system.mcp_requests WHERE expires_at<=statement_timestamp()")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM rootcx_system.mcp_grants WHERE expires_at<=statement_timestamp()")
        .execute(&mut *tx)
        .await?;
    let inserted = sqlx::query(
        "INSERT INTO rootcx_system.mcp_requests(browser,csrf,revision,request_data,passkey)
         SELECT $1,$2,revision,$4,$5 FROM rootcx_system.mcp_policy
         WHERE revision=$3 AND (SELECT count(*) FROM rootcx_system.mcp_requests)<4096",
    )
    .bind(tokens::hash(&browser).as_slice())
    .bind(tokens::hash(&csrf).as_slice())
    .bind(&conf.revision)
    .bind(DbJson(auth))
    .bind(passkey.as_ref().map(|(_, state)| state))
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(Error("temporarily_unavailable"));
    }
    tx.commit().await?;
    let mut response = page::login(
        client,
        &csrf,
        passkey.as_ref().map(|(options, _)| options),
        totp,
        !native,
    );
    let secure = if conf.origin.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    let value = format!(
        "{}={browser}; Path=/; Max-Age=600; HttpOnly; SameSite=Lax{secure}",
        cookie_name(conf)
    );
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&value).map_err(|_| INTERNAL)?,
    );
    Ok(response)
}

pub(super) async fn login(
    State(rt): State<SharedRuntime>,
    axum::Extension(conf): Settings,
    headers: HeaderMap,
    raw: Bytes,
) -> Reply {
    let f = Fields::form(&headers, &raw)?;
    let (browser, csrf) = browser(conf, &headers, &f)?;
    // Claim the login once. Even a failed WebAuthn assertion burns its challenge.
    let passkey: Option<Value> = sqlx::query_scalar(
        "UPDATE rootcx_system.mcp_requests SET csrf=''::bytea
        WHERE browser=$1 AND csrf=$2 AND revision=$3 AND session_id IS NULL
            AND expires_at>clock_timestamp() RETURNING passkey",
    )
    .bind(browser.as_slice())
    .bind(csrf.as_slice())
    .bind(&conf.revision)
    .fetch_optional(rt.pool())
    .await?
    .ok_or(DENIED)?;
    if !accounts::enabled() {
        return oidc::authorize_mcp(rt, &browser).await.map_err(|_| DENIED);
    }
    let result = if let Some(assertion) = f.get("credential") {
        let response = serde_json::from_str(assertion).map_err(|_| INVALID)?;
        passkeys::login(&rt, passkey.ok_or(DENIED)?, response).await
    } else {
        let creds = json!({"email":f.required("email")?,"password":f.required("password")?,"code":f.required("code")?});
        accounts::login(State(rt.clone()), Bytes::from(creds.to_string())).await
    };
    let session = match result {
        Ok(Json(session)) => session,
        Err(ApiError::Unavailable(_)) => return Err(Error("temporarily_unavailable")),
        Err(_) => return Ok(page::login_failed()),
    };
    // The full Core token never goes to the user agent or the OAuth client.
    let token = session["accessToken"].as_str().ok_or(DENIED)?;
    let id = jwt::decode_unscoped(rt.auth_config(), token)
        .map_err(|_| DENIED)?
        .session_id
        .ok_or(DENIED)?;
    signed_in(rt.pool(), conf, &browser, None, id).await
}

fn invalid_oidc() -> ApiError {
    ApiError::Unauthorized("Invalid or expired OAuth login".into())
}

pub(crate) async fn bind_oidc(pool: &PgPool, browser: &[u8], state: &str) -> Result<(), ApiError> {
    let bound = sqlx::query(
        "UPDATE rootcx_system.mcp_requests SET oidc_state=$1
        WHERE browser=$2 AND csrf=''::bytea AND session_id IS NULL AND oidc_state IS NULL
            AND expires_at>clock_timestamp()",
    )
    .bind(tokens::hash(state).as_slice())
    .bind(browser)
    .execute(pool)
    .await?;
    if bound.rows_affected() != 1 {
        return Err(invalid_oidc());
    }
    Ok(())
}

pub(crate) async fn verify_oidc(
    pool: &PgPool,
    headers: &HeaderMap,
    state: &str,
) -> Result<(), ApiError> {
    let conf = config().ok().flatten().ok_or_else(invalid_oidc)?;
    let browser = cookie(conf, headers).map_err(|_| invalid_oidc())?;
    let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM rootcx_system.mcp_requests
        WHERE browser=$1 AND oidc_state=$2 AND revision=$3 AND expires_at>clock_timestamp() AND session_id IS NULL)")
        .bind(browser.as_slice()).bind(tokens::hash(state).as_slice()).bind(&conf.revision)
        .fetch_one(pool).await?;
    if !valid {
        return Err(invalid_oidc());
    }
    Ok(())
}

pub(crate) async fn oidc_return(
    pool: &PgPool,
    headers: &HeaderMap,
    state: &str,
    session: Uuid,
) -> Result<Response, ApiError> {
    let conf = config().ok().flatten().ok_or_else(invalid_oidc)?;
    let browser = cookie(conf, headers).map_err(|_| invalid_oidc())?;
    signed_in(pool, conf, &browser, Some(tokens::hash(state)), session)
        .await
        .map_err(|_| invalid_oidc())
}

async fn signed_in(
    pool: &PgPool,
    conf: &Config,
    browser: &[u8],
    state: Option<[u8; 32]>,
    session: Uuid,
) -> Reply {
    let csrf = tokens::generate();
    let (DbJson(auth), subject, email): (DbJson<Authorization>, Uuid, String) = sqlx::query_as(
        "UPDATE rootcx_system.mcp_requests r SET session_id=s.id,csrf=$1,passkey=NULL,oidc_state=NULL
        FROM rootcx_system.sessions s JOIN rootcx_system.users u ON u.id=s.user_id
        WHERE r.browser=$2 AND r.csrf=''::bytea AND r.revision=$3 AND r.session_id IS NULL
            AND r.oidc_state IS NOT DISTINCT FROM $4 AND r.expires_at>clock_timestamp()
            AND s.id=$5 AND s.expires_at>clock_timestamp() AND u.disabled_at IS NULL
            AND NOT u.is_system AND u.kind='human' RETURNING r.request_data,u.id,u.email")
        .bind(tokens::hash(&csrf).as_slice()).bind(browser).bind(&conf.revision)
        .bind(state.as_ref().map(|s| s.as_slice())).bind(session)
        .fetch_optional(pool).await?.ok_or(DENIED)?;
    let client = conf.client(&auth.client_id).ok_or(DENIED)?;
    let access = page::Access::load(pool, subject, client, &auth.scope).await?;
    Ok(page::consent(
        client,
        &access,
        &csrf,
        &email,
        &auth.redirect,
    ))
}

pub(super) async fn consent(
    State(rt): State<SharedRuntime>,
    axum::Extension(conf): Settings,
    headers: HeaderMap,
    raw: Bytes,
) -> Reply {
    let f = Fields::form(&headers, &raw)?;
    let (browser, csrf) = browser(conf, &headers, &f)?;
    let approved = match f.required("decision")? {
        "allow" => true,
        "deny" => false,
        _ => return Err(INVALID),
    };
    let mut tx = rt.pool().begin().await?;
    let row = sqlx::query(
        "DELETE FROM rootcx_system.mcp_requests r USING rootcx_system.sessions s
        WHERE r.browser=$1 AND r.csrf=$2 AND r.revision=$3 AND r.expires_at>clock_timestamp()
        AND r.session_id=s.id AND s.expires_at>clock_timestamp()
        RETURNING r.request_data,s.id,s.user_id",
    )
    .bind(browser.as_slice())
    .bind(csrf.as_slice())
    .bind(&conf.revision)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(DENIED)?;
    let session: Uuid = row.try_get("id")?;
    let subject = row.try_get("user_id")?;
    let DbJson(auth): DbJson<Authorization> = row.try_get("request_data")?;
    let client = conf.client(&auth.client_id).ok_or(DENIED)?;
    let id = Uuid::new_v4();
    let mut code = None;
    if approved {
        let inserted = sqlx::query(
            "INSERT INTO rootcx_system.mcp_grants
                (id,session_id,user_id,client_id,policy,revision,resource,scope,redirect_uri,challenge,
                 expires_at,absolute_expires_at)
            SELECT $1,s.id,s.user_id,$3,$4,p.revision,$6,$7,$8,$9,
                least(cap.deadline,statement_timestamp()+make_interval(hours=>$12)),cap.deadline
            FROM rootcx_system.sessions s CROSS JOIN rootcx_system.mcp_policy p
            CROSS JOIN LATERAL (SELECT least(statement_timestamp()+make_interval(hours=>$11),
                CASE WHEN NOT $13 THEN s.expires_at END) AS deadline) cap
            WHERE s.id=$2 AND s.expires_at>clock_timestamp() AND p.revision=$5
                AND rootcx_system.has_permission(s.user_id,$10)
            FOR SHARE OF s,p")
            .bind(id).bind(session).bind(&client.client_id).bind(&client.policy).bind(&conf.revision)
            .bind(&conf.resource).bind(&auth.scope).bind(&auth.redirect).bind(&auth.challenge)
            .bind(client.permission()).bind(client.grant_ttl_hours).bind(client.idle_hours())
            .bind(crate::routes::accounts::enabled()).execute(&mut *tx).await?;
        if inserted.rows_affected() == 1 {
            match revalidate_in(&mut tx, id).await {
                Ok(_) => code = Some(token::mint(&mut tx, id, "code", 60).await?),
                Err(ApiError::Unauthorized(_)) => grant::revoke(&mut tx, id).await?,
                Err(_) => return Err(INTERNAL),
            }
        }
    }
    grant::event(
        &mut tx,
        code.as_ref().map(|_| id),
        subject,
        client,
        &auth.scope,
        if approved { "allow" } else { "deny" },
        code.is_some(),
    )
    .await?;
    tx.commit().await?;
    redirect(
        &conf.origin,
        &auth.redirect,
        auth.state.as_deref(),
        code.as_deref().ok_or(DENIED),
    )
}

#[cfg(test)]
mod tests {
    use super::super::tests::{RESOURCE, client};
    use super::*;

    #[test]
    fn only_s256_code_and_approved_scopes_and_resource() {
        let c = client();
        let base = format!(
            "response_type=code&resource={RESOURCE}&redirect_uri=https://client.test/return&code_challenge={}&code_challenge_method=S256",
            tokens::generate()
        );
        assert!(request(&c, RESOURCE, &Fields::parse(base.as_bytes()).unwrap()).is_ok());
        for raw in [
            base.replace("S256", "plain"),
            base.replace("type=code", "type=token"),
            base.replace(RESOURCE, "https://other.test/mcp"),
            format!("{base}&scope=mcp:read+mcp:write"),
        ] {
            assert!(request(&c, RESOURCE, &Fields::parse(raw.as_bytes()).unwrap()).is_err());
        }
        assert!(Fields::parse(format!("{base}&%72esource={RESOURCE}").as_bytes()).is_err());
    }

    #[test]
    fn consent_requires_same_origin_and_unambiguous_cookie() {
        let conf = Config {
            origin: "https://core.test".into(),
            resource: RESOURCE.into(),
            revision: String::new(),
            clients: vec![client()],
        };
        let fields = Fields::parse(b"csrf=token").unwrap();
        let mut headers = HeaderMap::new();
        let value =
            HeaderValue::from_str(&format!("__Host-goverun-mcp={}", tokens::generate())).unwrap();
        headers.insert(header::COOKIE, value.clone());
        assert!(browser(&conf, &headers, &fields).is_err());
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://client.test"),
        );
        assert!(browser(&conf, &headers, &fields).is_err());
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://core.test"),
        );
        assert!(browser(&conf, &headers, &fields).is_ok());
        headers.append(header::COOKIE, value);
        assert!(browser(&conf, &headers, &fields).is_err());
    }
}
