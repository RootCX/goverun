use super::*;
use axum::{body::Bytes, extract::State};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use sqlx::{PgConnection, Row};

const CLIENT: Error = Error("invalid_client");
const GRANT: Error = Error("invalid_grant");
const ACCESS_SECONDS: i64 = 300;

fn basic(header: &HeaderValue) -> Result<(String, String), Error> {
    let (scheme, encoded) = header
        .to_str()
        .map_err(|_| CLIENT)?
        .split_once(' ')
        .ok_or(CLIENT)?;
    if !scheme.eq_ignore_ascii_case("Basic") {
        return Err(CLIENT);
    }
    let raw = STANDARD.decode(encoded).map_err(|_| CLIENT)?;
    let (id, secret) = std::str::from_utf8(&raw)
        .map_err(|_| CLIENT)?
        .split_once(':')
        .ok_or(CLIENT)?;
    let decode = |s: &str| {
        url::form_urlencoded::parse(format!("x={s}").as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .ok_or(CLIENT)
    };
    if raw.contains(&b'&') {
        return Err(CLIENT);
    }
    Ok((decode(id)?, decode(secret)?))
}

fn client<'a>(conf: &'a Config, headers: &HeaderMap, f: &Fields) -> Result<&'a Client, Error> {
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let basic = auth.next().map(basic).transpose()?;
    if auth.next().is_some()
        || f.get("client_assertion").is_some()
        || basic.as_ref().is_some_and(|(id, _)| {
            f.get("client_secret").is_some() || f.get("client_id").is_some_and(|body| body != id)
        })
    {
        return Err(INVALID);
    }
    let id = basic
        .as_ref()
        .map(|p| p.0.as_str())
        .or(f.get("client_id"))
        .ok_or(CLIENT)?;
    let client = conf.client(id).ok_or(CLIENT)?;
    let secret = basic
        .as_ref()
        .map(|p| p.1.as_str())
        .or(f.get("client_secret"));
    match (&client.client_secret_sha256, secret) {
        (None, None) => Ok(client),
        (Some(expected), Some(secret))
            if !secret.is_empty()
                && tokens::verify(
                    &hex::decode(expected).map_err(|_| CLIENT)?,
                    &tokens::hash(secret),
                ) =>
        {
            Ok(client)
        }
        _ => Err(CLIENT),
    }
}

fn proof(verifier: &str, challenge: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c))
        && tokens::verify(
            URL_SAFE_NO_PAD.encode(tokens::hash(verifier)).as_bytes(),
            challenge.as_bytes(),
        )
}

pub(super) async fn exchange(
    State(rt): State<SharedRuntime>,
    axum::Extension(conf): Settings,
    headers: HeaderMap,
    raw: Bytes,
) -> Reply {
    let f = Fields::form(&headers, &raw)?;
    let client = client(conf, &headers, &f)?;
    redeem(rt.pool(), conf, client, &f).await
}

async fn redeem(pool: &PgPool, conf: &Config, client: &Client, f: &Fields) -> Reply {
    let kind = match f.required("grant_type")? {
        "authorization_code" => "code",
        "refresh_token" => "refresh",
        _ => return Err(Error("unsupported_grant_type")),
    };
    if f.get("resource") != Some(conf.resource.as_str()) {
        return Err(Error("invalid_target"));
    }
    let value = f.required(if kind == "code" {
        "code"
    } else {
        "refresh_token"
    })?;
    if !tokens::is_well_formed(value) {
        return Err(GRANT);
    }
    let digest = tokens::hash(value);
    let mut tx = pool.begin().await?;
    let row = sqlx::query("SELECT g.id,g.user_id,g.scope,g.redirect_uri,g.challenge,c.consumed,
            c.expires_at>clock_timestamp() AS fresh
        FROM rootcx_system.mcp_credentials c JOIN rootcx_system.mcp_grants g ON g.id=c.grant_id
        WHERE c.digest=$1 AND c.kind=$2 AND g.client_id=$3 AND g.revision=$4 AND g.revoked_at IS NULL
        FOR UPDATE OF g,c")
        .bind(digest.as_slice()).bind(kind).bind(&client.client_id).bind(&conf.revision)
        .fetch_optional(&mut *tx).await?.ok_or(GRANT)?;
    let id = row.try_get("id")?;
    let subject = row.try_get("user_id")?;
    let scope: &str = row.try_get("scope")?;
    if kind == "code"
        && (f.required("redirect_uri")? != row.try_get::<&str, _>("redirect_uri")?
            || !proof(f.required("code_verifier")?, row.try_get("challenge")?))
    {
        grant::event(&mut tx, Some(id), subject, client, scope, "code", false).await?;
        tx.commit().await?;
        return Err(GRANT);
    }
    if row.try_get::<bool, _>("consumed")? {
        grant::revoke(&mut tx, id).await?;
        grant::event(&mut tx, Some(id), subject, client, scope, "replay", false).await?;
        tx.commit().await?;
        return Err(GRANT);
    }
    if !row.try_get::<bool, _>("fresh")? {
        return Err(GRANT);
    }
    let live = match revalidate_in(&mut tx, id).await {
        Ok(grant) => grant,
        Err(crate::api_error::ApiError::Unauthorized(_)) => {
            grant::revoke(&mut tx, id).await?;
            grant::event(&mut tx, Some(id), subject, client, scope, kind, false).await?;
            tx.commit().await?;
            return Err(GRANT);
        }
        Err(_) => return Err(INTERNAL),
    };
    if let Some(requested) = f.get("scope")
        && requested
            .split(' ')
            .map(str::to_owned)
            .collect::<std::collections::HashSet<_>>()
            != live.scopes
    {
        return Err(Error("invalid_scope"));
    }
    sqlx::query(
        "UPDATE rootcx_system.mcp_credentials SET consumed=true
        WHERE grant_id=$1 AND NOT consumed AND (digest=$2 OR kind='access')",
    )
    .bind(id)
    .bind(digest.as_slice())
    .execute(&mut *tx)
    .await?;
    // Only a valid, single-use exchange can move the idle deadline.
    // Keep the original consent limit even if the client keeps refreshing.
    let deadline: i64 = sqlx::query_scalar(
        "UPDATE rootcx_system.mcp_grants SET expires_at=least(
            coalesce(absolute_expires_at,expires_at),clock_timestamp()+make_interval(hours=>$2))
         WHERE id=$1 AND expires_at>clock_timestamp() AND revoked_at IS NULL
         RETURNING floor(extract(epoch FROM expires_at))::bigint",
    )
    .bind(id)
    .bind(client.idle_hours())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(GRANT)?;
    let remaining = (deadline - chrono::Utc::now().timestamp()).min(ACCESS_SECONDS);
    if remaining <= 0 {
        return Err(GRANT);
    }
    let access = mint(&mut tx, id, "access", remaining).await?;
    let refresh = mint(
        &mut tx,
        id,
        "refresh",
        i64::from(client.idle_hours()) * 3600,
    )
    .await?;
    grant::event(&mut tx, Some(id), subject, client, scope, kind, true).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"access_token":access,"token_type":"Bearer","expires_in":remaining,
        "refresh_token":refresh,"scope":scope}),
    )
    .into_response())
}

