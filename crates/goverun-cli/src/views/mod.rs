mod company;
mod display;
mod events;
mod local;

use crate::{
    accounts,
    api::{Core, local_origin, selected_server, uuid},
    args::Args,
    project::{app_id, directory_id, identifier},
};
use anyhow::{Context, Result, bail, ensure};
pub use events::audit;
use indexmap::IndexMap;
use serde_json::Value;
use std::{env, fs, path::Path, sync::LazyLock};

pub fn help(command: &str) -> Option<String> {
    let guide = match command {
        "ps" | "ls" => {
            "goverun ps [-a | --all] [--json]\n\nList apps and service status. Include stopped apps with -a.\nRegistered means Core has a workload. Running requires observed replica status on Kubernetes."
        }
        "logs" => {
            "goverun logs [APP] [-f | --follow] [--tail LINES]\n\nShow the last 80 lines of app output. Use -f to follow new lines."
        }
        "describe" => {
            "goverun describe [APP] [--json]\n\nSee the deployment, services, data scopes and row security."
        }
        "access" => {
            "goverun access [APP] [--user USER] [--json]\n\nList accounts or inspect one account’s grants.\nSet access with goverun access APP viewer|editor|editor-delete|none EMAIL."
        }
        "audit" => concat!(
            "goverun audit [APP] [--changes | --denied | --requests] [--user USER] [--since 1h] [--limit 20] [--json]\n\n",
            "Show recent activity, newest first. Times are local. Use --since with m, h or d.\n",
            "--changes      Committed changes only\n--denied       Denied decisions and HTTP 401/403 responses\n",
            "--requests     All recorded HTTP responses\n--trace UUID   Inspect a request and its direct children\n\n",
            "Examples\n  goverun audit --user paul@example.com --since 1h\n  goverun audit shop --changes -n 10\n\nFor paginated evidence, use goverun audit --server URL --app ID [--trace UUID] [--after ID] [--json]."
        ),
        _ => return None,
    };
    let suffix = if matches!(command, "ps" | "ls") {
        ""
    } else {
        "\n\nOmit APP inside the app directory."
    };
    Some(format!(
        "{guide}\n\nCompany server   --server URL or GOVERUN_SERVER. Sign in with goverun login --server URL.\nAutomation       --token-file PATH or GOVERUN_TOKEN. Use an email or UUID for --user.{suffix}"
    ))
}

fn current_app(fixture: bool) -> Result<String> {
    for name in ["governance.json", "manifest.json"] {
        if Path::new(name).try_exists()? {
            return serde_json::from_slice::<Value>(&fs::read(name)?)
                .ok()
                .and_then(|v| v["appId"].as_str().map(String::from))
                .with_context(|| format!("Missing appId in {name}. Pass an app name explicitly."));
        }
    }
    ensure!(
        fixture,
        "Pass an app name or run inside an app with governance.json or manifest.json."
    );
    Ok(directory_id(&env::current_dir()?))
}

fn count(value: &str, max: u32) -> bool {
    !value.starts_with('0')
        && value.bytes().all(|c| c.is_ascii_digit())
        && value.parse::<u32>().is_ok_and(|v| v <= max)
}

fn since(value: &str) -> Result<u32> {
    let invalid = "Use --since with a duration such as 30m, 1h or 7d.";
    let unit = match value.as_bytes().last() {
        Some(b'm') => 60,
        Some(b'h') => 3600,
        Some(b'd') => 86400,
        _ => bail!("{invalid}"),
    };
    let number = &value[..value.len() - 1];
    ensure!(count(number, 99999), "{invalid}");
    number
        .parse::<u32>()?
        .checked_mul(unit)
        .filter(|n| *n <= i32::MAX as u32)
        .context("Choose a shorter time range.")
}

