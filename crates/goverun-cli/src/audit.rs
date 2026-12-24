use crate::{
    api::{Core, hash, positive_id, uuid},
    args::Args,
    project::{app_id, origin},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::env;

fn scalars(row: &Value, keys: &[&str]) -> Value {
    let mut result = json!({});
    for &key in keys {
        let v = &row[key];
        if v.is_boolean() || v.is_string() || v.is_number() {
            result[key] = if v.as_u64().is_some_and(|n| n > 9_007_199_254_740_991)
                || v.as_i64().is_some_and(|n| n < -9_007_199_254_740_991)
            {
                Value::String(v.to_string())
            } else {
                v.clone()
            };
        }
    }
    result
}

// Evidence can carry full record contents. Keep only the public summary.
fn summary(event: &Value) -> Value {
    let mut result = scalars(
        event,
        &[
            "id",
            "at",
            "app_id",
            "kind",
            "action",
            "trace",
            "parent_trace",
            "actor",
            "subject",
            "delegator",
            "permission",
            "allowed",
            "installation",
            "revision",
            "plan",
            "authority_sha256",
        ],
    );
    let details = &event["details"];
    let mut kept = scalars(
        details,
        &[
            "verb",
            "status",
            "outcome",
            "table",
            "record_id",
            "request_id",
            "audit_id",
            "action",
            "user",
            "operation",
        ],
    );
    for key in ["sha256", "policy_sha256"] {
        if details[key].as_str().is_some_and(hash) {
            kept[key] = details[key].clone();
        }
    }
    if let Some(fields) = details["fields"].as_array()
        && fields.len() <= 32
        && fields.iter().all(|v| {
            v.as_str().is_some_and(|s| {
                (1..=63).contains(&s.len())
                    && s.as_bytes()[0].is_ascii_alphabetic()
                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
        })
    {
        kept["fields"] = details["fields"].clone();
    }
    result["details"] = kept;
    result
}

fn valid_id(id: &Value) -> bool {
    match id {
        Value::String(s) => positive_id(s),
        Value::Number(n) => n.as_i64().is_some_and(|n| n > 0),
        _ => false,
    }
}

pub fn evidence(raw: &[String]) -> Result<()> {
    let args = Args::parse(
        raw,
        &["app", "server", "token-file", "trace", "after"],
        &["json"],
    )?;
    ensure!(
        args.positional.is_empty(),
        "Use goverun audit --server URL --app APP [--trace UUID] [--after ID]."
    );
    let server = args
        .get("server")
        .map(str::to_owned)
        .or_else(|| env::var("GOVERUN_SERVER").ok())
        .context("Specify your Goverun server URL.")?;
    let app = app_id(args.get("app").context("Supply --app APP.")?, true)?;
    let mut path = format!("audit/evidence?app_id={app}&limit=101");
    let trace = args.get("trace");
    if let Some(id) = trace {
        ensure!(uuid(id), "Supply a UUID with --trace.");
        path.push_str(&format!("&trace={id}"));
    }
    if let Some(after) = args.get("after") {
        ensure!(
            positive_id(after),
            "Supply a positive event ID with --after."
        );
        path.push_str(&format!("&after={after}"));
    }
    let api = Core::authenticated(&origin(&server)?, &args)?;
    let data = api.private_json(&path, None, "admin:audit.read")?;
    let events = data
        .as_array()
        .context("Invalid audit response from Core.")?;
    ensure!(
        events.iter().all(|e| e["app_id"] == app
            && valid_id(&e["id"])
            && trace.is_none_or(|t| e["trace"] == t || e["parent_trace"] == t)),
        "Invalid audit response from Core."
    );
    let page: Vec<_> = events.iter().take(100).map(summary).collect();
    if args.has("json") || !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        println!("{}", serde_json::to_string_pretty(&page)?);
    } else {
        crate::views::audit(&app, &page, &args, true)
    }
    if events.len() > page.len() {
        let id = &page[99]["id"];
        eprintln!(
            "More events available. Repeat with --after {}",
            id.as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| id.to_string())
        );
    }
    Ok(())
}
