use super::display;
use crate::{
    api::{Core, safe},
    args::Args,
    project::app_id,
    prompts::{self, PrivateScreen},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::json;

fn users(api: &Core, json: bool) -> Result<()> {
    let data = api.get("accounts")?;
    let users = data["users"]
        .as_array()
        .context("Invalid reply from Core.")?;
    if json {
        println!(
            "{:#}",
            json!({"organization":data["organization"],"users":users})
        );
        return Ok(());
    }
    println!(
        "{}  ·  {} accounts",
        display(&data["organization"]),
        users.len()
    );
    let width = users
        .iter()
        .map(|u| display(&u["email"]).chars().count())
        .max()
        .unwrap_or(0)
        .max(5);
    println!("{:width$}  STATUS    MFA           ROLE", "EMAIL");
    for u in users {
        let method = u["method"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(if u["mfa"] == true { "On" } else { "—" });
        println!(
            "{:width$}  {:8}  {:13}  {}",
            display(&u["email"]),
            display(&u["status"]),
            safe(method),
            if u["admin"] == true {
                "Administrator"
            } else {
                "Member"
            }
        );
    }
    Ok(())
}

fn audit(api: &Core, json: bool) -> Result<()> {
    let data = api.get("accounts/audit")?;
    if json {
        println!("{data:#}");
        return Ok(());
    }
    let events = data.as_array().context("Invalid reply from Core.")?;
    println!("Recent account activity · {} events", events.len());
    for e in events {
        let time: String = display(&e["at"]).chars().take(19).collect();
        let status = if e["allowed"] == true {
            "Allowed"
        } else {
            "Denied "
        };
        let actor = safe(e["actor"].as_str().unwrap_or("Unverified"));
        let mut detail = String::new();
        if e["app"].is_string() {
            detail = format!("  {}  {}", display(&e["app"]), display(&e["role"]))
        }
        if e["method"].is_string() {
            detail.push_str(&format!(" · {}", display(&e["method"])))
        }
        println!(
            "{time}Z  {status}  {:10}  {actor} → {}{detail}",
            display(&e["action"]),
            display(&e["account"])
        );
    }
    Ok(())
}

fn update(api: &Core, action: &str, email: &str, json: bool) -> Result<()> {
    let result = api.post(&format!("accounts/{action}"), &json!({"email":email}))?;
    if json {
        println!("{result}");
        return Ok(());
    }
    let email = display(&result["email"]);
    let server = &api.server;
    if action == "invite" {
        let code = display(&result["invitation"]);
        let message =
            format!("Share this one-use code privately with {email}. It expires in 24 hours.");
        if prompts::interactive() {
            {
                let _screen = PrivateScreen::enter();
                eprintln!("{message}\n\n{code}\n");
                prompts::ask("Press Enter to hide the code", false)?;
            }
            println!("Invitation created for {email}. Choose Accept an invitation on {server}.");
        } else {
            println!(
                "{message}\nChoose Accept an invitation when connecting to {server} or run goverun activate --server {server}.\n{code}"
            );
        }
    } else {
        let status = match action {
            "cancel" => "Invitation cancelled",
            "disable" => "Disabled",
            _ => "Enabled",
        };
        println!("{email}  {status}");
    }
    Ok(())
}

fn roles(api: &Core, json: bool) -> Result<()> {
    let roles = api.get("roles")?;
    if json {
        println!("{roles:#}");
        return Ok(());
    }
    let invalid = "Invalid reply from Core.";
    let mut lines = vec![];
    for role in roles.as_array().context(invalid)? {
        let grants = role["permissions"]
            .as_array()
            .context(invalid)?
            .iter()
            .map(display)
            .collect::<Vec<_>>();
        lines.push(format!("{}  {}", display(&role["name"]), grants.join(", ")));
    }
    println!("{}", lines.join("\n"));
    Ok(())
}

pub fn command(cmd: &str, server: &str, args: &Args, a: &[&str]) -> Result<()> {
    let api = || Core::authenticated(server, args);
    let json = args.has("json");
    let role = match (cmd, a) {
        ("users", [] | ["list"]) => return users(&api()?, json),
        ("users", ["audit"]) => return audit(&api()?, json),
        ("users", [act @ ("invite" | "cancel" | "disable" | "enable"), email])
            if !email.is_empty() =>
        {
            return update(&api()?, act, email, json);
        }
        (
            "access",
            [
                app,
                role @ ("viewer" | "editor" | "editor-delete" | "none"),
                email,
            ],
        ) if email.contains('@') => {
            let app = app_id(app, true)?;
            let result = api()?.post(
                &format!("console/apps/{app}/grants"),
                &json!({"email":email,"role":role}),
            )?;
            if json {
                println!("{result}")
            } else {
                println!("{}  ·  {app}  {role}", display(&result["email"]))
            }
            return Ok(());
        }
        ("roles", [] | ["list"]) => return roles(&api()?, json),
        ("roles", ["create", name, rest @ ..]) if !name.is_empty() && !rest.is_empty() => {
            api()?.post("roles", &json!({"name":name,"permissions":rest}))?;
            name
        }
        ("roles", [action @ ("assign" | "revoke"), role, email]) if !role.is_empty() => {
            api()?.post(
                &format!("roles/{action}"),
                &json!({"role":role,"email":email}),
            )?;
            role
        }
        _ => bail!("Check goverun {cmd} --help."),
    };
    println!("Role updated · {}", safe(role));
    Ok(())
}

pub fn mapping(api: &Core, app: &str, args: &Args) -> Result<(String, String)> {
    let invalid = "Supply an account email and positive customer ID.";
    let [email, id] = args.positional.as_slice() else {
        bail!("{invalid}")
    };
    ensure!(
        email.contains('@') && crate::api::positive_id(id),
        "{invalid}"
    );
    let email = email.to_lowercase();
    let users = api.get("accounts")?;
    let user = users["users"]
        .as_array()
        .and_then(|list| list.iter().find(|u| u["email"] == email))
        .and_then(|u| u["id"].as_str())
        .context("Activate this account first.")?;
    let data = api.get(&format!("console/apps/{app}/describe"))?;
    let plan = data["data"]["plan"]
        .as_str()
        .context("Supply --plan with the active reviewed plan hash.")?;
    Ok((user.into(), plan.into()))
}
