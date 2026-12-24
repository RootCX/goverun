use super::{approval, display};
use crate::{
    api::{Core, hash, safe, uuid},
    args::Args,
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::LazyLock;
use url::form_urlencoded;

// Escaping (rather than stripping) invisible characters keeps the actual
// content of every reviewed field visible in the terminal.
pub(super) fn review_text<T: Serialize>(v: &T) -> Result<String> {
    static CONTROLS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[\x7f-\x9f\p{Cf}\p{Zl}\p{Zp}]").unwrap());
    let json = serde_json::to_string_pretty(v)?;
    Ok(CONTROLS
        .replace_all(&json, |c: &regex::Captures| {
            c[0].encode_utf16()
                .map(|n| format!("\\u{n:04x}"))
                .collect::<String>()
        })
        .into_owned())
}

fn list(api: &Core, args: &Args) -> Result<()> {
    let admin = args.has("admin");
    let result = if admin {
        let mut query = form_urlencoded::Serializer::new(String::new());
        for key in ["user", "client", "policy", "after"] {
            if let Some(v) = args.get(key) {
                query.append_pair(key, v);
            }
        }
        api.get(&format!("mcp/admin/grants?{}", query.finish()))?
    } else {
        api.get("mcp/grants")?
    };
    if args.has("json") {
        if admin {
            println!("{}", review_text(&result)?)
        } else {
            println!("{result:#}")
        }
        return Ok(());
    }
    let grants = if admin { &result["grants"] } else { &result }
        .as_array()
        .context("Invalid reply from Core.")?;
    if admin {
        println!(
            "Tenant MCP connections · {} · {} on this page",
            api.server,
            grants.len()
        )
    } else if grants.is_empty() {
        println!("No active MCP connections.")
    }
    for g in grants {
        let mut line = format!(
            "{}  {}  {}",
            display(&g["id"]),
            display(&g["client_id"]),
            display(&g["scope"])
        );
        if admin {
            line.push_str(&format!(
                "\n  {}  {}  policy {}",
                display(&g["email"]),
                display(&g["user_id"]),
                display(&g["policy"])
            ))
        }
        println!("{line}  expires {}", display(&g["expires_at"]));
    }
    if let Some(next) = result["next"].as_str() {
        println!("Next page · repeat with --after {}", safe(next))
    }
    Ok(())
}

fn revoke(api: &Core, args: &Args, kind: &str, id: Option<&str>) -> Result<()> {
    let mut target = json!({"kind":kind});
    if let Some(id) = id {
        target["id"] = id.into()
    }
    let mut body = json!({"target":target});
    if let Some(confirm) = args.get("confirm") {
        body["confirm"] = confirm.into()
    }
    let me = api.get("auth/me")?;
    let mut result = api.post("mcp/admin/grants/revoke", &body)?;
    ensure!(result.is_object(), "Invalid reply from Core.");
    if args.has("json") {
        result["server"] = json!(api.server);
        result["operator"] = json!({"id":me["id"],"email":me["email"]});
        println!("{}", review_text(&result)?);
    } else {
        let done = result["revoked"] == true;
        println!(
            "{} · {} on {}",
            if done { "Revoked" } else { "Preview only" },
            display(&me["email"]),
            api.server
        );
        println!(
            "Target   {}",
            if kind == "all" {
                "ENTIRE TENANT".into()
            } else {
                format!("{kind} {}", display(&target["id"]))
            }
        );
        println!(
            "Connections   {}   Trace   {}",
            display(&result["count"]),
            display(&result["trace"])
        );
        if !done && result["count"].as_u64().unwrap_or_default() > 0 {
            println!(
                "To revoke this selection, repeat with --confirm {}",
                display(&result["plan"])
            )
        }
    }
    Ok(())
}

fn trace(api: &Core, id: &str, json: bool) -> Result<()> {
    let mut events = vec![];
    let mut after = 0;
    loop {
        let page = api.get(&format!(
            "audit/evidence?trace={id}&limit=500&after={after}"
        ))?;
        let Value::Array(page) = page else {
            bail!("Invalid reply from Core.")
        };
        let done = page.len() < 500;
        events.extend(page);
        if done {
            break;
        }
        after = events
            .last()
            .and_then(|v| v["id"].as_u64())
            .filter(|n| *n > after && *n <= 9_007_199_254_740_991)
            .context("Invalid audit cursor from Core.")?;
    }
    if json {
        println!("{}", review_text(&events)?);
        return Ok(());
    }
    if events.is_empty() {
        println!("No events for this trace.")
    }
    for e in events {
        let status = e["allowed"]
            .as_bool()
            .map(|b| if b { "allowed" } else { "denied" });
        let chain = e["authority"]["chain"]
            .as_array()
            .map(|a| a.iter().map(display).collect::<Vec<_>>().join(" → "));
        let target = chain.as_deref().or_else(|| e["app_id"].as_str());
        let fields = [
            e["at"].as_str(),
            e["kind"].as_str(),
            e["action"].as_str(),
            status,
            target,
            e["details"]["outcome"].as_str(),
            e["actor"].as_str(),
            e["subject"].as_str(),
            e["details"]["grant_id"].as_str(),
        ];
        println!(
            "{}",
            fields
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
                .map(safe)
                .collect::<Vec<_>>()
                .join("  ")
        );
    }
    Ok(())
}

pub fn command(cmd: &str, raw: &[String]) -> Result<()> {
    let usage = format!("Check goverun {cmd} --help.");
    let mut strings = vec!["server", "token-file", "confirm"];
    let mut flags = vec!["json"];
    if cmd == "connections" {
        strings.extend(["user", "client", "policy", "after"]);
        flags.extend(["admin", "all"]);
    }
    let args = Args::unique(raw, &strings, &flags).context(usage.clone())?;
    ensure!(args.get("confirm").is_none_or(hash), "{usage}");
    let server = crate::api::selected_server(&args)?;
    let pos = &args.positional;
    let action = pos.first().map_or("", String::as_str);
    if cmd == "approvals" {
        ensure!(
            pos.len() == 1
                && matches!(action, "review" | "approve" | "reject")
                && (action == "review") != args.has("confirm"),
            "{usage}"
        );
        return approval::command(&server, action, &args);
    }
    let id = pos.get(1).map(String::as_str);
    let filters: Vec<_> = ["user", "client", "policy"]
        .into_iter()
        .filter(|k| args.has(k))
        .collect();
    ensure!(
        pos.len() <= 2
            && filters.len() <= 1
            && [id, args.get("user"), args.get("after")]
                .into_iter()
                .flatten()
                .all(uuid),
        "{usage}"
    );
    let api = || Core::authenticated(&server, &args);
    if args.has("admin") {
        if pos.is_empty() {
            ensure!(!args.has("confirm") && !args.has("all"), "{usage}");
            return list(&api()?, &args);
        }
        ensure!(
            action == "revoke"
                && !args.has("after")
                && filters.len() + id.is_some() as usize + args.has("all") as usize == 1,
            "{usage}"
        );
        let kind = if id.is_some() {
            "grant"
        } else if args.has("all") {
            "all"
        } else {
            filters[0]
        };
        return revoke(
            &api()?,
            &args,
            kind,
            id.or_else(|| filters.first().and_then(|key| args.get(key))),
        );
    }
    ensure!(
        filters.is_empty() && !args.has("after") && !args.has("all") && !args.has("confirm"),
        "{usage}"
    );
    if pos.is_empty() {
        return list(&api()?, &args);
    }
    let id = id.context(usage.clone())?;
    match action {
        "trace" => trace(&api()?, id, args.has("json")),
        "revoke" => {
            let api = api()?;
            ensure!(
                api.get("mcp/grants")?
                    .as_array()
                    .is_some_and(|grants| grants.iter().any(|g| g["id"] == id)),
                "No active connection with that ID on your account."
            );
            api.account_response(&format!("mcp/grants/{id}"), Method::DELETE, None)?;
            if args.has("json") {
                println!("{}", json!({"id":id,"active":false}))
            } else {
                println!("Disconnected · {id}")
            }
            Ok(())
        }
        _ => bail!("{usage}"),
    }
}
