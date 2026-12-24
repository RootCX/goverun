mod contract;
mod core;
mod database;
mod fixtures;
mod probe;
use anyhow::{Context, Result, bail, ensure};
use contract::Contract;
use core::Core;
use serde_json::Value;
use std::{
    env,
    io::{self, Read},
    process::ExitCode,
};
use tokio_postgres::Client;

struct Operation<'a> {
    command: &'a str,
    app: &'a str,
    user: &'a str,
    args: &'a [String],
    web: bool,
    signed: bool,
}

fn flag(name: &str) -> bool {
    env::var(name).as_deref() == Ok("1")
}
fn port(key: &str, default: u16) -> Result<u16> {
    let port = env::var(key)
        .ok()
        .map(|value| value.parse::<u16>())
        .transpose()?
        .unwrap_or(default);
    ensure!(port > 0, "Invalid local port.");
    Ok(port)
}

impl<'a> Operation<'a> {
    fn parse(input: &'a [String], web: bool, signed: bool) -> Result<Self> {
        let [command, app, args @ ..] = input else {
            bail!("Use the Goverun CLI to manage a local project.")
        };
        let command = command.as_str();
        let limit = match command {
            "close" | "import" | "deploy" | "audit" | "seed" => 0,
            "access" | "link-user" | "unlink-user" => 2,
            "login" => 1,
            _ => bail!("Unknown local command."),
        };
        let user = args
            .get(usize::from(command == "access"))
            .map_or("dev", String::as_str);
        let id = regex::Regex::new(r"^[a-z][a-z0-9_]{0,30}$")?;
        ensure!(
            args.len() <= limit && id.is_match(app) && id.is_match(user),
            "Check the command and local user name with ./goverun help."
        );
        ensure!(
            !signed || matches!(command, "close" | "deploy" | "import"),
            "Use the authenticated CLI."
        );
        ensure!(
            web || !matches!(command, "close" | "import"),
            "Expected a local web app."
        );
        if command == "access" {
            ensure!(
                matches!(
                    args.first().map(String::as_str),
                    Some("viewer" | "editor" | "editor-delete" | "none")
                ),
                "Choose viewer, editor, editor-delete or none."
            );
        }
        if matches!(command, "link-user" | "unlink-user") {
            ensure!(
                args.get(1)
                    .is_some_and(|s| s.parse::<i64>().is_ok_and(|n| n > 0 && n.to_string() == *s)),
                "Supply a local user and a positive customer ID."
            );
        }
        Ok(Self {
            command,
            app,
            user,
            args,
            web,
            signed,
        })
    }
    fn email(&self) -> String {
        format!("{}@{}.test", self.user, self.app)
    }
    fn deploying(&self) -> bool {
        matches!(self.command, "deploy" | "import")
    }

    async fn deploy_web(
        &self,
        db: &mut Client,
        api: &Core,
        body: &[u8],
    ) -> Result<(Contract, Option<Value>)> {
        let app = self.app;
        let mut samples = None;
        let contract = if self.command == "import" {
            let mut input: Value = serde_json::from_slice(body)?;
            if let Some(sample) = input
                .as_object_mut()
                .context("Expected an import policy.")?
                .remove("localSamples")
            {
                ensure!(!self.signed, "Synthetic samples are disabled.");
                let prior = db
                    .query_opt(
                        "SELECT 1 FROM rootcx_system.orm_revisions WHERE app_id=$1
                  UNION ALL SELECT 1 FROM rootcx_system.app_installations WHERE app_id=$1 LIMIT 1",
                        &[&app],
                    )
                    .await?;
                if prior.is_some() {
                    println!("Redeploying · keeping existing data and identity links")
                } else {
                    samples = Some(sample)
                }
            }
            let contract: Contract = serde_json::from_value(
                api.post(&format!("apps/{app}/development-schema"), input)
                    .await?,
            )?;
            ensure!(
                contract.app_id == app && contract.revision.is_some(),
                "Invalid development schema response."
            );
            contract
        } else {
            let (contract, value) = contract::manifest(app, body)?;
            api.post("apps", value).await?;
            contract
        };
        database::provision(
            db,
            &contract,
            &env::var("CONNECTOR_SECRET").unwrap_or_default(),
        )
        .await?;
        let mapped = contract
            .collections
            .iter()
            .any(|r| r.scope.as_deref() == Some("mapped"));
        let automatic = contract.collections.iter().any(|r| r.provision.is_some());
        println!(
            "Deployed {app} · http://{}.localhost:{}",
            app.replace('_', "-"),
            port("GOVERUN_WEB_PORT", 9101)?
        );
        if automatic {
            println!("Goverun creates a private profile on first authorized use.")
        } else if self.signed && mapped {
            println!("Private rows require a verified customer link.")
        } else if mapped && samples.is_none() {
            let email = self.email();
            let linked = db
                .query_opt(
                    "SELECT 1 FROM rootcx_system.orm_identities i JOIN rootcx_system.users u
              ON u.id=i.user_id WHERE i.app_id=$1 AND u.email=$2 LIMIT 1",
                    &[&app, &email],
                )
                .await?;
            if linked.is_some() {
                println!("Customer linked · {email}")
            } else {
                println!("No customer linked to {email}. Private customer rows are unavailable.")
            }
        }
        if !self.signed {
            println!(
                "Inspect access    ./goverun access {app}\nView activity     ./goverun audit {app}"
            )
        }
        Ok((contract, samples))
    }

