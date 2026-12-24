use super::{
    bootstrap::{self, Options},
    cluster::{Tenant, helm_connection, label, output, tool},
    network,
    values::{self, DOCS, expand, field, public_bundle, text},
};
use crate::{
    VERSION, accounts,
    api::safe,
    platform::profile,
    project::app_id,
    prompts::{ask, choose, confirm, with_default},
    resources::chart,
};
use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use reqwest::{blocking::Client, redirect, retry};
use serde_json::Value;
use std::{collections::BTreeSet, env, fs, path::Path, thread, time::Duration};

fn prerequisites() -> Result<()> {
    helm_connection()?;
    let mut missing = Vec::new();
    for (name, args) in [
        ("openssl", &["version"][..]),
        ("helm", &["version", "--short"]),
        ("kubectl", &["version", "--client"]),
    ] {
        if tool(name)
            .and_then(|mut cmd| output(cmd.args(args), None, 10))
            .is_err()
        {
            missing.push(name)
        }
    }
    ensure!(
        missing.is_empty(),
        "Install {} on this computer, then run goverun up again.",
        missing.join(", ")
    );
    Ok(())
}

fn select_tenant() -> Result<Tenant> {
    let default = env::var("KUBECONFIG")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| dirs::home_dir().map(|h| h.join(".kube/config").to_string_lossy().into_owned()))
        .unwrap_or_default();
    let config = expand(&with_default("Kubeconfig", &safe(&default))?)?;
    ensure!(config.is_file(), "Select one trusted kubeconfig file.");
    let names = output(
        tool("kubectl")?.arg("--kubeconfig").arg(&config).args([
            "config",
            "get-contexts",
            "-o",
            "name",
        ]),
        None,
        45,
    )
    .context("Cannot list contexts in this kubeconfig.")?;
    let contexts = names.lines().filter(|s| !s.is_empty()).collect::<Vec<_>>();
    ensure!(!contexts.is_empty(), "Your kubeconfig has no contexts.");
    println!("Available contexts  {}", safe(&contexts.join(", ")));
    let default = if contexts.len() == 1 {
        safe(contexts[0])
    } else {
        String::new()
    };
    let context = with_default("Cluster context", &default)?;
    ensure!(
        contexts.contains(&context.as_str())
            && safe(&context) == context
            && !context.starts_with('-'),
        "Choose a listed cluster context."
    );
    let ns = field("Dedicated namespace", "goverun", label)?;
    ensure!(
        !matches!(ns.split('-').next(), Some("default" | "kube" | "openshift")),
        "Choose a dedicated namespace outside the system namespaces."
    );
    Tenant::new(config, context, ns)
}

fn check_cluster(t: &Tenant, openshift: bool) -> Result<()> {
    ensure!(
        t.read(&["api-versions"])?
            .lines()
            .any(|a| a == "security.openshift.io/v1")
            == openshift,
        "Cluster type does not match your selection. Check the context and platform."
    );
    for kind in ["service", "deployment"] {
        ensure!(
            t.read(&["get", kind, "core", "--ignore-not-found", "-o", "name"])?
                .is_empty(),
            "Core already exists here. Connect to your organization or follow {DOCS}#upgrade-and-rotate-credentials"
        );
    }
    Ok(())
}

fn connect(t: &Tenant, v: &mut Value, openshift: bool) -> Result<()> {
    let runtime = text(&v["isolation"]["runtimeClassName"]);
    let class = t.json(&["get", "runtimeclass", runtime, "-o", "json"])?;
    let handler = text(&class["handler"]);
    ensure!(
        if openshift {
            handler == "kata"
        } else {
            matches!(handler, "runsc" | "gvisor")
        },
        "Check the {runtime} RuntimeClass handler with your platform team. See {DOCS}#enable-source-builds"
    );
    network::connect(t, v)?;
    let b = &mut v["builds"];
    if b["https"].as_array().is_some_and(|a| !a.is_empty()) {
        b["caBundle"] = public_bundle("build mirrors")?.into();
    }
    b["controllerCA"] = public_bundle("Core and registry")?.into();
    Ok(())
}

