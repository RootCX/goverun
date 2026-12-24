//! Only used on disposable projects without a native organization. Fixture
//! authority and synthetic users never share an account or a saved session.
use crate::{
    Operation, contract,
    core::{Core, Session},
    database, port,
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;
use url::Url;

pub async fn authenticate(db: &Client) -> Result<Session> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random)
        .map_err(|_| anyhow::anyhow!("Unable to initialize the test project."))?;
    let nonce = URL_SAFE_NO_PAD.encode(random);
    let digest = Sha256::digest(nonce.as_bytes());
    db.execute("INSERT INTO rootcx_system.magic_link_tokens(token_hash,email,roles,created_by,expires_at)
        VALUES ($1,'operator@example.invalid',ARRAY['admin'],'00000000-0000-0000-0000-000000000001',now()+interval '1 minute')",
        &[&&digest[..]]).await?;
    Core::new(String::new())?.session(&nonce).await
}

pub struct Fixture<'a> {
    op: &'a Operation<'a>,
    api: &'a Core,
    db: &'a Client,
    role: String,
    email: String,
}
impl<'a> Fixture<'a> {
    pub fn new(op: &'a Operation<'a>, api: &'a Core, db: &'a Client) -> Self {
        Self {
            op,
            api,
            db,
            role: format!("local:{}:{}", op.app, op.user),
            email: op.email(),
        }
    }
    async fn access(&self, entities: &[String], mode: &str, exists: bool) -> Result<()> {
        let app = self.op.app;
        let policy = if self.op.web && mode != "none" {
            database::policy(self.db, app).await?
        } else {
            None
        };
        let mut keys =
            contract::permissions(app, entities, mode, policy.as_ref().map(|p| &p.tables))?;
        if self.op.web && mode != "none" {
            keys.push(format!("app:{app}:invoke"))
        }
        if exists {
            self.api
                .patch(
                    &format!("roles/{}", self.role.replace(':', "%3A")),
                    json!({"permissions":keys}),
                )
                .await?;
        } else {
            self.api
                .post("roles", json!({"name":self.role,"permissions":keys}))
                .await?;
        }
        println!("{} · {mode}", self.email);
        Ok(())
    }

    async fn invitation(&self) -> Result<Url> {
        let origin = format!("http://127.0.0.1:{}", port("GOVERUN_CORE_PORT", 9100)?);
        let link = self
            .api
            .post(
                "auth/magic-link/generate",
                json!({"email":self.email,"roles":[self.role],"tokenDelivery":"nonce",
            "expiresInSeconds":600,"redirectUri":format!("{origin}/apps/{}/",self.op.app)}),
            )
            .await?;
        Ok(Url::parse(
            link["magicLinkUrl"]
                .as_str()
                .context("Missing invitation.")?,
        )?)
    }

    async fn session(&self) -> Result<Session> {
        let link = self.invitation().await?;
        let nonce = link
            .query_pairs()
            .find(|(k, _)| k == "token")
            .context("Missing invitation.")?
            .1;
        self.api.session(&nonce).await
    }

    async fn login(&self) -> Result<()> {
        if self.op.web {
            let session = self.session().await?;
            let result = Core::new(session.access_token.clone())?
                .post(&format!("apps/{}/web-session", self.op.app), json!({}))
                .await;
            self.api.logout(&session).await?;
            let url = result?["url"]
                .as_str()
                .context("Missing sign-in link.")?
                .to_owned();
            let origin = format!(
                "http://{}.localhost:{}",
                self.op.app.replace('_', "-"),
                port("GOVERUN_WEB_PORT", 9101)?
            );
            ensure!(
                url.starts_with(&format!("{origin}/.goverun/login#"))
                    && !url.chars().any(char::is_control),
                "Invalid sign-in link."
            );
            println!("Open this link within 90 seconds as {}\n{url}", self.email)
        } else {
            let url = self.invitation().await?;
            println!(
                "Open this one-time link within 10 minutes as {}\nhttp://127.0.0.1:{}{}",
                self.email,
                port("GOVERUN_CORE_PORT", 9100)?,
                &url[url::Position::BeforePath..url::Position::AfterQuery]
            );
        }
        Ok(())
    }

    async fn identity(&self, enabled: bool, customer: &str, operation: &str) -> Result<()> {
        let app = self.op.app;
        let policy = database::policy(self.db, app)
            .await?
            .filter(|p| {
                p.tables
                    .values()
                    .any(|r| r.scope.as_deref() == Some("mapped"))
            })
            .context("Deploy a local policy with a mapped table first.")?;
        let id = if operation == "link" {
            ensure!(
                enabled,
                "First run goverun access {app} viewer {}",
                self.op.user
            );
            let session = self.session().await?;
            self.api.logout(&session).await?;
            session.user["id"].clone()
        } else {
            self.api
                .get("users")
                .await?
                .as_array()
                .and_then(|v| v.iter().find(|u| u["email"] == self.email))
                .context("Unknown local test user.")?["id"]
                .clone()
        };
        ensure!(id.is_string(), "Unknown local test user.");
        self.api
            .post(
                &format!("apps/{app}/deployments/identities"),
                json!({"user":id,"customerId":customer,"action":operation,"plan":policy.plan}),
            )
            .await?;
        println!("{} · {operation}ed customer {customer}", self.email);
        Ok(())
    }

