use super::display::{bold, clock, dim, hint, table, title};
use crate::{
    api::{display as field, safe},
    args::Args,
};
use serde_json::Value;

fn short(s: &str) -> String {
    format!("{}…", s.chars().take(8).collect::<String>())
}
fn actor(e: &Value, app: &str, remote: bool) -> String {
    if let Some(email) = e["email"].as_str().filter(|s| !s.is_empty()) {
        if !remote {
            if email == "operator@example.invalid" {
                return "Local operator".into();
            }
            if let Some(name) = email.strip_suffix(&format!("@{app}.test")) {
                return safe(name);
            }
        }
        return safe(email);
    }
    if let Some(id) = e["actor"].as_str() {
        return short(&safe(id));
    }
    if matches!(
        e["kind"].as_str(),
        Some("request" | "response" | "decision")
    ) {
        "Anonymous"
    } else {
        "—"
    }
    .into()
}

fn summary(e: &Value, requests: bool) -> String {
    let d = &e["details"];
    let action = e["action"].as_str().unwrap_or("");
    let kind = e["kind"].as_str().unwrap_or("event");
    let verb = |default: &str| safe(d["verb"].as_str().unwrap_or(default));
    match kind {
        "write" => {
            let label = match action {
                "INSERT" => "Created",
                "UPDATE" => "Updated",
                "DELETE" => "Deleted",
                _ => "Changed",
            };
            let table = safe(d["table"].as_str().unwrap_or("record"));
            let mut s = format!("{label} {table}");
            if !d["record_id"].is_null() && d["record_id"] != "" {
                let id = field(&d["record_id"]);
                s.push_str(" #");
                if id.chars().count() > 20 {
                    s.push_str(&short(&id))
                } else {
                    s.push_str(&id)
                }
            }
            s
        }
        "decision" => {
            let p = e["permission"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("Request");
            let what = if p.ends_with(":invoke") {
                "Open app".into()
            } else {
                safe(p)
            };
            let result = match e["allowed"].as_bool() {
                Some(true) => "Allowed",
                Some(false) => "Denied by Goverun",
                None => "Checked",
            };
            format!("{result} · {what}")
        }
        "response" => {
            let outcome = d["outcome"]
                .as_str()
                .filter(|s| !s.is_empty() && *s != "complete");
            if !requests {
                match d["status"].as_u64() {
                    Some(403) => return "Forbidden response · HTTP 403".into(),
                    Some(401) => return "Sign-in required · HTTP 401".into(),
                    Some(200..=399) if outcome.is_none() => return "Request completed".into(),
                    _ => (),
                }
            }
            let mut message = format!("HTTP {} · {}", field(&d["status"]), verb("Response"));
            if let Some(o) = outcome {
                message.push_str(&format!(" · {}", safe(o)))
            }
            message
        }
        "account" if action == "access" => {
            let label = if d["operation"] == "none" {
                "Access revoked".into()
            } else {
                format!("Access set to {}", field(&d["operation"]))
            };
            format!("{label} · {}", field(&d["user"]))
        }
        "binding" => "Database identity verified".into(),
        "identity" if action.starts_with("orm_identities.") => {
            let label = if action.ends_with("DELETE") {
                "Customer unlinked"
            } else {
                "Customer linked"
            };
            if d["user"].is_string() {
                format!("{label} · {}", field(&d["user"]))
            } else {
                label.into()
            }
        }
        "rbac" if d["user"].is_string() && d["access"].is_boolean() => {
            let label = if d["access"] == false {
                "Access revoked"
            } else if d["previousAccess"] == true {
                "Permissions updated"
            } else {
                "Access granted"
            };
            format!("{label} · {}", field(&d["user"]))
        }
        _ if action == "orm_revisions.INSERT" => "Data policy applied".into(),
        _ if action == "app_installations.INSERT" => "App installed".into(),
        _ => {
            let name = title(&safe(kind).replace('_', " "));
            if d["verb"].is_string() {
                format!("{name} · {}", verb(""))
            } else {
                name
            }
        }
    }
}

pub fn audit(app: &str, events: &[Value], args: &Args, remote: bool) {
    let requests = args.has("requests");
    let label = if args.has("changes") {
        "Committed changes"
    } else if args.has("denied") {
        "Denials and HTTP 401/403"
    } else if requests {
        "HTTP responses"
    } else {
        "Activity"
    };
    println!("{}  {}", bold(app), dim(label));
    if events.is_empty() {
        println!("No matching events.");
        return;
    }
    let rows = events
        .iter()
        .map(|e| vec![clock(&e["at"]), actor(e, app, remote), summary(e, requests)])
        .collect();
    table(
        &["LOCAL TIME", "WHO", "WHAT HAPPENED"],
        rows,
        Some(|rows| {
            for row in rows {
                println!("{}  {}\n  {}", dim(&row[0]), bold(&row[1]), row[2])
            }
        }),
    );
    if !requests
        && events.iter().any(|e| {
            e["kind"] == "response" && matches!(e["details"]["status"].as_u64(), Some(401 | 403))
        })
    {
        println!(
            "{}",
            dim("\nOnly “Denied by Goverun” confirms a Core denial.")
        );
    }
    if !remote
        && !["changes", "trace", "denied", "requests"]
            .iter()
            .any(|name| args.has(name))
    {
        hint(&[
            format!("goverun audit {app} --changes"),
            format!("goverun audit {app} --denied"),
        ])
    }
}