fn runtimes(t: &Tenant, v: &Value) -> Result<()> {
    let mut classes = BTreeSet::new();
    let base = text(&v["isolation"]["runtimeClassName"]);
    if v["isolation"]["profile"] == "hardened" {
        classes.insert(base);
    }
    if v["builds"]["enabled"] == true {
        let name = text(&v["builds"]["runtimeClassName"]);
        classes.insert(if name.is_empty() { base } else { name });
    }
    for name in classes {
        ensure!(
            name.len() <= 253 && name.split('.').all(label),
            "Invalid RuntimeClass name."
        );
        t.read(&["get", "runtimeclass", name, "-o", "name"])?;
    }
    Ok(())
}

// Reuse the exact chart and in-memory values from the preview, including for
// file-based installs. A changed input file cannot alter a reviewed release.
fn helm(t: &Tenant, chart: &Path, values: &[u8], preview: bool) -> Result<String> {
    let mut cmd = t.helm()?;
    cmd.args(["install", "goverun"])
        .arg(chart)
        .args(["-f", "-"]);
    let (timeout, message) = if preview {
        cmd.args(["--dry-run=client", "-o", "json"]);
        (
            45,
            "Helm could not preview this tenant. Check the Helm values, release images and cluster permissions.",
        )
    } else {
        cmd.args(["--wait", "--timeout", "10m"]);
        (
            660,
            "Helm installation failed. Check the status of the release before retrying.",
        )
    };
    output(&mut cmd, Some(values.to_vec()), timeout).context(message)
}

fn check_secrets(t: &Tenant, types: &IndexMap<&str, &str>, pki: &str) -> Result<bool> {
    loop {
        let mut missing = Vec::new();
        for (&name, &kind) in types {
            let found = t.read(&[
                "get",
                "secret",
                name,
                "--ignore-not-found",
                "-o",
                "jsonpath={.type}",
            ])?;
            if found.is_empty() || (!kind.is_empty() && found != kind) {
                missing.push(format!("{name}  {kind}"));
            }
        }
        if missing.is_empty() {
            return Ok(true);
        }
        println!(
            "Provision these Secrets in {} from another terminal. Keep the private keys out of Helm values.\n{}",
            t.namespace,
            missing.join("\n")
        );
        if !confirm("Check again?", true)? {
            println!("Namespace prepared. Keep {pki} and repeat this setup when ready.");
            return Ok(false);
        }
    }
}

fn ready(server: &str, action: &str) -> Result<()> {
    let client = Client::builder()
        .timeout(Duration::from_secs(3))
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .build()?;
    for i in 0..10 {
        if i != 0 {
            thread::sleep(Duration::from_secs(2))
        }
        if let Ok(resp) = client.get(format!("{server}/ready")).send()
            && resp.status().is_success()
            && let Ok(json) = resp.json::<Value>()
            && json["ready"] == true
        {
            return Ok(());
        }
    }
    bail!(
        "Helm finished, but {server}/ready is unavailable. Check DNS, TLS and ingress before signing in. Then run goverun {action} --server {server}"
    )
}

