use crate::api::{display as field, safe};
use chrono::{DateTime, Local};
use console::Term;
use indexmap::IndexMap;
use serde_json::Value;
use std::{
    env,
    io::{self, IsTerminal},
};

pub(super) fn clock(v: &Value) -> String {
    let Some(t) = v
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    else {
        return "—".into();
    };
    let local = t.with_timezone(&Local);
    let today = local.date_naive() == Local::now().date_naive();
    local
        .format(if today {
            "%H:%M:%S"
        } else {
            "%Y-%m-%d %H:%M:%S"
        })
        .to_string()
}

fn width() -> usize {
    Term::stdout()
        .size_checked()
        .map(|(_, width)| width as usize)
        .filter(|n| *n > 0)
        .unwrap_or(100)
}

fn paint(s: &str, code: u8) -> String {
    if io::stdout().is_terminal()
        && env::var_os("NO_COLOR").is_none()
        && env::var("TERM").as_deref() != Ok("dumb")
    {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.into()
    }
}
pub(super) fn bold(s: &str) -> String {
    paint(s, 1)
}
pub(super) fn dim(s: &str) -> String {
    paint(s, 2)
}
pub(super) fn title(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| format!("{}{}", c.to_uppercase(), chars.as_str()))
        .unwrap_or_default()
}

fn color(s: &str) -> String {
    if [
        "Running", "Enabled", "Linked", "Created ", "Updated ", "Deleted ", "Enforced", "Yes",
    ]
    .iter()
    .any(|p| s.starts_with(p))
    {
        paint(s, 32)
    } else if [
        "Denied",
        "Disabled",
        "Degraded",
        "Missing",
        "HTTP 4",
        "HTTP 5",
        "Access revoked",
        "Check policy",
        "Forbidden",
    ]
    .iter()
    .any(|p| s.starts_with(p))
    {
        paint(s, 31)
    } else {
        s.into()
    }
}

pub(super) fn table(
    headers: &[&str],
    rows: Vec<Vec<String>>,
    compact: Option<fn(Vec<Vec<String>>)>,
) {
    let widths: Vec<_> = headers
        .iter()
        .enumerate()
        .map(|(i, h)| {
            rows.iter()
                .map(|row| row[i].chars().count())
                .fold(h.len(), usize::max)
        })
        .collect();
    if widths.iter().sum::<usize>() + headers.len() * 2 - 2 > width() {
        if let Some(compact) = compact {
            return compact(rows);
        }
        for row in rows {
            println!("{}", bold(&row[0]));
            for (name, cell) in headers.iter().zip(row).skip(1) {
                println!("  {}  {}", dim(&name.to_lowercase()), color(&cell))
            }
        }
        return;
    }
    let pad = |i: usize, s: &str| {
        if i + 1 == headers.len() {
            s.into()
        } else {
            format!("{s:width$}", width = widths[i])
        }
    };
    println!(
        "{}",
        dim(&headers
            .iter()
            .enumerate()
            .map(|(i, h)| pad(i, h))
            .collect::<Vec<_>>()
            .join("  "))
    );
    for row in rows {
        println!(
            "{}",
            row.iter()
                .enumerate()
                .map(|(i, s)| color(&pad(i, s)))
                .collect::<Vec<_>>()
                .join("  ")
        )
    }
}

