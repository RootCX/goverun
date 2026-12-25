//! Build a single report from the Core catalog and Kubernetes observations.
//! Keep only the public fields in the inventory contract. Never print raw
//! diagnostics, arbitrary metadata, environment variables or partial reports.
use super::cluster::Tenant;
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const QUERY: &str = include_str!("inventory.sql");
const ERROR: &str = "Cannot read tenant inventory. Check the Core schema, database access and Kubernetes list permissions.";

pub(super) fn command(t: &Tenant) -> Result<()> {
    let report = collect(t).context(ERROR)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn required<'a>(obj: &'a Value, name: &str) -> Result<&'a str> {
    obj[name].as_str().filter(|s| !s.is_empty()).context(ERROR)
}

fn controlled_by<'a>(meta: &'a Value, kind: &str) -> Option<&'a str> {
    meta["ownerReferences"]
        .as_array()?
        .iter()
        .find(|r| r["controller"] == true && r["kind"] == kind)?["uid"]
        .as_str()
}

fn objects(t: &Tenant, kind: &str) -> Result<Vec<Value>> {
    let output = t.request(
        &["get", kind, "-o", "json", "--request-timeout=15s"],
        None,
        30,
    )?;
    let mut list: Value = serde_json::from_str(&output)?;
    let mut items = std::mem::take(list["items"].as_array_mut().context(ERROR)?);
    for obj in &items {
        required(&obj["metadata"], "name")?;
    }
    items.sort_by(|a, b| {
        a["metadata"]["name"]
            .as_str()
            .cmp(&b["metadata"]["name"].as_str())
    });
    Ok(items)
}

fn registrations(t: &Tenant) -> Result<Value> {
    let data: Value = serde_json::from_str(&t.sql(QUERY, 30)?)?;
    let mut report = json!({"namespace":t.namespace});
    for (name, fields) in [
        (
            "apps",
            "appId status version active installation workloadRegistered revision digest reviewed enabled",
        ),
        ("pending", "appId id state digest reviewed expiresAt"),
        ("agents", "appId name"),
    ] {
        let mut rows = Vec::new();
        for row in data[name].as_array().context(ERROR)? {
            let mut selected = json!({});
            for key in fields.split_whitespace() {
                let value = row.get(key).context(ERROR)?;
                ensure!(!value.is_object() && !value.is_array(), "{ERROR}");
                selected[key] = value.clone();
            }
            rows.push(selected);
        }
        report[name] = rows.into();
    }
    Ok(report)
}

fn collect(t: &Tenant) -> Result<Value> {
    let mut result = registrations(t)?;
    let pattern = Regex::new(
        r"^(?:(?:docker-pullable|docker|containerd|cri-o)://)?[\w.:-]+(?:/[\w.:-]+)*(?:@sha256:[a-f0-9]{64})?$",
    )?;
    let image = |v: &Value| {
        v.as_str()
            .filter(|s| pattern.is_match(s))
            .map(str::to_owned)
    };
    let mut deployments = BTreeMap::new();
    let mut desired = Vec::new();
    for obj in objects(t, "deployments.apps")? {
        let meta = &obj["metadata"];
        let name = required(meta, "name")?;
        deployments.insert(required(meta, "uid")?.to_owned(), name.to_owned());
        let spec = &obj["spec"];
        let template = &spec["template"];
        let status = &obj["status"];
        let mut images = Vec::new();
        for c in template["spec"]["containers"].as_array().context(ERROR)? {
            images.push(
                json!({"name":required(c,"name")?,"image":image(c.get("image").context(ERROR)?)}),
            );
        }
        desired.push(json!({
            "name":name, "appId":meta["labels"]["rootcx.io/workload"].as_str(),
            "rolloutId":template["metadata"]["labels"]["goverun.io/rollout"].as_str(),
            "desired":spec["replicas"].as_u64().unwrap_or(1),
            "ready":status["readyReplicas"].as_u64().unwrap_or(0),
            "updated":status["updatedReplicas"].as_u64().unwrap_or(0),
            "images":images,
        }));
    }
    result["deployments"] = desired.into();

    // A rolling upgrade can leave old and orphaned replicas running. Only
    // attribute a pod to a deployment via its two controller references.
    let mut sets = BTreeMap::new();
    for obj in objects(t, "replicasets.apps")? {
        let meta = &obj["metadata"];
        let uid = required(meta, "uid")?;
        if let Some(deployment) =
            controlled_by(meta, "Deployment").and_then(|id| deployments.get(id))
        {
            sets.insert(uid.to_owned(), deployment);
        }
    }
    let mut running = Vec::new();
    for obj in objects(t, "pods")? {
        let status = &obj["status"];
        if status["phase"] != "Running" {
            continue;
        }
        let meta = &obj["metadata"];
        let deployment = controlled_by(meta, "ReplicaSet").and_then(|id| sets.get(id));
        for c in status["containerStatuses"].as_array().into_iter().flatten() {
            if c["state"]["running"].is_null() {
                continue;
            }
            running.push(json!({"pod":required(meta,"name")?,"deployment":deployment,
                "container":required(c,"name")?, "rolloutId":meta["labels"]["goverun.io/rollout"].as_str(),
                "imageId":image(&c["imageID"]),"ready":c["ready"].as_bool().unwrap_or(false),
                "terminating":meta["deletionTimestamp"].as_str().is_some_and(|s|!s.is_empty())
            }));
        }
    }
    result["running"] = running.into();
    Ok(result)
}