pub fn install(openshift: bool) -> Result<()> {
    let sandbox = if openshift { "Kata" } else { "gVisor" };
    println!(
        "Use a dedicated namespace, persistent storage, HTTPS ingress and a network plugin that enforces NetworkPolicies."
    );
    println!(
        "For Git builds, prepare a private registry project, read-only dependency mirrors and {sandbox}."
    );
    println!("You need Helm, kubectl and OpenSSL.\n{DOCS}#install-a-tenant");
    prerequisites()?;
    let t = select_tenant()?;
    let ns = &t.namespace;
    let context = &t.context;
    let Some(choice) = choose(
        "How would you like to configure Goverun?",
        &[
            (
                "Set up a new organization",
                &format!(
                    "Passkeys and isolated Git builds with {sandbox}. Requires a private registry."
                ),
            ),
            (
                "Use a Helm values file",
                "Use your own network settings, SSO or replication.",
            ),
        ],
    )?
    else {
        return Ok(());
    };
    let file = if choice == 1 {
        let file = expand(&with_default("Helm values file", "tenant.yaml")?)?;
        ensure!(
            file.is_file(),
            "Select a Helm values file. See {DOCS}#configure-https"
        );
        Some(file)
    } else {
        None
    };
    let mut guided = if file.is_none() {
        Some(values::guided(openshift)?)
    } else {
        None
    };
    let pki = profile()?.join("pki").join(ns);
    println!("\nGoverun {VERSION}  ·  {context} / {ns}");
    if let Some(v) = &guided {
        println!(
            "Core  {}\nApps  *.{}",
            text(&v["nativeAuthOrigin"]),
            text(&v["webIngress"]["domain"])
        );
        println!(
            "Git builds  {}  ·  {}  ·  Independent approval required",
            text(&v["isolation"]["runtimeClassName"]),
            text(&v["builds"]["repositoryPrefix"])
        );
        println!(
            "The installer reads the API endpoints and ingress Services to propose network rules."
        );
    }
    if !confirm(&format!("Check prerequisites on {context}?"), true)? {
        return Ok(());
    }
    check_cluster(&t, openshift)?;
    let bytes = if let Some(v) = &mut guided {
        connect(&t, v, openshift)?;
        serde_json::to_vec(v)?
    } else {
        fs::read(file.context("Choose a values file.")?)?
    };
    let package = chart("goverun")?;
    // Helm 3 can contact the API even for install --dry-run=client. Guided
    // values already have a typed representation, so render them locally.
    // For user-supplied YAML keep Helm's own parsing and JSON configuration.
    let preview: Value;
    let v = if let Some(config) = &guided {
        let mut cmd = t.helm()?;
        cmd.args(["template", "goverun"])
            .arg(package.path())
            .args(["-f", "-", "--dry-run=client"]);
        let manifest = output(&mut cmd, Some(bytes.clone()), 45).context(
            "Helm could not preview this tenant. Check the Helm values and release images.",
        )?;
        ensure!(!manifest.is_empty(), "Invalid Helm preview.");
        config
    } else {
        preview = serde_json::from_str(&helm(&t, package.path(), &bytes, true)?)
            .context("Invalid Helm preview.")?;
        &preview["config"]
    };
    let server = values::server(v, openshift)?;
    let native = v["nativeAuthSecret"] == "goverun-enrollment";
    let builds = v["builds"]["enabled"] == true;
    if guided.is_none() {
        runtimes(&t, v)?;
        println!(
            "Core  {server}\nApps  *.{}",
            safe(text(&v["webIngress"]["domain"]))
        );
    }
    let folder = safe(&pki.to_string_lossy());
    println!("Private keys  {folder}");
    println!(
        "Identity  {}  ·  Source builds  {}",
        if native { "Passkeys" } else { "SSO" },
        if builds { "enabled" } else { "disabled" }
    );
    if builds || v["isolation"]["profile"] == "hardened" {
        println!(
            "This profile installs cluster-wide admission policies. Review your runtime and namespace permissions first."
        );
    }
    if v["builds"]["kataFileCapabilities"] == true {
        println!("Kata overrides will be reserved for {ns}-builds across the cluster.");
    }
    if guided.is_some() {
        if openshift {
            println!(
                "Confirm that no other namespace needs Kata overrides. {DOCS}#build-on-the-same-openshift-cluster"
            );
        }
        if !confirm(
            "Have you verified network policy enforcement, sandbox isolation and the listed routes?",
            false,
        )? {
            return Ok(());
        }
    }
    let types = values::secrets(v)?;
    println!(
        "Point both DNS names at your ingress controller. Prepare these Secrets in {ns}\n{}",
        types.keys().copied().collect::<Vec<_>>().join(", ")
    );
    if guided.is_some() {
        println!(
            "Use separate registry credentials. Give build-push write access to this project only and build-pull read-only access."
        );
    }
    if !confirm(
        "Prepare the namespace and create Goverun credentials?",
        false,
    )? {
        return Ok(());
    }
    let options = Options {
        pki,
        enroll: native,
        replicated: v["database"]["enabled"] == true,
        direct: v["directApi"] == true,
        ..Default::default()
    };
    bootstrap::run(&t, &options)?;
    if !check_secrets(&t, &types, &folder)? {
        return Ok(());
    }
    if !confirm(
        &format!("Install Goverun in {context} / {ns} with Helm?"),
        false,
    )? {
        println!("Namespace prepared. Helm did not run.");
        return Ok(());
    }
    println!(
        "{}",
        if builds {
            "Starting Core, PostgreSQL and a test build in the sandbox…"
        } else {
            "Starting Core and PostgreSQL…"
        }
    );
    helm(&t, package.path(), &bytes, false)?;
    if builds {
        t.read(&[
            "rollout",
            "status",
            "deployment/goverun-builder",
            "--timeout=30s",
        ])?;
        println!(
            "Build worker ready. Registry publication is checked on the first approved deployment."
        );
    }
    let action = if native { "setup" } else { "login" };
    if native {
        println!(
            "Read your installation key privately from {}.",
            safe(&options.pki.join("installation-key").to_string_lossy())
        );
    }
    ready(&server, action)?;
    println!("Goverun is ready at {server}");
    if !builds {
        println!("To deploy from Git, enable source builds. {DOCS}#enable-source-builds");
    }
    if !confirm(
        if native {
            "Create your administrator account now?"
        } else {
            "Sign in now?"
        },
        !native,
    )? {
        println!("Continue with goverun {action} --server {server}");
        return Ok(());
    }
    account(&server, action, &[])?;
    if builds && confirm("Prepare your first app for Git deployments?", true)? {
        return prepare_app(&t, options, &server);
    }
    println!("Prepare an app and grant deployment access  {DOCS}#prepare-delivery");
    Ok(())
}