    async fn samples(&self, input: &Value) -> Result<()> {
        let app = self.op.app;
        let policy = database::policy(self.db, app)
            .await?
            .context("An active local policy is required for synthetic data.")?;
        let mut customer = None;
        for (table, rows) in input.as_object().context("Expected synthetic rows.")? {
            let rows = rows.as_array().context("Expected synthetic rows.")?;
            let rule = policy
                .tables
                .get(table)
                .context("Expected a shared catalog.")?;
            if rule.scope.as_deref() == Some("mapped") && rule.owner.as_deref() == Some("id") {
                let error = "Expected one synthetic customer for the local developer.";
                ensure!(customer.is_none() && rows.len() == 1, "{error}");
                customer = Some(
                    rows[0]["id"]
                        .as_u64()
                        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
                        .context(error)?,
                );
            } else {
                ensure!(
                    rule.scope.as_deref() == Some("shared"),
                    "Expected a shared catalog."
                )
            }
            self.api
                .post(
                    &format!("apps/{app}/development-seed"),
                    json!({"table":table,"rows":rows}),
                )
                .await?;
            println!("Local sample · {table} · {} synthetic rows", rows.len())
        }
        if let Some(id) = customer {
            self.identity(true, &id.to_string(), "link").await?
        }
        Ok(())
    }

    async fn audit(&self) -> Result<()> {
        let app = self.op.app;
        if self.op.web {
            database::audit(self.db, app).await?
        }
        let users = self.api.get("users").await?;
        let users = users.as_array().context("Invalid test user list.")?;
        let events = self
            .api
            .get(&format!("audit?app_id={app}&limit=20&order=desc"))
            .await?;
        let events = events.as_array().context("Invalid audit response.")?;
        if events.is_empty() {
            println!("No committed changes for {app} yet.")
        }
        for event in events {
            let field = |key: &str| event[key].as_str().unwrap_or("");
            let actor = users
                .iter()
                .find(|u| u["id"] == event["actor_uid"])
                .and_then(|u| u["email"].as_str())
                .unwrap_or_else(|| field("actor_uid"));
            let row = &event["new_record"];
            let state = match row["done"].as_bool() {
                Some(true) => " [done]",
                Some(false) => " [open]",
                None => "",
            };
            let details = row["title"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| format!("{}{state}", json!(s)))
                .unwrap_or_default();
            let date = chrono::DateTime::parse_from_rfc3339(field("changed_at"))?
                .to_utc()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            println!(
                "{date} {actor} {} {app}.{} {} {details} {}",
                field("operation"),
                field("table_name"),
                field("record_id"),
                field("trigger_ref")
            )
        }
        Ok(())
    }

    pub async fn execute(&self, entities: Vec<String>, samples: Option<Value>) -> Result<()> {
        let op = self.op;
        let app = op.app;
        if op.command == "audit" {
            return self.audit().await;
        }
        let roles = self.api.get("roles").await?;
        let current = roles
            .as_array()
            .context("Invalid role list.")?
            .iter()
            .find(|r| r["name"] == self.role);
        let invoke = format!("app:{app}:invoke");
        let enabled = current.is_some_and(|r| {
            r["permissions"]
                .as_array()
                .is_some_and(|p| p.iter().any(|k| k == &invoke))
        });
        match op.command {
            "link-user" | "unlink-user" => {
                return self
                    .identity(
                        enabled,
                        &op.args[1],
                        if op.command == "link-user" {
                            "link"
                        } else {
                            "unlink"
                        },
                    )
                    .await;
            }
            "access" => return self.access(&entities, &op.args[0], current.is_some()).await,
            _ => {}
        }
        if op.web && current.is_some() && !enabled {
            let message = format!(
                "Access is disabled for {}. Grant access with ./goverun access {app} viewer {}",
                self.email, op.user
            );
            if op.deploying() {
                println!("{message}");
                return Ok(());
            }
            bail!(message)
        }
        if current.is_none() {
            ensure!(
                op.deploying(),
                "First run ./goverun access {app} viewer {}",
                op.user
            );
            self.access(&entities, "editor", false).await?;
            if let Some(data) = samples {
                self.samples(&data).await?
            }
        }
        self.login().await
    }
}
