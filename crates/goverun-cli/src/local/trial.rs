use super::{Installation, Local, app::App};
use crate::{
    api::{hash, uuid},
    docker::Docker,
    platform::{capture, random},
    views::{Filters, local::Project},
};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{
    blocking::Client,
    header::{COOKIE, HOST, ORIGIN, SET_COOKIE},
    redirect, retry,
};
use serde_json::Value;
use std::{
    env,
    io::{ErrorKind, Read},
    net::TcpListener,
    time::Duration,
};

pub(crate) fn validate(path: &str) -> Result<()> {
    ensure!(
        path.starts_with('/')
            && !path.starts_with("//")
            && path
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'~' | b'/' | b'-'))
            && !path
                .split('/')
                .any(|s| matches!(s, "." | ".." | ".goverun")),
        "Use an application GET path such as / or /books."
    );
    Ok(())
}

fn ports(docker: &Docker, local: &Local) -> Result<(String, String)> {
    let mut listeners = vec![];
    for (port, target) in [(&local.port, "9100/tcp"), (&local.web, "9101/tcp")] {
        match TcpListener::bind(("127.0.0.1", port.parse()?)) {
            Ok(listener) => listeners.push(listener),
            Err(error) if error.kind() == ErrorKind::AddrInUse => {
                let current = docker.output(
                    &[
                        "ps",
                        "-q",
                        "--no-trunc",
                        "--filter",
                        &format!("label=com.docker.compose.project={}", local.project),
                        "--filter",
                        "label=com.docker.compose.service=core",
                    ],
                    None,
                )?;
                let id = std::str::from_utf8(&current)?.trim();
                ensure!(
                    hash(id)
                        && docker
                            .output(&["port", id, target], None)
                            .is_ok_and(|s| String::from_utf8_lossy(&s).trim()
                                == format!("127.0.0.1:{port}")),
                    "Local port {port} is already in use outside this Goverun project."
                );
            }
            Err(error) => return Err(error.into()),
        }
    }
    let a = TcpListener::bind("127.0.0.1:0")?;
    let b = TcpListener::bind("127.0.0.1:0")?;
    Ok((
        a.local_addr()?.port().to_string(),
        b.local_addr()?.port().to_string(),
    ))
}

fn visit(web: &str, app: &str, path: &str, output: &str, count: usize) -> Result<Vec<String>> {
    let host = format!("{}.localhost:{web}", app.replace('_', "-"));
    let origin = format!("http://{host}");
    let prefix = format!("{origin}/.goverun/login#");
    let nonce = output
        .lines()
        .find_map(|s| s.strip_prefix(&prefix))
        .filter(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        })
        .context("Trial did not issue a local sign-in link.")?;
    let client = Client::builder()
        .no_proxy()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .timeout(Duration::from_secs(15))
        .build()?;
    let request = |method, route: &str| {
        client
            .request(method, format!("http://127.0.0.1:{web}{route}"))
            .header(HOST, &host)
            .header(ORIGIN, &origin)
    };
    let status = request(reqwest::Method::GET, path)
        .send()?
        .status()
        .as_u16();
    ensure!(
        status == 401,
        "Trial expected HTTP 401 before sign-in. Got {status}."
    );
    let session = request(reqwest::Method::POST, "/.goverun/login")
        .body(nonce.to_owned())
        .send()?;
    ensure!(session.status() == 204, "Trial sign-in failed.");
    let cookie = session
        .headers()
        .get(SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .filter(|s| s.contains('='))
        .context("Trial sign-in failed.")?;
    let mut traces = Vec::new();
    for _ in 0..count {
        let response = request(reqwest::Method::GET, path)
            .header(COOKIE, cookie)
            .send()?;
        let status = response.status();
        let trace = response
            .headers()
            .get("x-goverun-trace")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        ensure!(
            status.is_success() && uuid(trace),
            "Trial could not verify the authenticated GET {path} (HTTP {}). Check the app or choose a read-only route with --probe.",
            status.as_u16()
        );
        traces.push(trace.to_owned());
        // Drain the response before inspecting committed evidence. Discard all application data.
        std::io::copy(&mut response.take(64 * 1024 * 1024), &mut std::io::sink())?;
    }
    println!("Anonymous request denied · signed in · GET {path} succeeded");
    Ok(traces)
}

