use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    Client, RequestBuilder,
    multipart::{Form, Part},
    redirect::Policy,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub access_token: String,
    pub refresh_token: String,
    pub user: Value,
}

pub struct Core {
    client: Client,
    token: String,
}

impl Core {
    pub fn new(token: String) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .no_proxy()
                .retry(reqwest::retry::never())
                .redirect(Policy::none())
                .timeout(Duration::from_secs(120))
                .build()?,
            token,
        })
    }
    fn request(&self, method: reqwest::Method, path: &str) -> RequestBuilder {
        let r = self
            .client
            .request(method, format!("http://core:9100/api/v1/{path}"));
        if self.token.is_empty() {
            r
        } else {
            r.bearer_auth(&self.token)
        }
    }
    async fn send(request: RequestBuilder, path: &str) -> Result<Value> {
        let r = request
            .send()
            .await
            .context("Start the server with ./goverun up.")?;
        let status = r.status();
        if !status.is_success() {
            // Never forward authentication response bodies to the terminal.
            if path.starts_with("auth/") {
                bail!("/{path} returned HTTP {}.", status.as_u16())
            }
            let detail = r.json::<Value>().await.unwrap_or_default();
            let error = detail["error"]
                .as_str()
                .unwrap_or("")
                .chars()
                .filter(|c| !c.is_control())
                .take(512)
                .collect::<String>();
            bail!("/{path} returned HTTP {}. {error}", status.as_u16())
        }
        r.json().await.context("Invalid Core response.")
    }
    pub async fn get(&self, path: &str) -> Result<Value> {
        Self::send(self.request(reqwest::Method::GET, path), path).await
    }
    pub async fn post(&self, path: &str, input: Value) -> Result<Value> {
        Self::send(self.request(reqwest::Method::POST, path).json(&input), path).await
    }
    pub async fn patch(&self, path: &str, input: Value) -> Result<Value> {
        Self::send(
            self.request(reqwest::Method::PATCH, path).json(&input),
            path,
        )
        .await
    }
    pub async fn seed(&self, app: &str, bytes: Vec<u8>) -> Result<Value> {
        let path = format!("apps/{app}/development-seed");
        Self::send(
            self.request(reqwest::Method::POST, &path)
                .header("Content-Type", "application/json")
                .body(bytes),
            &path,
        )
        .await
    }
    pub async fn archive(&self, app: &str, bytes: Vec<u8>) -> Result<()> {
        let path = format!("apps/{app}/releases");
        let archive = Part::bytes(bytes)
            .file_name("release.tar")
            .mime_str("application/octet-stream")?;
        let result = Self::send(
            self.request(reqwest::Method::POST, &path)
                .multipart(Form::new().part("archive", archive)),
            &path,
        )
        .await?;
        let digest = result["digest"]
            .as_str()
            .and_then(|s| s.strip_prefix("sha256:"))
            .context("Missing release digest.")?;
        ensure!(
            digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit()),
            "Invalid release digest."
        );
        println!("Deployed {app} · {}", &digest[..12]);
        Ok(())
    }
    pub async fn session(&self, token: &str) -> Result<Session> {
        Ok(serde_json::from_value(
            self.post("auth/magic-link/consume", json!({"token":token}))
                .await?,
        )?)
    }
    pub async fn logout(&self, session: &Session) -> Result<()> {
        self.post("auth/logout", json!({"refreshToken":session.refresh_token}))
            .await?;
        Ok(())
    }
}