pub(super) fn hint(cmds: &[String]) {
    let full = cmds.join("   ·   ");
    let lines = if full.chars().count() + 6 <= width() {
        std::slice::from_ref(&full)
    } else {
        cmds
    };
    println!();
    for line in lines {
        let prefix = if line.chars().count() + 6 <= width() {
            dim("Next  ")
        } else {
            String::new()
        };
        println!("{prefix}{}", safe(line))
    }
}
fn array(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

pub(super) fn apps(data: &Value, all: bool, target: Option<&str>) {
    let apps = array(data);
    if apps.is_empty() {
        let message = match (target.is_some(), all) {
            (true, true) => "No registered apps.",
            (true, false) => "No apps to show. Use goverun ps -a to include stopped apps.",
            (false, true) => "No local apps. Run goverun deploy from an app directory.",
            (false, false) => "No running apps. Use goverun ps -a to include stopped apps.",
        };
        println!("{message}");
        return;
    }
    let rows = apps
        .iter()
        .map(|a| {
            let mut status = title(&field(&a["status"]));
            let r = &a["replicas"];
            if r.is_object() {
                status.push_str(&format!(" {}/{}", field(&r["ready"]), field(&r["desired"])))
            }
            let db = if a["components"]["connector"].is_string() {
                "PostgreSQL"
            } else {
                "—"
            };
            vec![field(&a["app"]), status, db.into(), field(&a["url"])]
        })
        .collect();
    table(
        &["APP", "STATUS", "DATABASE", "URL"],
        rows,
        Some(|rows| {
            for row in rows {
                println!(
                    "{}  {}{}",
                    bold(&row[0]),
                    row[1],
                    if row[2] == "—" {
                        String::new()
                    } else {
                        format!(" · {}", row[2])
                    }
                );
                if row[3] != "—" {
                    println!("{}", row[3])
                }
            }
        }),
    );
    if target.is_some() && apps.iter().any(|a| a["status"] == "registered") {
        println!(
            "{}",
            dim("Core registration only. Enable console.live in Helm to see replica status.")
        )
    }
    hint(&[format!(
        "goverun describe {}{}",
        field(&apps[0]["app"]),
        target.unwrap_or_default()
    )])
}

pub(super) fn describe(data: &Value, target: Option<&str>) {
    let app = field(&data["app"]);
    let status = field(&data["status"]);
    let url = data["url"].as_str().map(safe).unwrap_or_default();
    let divider = if app.len() + status.len() + url.len() + 4 > width() {
        "\n"
    } else {
        "  "
    };
    println!(
        "{}  {}{}",
        bold(&app),
        title(&status),
        if url.is_empty() {
            String::new()
        } else {
            format!("{divider}{url}")
        }
    );
    if data["metadataAvailable"] != true {
        println!("Deployment details unavailable. Run goverun up to start the local database.");
        return;
    }
    if data["generation"].is_null() || data["generation"] == 0 {
        println!("Deployment    No active installation")
    } else {
        println!(
            "Deployment    #{} · {}",
            field(&data["generation"]),
            clock(&data["installedAt"])
        )
    }
    let r = &data["replicas"];
    if r.is_object() {
        println!(
            "Replicas      {} of {} ready · {} updated",
            field(&r["ready"]),
            field(&r["desired"]),
            field(&r["updated"])
        )
    }
    let services: Vec<_> = data["components"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| format!("{} {}", safe(k), field(v)))
        .collect();
    let mut states = services.join(" · ");
    if states.chars().count() + 14 > width() {
        states = if status == "running" {
            format!("All {} running", services.len())
        } else {
            services.join("\n              ")
        }
    }
    println!("Services      {states}");
    if data["registered"] != true {
        println!(
            "{}",
            paint(
                "App not registered with Core. Check the last deployment.",
                33
            )
        )
    }
    if data["policyEnabled"] == false {
        println!(
            "{}",
            paint("Data access is disabled. Check the last deployment.", 31)
        )
    }
    for (name, key, missing) in [
        ("Last request", "lastRequest", "No web requests"),
        ("Last write", "lastWrite", "No committed changes"),
    ] {
        println!(
            "{name:14}{}",
            if data[key].is_null() {
                missing.into()
            } else {
                clock(&data[key])
            }
        )
    }
    let tables = array(&data["tables"]);
    if !tables.is_empty() {
        let enforced = tables.iter().filter(|v| v["enforced"] == true).count();
        println!(
            "\n{}  {enforced} of {} tables with forced RLS",
            bold("Row security"),
            tables.len()
        );
        let rows = tables
            .iter()
            .map(|t| {
                let scope = match t["scope"].as_str() {
                    Some("shared") => "Shared",
                    Some("mapped") => "Linked customer",
                    Some("user") => "Own rows",
                    Some("parent") => "Via parent",
                    _ => "See policy",
                };
                vec![
                    field(&t["name"]),
                    scope.into(),
                    field(&t["owner"]),
                    if t["enforced"] == true {
                        "Enforced"
                    } else {
                        "Check policy"
                    }
                    .into(),
                ]
            })
            .collect();
        table(
            &["TABLE", "SCOPE", "OWNER KEY", "ROW SECURITY"],
            rows,
            Some(|rows| {
                table(
                    &["TABLE", "SCOPE"],
                    rows.into_iter()
                        .map(|row| {
                            vec![
                                row[0].clone(),
                                if row[3] == "Enforced" {
                                    row[1].clone()
                                } else {
                                    "Check policy".into()
                                },
                            ]
                        })
                        .collect(),
                    None,
                )
            }),
        );
    } else if data["components"]["connector"].is_string() {
        println!("No app tables found.")
    } else if target.is_some() {
        println!("No managed tables found.")
    } else {
        println!("HTTP only · no managed database")
    }
    let target = target.unwrap_or_default();
    hint(&[
        format!("goverun access {app}{target}"),
        format!("goverun audit {app}{target}"),
    ])
}

const OPERATIONS: [&str; 4] = ["read", "create", "update", "delete"];
fn grants(user: &Value) -> String {
    if user["invoke"] != true {
        return "Cannot open app".into();
    }
    if user["wildcard"] == true {
        return "All app grants".into();
    }
    let grants = array(&user["grants"]);
    let ops: Vec<_> = OPERATIONS
        .into_iter()
        .filter(|op| {
            grants
                .iter()
                .filter_map(Value::as_str)
                .any(|s| s.split('.').nth(1) == Some(op))
        })
        .map(title)
        .collect();
    if ops.is_empty() {
        "Open app".into()
    } else {
        ops.join(", ")
    }
}

fn plain(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+@-".contains(&c))
}

pub(super) fn access(data: &Value, who: Option<&str>, target: Option<&str>) {
    let remote = target.is_some();
    let target = target.unwrap_or_default();
    let app = field(&data["app"]);
    let users = array(&data["users"]);
    let links = data["needsLink"] == true;
    let auto = data["autoProvision"] == true;
    println!(
        "{}  {}",
        bold(&app),
        dim(if remote {
            "Company accounts"
        } else {
            "Local test accounts"
        })
    );
    if data["truncated"] == true {
        println!("Showing the first 1000 accounts. Use --user with an email or UUID.")
    }
    if users.is_empty() {
        println!(
            "{}",
            if remote {
                "No matching app grants or customer links."
            } else {
                "No local roles for this app."
            }
        );
        return;
    }
    let mut headers = vec![
        "USER",
        if remote { "OPEN APP" } else { "ACCESS" },
        "DATA GRANTS",
    ];
    if links {
        headers.push(if auto { "PROFILE" } else { "CUSTOMER" })
    }
    let rows = users
        .iter()
        .map(|u| {
            let open = if u["pending"] == true {
                "Pending"
            } else if u["invoke"] == true {
                "Enabled"
            } else {
                "Disabled"
            };
            let mut row = vec![field(&u["user"]), open.into(), grants(u)];
            if links {
                row.push(
                    if u["linked"] == true {
                        "Linked"
                    } else if u["held"] == true {
                        "Suspended"
                    } else if auto {
                        "Pending"
                    } else {
                        "Missing"
                    }
                    .into(),
                )
            }
            row
        })
        .collect();
    table(&headers, rows, None);
    if links
        && users
            .iter()
            .any(|u| u["invoke"] == true && u["linked"] != true && u["held"] != true)
    {
        println!(
            "\n{}",
            if auto {
                "Goverun creates private profiles on first authorized use."
            } else {
                "A customer link is required for customer rows."
            }
        )
    }
    let first = &users[0];
    let Some(who) = who else {
        let user = first["user"].as_str().unwrap_or_default();
        let example = if remote && !plain(user) {
            "EMAIL"
        } else {
            user
        };
        return hint(&[format!("goverun access {app} --user {example}{target}")]);
    };
    if first["invoke"] != true || first["wildcard"] == true {
        return;
    }
    let mut rules = IndexMap::<(&str, &str), Vec<&str>>::new();
    for grant in array(&first["grants"]).iter().filter_map(Value::as_str) {
        let mut parts = grant.split('.');
        let (Some(entity), Some(op)) = (parts.next(), parts.next()) else {
            continue;
        };
        if !OPERATIONS.contains(&op) {
            continue;
        }
        let scope = if parts.next() == Some("own") {
            "Own rows"
        } else {
            "All rows"
        };
        rules.entry((entity, scope)).or_default().push(op);
    }
    if !rules.is_empty() {
        println!();
        let rows = rules
            .into_iter()
            .map(|((entity, scope), ops)| {
                let mut row = vec![safe(entity), scope.into()];
                row.extend(
                    OPERATIONS.map(|o| if ops.contains(&o) { "Yes" } else { "—" }.to_owned()),
                );
                row
            })
            .collect();
        table(
            &["TABLE", "SCOPE", "READ", "CREATE", "UPDATE", "DELETE"],
            rows,
            Some(|rows| {
                for row in rows {
                    println!("{}  {}", bold(&row[0]), dim(&row[1]));
                    println!(
                        "  {}",
                        OPERATIONS
                            .iter()
                            .zip(&row[2..])
                            .filter(|(_, g)| *g == "Yes")
                            .map(|(op, _)| title(op))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            }),
        )
    }
    if plain(who) {
        hint(&[format!("goverun audit {app} --user {who}{target}")])
    }
}
