use super::Filters;
use crate::{
    api::{Core, safe},
    args::Args,
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::Method;
use serde_json::Value;
use std::{collections::HashMap, thread, time::Duration};
use url::form_urlencoded;

fn hint(cmd: &str, server: &str, status: u16) -> String {
    let permission = match cmd {
        "ps" | "describe" => "admin:workloads.read",
        "access" => "admin:workloads.access.read",
        "audit" => "admin:audit.read",
        _ => "admin:workloads.logs",
    };
    match status {
        401 => format!("Sign in with goverun login --server {server}"),
        403 => format!("Ask your administrator for {permission}."),
        404 => "Check the app name and that Core supports the company CLI.".into(),
        409 => "Application logs are disabled on this server.".into(),
        503 => "Check Core readiness, the workload and Kubernetes API access.".into(),
        _ => "Check the server version.".into(),
    }
}

type Window = HashMap<[String; 3], usize>;
fn logs(data: Value, previous: Option<&Window>) -> Result<Window> {
    let rows: Vec<[String; 3]> =
        serde_json::from_value(data).context("Invalid log response from Core.")?;
    let mut seen = Window::new();
    let mut overlap = false;
    let mut output = vec![];
    for line in rows {
        let count = seen.entry(line.clone()).or_default();
        *count += 1;
        if previous
            .and_then(|m| m.get(&line))
            .is_some_and(|n| n >= count)
        {
            overlap = true
        } else {
            output.push(line.map(|s| safe(&s)).join("  "))
        }
    }
    if previous.is_some() && !seen.is_empty() && !overlap {
        eprintln!("Log window changed. Some lines may be missing.")
    }
    for line in output {
        println!("{line}")
    }
    Ok(seen)
}

pub fn view(server: &str, cmd: &str, app: &str, args: &Args, params: &Filters) -> Result<Value> {
    let mut path = "console/apps".to_string();
    if !app.is_empty() {
        path.push_str(&format!("/{app}/{cmd}"))
    }
    let mut query = form_urlencoded::Serializer::new(String::new());
    for (name, value) in params {
        if !value.is_empty() && (*name != "seconds" || value != "0") {
            query.append_pair(name, value);
        }
    }
    let query = query.finish();
    if !query.is_empty() {
        path.push('?');
        path.push_str(&query)
    }
    let mut previous = None;
    loop {
        let api = Core::authenticated(server, args)?;
        let reply = api.request(Method::GET, &path, None, 15)?;
        if !reply.status().is_success() {
            let status = reply.status().as_u16();
            bail!(
                "{server} returned HTTP {status}. {}",
                hint(cmd, server, status)
            )
        }
        let invalid = "Invalid console response from Core. Check the server version.";
        let mut result: Value = reply.json().context(invalid)?;
        let data = result.get_mut("data").context(invalid)?.take();
        ensure!(
            if matches!(cmd, "ps" | "audit" | "logs") {
                data.is_array()
            } else {
                data["app"] == app
            },
            "{invalid}"
        );
        if cmd == "audit" {
            let trace = &params["trace"];
            ensure!(
                data.as_array().unwrap().iter().all(|e| e["app_id"] == app
                    && (trace.is_empty() || e["trace"] == *trace || e["parent_trace"] == *trace)),
                "Invalid audit response from Core."
            );
        }
        if cmd != "logs" {
            if !args.has("json") {
                if let Some(ns) = result["namespace"].as_str().filter(|s| !s.is_empty()) {
                    eprintln!("{server}  ·  {}", safe(ns))
                } else {
                    eprintln!("{server}")
                }
            }
            return Ok(data);
        }
        previous = Some(logs(data, previous.as_ref())?);
        if !args.has("follow") {
            return Ok(Value::Null);
        }
        thread::sleep(Duration::from_secs(2));
    }
}