fn verify(
    schema: Option<&Value>,
    visit: impl FnOnce(usize) -> Result<Vec<String>>,
    query: impl FnOnce(&str, &Filters) -> Result<Value>,
) -> Result<()> {
    let Some(schema) = schema else {
        visit(1)?;
        return Ok(());
    };
    let tables = schema["tables"]
        .as_object()
        .context("Missing policy tables.")?;
    let mapped = tables.values().any(|t| t["scope"] == "mapped");
    let profile = tables
        .iter()
        .find(|(_, v)| v["provision"].is_object())
        .map(|(k, _)| k.as_str());
    let count = if profile.is_some() { 2 } else { 1 };
    let traces = visit(count)?;
    ensure!(traces.len() == count, "Incomplete trial.");
    let identity = if mapped {
        "JOIN orm_identities i ON i.app_id=e.app_id AND i.user_id=e.subject AND i.customer_id::text=e.authority->>'customer_id'"
    } else {
        ""
    };
    let join = if profile.is_some() {
        r#"JOIN :"app".:"profile" p ON p.id=i.customer_id"#
    } else {
        ""
    };
    let sql = format!(
        "SELECT to_json(EXISTS (
        SELECT FROM governance_evidence e {identity} {join}
        WHERE e.app_id=:'app' AND e.trace IN (:'first'::uuid, :'last'::uuid)
          AND e.kind='binding' AND e.action='pooled.bind' AND e.allowed AND e.revision IS NOT NULL
        GROUP BY e.subject,e.revision HAVING count(DISTINCT e.trace)=:'count'::int
    ));\n"
    );
    let params = Filters::from([
        ("profile", profile.unwrap_or("").to_string()),
        ("first", traces[0].clone()),
        ("last", traces[count - 1].clone()),
        ("count", count.to_string()),
    ]);
    let detail = if profile.is_some() {
        " and the same private profile on both requests"
    } else if mapped {
        " and a linked customer"
    } else {
        ""
    };
    ensure!(
        query(&sql, &params)? == true,
        "Trial could not confirm a committed SQL binding{detail}. Choose a real database read with --probe and commit the transaction before responding."
    );
    println!(
        "{}",
        if profile.is_some() {
            "Two committed SQL bindings · same private profile"
        } else {
            "Committed SQL binding verified"
        }
    );
    ensure!(
        !mapped || profile.is_some(),
        "Manual mapping requires a verified customer link. A synthetic link cannot verify a fresh deployment."
    );
    ensure!(
        schema.get("localSamples").is_none(),
        "Trial used sample data. Link again without --sample to verify a fresh deployment."
    );
    Ok(())
}

fn clean(install: &Installation, app: &str) -> Result<()> {
    let local = &install.local;
    ensure!(
        local.trial && local.project.starts_with("gvrcheck"),
        "Expected a temporary deployment."
    );
    capture(
        install
            .compose()?
            .args(["-p", &local.project, "down", "-v", "--remove-orphans"]),
        None,
        8192,
        Duration::from_secs(90),
    )?;
    let image = format!("{}-app-{app}:local", local.project);
    if install
        .docker
        .output(&["image", "inspect", &image], None)
        .is_ok()
    {
        install
            .docker
            .output(&["image", "rm", "--no-prune", &image], None)?;
    }
    Ok(())
}

pub(super) fn run(base: Local, app: App, path: &str) -> Result<()> {
    let docker = Docker::local()?;
    let (port, web) = ports(&docker, &base)?;
    let temp = dunce::canonicalize(env::temp_dir())?;
    ensure!(
        !crate::platform::within(&app.dir, &temp),
        "Keep the temporary directory outside the build context."
    );
    let dir = tempfile::Builder::new()
        .prefix("goverun-trial-")
        .tempdir_in(temp)?;
    let home = dir.path().to_path_buf();
    #[cfg(windows)]
    crate::windows::verify_windows(&home, false)?;
    let local = Local {
        project: format!("gvrcheck{}", hex::encode(random::<10>()?)),
        state: home.join(".goverun"),
        home,
        port,
        web,
        fixture: true,
        trial: true,
        prefix: if base.prefix.is_some() {
            Some(format!("10.{}", 64 + random::<1>()?[0] % 160))
        } else {
            None
        },
    };
    println!("Testing a fresh local deployment in a temporary Docker project…");
    let install = local.open_with(docker)?;
    let local = &install.local;
    let failed = "Trial deployment failed. Check Docker, the image, server startup, governance policy and synthetic data.";
    let result = install.deploy(&app).context(failed).and_then(|output| {
        verify(
            app.schema.as_ref(),
            |count| visit(&local.web, &app.id, path, &output, count),
            |sql, params| {
                Project::with_docker(&local.project, install.docker.clone())?
                    .query(sql, &app.id, params)
            },
        )
    });
    let cleanup = clean(&install, &app.id);
    drop(install);
    if cleanup.is_err() {
        let retained = dir.keep();
        bail!(
            "Could not clean up the temporary Docker project. Its temporary state is at {}.",
            retained.display()
        );
    }
    dir.close()?;
    result?;
    println!("Local deployment verified · temporary project removed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn trial_only_visits_local_application_paths() {
        for value in [
            "//remote",
            "https://remote",
            "/.goverun/login",
            "/../admin",
            "/a?secret",
            "/a%2fb",
            "/a\\b",
        ] {
            assert!(validate(value).is_err())
        }
        for value in ["/", "/account", "/profile/orders-1"] {
            validate(value).unwrap()
        }
    }

    #[test]
    fn trials_require_committed_bindings_for_every_trace() {
        let schema = json!({"tables":{"customers":{"scope":"mapped","owner":"id","provision":{}}}});
        let visit = |n| {
            assert_eq!(n, 2);
            Ok(vec!["first".to_owned(), "last".to_owned()])
        };
        verify(Some(&schema), visit, |sql, params| {
            assert_eq!(params["profile"], "customers");
            assert_eq!(params["count"], "2");
            assert!(
                sql.contains("pooled.bind")
                    && sql.contains("i.customer_id::text=e.authority->>'customer_id'")
                    && sql.contains(r#"JOIN :"app".:"profile""#)
            );
            Ok(json!(true))
        })
        .unwrap();
        assert!(
            verify(Some(&schema), visit, |_, _| Ok(json!(false)))
                .unwrap_err()
                .to_string()
                .contains("same private profile")
        );
        let once = |n| {
            assert_eq!(n, 1);
            Ok(vec!["trace".to_owned()])
        };
        for extra in [
            json!({"tables":{"customers":{"scope":"mapped"}}}),
            json!({"tables":{},"localSamples":{}}),
        ] {
            assert!(verify(Some(&extra), once, |_, _| Ok(json!(true))).is_err());
        }
        verify(None, once, |_, _| unreachable!()).unwrap();
    }
}
