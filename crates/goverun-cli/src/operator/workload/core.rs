//! Use the curl transport already present in the Core container. Both
//! headers and payload are sent by stdin. No port forward or proxy is used.
use super::{Tenant, database::digest, package::Package};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use uuid::Uuid;

fn request(t: &Tenant, token: &str, path: &str, data: &Value) -> Result<(u16, String)> {
    ensure!(
        !token.is_empty() && token.bytes().all(|c| c.is_ascii_graphic()),
        "Invalid operator token."
    );
    ensure!(data.is_object(), "Expected an object.");
    let auth = serde_json::to_string(&format!("Authorization: Bearer {token}"))?;
    let payload = serde_json::to_string(&serde_json::to_string(data)?)?;
    let options = format!(
        "header = {auth}\nheader = \"Content-Type: application/json\"\ndata-binary = {payload}\n"
    );
    let url = format!("http://127.0.0.1:9100/api/v1/apps{path}");
    let response = t
        .request(
            &[
                "exec",
                "-i",
                "deploy/core",
                "-c",
                "core",
                "--",
                "curl",
                "-q",
                "--silent",
                "--noproxy",
                "*",
                "--max-time",
                "60",
                "--config",
                "-",
                "--write-out",
                r"\n%{http_code}",
                &url,
            ],
            Some(options.into_bytes()),
            75,
        )
        .context("Cannot contact Core through the selected pod.")?;
    let (body, status) = response
        .rsplit_once('\n')
        .unwrap_or(("", response.as_str()));
    let status = status
        .parse::<u16>()
        .context("Invalid response from Core.")?;
    ensure!(
        (200..300).contains(&status),
        "Core rejected the operator request (HTTP {status})."
    );
    Ok((status, body.to_owned()))
}

pub(super) fn manifest(t: &Tenant, token: &str, package: &Package) -> Result<()> {
    let (status, _) = request(t, token, "", &package.manifest)?;
    ensure!(matches!(status, 200 | 201), "Core rejected the manifest.");
    Ok(())
}

fn delivery(
    t: &Tenant,
    token: &str,
    p: &Package,
    id: Uuid,
    action: &str,
    source: Option<&str>,
) -> Result<Value> {
    let mut data = json!({"digest":digest(&p.workload.image)?});
    if action == "authorize" {
        data["source_sha256"] = json!(source);
    }
    let path = format!("/{}/deployments/{id}/{action}", p.app);
    let (_, response) = request(t, token, &path, &data)?;
    serde_json::from_str(&response).context("Invalid deployment response from Core.")
}

pub(super) fn authorize(
    t: &Tenant,
    token: &str,
    package: &Package,
    id: Uuid,
    source: Option<&str>,
) -> Result<()> {
    let approved = delivery(t, token, package, id, "authorize", source)?;
    ensure!(
        approved["id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            == Some(id),
        "Unexpected deployment approval."
    );
    Ok(())
}

pub(super) fn apply(t: &Tenant, token: &str, package: &mut Package, id: Uuid) -> Result<()> {
    let response = delivery(t, token, package, id, "apply", None)?;
    package.reviewed(&response, id)
}
