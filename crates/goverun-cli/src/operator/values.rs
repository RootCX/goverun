//! Tenant choices and checks performed before creating a namespace or a Secret.
use super::{
    cluster::{label, output},
    network,
};
use crate::{
    platform::client_command,
    project::origin,
    prompts::{ask, with_default},
};
use anyhow::{Context, Result, ensure};
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Value, json};
use std::{fs, path::PathBuf};
use url::Url;

pub(super) const DOCS: &str =
    "https://github.com/RootCX/goverun/blob/v0.6.0/deploy/onprem/README.md";
const BUNDLE: &str = "Supply public CA certificates only. Never put keys in Helm values.";

pub(super) fn expand(path: &str) -> Result<PathBuf> {
    if let Some(path) = path.strip_prefix("~/") {
        return Ok(dirs::home_dir()
            .context("Cannot find the home directory.")?
            .join(path));
    }
    Ok(std::path::absolute(path)?)
}

pub(super) fn field(
    question: &str,
    fallback: &str,
    valid: impl Fn(&str) -> bool,
) -> Result<String> {
    loop {
        let reply = with_default(question, fallback)?;
        if valid(&reply) {
            return Ok(reply);
        }
        eprintln!("Check the value and try again.");
    }
}

fn certificates(contents: &str) -> Result<String> {
    let pem = Regex::new(
        r"-----BEGIN CERTIFICATE-----[ \t]*\r?\n[A-Za-z0-9+/=\r\n]+-----END CERTIFICATE-----",
    )?;
    ensure!(
        !contents.trim().is_empty() && pem.replace_all(contents, "").trim().is_empty(),
        "{BUNDLE}"
    );
    let mut bundle = Vec::new();
    for found in pem.find_iter(contents) {
        let mut cmd = client_command("openssl")?;
        let cert = found.as_str();
        let data = output(
            cmd.args(["x509", "-noout", "-ext", "basicConstraints"]),
            Some(format!("{cert}\n").into_bytes()),
            10,
        )
        .context(BUNDLE)?;
        ensure!(
            data.lines()
                .any(|line| line.trim().split(',').next() == Some("CA:TRUE")),
            "{BUNDLE}"
        );
        bundle.push(cert);
    }
    Ok(bundle.join("\n"))
}

pub(super) fn public_bundle(target: &str) -> Result<String> {
    loop {
        let file = ask(
            &format!("Public CA bundle for {target} (optional PEM file)"),
            false,
        )?;
        if file.is_empty() {
            return Ok(String::new());
        }
        match fs::read_to_string(expand(&file)?)
            .map_err(anyhow::Error::from)
            .and_then(|s| certificates(&s))
        {
            Ok(bundle) => return Ok(bundle),
            Err(_) => eprintln!("Choose a PEM file containing only public CA certificates."),
        }
    }
}

pub(super) fn guided(openshift: bool) -> Result<Value> {
    let host = field("Core hostname (e.g. core.example.com)", "", network::domain)?;
    let apps = field("App domain (e.g. apps.example.com)", "", network::domain)?;
    let controller = field(
        "Ingress class",
        if openshift {
            "openshift-default"
        } else {
            "traefik"
        },
        label,
    )?;
    let ns = field(
        "Ingress controller namespace",
        if openshift {
            "openshift-ingress"
        } else {
            "ingress-system"
        },
        label,
    )?;
    let matcher = Regex::new(r"^[A-Za-z0-9_./-]+=[A-Za-z0-9_.-]+$")?;
    let selector = field(
        "Controller pod label (key=value)",
        if openshift {
            "ingresscontroller.operator.openshift.io/deployment-ingresscontroller=default"
        } else {
            "app.kubernetes.io/name=traefik"
        },
        |s| matcher.is_match(s),
    )?;
    let (key, value) = selector
        .split_once('=')
        .context("Invalid controller label.")?;
    println!("For a registry inside the cluster, use SERVICE.NAMESPACE.svc:PORT/PROJECT.");
    let mut config = loop {
        let prefix = ask(
            "Private registry project (e.g. registry.example.com/team)",
            false,
        )?;
        match network::profile(openshift, &prefix) {
            Ok(profile) => break profile,
            Err(e) => eprintln!("{e}"),
        }
    };
    if openshift {
        config["podIdentity"] = "assigned".into();
        config["global"] = json!({"dns":{"namespace":"openshift-dns","podLabels":{"dns.operator.openshift.io/daemonset-dns":"default"},"port":5353}});
    }
    let peer =
        json!({"namespaceLabels":{"kubernetes.io/metadata.name":ns},"podLabels":{(key):value}});
    config["delivery"] = true.into();
    config["nativeAuthSecret"] = "goverun-enrollment".into();
    config["nativeAuthOrigin"] = format!("https://{host}").into();
    config["coreIngress"] = json!({"host":host,"className":controller,"tlsSecret":"core-tls"});
    config["ingressPeer"] = peer.clone();
    config["webIngress"] = peer;
    let web = &mut config["webIngress"];
    web["domain"] = apps.into();
    web["className"] = controller.into();
    web["tlsSecret"] = "wildcard-apps".into();
    web["perApp"] = openshift.into();
    Ok(config)
}

