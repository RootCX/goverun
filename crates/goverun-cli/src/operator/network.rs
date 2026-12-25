//! Build network rules from the selected cluster. Advertised Service ports
//! and ports observed at the pods can differ, especially on OpenShift.
use super::cluster::{Tenant, label, output};
use crate::{
    api::safe,
    prompts::{ask, with_default},
};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, ToSocketAddrs},
};

const PROJECT: &str = "Use a private registry project such as registry.example.com/team, without credentials or https://.";
const API: &str = "Cannot determine Kubernetes API addresses. Use a reviewed Helm values file.";
type Target = (IpAddr, u16);

pub(super) fn domain(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(label)
        && host.rsplit_once('.').is_some_and(|(_, zone)| {
            zone.len() >= 2 && zone.bytes().all(|c| c.is_ascii_lowercase())
        })
}

fn registry(prefix: &str) -> Result<(&str, u16)> {
    let (server, project) = prefix.split_once('/').context(PROJECT)?;
    let (host, port) = match server.split_once(':') {
        Some((host, port)) => {
            ensure!(
                !port.starts_with('0') && port.bytes().all(|b| b.is_ascii_digit()),
                "{PROJECT}"
            );
            (host, port.parse::<u16>().context(PROJECT)?)
        }
        None => (server, 443),
    };
    ensure!(
        domain(host)
            && Regex::new(r"^[a-z0-9][a-z0-9._-]*(/[a-z0-9][a-z0-9._-]*)*$")?.is_match(project),
        "{PROJECT}"
    );
    Ok((host, port))
}

pub(super) fn profile(openshift: bool, prefix: &str) -> Result<Value> {
    registry(prefix)?;
    let mut v = json!({
        "isolation":{"profile":"hardened","runtimeClassName":if openshift {"kata"} else {"gvisor"}},
        "builds":{"enabled":true,"requireSourceApproval":true,"allowExternalImages":false,
          "repositoryPrefix":prefix,"pushSecret":"build-push","pullSecret":"build-pull"}
    });
    if openshift {
        v["builds"]["openShiftSandbox"] = true.into();
        v["builds"]["kataFileCapabilities"] = true.into();
    }
    Ok(v)
}

fn list(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
}

fn mirrors(text: &str, blocked: &BTreeSet<String>) -> Result<Vec<Value>> {
    const FORMAT: &str = "Use one mirror.example.com=IPv4 entry per host.";
    let mut seen = BTreeSet::new();
    list(text).map(|s|{
        let (host,ip)=s.split_once('=').context(FORMAT)?;
        let addr=ip.parse::<Ipv4Addr>().context(FORMAT)?;
        ensure!(domain(host) && seen.insert(host),"{FORMAT}");
        ensure!(!blocked.contains(ip) && !blocked.contains(host) && !addr.is_loopback() && !addr.is_link_local()
            && matches!(addr.octets()[0],1..=223),
            "Use dedicated mirror addresses, separate from internal services and the push registry.");
        Ok(json!({"host":host,"ip":ip}))
    }).collect()
}

fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn port_number(v: &Value) -> Option<u16> {
    u16::try_from(v.as_u64()?).ok().filter(|n| *n != 0)
}

fn ip(v: &Value) -> Option<IpAddr> {
    v.as_str()?.parse().ok()
}

fn api_destinations(service: &Value, slices: &Value) -> Result<Vec<Target>> {
    let spec = &service["spec"];
    let ips = spec["clusterIPs"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(&spec["clusterIP"]));
    let mut targets = Vec::new();
    for raw in ips {
        targets.push((ip(raw).context(API)?, 443));
    }
    for slice in items(&slices["items"]) {
        let port = items(&slice["ports"])
            .find(|p| p["name"] == "https" && p["protocol"] == "TCP")
            .and_then(|p| port_number(&p["port"]));
        for endpoint in items(&slice["endpoints"]) {
            for raw in items(&endpoint["addresses"]) {
                targets.push((ip(raw).context(API)?, port.context(API)?));
            }
        }
    }
    ensure!(!ips.is_empty() && targets.len() > ips.len(), "{API}");
    Ok(targets)
}

fn service_port(service: &Value, port: u16) -> Option<&Value> {
    items(&service["spec"]["ports"])
        .find(|p| port_number(&p["port"]) == Some(port) && p["protocol"] == "TCP")
}

