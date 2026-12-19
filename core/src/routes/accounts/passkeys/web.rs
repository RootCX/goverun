use super::*;
use axum::{http::header, response::Html};

pub(super) async fn page() -> impl axum::response::IntoResponse {
    let nonce = tokens::generate();
    let policy = format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    );
    (
        [
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::REFERRER_POLICY, "no-referrer".into()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
            (header::X_FRAME_OPTIONS, "DENY".into()),
            (
                header::HeaderName::from_static("cross-origin-opener-policy"),
                "same-origin".into(),
            ),
            (
                header::HeaderName::from_static("permissions-policy"),
                "publickey-credentials-get=(self), publickey-credentials-create=(self)".into(),
            ),
        ],
        Html(include_str!("page.html").replace("__NONCE__", &nonce)),
    )
}

fn browser(headers: &HeaderMap) -> Result<(), ApiError> {
    let origin = std::env::var("GOVERUN_PASSKEY_ORIGIN").map_err(|_| denied())?;
    if headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(origin.as_str()) {
        return Err(denied());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    ticket: String,
}

pub(super) async fn options(
    State(rt): State<SharedRuntime>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    browser(&headers)?;
    let Ticket { ticket } = parse(&bytes)?;
    let options = sqlx::query_scalar(
        "SELECT options FROM rootcx_system.native_ceremonies
        WHERE ticket=$1 AND response IS NULL AND expires_at>now()",
    )
    .bind(tokens::hash(&ticket).as_slice())
    .fetch_optional(rt.pool())
    .await?
    .ok_or_else(denied)?;
    Ok(Json(options))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Complete {
    ticket: String,
    credential: Value,
}

pub(super) async fn complete(
    State(rt): State<SharedRuntime>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    browser(&headers)?;
    let Complete { ticket, credential } = parse(&bytes)?;
    let code = tokens::generate();
    let result=sqlx::query("UPDATE rootcx_system.native_ceremonies SET grant_digest=$1,response=$2,
        expires_at=least(expires_at,now()+interval '30 seconds') WHERE ticket=$3 AND response IS NULL AND expires_at>now()")
        .bind(tokens::hash(&code).as_slice()).bind(credential).bind(tokens::hash(&ticket).as_slice())
        .execute(rt.pool()).await?;
    if result.rows_affected() != 1 {
        return Err(denied());
    }
    Ok(Json(json!({"code":code})))
}
