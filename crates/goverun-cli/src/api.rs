use crate::{
    args::Args,
    platform::{profile, sha256},
    project::origin,
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    Method,
    blocking::{Client, Response},
    redirect, retry,
};
use serde_json::Value;
use std::{env, fs, path::PathBuf, sync::LazyLock, time::Duration};
use uuid::Uuid;

pub fn safe(text: &str) -> String {
    static CONTROLS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]").unwrap());
    CONTROLS.replace_all(text, "").into_owned()
}

pub fn display(value: &Value) -> String {
    match value {
        Value::String(s) => safe(s),
        Value::Null => "—".into(),
        other => safe(&other.to_string()),
    }
}

pub fn uuid(text: &str) -> bool {
    Uuid::try_parse(text).is_ok_and(|id| id.to_string() == text)
}

pub fn positive_id(text: &str) -> bool {
    matches!(text.as_bytes().first(), Some(b'1'..=b'9')) && text.parse::<i64>().is_ok()
}

pub fn hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub fn session_file(server: &str) -> Result<PathBuf> {
    Ok(profile()?.join("sessions").join(sha256(server)))
}

pub fn access_token(server: &str, file: Option<&str>) -> Result<String> {
    let source = if let Some(file) = file {
        fs::read_to_string(file)?
    } else if let Ok(token) = env::var("GOVERUN_TOKEN")
        && !token.is_empty()
    {
        if let Ok(configured) = env::var("GOVERUN_SERVER") {
            ensure!(
                origin(&configured)? == server,
                "GOVERUN_TOKEN belongs to another server. Use a token file for this server."
            );
        }
        token
    } else {
        fs::read_to_string(session_file(server)?)
            .with_context(|| format!("Sign in with goverun login --server {server}"))?
    };
    let token = source.trim();
    ensure!(
        !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
        "Provide a Goverun access token via GOVERUN_TOKEN or --token-file."
    );
    Ok(token.into())
}

pub fn local_origin() -> Result<String> {
    let port = env::var("GOVERUN_CORE_PORT").unwrap_or_else(|_| "9100".into());
    ensure!(
        positive_id(&port) && port.parse::<u16>().is_ok(),
        "Invalid local Core port."
    );
    Ok(format!("http://127.0.0.1:{port}"))
}

pub fn selected_server(args: &Args) -> Result<String> {
    if let Some(server) = args.get("server") {
        origin(server)
    } else if let Ok(server) = env::var("GOVERUN_SERVER") {
        origin(&server)
    } else {
        local_origin()
    }
}

#[derive(Debug)]
pub struct HttpError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for HttpError {}

pub struct Core {
    pub server: String,
    client: Client,
    token: Option<String>,
}

impl Core {
    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }
    pub fn new(server: &str, token: Option<String>) -> Result<Self> {
        let client = Client::builder()
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .build()?;
        Ok(Self {
            server: origin(server)?,
            client,
            token,
        })
    }

    pub fn authenticated(server: &str, args: &Args) -> Result<Self> {
        Self::new(server, Some(access_token(server, args.get("token-file"))?))
    }

    pub fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
        timeout: u64,
    ) -> Result<Response> {
        let mut req = self
            .client
            .request(method, format!("{}/api/v1/{path}", self.server))
            .timeout(Duration::from_secs(timeout))
            .header("content-type", "application/json");
        if self.server.starts_with("http://") {
            req = req.header("connection", "close");
        }
        if let Some(token) = &self.token {
            req = req.bearer_auth(token);
        }
        if let Some(data) = body {
            req = req.body(data);
        }
        req.send().map_err(|_| {
            anyhow::anyhow!(
                "Cannot reach Goverun at {}. Check the address and TLS certificate.",
                self.server
            )
        })
    }

    pub fn signed_in(server: &str) -> Result<Option<Self>> {
        if !session_file(server)?.try_exists()? {
            return Ok(None);
        }
        let api = Self::authenticated(server, &Args::default())?;
        match api.private_json("auth/me", None, "auth/me") {
            Ok(_) => Ok(Some(api)),
            Err(e)
                if e.downcast_ref::<HttpError>()
                    .is_some_and(|s| s.status == 401) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    pub fn private_json(&self, path: &str, body: Option<Value>, permission: &str) -> Result<Value> {
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let response = self.request(method, path, body.map(|v| v.to_string().into_bytes()), 15)?;
        if !response.status().is_success() {
            let code = response.status().as_u16();
            let hint = match code {
                401 => format!(". Sign in with goverun login --server {}", self.server),
                403 => format!(". Check access to {permission}"),
                _ => String::new(),
            };
            bail!(HttpError {
                status: code,
                message: format!("Core request returned HTTP {code}{hint}")
            });
        }
        response.json().context("Invalid response from Core.")
    }
}