    async fn execute(&self, db: &mut Client, api: &Core, body: Vec<u8>) -> Result<()> {
        if self.command == "close" {
            return database::close(db, self.app).await;
        }
        if self.command == "seed" {
            let result = api.seed(self.app, body).await?;
            println!(
                "Seeded {} · {} synthetic rows",
                self.app, result["imported"]
            );
            return Ok(());
        }
        let mut entities = vec!["tasks".to_owned()];
        let mut samples = None;
        if self.deploying() {
            if self.web {
                let (contract, data) = self.deploy_web(db, api, &body).await?;
                entities = contract
                    .data_contract
                    .into_iter()
                    .map(|e| e.entity_name)
                    .collect();
                samples = data;
            } else {
                api.archive(self.app, body).await?
            }
        } else {
            let installed = api.get(&format!("apps/{}", self.app)).await?;
            if self.web {
                entities = installed["dataContract"]
                    .as_array()
                    .context("Missing data contract.")?
                    .iter()
                    .map(|v| {
                        v["entityName"]
                            .as_str()
                            .map(String::from)
                            .context("Invalid data contract.")
                    })
                    .collect::<Result<_>>()?;
            }
        }
        if self.signed {
            return Ok(());
        }
        fixtures::Fixture::new(self, api, db)
            .execute(entities, samples)
            .await
    }
}

async fn run() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.first().is_some_and(|s| s == "probe") {
        return probe::run(&args[1..]).await;
    }
    let op = Operation::parse(&args, flag("GOVERUN_WEB"), flag("GOVERUN_SIGNED"))?;
    let mut body = Vec::new();
    if op.signed || op.deploying() || op.command == "seed" {
        io::stdin().read_to_end(&mut body)?;
    }
    if op.signed {
        let cut = body
            .iter()
            .position(|&b| b == b'\n')
            .context("Missing session.")?;
        let token = std::str::from_utf8(&body[..cut])?.trim();
        ensure!(!token.is_empty(), "Missing session.");
        let api = Core::new(token.to_owned())?;
        api.get("accounts").await?;
        let mut db = database::connect(true).await?;
        return op.execute(&mut db, &api, body.split_off(cut + 1)).await;
    }
    let mut db = database::connect(false).await?;
    if op.command == "close" {
        return database::close(&mut db, op.app).await;
    }
    let session = fixtures::authenticate(&db).await?;
    let api = Core::new(session.access_token.clone())?;
    let result = op.execute(&mut db, &api, body).await;
    result.and(api.logout(&session).await)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_operators_cannot_manage_fictional_users() {
        for cmd in ["login", "seed", "link-user", "access", "audit"] {
            assert!(Operation::parse(&[cmd.into(), "shop".into()], true, true).is_err());
        }
        assert!(Operation::parse(&["close".into(), "shop".into()], true, true).is_ok());
        assert!(Operation::parse(&["deploy".into(), "bad name".into()], true, true).is_err());
    }
}
