//! Only retry read-only observations. Nothing below submits an approval,
//! updates credentials, restarts an app or repeats a Helm operation.
use super::{LOCK, Tenant};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    thread,
    time::{Duration, Instant},
};

fn matches(labels: &Value, selector: &Value) -> bool {
    selector
        .as_object()
        .is_some_and(|s| s.iter().all(|(k, v)| labels.get(k) == Some(v)))
}

fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn ready(
    config: &Value,
    deployment: &Value,
    service: &Value,
    pods: &[Value],
    slices: &[Value],
) -> Result<Option<IpAddr>> {
    let desired = config["replicas"]
        .as_u64()
        .context("Missing replica count.")?;
    let app = config["appId"]
        .as_str()
        .context("Missing application ID.")?;
    let selector = json!({"component":"application","execution":format!("{app}-pool"),"goverun.io/rollout":config["rolloutId"]});
    let spec = &deployment["spec"];
    let status = &deployment["status"];
    ensure!(
        service["spec"]["selector"] == selector && spec["replicas"] == desired,
        "Workload selector or replica count does not match the rollout."
    );
    ensure!(
        matches(&spec["template"]["metadata"]["labels"], &selector),
        "Unexpected workload revision."
    );
    if deployment["metadata"]["generation"].as_u64().is_none()
        || status["observedGeneration"] != deployment["metadata"]["generation"]
        || [
            "replicas",
            "readyReplicas",
            "updatedReplicas",
            "availableReplicas",
        ]
        .iter()
        .any(|k| status[*k] != desired)
    {
        return Ok(None);
    }
    let mut expected = BTreeMap::new();
    for pod in pods {
        let meta = &pod["metadata"];
        let state = &pod["status"];
        if matches!(state["phase"].as_str(), Some("Failed" | "Succeeded")) {
            continue;
        }
        if !meta["deletionTimestamp"].is_null()
            || !matches(&meta["labels"], &selector)
            || state["phase"] != "Running"
            || !items(&state["conditions"]).any(|c| c["type"] == "Ready" && c["status"] == "True")
        {
            return Ok(None);
        }
        let spec = &pod["spec"];
        if let Some(runtime) = config["runtimeClassName"].as_str() {
            ensure!(
                spec["runtimeClassName"] == runtime,
                "Pod is missing the approved application sandbox."
            );
        }
        for (c, key) in [("app", "image"), ("connector", "connectorImage")] {
            let image = items(&spec["containers"])
                .find(|item| item["name"] == c)
                .and_then(|item| item["image"].as_str());
            ensure!(
                image.is_some() && image == config[key].as_str(),
                "Unexpected workload image."
            );
        }
        let Some(uid) = meta["uid"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let ips = items(&state["podIPs"])
            .filter_map(|obj| obj["ip"].as_str())
            .collect::<BTreeSet<_>>();
        if ips.is_empty() || expected.insert(uid, ips).is_some() {
            return Ok(None);
        }
    }
    if expected.len() as u64 != desired {
        return Ok(None);
    }
    let address = service["spec"]["clusterIP"]
        .as_str()
        .context("Missing Service IP.")?
        .parse::<IpAddr>()
        .context("Invalid Service IP.")?;
    let family = if address.is_ipv4() { "IPv4" } else { "IPv6" };
    let mut observed = BTreeSet::new();
    for slice in slices {
        if slice["addressType"] != family {
            continue;
        }
        if !items(&slice["ports"]).any(|p| p["port"] == 8443 && p["protocol"] == "TCP") {
            return Ok(None);
        }
        for ep in items(&slice["endpoints"]) {
            let target = &ep["targetRef"];
            let flags = &ep["conditions"];
            let Some(uid) = target["uid"].as_str() else {
                return Ok(None);
            };
            let Some(ips) = expected.get(uid) else {
                return Ok(None);
            };
            if target["kind"] != "Pod"
                || flags["ready"] != true
                || flags["terminating"] == true
                || flags["serving"] == false
                || !ep["addresses"].as_array().is_some_and(|addresses| {
                    !addresses.is_empty()
                        && addresses
                            .iter()
                            .all(|ip| ip.as_str().is_some_and(|ip| ips.contains(ip)))
                })
            {
                return Ok(None);
            }
            observed.insert(uid);
        }
    }
    Ok((observed.len() == expected.len()).then_some(address))
}

#[derive(Debug)]
struct Unavailable;
impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Kubernetes API unavailable.")
    }
}
impl std::error::Error for Unavailable {}

fn observe(t: &Tenant, release: &str, config: &Value, lock_uid: &str) -> Result<Option<IpAddr>> {
    let get = |args: &[&str]| -> Result<Value> {
        let mut command = vec!["get"];
        command.extend_from_slice(args);
        command.extend(["-o", "json", "--request-timeout=10s"]);
        let text = t.request(&command, None, 15).context(Unavailable)?;
        serde_json::from_str(&text).context("Invalid Kubernetes response.")
    };
    let deployment = get(&["deployment", release])?;
    ensure!(
        deployment["spec"]["paused"] != true,
        "Rollout paused. Access stays closed."
    );
    let status = &deployment["status"];
    let mut address = None;
    if status["observedGeneration"] == deployment["metadata"]["generation"] {
        ensure!(
            !items(&status["conditions"]).any(|c| c["reason"] == "ProgressDeadlineExceeded"),
            "Rollout exceeded its progress deadline. Access stays closed."
        );
        if status["availableReplicas"] == config["replicas"] {
            let app = config["appId"].as_str().context("Missing app ID.")?;
            let svc = get(&["service", release])?;
            let pods = get(&[
                "pods",
                "-l",
                &format!("component=application,execution={app}-pool"),
            ])?;
            let slices = get(&[
                "endpointslices.discovery.k8s.io",
                "-l",
                &format!("kubernetes.io/service-name={release}"),
            ])?;
            address = ready(
                config,
                &deployment,
                &svc,
                pods["items"].as_array().context("Missing pod list.")?,
                slices["items"]
                    .as_array()
                    .context("Missing endpoint list.")?,
            )?;
        }
    }
    let owner = get(&["configmap", LOCK])?;
    ensure!(
        owner["metadata"]["uid"] == lock_uid && owner["metadata"]["deletionTimestamp"].is_null(),
        "Operator lock changed. Access stays closed."
    );
    Ok(address)
}

pub(super) fn verify(t: &Tenant, release: &str, config: &Value, lock_uid: &str) -> Result<IpAddr> {
    let deadline = Instant::now() + Duration::from_secs(330);
    let mut interrupted = false;
    while Instant::now() < deadline {
        match observe(t, release, config, lock_uid) {
            Ok(Some(ip)) if Instant::now() < deadline => return Ok(ip),
            Ok(_) => {}
            Err(e) if e.is::<Unavailable>() => {
                if !interrupted {
                    eprintln!("Waiting for the Kubernetes API to confirm the rollout…");
                    interrupted = true;
                }
            }
            Err(e) => return Err(e),
        }
        thread::sleep(Duration::from_secs(2));
    }
    bail!(
        "Waiting for all reviewed pods and ready Service endpoints timed out. Access stays closed."
    )
}

#[cfg(test)]
#[path = "rollout_tests.rs"]
mod tests;