pub(super) fn server(v: &Value, openshift: bool) -> Result<String> {
    let host = text(&v["coreIngress"]["host"]);
    let web = text(&v["webIngress"]["domain"]);
    let builds = &v["builds"];
    // Helm treats a nonempty string, including "false", as truthy. Don't
    // approve a preview that may evaluate differently in the templates.
    for flag in [
        &v["cloudNativePG"],
        &v["replicatedCore"],
        &v["database"]["enabled"],
        &v["directApi"],
        &builds["enabled"],
        &builds["requireSourceApproval"],
        &builds["openShiftSandbox"],
        &builds["kataFileCapabilities"],
        &builds["allowExternalImages"],
    ] {
        ensure!(
            flag.is_null() || flag.is_boolean(),
            "Use boolean values for tenant and build settings."
        );
    }
    for name in [&v["identitySecret"], &v["nativeAuthSecret"]] {
        ensure!(
            name.is_null() || name.is_string(),
            "Check the Secret names in your Helm values."
        );
    }
    ensure!(
        !host.is_empty()
            && !web.is_empty()
            && v["delivery"] == true
            && (v["localImages"].is_null() || v["localImages"] == false)
            && (v["maintenance"].is_null() || v["maintenance"] == false)
            && (v["components"].is_null() || v["components"] == "all"),
        "Use a single-cluster tenant with HTTPS, app delivery and pinned images. See {DOCS}"
    );
    let replicated = v["database"]["enabled"] == true;
    ensure!(
        [&v["cloudNativePG"], &v["replicatedCore"]]
            .iter()
            .all(|flag| flag.as_bool().unwrap_or(false) == replicated),
        "For replication, enable database.enabled, cloudNativePG and replicatedCore together."
    );
    ensure!(
        !openshift || v["podIdentity"] == "assigned",
        "OpenShift needs podIdentity set to assigned. See {DOCS}#openshift"
    );
    ensure!(
        builds["enabled"] != true
            || (builds["requireSourceApproval"] == true
                && (!openshift || builds["openShiftSandbox"] == true)),
        "Enable independent source approval and configure a supported build sandbox. See {DOCS}#enable-source-builds"
    );
    let server = match text(&v["nativeAuthSecret"]) {
        "" => origin(&format!("https://{host}"))?,
        "goverun-enrollment" => origin(text(&v["nativeAuthOrigin"]))?,
        _ => anyhow::bail!("Use the goverun-enrollment Secret for a new organization."),
    };
    let url = Url::parse(&server)?;
    ensure!(
        url.scheme() == "https" && url.host_str() == Some(host),
        "Use the HTTPS Core ingress address."
    );
    Ok(server)
}

pub(super) fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

pub(super) fn secrets(v: &Value) -> Result<IndexMap<&str, &'static str>> {
    const TLS: &str = "kubernetes.io/tls";
    const REGISTRY: &str = "kubernetes.io/dockerconfigjson";
    let mut secrets = IndexMap::new();
    let mut required = vec![
        (text(&v["coreIngress"]["tlsSecret"]), TLS),
        (text(&v["webIngress"]["tlsSecret"]), TLS),
    ];
    if let Some(name) = v["identitySecret"].as_str().filter(|s| !s.is_empty()) {
        required.push((name, ""));
    }
    if v["builds"]["enabled"] == true {
        for key in ["pushSecret", "pullSecret"] {
            required.push((text(&v["builds"][key]), REGISTRY));
        }
    }
    for (name, kind) in required {
        ensure!(
            name.len() <= 253 && name.split('.').all(label),
            "Check the Secret names in your Helm values."
        );
        ensure!(
            secrets.get(name).is_none_or(|old| *old == kind),
            "Use separate Secrets for each credential type."
        );
        secrets.insert(name, kind);
    }
    Ok(secrets)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn helm_profiles_require_a_consistent_origin_and_topology() -> Result<()> {
        let mut values = json!({"coreIngress":{"host":"core.example.com","tlsSecret":"core-tls"},
        "delivery":true,"webIngress":{"domain":"apps.example.com","tlsSecret":"apps-tls"},"identitySecret":"oidc"});
        assert_eq!(server(&values, false)?, "https://core.example.com");
        assert_eq!(secrets(&values)?.len(), 3);
        for bad in [
            json!({"enabled":"false"}),
            json!({"enabled":"true"}),
            json!({"allowExternalImages":"false"}),
        ] {
            let mut case = values.clone();
            case["builds"] = bad;
            assert!(server(&case, false).is_err());
        }
        assert!(server(&values, true).is_err());
        values["nativeAuthSecret"] = "goverun-enrollment".into();
        values["nativeAuthOrigin"] = "https://app.example.com".into();
        assert!(server(&values, false).is_err());
        values["nativeAuthOrigin"] = "https://core.example.com".into();
        values["database"] = json!({"enabled":true});
        assert!(server(&values, false).is_err());
        values["cloudNativePG"] = true.into();
        values["replicatedCore"] = true.into();
        values["podIdentity"] = "assigned".into();
        assert!(server(&values, true).is_ok());
        values["builds"] = json!({"enabled":true});
        assert!(server(&values, false).is_err());
        values["builds"]["requireSourceApproval"] = true.into();
        assert!(server(&values, true).is_err());
        values["builds"]["openShiftSandbox"] = true.into();
        assert!(server(&values, true).is_ok());
        assert!(secrets(&values).is_err());
        values["builds"]["pushSecret"] = "push".into();
        values["builds"]["pullSecret"] = "pull".into();
        assert_eq!(secrets(&values)?.len(), 5);
        values["webIngress"]["tlsSecret"] = "-wrong".into();
        assert!(secrets(&values).is_err());
        for key in ["localImages", "maintenance"] {
            values[key] = true.into();
            assert!(server(&values, true).is_err());
            values[key] = false.into();
        }
        Ok(())
    }

    #[test]
    fn private_keys_are_never_included_in_a_bundle() {
        for contents in [
            "",
            "-----BEGIN PRIVATE KEY-----",
            "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n-----BEGIN PRIVATE KEY-----",
        ] {
            assert!(certificates(contents).is_err());
        }
    }
}
