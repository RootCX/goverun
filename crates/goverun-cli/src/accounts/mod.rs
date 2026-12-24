mod approval;
pub mod browser;
mod enroll;
mod http;
mod manage;
pub use manage::mapping;
mod mcp;

use crate::{
    api::{Core, display, safe, selected_server, session_file},
    args::Args,
    platform::{atomic_write, private_dir, profile, random},
    remote,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{env, fs, io, path::PathBuf};

fn save(api: &Core, result: &Value) -> Result<PathBuf> {
    let file = session_file(&api.server)?;
    let token = result["accessToken"]
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
        .context("Missing access token.")?;
    private_dir(file.parent().context("Missing session directory.")?)?;
    atomic_write(&file, token)?;
    Ok(file)
}

fn authenticate(
    api: &Core,
    action: &str,
    args: &Args,
    token: Option<&str>,
    status: Option<&Value>,
    email: Option<&str>,
) -> Result<Value> {
    let totp = args.has("totp") || args.has("stdin") || action == "recover";
    if !args.has("stdin") {
        let fetched;
        let status = match status {
            Some(v) => v,
            None => {
                fetched = api.get("auth/native/status")?;
                &fetched
            }
        };
        ensure!(
            !totp || status["policy"] != "passkey-only",
            "Your organization requires a passkey."
        );
        ensure!(
            (totp && action != "add") || status["passkeys"] == true,
            "Passkeys are unavailable. Update Core and configure its passkey origin, or use --totp if allowed."
        );
    }
    if totp && action != "add" {
        let data = if args.has("stdin") {
            let msg = "Expected credentials as JSON on standard input.";
            let mut data: Value = serde_json::from_reader(io::stdin().lock()).context(msg)?;
            ensure!(data.is_object(), "{msg}");
            if let Some(key) = token {
                data["token"] = key.into()
            }
            data
        } else {
            enroll::credentials(action, token, args.has("lost-authenticator"), false, email)?
        };
        return api.post(&format!("auth/native/{action}"), &data);
    }
    let data = match action {
        "bootstrap" | "activate" => {
            let mut data = enroll::credentials(action, token, false, true, email)?;
            data["action"] = action.into();
            data
        }
        "add" if totp => {
            let mut data = enroll::credentials("login", None, false, false, None)?;
            data["addPasskey"] = true.into();
            data
        }
        _ => json!({"action":"authenticate","purpose":action}),
    };
    browser::passkey(api, &data, args.has("no-browser"))
}

pub(crate) fn sign_in(
    api: &Core,
    action: &str,
    args: &Args,
    token: Option<&str>,
    status: Option<&Value>,
) -> Result<()> {
    let result = authenticate(api, action, args, token, status, None)?;
    let file = save(api, &result)?;
    if args.has("stdin") {
        let mut receipt = json!({});
        for k in ["email", "recovery"] {
            if let Some(v) = result.get(k) {
                receipt[k] = v.clone()
            }
        }
        receipt["session"] = json!(file);
        println!("{receipt}");
        return Ok(());
    }
    eprintln!(
        "Signed in as {} on {}",
        display(&result["email"]),
        api.server
    );
    if let Some(s) = result["recovery"].as_str().filter(|s| !s.is_empty()) {
        eprintln!(
            "\nSave this one-time recovery code in a password manager.\n{}\n",
            safe(s)
        );
    }
    match action {
        "login" => println!("{}", file.display()),
        "activate" | "bootstrap" if !args.has("totp") => eprintln!(
            "Keep a second way to sign in. Run goverun passkey add to register another authenticator."
        ),
        "add" => eprintln!("Passkey added. Next time, run goverun login."),
        s if s.starts_with("passkey-") => eprintln!("Organization policy · {action}"),
        _ => (),
    }
    Ok(())
}

// The demo's second account may open an app, but must never replace the
// administrator's persisted CLI session.
pub(crate) fn activate_member(admin: &Core, email: &str, args: &Args) -> Result<Core> {
    let users = admin.get("accounts")?;
    let users = users["users"]
        .as_array()
        .context("Could not verify local accounts.")?;
    ensure!(
        !users.iter().any(|u| u["email"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(email))),
        "That address already has an account or invitation. Use a new address."
    );
    let response = admin.post("accounts/invite", &json!({"email":email}))?;
    let invitation = response["invitation"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("Missing invitation.")?;
    let api = Core::new(&admin.server, None)?;
    let member = authenticate(&api, "activate", args, Some(invitation), None, Some(email))?;
    let invalid = "Could not verify the new account.";
    ensure!(
        member["email"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(email)),
        "{invalid}"
    );
    let token = member["accessToken"]
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
        .context(invalid)?;
    if let Some(code) = member["recovery"].as_str().filter(|s| !s.is_empty()) {
        eprintln!(
            "Save the new account’s recovery code privately.\n{}",
            safe(code)
        );
    }
    Core::new(&admin.server, Some(token.into()))
}

fn external_token() -> bool {
    env::var_os("GOVERUN_TOKEN").is_some_and(|s| !s.is_empty())
}

fn whoami(api: &Core, args: &Args) -> Result<()> {
    let mut me = api.get("auth/me")?;
    if !args.has("json") {
        println!("{}  {}", display(&me["email"]), api.server);
        return Ok(());
    }
    ensure!(me.is_object(), "Invalid reply from Core.");
    let local = !args.has("server")
        && env::var_os("GOVERUN_SERVER").is_none()
        && !args.has("token-file")
        && !external_token()
        && profile()?.join(".goverun/accounts.json").is_file();
    let can_deploy = local
        && api.get("permissions")?["permissions"]
            .as_array()
            .is_some_and(|p| p.iter().any(|v| v == "*"));
    me["canDeployLocally"] = can_deploy.into();
    println!("{me}");
    Ok(())
}

fn logout(server: &str, args: &Args) -> Result<()> {
    ensure!(
        !args.has("token-file") && !external_token(),
        "Use the saved CLI session for logout."
    );
    let native = Core::new(server, None)?.get("auth/mode")?["native"] != false;
    if native {
        Core::authenticated(server, args)?.post("auth/native/logout", &json!({}))?;
    }
    fs::remove_file(session_file(server)?)?;
    if native {
        println!("Signed out of all native sessions.")
    } else {
        println!("Signed out of this CLI. Your identity provider session is unchanged.")
    }
    Ok(())
}

pub fn command(cmd: &str, raw: &[String]) -> Result<()> {
    if matches!(cmd, "connections" | "approvals") {
        return mcp::command(cmd, raw);
    }
    let args = Args::parse(
        raw,
        &["server", "token-file", "provider"],
        &["stdin", "totp", "no-browser", "lost-authenticator", "json"],
    )?;
    let server = selected_server(&args)?;
    let a = args
        .positional
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let usage = format!("Check goverun {cmd} --help.");
    let stdin = args.has("stdin");
    let totp = args.has("totp");
    let manual = args.has("no-browser");
    ensure!(
        !args.has("provider") || cmd == "login",
        "Use --provider with goverun login."
    );
    if totp || manual {
        ensure!(
            matches!(cmd, "setup" | "activate" | "login" | "passkey" | "auth")
                && !stdin
                && !args.has("provider")
                && !args.has("token-file")
                && (!totp || !manual || cmd == "passkey"),
            "{usage}"
        );
    }
    ensure!(
        !stdin || matches!(cmd, "setup" | "activate" | "login" | "recover"),
        "{usage}"
    );
    ensure!(
        !args.has("lost-authenticator") || cmd == "recover",
        "{usage}"
    );
    if matches!(
        cmd,
        "setup" | "activate" | "login" | "recover" | "passkey" | "auth"
    ) {
        if cmd == "login" && a.len() == 1 {
            ensure!(
                !stdin && !args.has("provider") && !totp && !manual,
                "{usage}"
            );
            return remote::login(raw);
        }
        ensure!(!args.has("token-file"), "{usage}");
        let api = Core::new(&server, None)?;
        let action = match (cmd, a.as_slice()) {
            ("passkey", ["add"]) => "add",
            ("auth", ["policy"]) if !totp => {
                println!("{}", display(&api.get("auth/native/status")?["policy"]));
                return Ok(());
            }
            ("auth", ["policy", policy @ ("passkey-only" | "passkey-preferred")]) if !totp => {
                policy
            }
            ("setup", []) => "bootstrap",
            ("login", []) if api.get("auth/mode")?["native"] != true => {
                ensure!(
                    !stdin && !totp && !manual,
                    "Use goverun login with your company provider."
                );
                return browser::oidc(&api, args.get("provider"));
            }
            ("login" | "activate" | "recover", []) => cmd,
            _ => bail!("{usage}"),
        };
        return sign_in(&api, action, &args, None, None);
    }
    if matches!(cmd, "logout" | "whoami") {
        ensure!(a.is_empty(), "{usage}");
        if cmd == "logout" {
            return logout(&server, &args);
        }
        return whoami(&Core::authenticated(&server, &args)?, &args);
    }
    manage::command(cmd, &server, &args, &a)
}