fn account(server: &str, cmd: &str, args: &[&str]) -> Result<()> {
    let args = args
        .iter()
        .copied()
        .chain(["--server", server])
        .map(str::to_owned)
        .collect::<Vec<_>>();
    accounts::command(cmd, &args)
}

fn prepare_app(t: &Tenant, mut options: Options, server: &str) -> Result<()> {
    let app = loop {
        match app_id(&ask("App ID (e.g. portal)", false)?, false) {
            Ok(id) => break id,
            Err(e) => eprintln!("{e}"),
        }
    };
    let role = format!("{app}-deployers");
    println!("The role {role} can submit {app} for review. It grants no access to app data.");
    if !confirm("Provision the app certificate and create this role?", false)? {
        return Ok(());
    }
    options.apps.push(app.clone());
    bootstrap::run(t, &options)?;
    account(
        server,
        "roles",
        &["create", &role, &format!("admin:workloads.deploy:{app}")],
    )?;
    println!("Share the server URL {server} and app ID {app} with the developer.");
    println!("From the Git checkout, run goverun deploy and choose your organization.");
    println!("Approve each build from an independent checkout  {DOCS}#approve-the-image");
    println!("Grant app access separately after deployment  {DOCS}#grant-access");
    let actions = [
        ("Invite a new developer", ""),
        ("Grant an existing account access to deploy", ""),
        ("Decide later", ""),
    ];
    let start = usize::from(!options.enroll);
    let choice = choose(&format!("Who will deploy {app}?"), &actions[start..])?.map(|i| i + start);
    let assign = format!("goverun roles assign {role} EMAIL --server {server}");
    let Some(action @ (0 | 1)) = choice else {
        println!("After sign-in, run {assign}");
        return Ok(());
    };
    let mail = regex::Regex::new(r"^[^\s@]+@[^\s@]+$")?;
    let email = field("Developer email", "", |s| {
        !s.starts_with('-') && mail.is_match(s) && safe(s) == s
    })?;
    if action == 0 {
        if !confirm(&format!("Invite {email} to {server}?"), false)? {
            return Ok(());
        }
        account(server, "users", &["invite", &email])?;
        println!("Wait for activation and verify the account. To grant access later, run {assign}");
    }
    if confirm(
        &format!("Grant {email} permission to deploy {app} now?"),
        false,
    )? {
        account(server, "roles", &["assign", &role, &email])?;
    }
    Ok(())
}