pub(super) async fn mint(
    db: &mut PgConnection,
    id: Uuid,
    kind: &str,
    ttl: i64,
) -> Result<String, Error> {
    let credential = tokens::generate();
    sqlx::query(
        "INSERT INTO rootcx_system.mcp_credentials(digest,grant_id,kind,expires_at)
        SELECT $1,id,$3,least(expires_at,clock_timestamp()+make_interval(secs=>$4))
        FROM rootcx_system.mcp_grants WHERE id=$2",
    )
    .bind(tokens::hash(&credential).as_slice())
    .bind(id)
    .bind(kind)
    .bind(ttl as f64)
    .execute(db)
    .await?;
    Ok(credential)
}

pub(super) async fn revoke(
    State(rt): State<SharedRuntime>,
    axum::Extension(conf): Settings,
    headers: HeaderMap,
    raw: Bytes,
) -> Reply {
    let f = Fields::form(&headers, &raw)?;
    let client = client(conf, &headers, &f)?;
    let token = f.required("token")?;
    let mut tx = rt.pool().begin().await?;
    let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        "UPDATE rootcx_system.mcp_grants g SET revoked_at=clock_timestamp()
        FROM rootcx_system.mcp_credentials c WHERE c.grant_id=g.id AND c.digest=$1
            AND c.kind IN ('refresh','access') AND g.client_id=$2 AND g.revoked_at IS NULL
        RETURNING g.id,g.user_id,g.scope",
    )
    .bind(tokens::hash(token).as_slice())
    .bind(&client.client_id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((id, subject, scope)) = row {
        grant::event(&mut tx, Some(id), subject, client, &scope, "revoke", true).await?;
    }
    tx.commit().await?;
    Ok(StatusCode::OK.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc7636_vector_and_invalid_verifiers() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert!(proof(verifier, challenge));
        assert!(!proof(verifier, verifier));
        for v in ["x".repeat(42), "x".repeat(129), format!("{verifier}=")] {
            assert!(!proof(&v, &URL_SAFE_NO_PAD.encode(tokens::hash(&v))));
        }
    }

    #[test]
    fn confidential_auth_methods_cannot_be_combined_or_downgraded() {
        let secret = tokens::generate();
        let mut client_metadata = super::super::tests::client();
        client_metadata.client_secret_sha256 = Some(hex::encode(tokens::hash(&secret)));
        let conf = Config {
            clients: vec![client_metadata],
            origin: String::new(),
            resource: String::new(),
            revision: String::new(),
        };
        let mut headers = HeaderMap::new();
        let id = Fields::parse(b"client_id=client").unwrap();
        let post =
            Fields::parse(format!("client_id=client&client_secret={secret}").as_bytes()).unwrap();
        assert!(client(&conf, &headers, &id).is_err());
        assert!(client(&conf, &headers, &post).is_ok());
        let value = format!("Basic {}", STANDARD.encode(format!("client:{secret}")));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&value).unwrap(),
        );
        assert!(client(&conf, &headers, &id).is_ok());
        assert!(client(&conf, &headers, &post).is_err());
        headers.append(
            header::AUTHORIZATION,
            HeaderValue::from_str(&value).unwrap(),
        );
        assert!(client(&conf, &headers, &id).is_err());
    }
}