fn target_port(
    service: &Value,
    port: u16,
    get: impl FnOnce(&str, &str) -> Result<Value>,
) -> Result<u16> {
    let source = service_port(service, port).context("Check the HTTPS port on the Service.")?;
    if let Some(port) = port_number(&source["targetPort"]) {
        return Ok(port);
    }
    let metadata = &service["metadata"];
    let name = metadata["name"]
        .as_str()
        .filter(|s| label(s))
        .context("Invalid Service name.")?;
    let ns = metadata["namespace"]
        .as_str()
        .filter(|s| label(s))
        .context("Invalid Service namespace.")?;
    let slices = get(ns, name)?;
    let ports: BTreeSet<_> = items(&slices["items"])
        .flat_map(|s| items(&s["ports"]))
        .filter(|p| {
            p["protocol"] == "TCP"
                && p["name"].as_str().unwrap_or_default()
                    == source["name"].as_str().unwrap_or_default()
        })
        .map(|p| port_number(&p["port"]))
        .collect();
    let message = format!(
        "Expected one HTTPS target port for {ns}/{name}. Check the EndpointSlices or use a Helm values file."
    );
    ensure!(ports.len() == 1, "{message}");
    ports.into_iter().next().flatten().context(message)
}

fn addresses(host: &str, port: u16) -> Result<Vec<Target>> {
    let defaults = (host, port)
        .to_socket_addrs()
        .into_iter()
        .flatten()
        .map(|a| a.ip().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    loop {
        let reply = with_default(
            &format!("Controller access to {host} (IP addresses)"),
            &defaults,
        )?;
        if let Ok(ips) = list(&reply)
            .map(|s| s.parse::<IpAddr>().map(|ip| (ip, port)))
            .collect::<Result<Vec<_>, _>>()
            && !ips.is_empty()
        {
            return Ok(ips);
        }
        eprintln!("Enter exact IP addresses reachable from the cluster, separated by commas.");
    }
}

fn get(t: &Tenant, ns: &str, resources: &[&str]) -> Result<Value> {
    ensure!(label(ns), "Invalid Service namespace.");
    let mut cmd = t.kube_in(ns)?;
    let text = output(
        cmd.arg("get").args(resources).args(["-o", "json"]),
        None,
        45,
    )
    .with_context(|| {
        format!(
            "Cannot read {} in {ns}. Check the cluster permissions.",
            resources[0]
        )
    })?;
    serde_json::from_str(&text).context("Invalid JSON response from Kubernetes.")
}

pub(super) fn connect(t: &Tenant, values: &mut Value) -> Result<()> {
    let host = values["coreIngress"]["host"]
        .as_str()
        .context("Missing Core hostname.")?;
    let peer = &values["ingressPeer"];
    let ns = peer["namespaceLabels"]["kubernetes.io/metadata.name"]
        .as_str()
        .context("Missing ingress namespace.")?;
    let labels = peer["podLabels"]
        .as_object()
        .filter(|m| !m.is_empty())
        .context("Missing ingress pod labels.")?;
    let (reg, port) = registry(
        values["builds"]["repositoryPrefix"]
            .as_str()
            .context(PROJECT)?,
    )?;
    ensure!(
        reg != host,
        "Use a dedicated registry hostname separate from Core."
    );
    let slices = |ns: &str, name: &str| {
        get(
            t,
            ns,
            &[
                "endpointslices",
                "-l",
                &format!("kubernetes.io/service-name={name}"),
            ],
        )
    };
    let mut targets = api_destinations(
        &get(t, "default", &["service", "kubernetes"])?,
        &slices("default", "kubernetes")?,
    )?;
    let services = get(t, ns, &["services"])?;
    let routes = items(&services["items"])
        .filter_map(|s| {
            let addr = ip(&s["spec"]["clusterIP"])?;
            service_port(s, 443)?;
            labels
                .iter()
                .all(|(k, v)| s["spec"]["selector"][k] == *v)
                .then_some((s, addr))
        })
        .collect::<Vec<_>>();
    let mut builds = values["builds"].clone();
    if let [(route, addr)] = routes.as_slice() {
        let dest = target_port(route, 443, slices)?;
        builds["ingressIP"] = addr.to_string().into();
        builds["ingressPort"] = dest.into();
        targets.push((*addr, 443));
        println!("Core via ingress  {addr}:443 → port {dest}");
    } else {
        targets.extend(addresses(host, 443)?);
    }
    let mut egress = Vec::new();
    let labels = reg.split('.').collect::<Vec<_>>();
    if let [name, ns, "svc"] | [name, ns, "svc", "cluster", "local"] = labels.as_slice() {
        let resource = get(t, ns, &["service", name])?;
        let spec = &resource["spec"];
        let dest = target_port(&resource, port, slices)?;
        let error = "Check the registry Service or supply explicit routes in a Helm values file.";
        let addr = ip(&spec["clusterIP"]).context(error)?;
        ensure!(
            spec["selector"].as_object().is_some_and(|o| !o.is_empty()),
            "{error}"
        );
        targets.push((addr, port));
        egress.push(json!({"namespace":ns,"podLabels":spec["selector"],"port":dest}));
    } else {
        targets.extend(addresses(reg, port)?);
    }
    let mut blocked = BTreeSet::from([host.to_owned(), reg.to_owned()]);
    for (addr, port) in targets {
        let bits = if addr.is_ipv4() { 32 } else { 128 };
        egress.push(json!({"cidr":format!("{addr}/{bits}"),"port":port}));
        blocked.insert(addr.to_canonical().to_string());
    }
    println!(
        "Build jobs only reach approved, read-only mirrors over HTTPS. Leave blank for offline builds."
    );
    let mirrors = loop {
        let text = ask("Mirrors (host=IPv4, separated by commas)", false)?;
        match mirrors(&text, &blocked) {
            Ok(m) => break m,
            Err(e) => eprintln!("{e}"),
        }
    };
    let routes = egress
        .iter()
        .map(|r| {
            let target = r["cidr"].as_str().map(str::to_owned).unwrap_or_else(|| {
                format!(
                    "{}/{}",
                    r["namespace"].as_str().unwrap_or_default(),
                    r["podLabels"]
                )
            });
            format!("{target}:{}", r["port"])
        })
        .collect::<Vec<_>>()
        .join(", ");
    let network = mirrors
        .iter()
        .map(|m| {
            format!(
                "{}={}:443",
                m["host"].as_str().unwrap(),
                m["ip"].as_str().unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    println!("Controller routes  {}", safe(&routes));
    println!(
        "Build network  {}",
        if network.is_empty() {
            "offline"
        } else {
            &network
        }
    );
    builds["controllerEgress"] = egress.into();
    builds["https"] = mirrors.into();
    values["builds"] = builds;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guided_builds_are_isolated_and_source_only() {
        for openshift in [false, true] {
            let v = profile(openshift, "registry.company.test:5000/finance").unwrap();
            assert_eq!(
                v["isolation"],
                json!({"profile":"hardened","runtimeClassName":if openshift{"kata"}else{"gvisor"}})
            );
            let b = &v["builds"];
            assert_eq!(b["enabled"], true);
            assert_eq!(b["requireSourceApproval"], true);
            assert_eq!(b["allowExternalImages"], false);
            assert_ne!(b["pushSecret"], b["pullSecret"]);
            assert_eq!(b["openShiftSandbox"] == true, openshift);
            assert_eq!(b["kataFileCapabilities"] == true, openshift);
        }
        for invalid in [
            "registry.test",
            "https://registry.test/t",
            "user:pass@registry.test/t",
            "registry.test:65536/t",
            "10.96.0.2/t",
            "registry.test:0/t",
            "registry.test/-project",
        ] {
            assert!(profile(false, invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn only_exact_service_and_endpoint_ports_are_allowed() -> Result<()> {
        let service = json!({"metadata":{"namespace":"default","name":"kubernetes"},"spec":{"clusterIP":"10.96.0.1",
            "ports":[{"name":"https","protocol":"TCP","port":443,"targetPort":"secure"}]}});
        let item = |port: Value| json!({"ports":[{"port":port,"name":"https","protocol":"TCP"}],"endpoints":[{"addresses":["192.0.2.1"]}]});
        let slices = json!({"items":[item(6443.into())]});
        let targets = api_destinations(&service, &slices)?;
        assert_eq!(
            targets,
            vec![("10.96.0.1".parse()?, 443), ("192.0.2.1".parse()?, 6443)]
        );
        assert_eq!(target_port(&service, 443, |_, _| Ok(slices))?, 6443);
        assert!(
            target_port(&service, 443, |_, _| Ok(
                json!({"items":[item(8443.into()),item(6443.into())]})
            ))
            .is_err()
        );
        for items in [
            json!([]),
            json!([item(0.into())]),
            json!([item(65536.into())]),
            json!([item("6443".into())]),
        ] {
            assert!(api_destinations(&service, &json!({"items":items})).is_err());
        }
        let mut blocked = BTreeSet::from(["registry.test".to_owned()]);
        blocked.extend(targets.iter().map(|(addr, _)| addr.to_string()));
        assert!(mirrors("", &blocked)?.is_empty());
        assert_eq!(
            mirrors("mirror.test=192.0.2.5", &blocked)?,
            vec![json!({"host":"mirror.test","ip":"192.0.2.5"})]
        );
        for bad in [
            "registry.test=192.0.2.5",
            "mirror.test=10.96.0.1",
            "mirror.test=192.0.2.1",
            "mirror.test=0.0.0.0/0",
            "mirror.test=127.0.0.1",
            "mirror.test=169.254.169.254",
            "mirror.test=192.0.2.3,mirror.test=192.0.2.4",
        ] {
            assert!(mirrors(bad, &blocked).is_err(), "{bad}");
        }
        Ok(())
    }
}
