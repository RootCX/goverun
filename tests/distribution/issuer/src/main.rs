//! Synthetic identities on a disposable test network. No production accounts.
use axum::{
    Form, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::Redirect,
    routing::{get, post},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64},
};
use rand::rngs::OsRng;
use rsa::{
    RsaPrivateKey,
    pkcs1v15::SigningKey,
    signature::{RandomizedSigner, SignatureEncoding},
    traits::PublicKeyParts,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use url::Url;
use uuid::Uuid;

const ISSUER: &str = "http://identity:9340";
const CALLBACK: &str = "http://control:9100/api/v1/auth/oidc/callback";
const BAD: StatusCode = StatusCode::BAD_REQUEST;

struct Provider {
    authorization: String,
    signer: SigningKey<Sha256>,
    keys: Value,
    grants: Mutex<HashMap<String, Grant>>,
}

struct Grant {
    sub: String,
    nonce: String,
    challenge: String,
    issued: Instant,
}

async fn discovery() -> Json<Value> {
    Json(json!({
        "issuer":ISSUER, "authorization_endpoint":format!("{ISSUER}/authorize"),
        "token_endpoint":format!("{ISSUER}/token"), "jwks_uri":format!("{ISSUER}/keys"),
        "response_types_supported":["code"], "subject_types_supported":["public"],
        "id_token_signing_alg_values_supported":["RS256"]
    }))
}

async fn jwks(State(provider): State<Arc<Provider>>) -> Json<Value> {
    Json(provider.keys.clone())
}

#[derive(Deserialize)]
struct Request {
    client_id: String,
    redirect_uri: String,
    state: String,
    nonce: String,
    code_challenge_method: String,
    code_challenge: String,
    response_type: String,
}

async fn authorize(
    State(provider): State<Arc<Provider>>,
    headers: HeaderMap,
    Query(request): Query<Request>,
) -> Result<Redirect, StatusCode> {
    let sub = headers
        .get("x-test-user")
        .and_then(|v| v.to_str().ok())
        .ok_or(BAD)?;
    if !matches!(
        sub,
        "director" | "paul" | "replacement" | "Renard" | "renard"
    ) || request.client_id != "trial"
        || request.redirect_uri != CALLBACK
        || request.state.is_empty()
        || request.nonce.is_empty()
        || request.response_type != "code"
        || request.code_challenge_method != "S256"
        || request.code_challenge.is_empty()
    {
        return Err(BAD);
    }
    let code = Uuid::new_v4().to_string();
    let grant = Grant {
        sub: sub.to_owned(),
        nonce: request.nonce,
        challenge: request.code_challenge,
        issued: Instant::now(),
    };
    provider.grants.lock().unwrap().insert(code.clone(), grant);
    let mut redirect = Url::parse(CALLBACK).unwrap();
    redirect
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &request.state);
    Ok(Redirect::to(redirect.as_str()))
}

#[derive(Deserialize)]
struct Exchange {
    code: String,
    code_verifier: String,
    grant_type: String,
    redirect_uri: String,
}

async fn token(
    State(provider): State<Arc<Provider>>,
    headers: HeaderMap,
    Form(form): Form<Exchange>,
) -> Result<Json<Value>, StatusCode> {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(&provider.authorization) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let grant = provider
        .grants
        .lock()
        .unwrap()
        .remove(&form.code)
        .ok_or(BAD)?;
    if form.grant_type != "authorization_code"
        || form.redirect_uri != CALLBACK
        || grant.issued.elapsed() > Duration::from_secs(60)
        || form.code_verifier.is_empty()
        || B64.encode(Sha256::digest(form.code_verifier)) != grant.challenge
    {
        return Err(BAD);
    }

    // One subject deliberately collides with the existing administrator's email.
    let email = match grant.sub.as_str() {
        "replacement" => "director@trial.invalid".to_owned(),
        sub => format!("{sub}@trial.invalid"),
    };
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let claims = json!({
        "iss":ISSUER, "aud":"trial", "sub":grant.sub, "email":email,
        "email_verified":true, "iat":now, "exp":now+60, "nonce":grant.nonce
    });
    let header = B64.encode(br#"{"alg":"RS256","kid":"local"}"#);
    let payload = format!("{header}.{}", B64.encode(claims.to_string()));
    let signature = provider
        .signer
        .sign_with_rng(&mut OsRng, payload.as_bytes());
    Ok(Json(json!({
        "access_token":Uuid::new_v4().to_string(), "token_type":"Bearer",
        "id_token":format!("{payload}.{}", B64.encode(signature.to_bytes()))
    })))
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let secret = env::var("TEST_CLIENT_SECRET").expect("Missing disposable client secret");
    assert!(!secret.is_empty());
    let key = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
    let keys = json!({"keys":[{
        "kty":"RSA","kid":"local","alg":"RS256","use":"sig",
        "n":B64.encode(key.n().to_bytes_be()),"e":B64.encode(key.e().to_bytes_be())
    }]});
    let provider = Provider {
        authorization: format!("Basic {}", STANDARD.encode(format!("trial:{secret}"))),
        signer: SigningKey::new(key),
        keys,
        grants: Mutex::default(),
    };
    let router = Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/keys", get(jwks))
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .with_state(Arc::new(provider));
    let listener = tokio::net::TcpListener::bind("0.0.0.0:9340").await.unwrap();
    axum::serve(listener, router).await.unwrap();
}