type Filters = IndexMap<&'static str, String>;
fn filters(cmd: &str, args: &Args, local: bool, fixture: bool) -> Result<Filters> {
    let mut params = Filters::new();
    if let Some(user) = args.get("user") {
        if fixture {
            ensure!(
                identifier(user) && user.len() <= 31,
                "Use a local user name such as dev."
            )
        } else {
            static EMAIL: LazyLock<regex::Regex> =
                LazyLock::new(|| regex::Regex::new(r"^[^\s@\p{C}]+@[^\s@\p{C}]+$").unwrap());
            ensure!(
                EMAIL.is_match(user) || uuid(&user.to_ascii_lowercase()),
                "Use a company email or user UUID."
            );
        }
    }
    match cmd {
        "audit" => {
            let limit = args.get("limit").unwrap_or("20");
            ensure!(count(limit, 200), "Choose a limit between 1 and 200.");
            let modes: Vec<_> = ["changes", "denied", "requests"]
                .into_iter()
                .filter(|s| args.has(s))
                .collect();
            ensure!(
                modes.len() <= 1,
                "Choose one filter, --changes, --denied or --requests."
            );
            let trace = args.get("trace").unwrap_or("").to_ascii_lowercase();
            if args.has("trace") {
                ensure!(!trace.is_empty(), "Supply a trace UUID.");
                ensure!(
                    uuid(&trace),
                    "Copy the full trace UUID from goverun audit --json."
                );
            }
            let seconds = args
                .get("since")
                .map(since)
                .transpose()?
                .unwrap_or_default();
            params.insert("count", limit.into());
            params.insert("seconds", seconds.to_string());
            params.insert("who", args.get("user").unwrap_or("").into());
            params.insert("trace", trace);
            params.insert("mode", modes.first().copied().unwrap_or("all").into());
        }
        "access" => {
            params.insert("who", args.get("user").unwrap_or("").into());
        }
        "logs" => {
            let tail = args.get("tail").unwrap_or("80");
            ensure!(
                count(tail, 99999),
                "Choose a line count between 1 and 99999."
            );
            ensure!(
                local || count(tail, 1000),
                "Choose a server log tail between 1 and 1000 lines."
            );
            params.insert("count", tail.into());
        }
        _ => {}
    }
    Ok(params)
}

fn options(cmd: &str, raw: &[String]) -> Result<Args> {
    let mut strings = vec!["server", "token-file"];
    let mut flags = vec![];
    if cmd != "logs" {
        flags.push("json")
    }
    match cmd {
        "ps" => flags.push("all"),
        "logs" => {
            strings.push("tail");
            flags.push("follow");
        }
        "access" => strings.push("user"),
        "audit" => {
            strings.extend(["user", "trace", "limit", "since"]);
            flags.extend(["changes", "denied", "requests"]);
        }
        _ => (),
    }
    Args::parse(raw, &strings, &flags)
}

pub fn command(cmd: &str, raw: &[String]) -> Result<()> {
    let cmd = if cmd == "ls" { "ps" } else { cmd };
    if cmd == "audit" && raw.iter().any(|a| a == "--raw") {
        bail!("Use goverun audit APP --json.")
    }
    let args = options(cmd, raw)?;
    let local = !args.has("server") && env::var_os("GOVERUN_SERVER").is_none();
    let project = local::project_name();
    let fixture = local && local::fixtures(&project)?;
    if cmd == "access" && args.positional.len() >= 2 {
        ensure!(
            !args.has("user"),
            "Use goverun access APP --user USER to inspect grants or goverun access APP viewer|editor|editor-delete|none EMAIL to change them."
        );
        ensure!(
            !fixture,
            "Use goverun access APP --user USER to inspect fixture grants."
        );
        return accounts::command(cmd, raw);
    }
    let docker_logs = local && cmd == "logs";
    let direct = fixture || docker_logs;
    if let Some(token) = args.get("token-file") {
        ensure!(
            !direct && !token.is_empty(),
            "Use --token-file PATH with a company server."
        )
    }
    ensure!(
        args.positional.len() <= usize::from(cmd != "ps"),
        "{}",
        help(cmd).unwrap()
    );
    let params = filters(cmd, &args, local, fixture)?;
    let app = if cmd == "ps" {
        String::new()
    } else {
        let name = match args.positional.first() {
            Some(name) => name.clone(),
            None => current_app(direct)?,
        };
        app_id(&name, !direct)?
    };
    if docker_logs && !fixture {
        ensure!(
            env::var_os("GOVERUN_TOKEN").is_none_or(|v| v.is_empty()),
            "Unset GOVERUN_TOKEN and sign in locally with goverun login."
        );
        Core::authenticated(&local_origin()?, &Args::default())?.get("accounts")?;
    }
    let mut target = String::new();
    let mut data = if direct {
        local::view(&project, cmd, &app, &args, &params)?
    } else {
        let server = selected_server(&args)?;
        if args.has("server") {
            target = format!(" --server {server}")
        }
        let mut data = company::view(&server, cmd, &app, &args, &params)?;
        if local && matches!(cmd, "ps" | "describe") {
            local::merge(&project, &mut data)?;
        }
        data
    };
    if cmd == "logs" {
        return Ok(());
    }
    if cmd == "ps" && !args.has("all") {
        data.as_array_mut()
            .context("Invalid app list.")?
            .retain(|v| v["status"] != "stopped");
    }
    if args.has("json") {
        println!("{data:#}");
        return Ok(());
    }
    let target = (!direct).then_some(target.as_str());
    match cmd {
        "ps" => display::apps(&data, args.has("all"), target),
        "describe" => display::describe(&data, target),
        "access" => display::access(&data, args.get("user"), target),
        "audit" => audit(
            &app,
            data.as_array()
                .context("Invalid audit response from Core.")?,
            &args,
            !direct,
        ),
        _ => unreachable!(),
    }
    Ok(())
}
