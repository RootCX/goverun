//! Pin kubectl and Helm to the same explicit config, context and namespace.
//! Don't copy diagnostics or responses containing private tenant data to stderr.
use crate::{
    api::safe,
    platform::{capture, executable},
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{env, path::PathBuf, process::Command, time::Duration};

pub(super) fn tool(name: &str) -> Result<Command> {
    let mut cmd = Command::new(executable(name)?);
    // Keep cloud-provider authentication for kubeconfig exec plugins.
    for (key, _) in env::vars_os() {
        let upper = key.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("GOVERUN_") || upper.starts_with("ROOTCX_") || upper == "KUBECONFIG" {
            cmd.env_remove(key);
        }
    }
    Ok(cmd)
}

pub(super) fn helm_connection() -> Result<()> {
    for name in [
        "HELM_KUBEAPISERVER",
        "HELM_KUBEINSECURE_SKIP_TLS_VERIFY",
        "HELM_KUBETOKEN",
        "HELM_KUBEASUSER",
        "HELM_KUBEASGROUPS",
        "HELM_KUBECAFILE",
        "HELM_KUBETLS_SERVER_NAME",
    ] {
        ensure!(
            env::var_os(name).is_none_or(|v| v.is_empty()),
            "Remove Helm connection overrides and use the selected kubeconfig."
        );
    }
    Ok(())
}

pub(super) fn output(cmd: &mut Command, body: Option<Vec<u8>>, seconds: u64) -> Result<String> {
    let bytes = capture(cmd, body, 8 * 1024 * 1024, Duration::from_secs(seconds))?;
    Ok(String::from_utf8(bytes)?.trim().to_owned())
}

pub(super) fn label(value: &str) -> bool {
    let valid = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    let b = value.as_bytes();
    (1..=63).contains(&b.len())
        && valid(&b[0])
        && valid(&b[b.len() - 1])
        && b.iter().all(|c| valid(c) || *c == b'-')
}

pub(super) struct Tenant {
    pub config: PathBuf,
    pub context: String,
    pub namespace: String,
}

impl Tenant {
    pub fn new(config: PathBuf, context: String, namespace: String) -> Result<Self> {
        ensure!(config.is_file(), "Select one trusted kubeconfig file.");
        ensure!(
            !context.is_empty() && !context.starts_with('-') && safe(&context) == context,
            "Invalid cluster context."
        );
        ensure!(label(&namespace), "Invalid namespace.");
        Ok(Self {
            config: std::path::absolute(config)?,
            context,
            namespace,
        })
    }
    pub fn kube(&self) -> Result<Command> {
        self.kube_in(&self.namespace)
    }
    pub fn kube_in(&self, namespace: &str) -> Result<Command> {
        let mut cmd = tool("kubectl")?;
        cmd.arg("--kubeconfig").arg(&self.config).args([
            "--context",
            &self.context,
            "-n",
            namespace,
        ]);
        Ok(cmd)
    }
    pub fn helm(&self) -> Result<Command> {
        helm_connection()?;
        let mut cmd = tool("helm")?;
        cmd.arg("--kubeconfig").arg(&self.config).args([
            "--kube-context",
            &self.context,
            "-n",
            &self.namespace,
        ]);
        Ok(cmd)
    }

    pub fn release(&self, service: &Value) -> Result<String> {
        let name = service["metadata"]["annotations"]["meta.helm.sh/release-name"]
            .as_str()
            .filter(|s| s.split('.').all(label))
            .context("Check the tenant release name.")?;
        Ok(name.to_owned())
    }
    pub fn helm_values(&self, release: &str) -> Result<Value> {
        ensure!(release.split('.').all(label), "Invalid release name.");
        let s = output(
            self.helm()?
                .args(["get", "values", release, "--all", "-o", "json"]),
            None,
            45,
        )
        .context("Cannot read the tenant Helm values.")?;
        serde_json::from_str(&s).context("Invalid Helm values.")
    }
    pub fn primary(&self, seconds: u64) -> Result<String> {
        let primary = self.request(
            &[
                "get",
                "clusters.postgresql.cnpg.io",
                "pg",
                "-o",
                "jsonpath={.status.currentPrimary}",
            ],
            None,
            seconds,
        )?;
        ensure!(
            regex::Regex::new(r"^pg-[1-9][0-9]*$")?.is_match(&primary),
            "Waiting for the database primary."
        );
        Ok(primary)
    }
    pub fn request(&self, args: &[&str], body: Option<Vec<u8>>, seconds: u64) -> Result<String> {
        let op = args.first().copied().unwrap_or("command");
        output(self.kube()?.args(args), body, seconds).with_context(|| {
            format!("kubectl {op} failed. Check the context, permissions and cluster status.")
        })
    }
    pub fn read(&self, args: &[&str]) -> Result<String> {
        self.request(args, None, 45)
    }
    /// Use the tenant's own PostgreSQL client. Both profiles accept SQL via
    /// stdin only. CloudNativePG must resolve to the current primary.
    pub fn sql(&self, sql: &str, seconds: u64) -> Result<String> {
        let svc: Value = serde_json::from_str(&self.request(
            &["get", "svc", "postgres", "-o", "json"],
            None,
            seconds,
        )?)?;
        let selector = svc["spec"]["selector"]
            .as_object()
            .context("Missing PostgreSQL selector.")?;
        if selector.get("cnpg.io/cluster").and_then(Value::as_str) == Some("pg") {
            let primary = self.primary(seconds)?;
            return self.request(
                &[
                    "exec",
                    "-i",
                    &primary,
                    "-c",
                    "postgres",
                    "--",
                    "psql",
                    "-XqAt",
                    "-v",
                    "ON_ERROR_STOP=1",
                    "-U",
                    "postgres",
                    "-d",
                    "rootcx",
                ],
                Some(format!("SET ROLE rootcx;\n{sql}").into_bytes()),
                seconds,
            );
        }
        self.request(&["exec","-i","deploy/postgres","--","sh","-ec",
            r#"export PGPASSWORD="$POSTGRES_PASSWORD"; exec psql -XqAt -v ON_ERROR_STOP=1 -h /tmp -U rootcx -d rootcx"#],
            Some(sql.as_bytes().to_vec()),seconds)
    }
    pub fn patch_secret(&self, name: &str, change: &Value) -> Result<()> {
        let mut cmd = self.kube()?;
        cmd.args([
            "patch",
            "secret",
            name,
            if change.is_array() {
                "--type=json"
            } else {
                "--type=merge"
            },
        ]);
        let bytes = serde_json::to_vec(change)?;
        #[cfg(unix)]
        {
            output(cmd.arg("--patch-file=/dev/stdin"), Some(bytes), 45)?;
        }
        #[cfg(windows)]
        {
            // kubectl requires a filename for JSON patches on Windows. The
            // profile verifies its private ACL and NamedTempFile unlinks on drop.
            use std::io::Write;
            let dir = crate::platform::profile()?;
            crate::platform::private_dir(&dir)?;
            crate::windows::verify_windows(&dir, false)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            crate::windows::verify_windows(file.path(), true)?;
            file.write_all(&bytes)?;
            file.flush()?;
            output(cmd.arg("--patch-file").arg(file.path()), None, 45)?;
        }
        Ok(())
    }

    pub fn json(&self, args: &[&str]) -> Result<Value> {
        serde_json::from_str(&self.read(args)?).context("Invalid JSON response from Kubernetes.")
    }
}

pub(super) const LOCK: &str = "rootcx-onprem-operation";
pub(super) fn locked<T>(
    t: &Tenant,
    action: &str,
    run: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    let uid = t
        .read(&[
            "create",
            "configmap",
            LOCK,
            &format!("--from-literal=operation={action}"),
            "-o",
            "jsonpath={.metadata.uid}",
        ])
        .context("Cannot acquire the operator lock. Check for an operation in progress.")?;
    ensure!(!uid.is_empty(), "Missing operator lock UID.");
    let result = run(&uid);
    let release = (|| -> Result<()> {
        if t.read(&["get", "configmap", LOCK, "-o", "jsonpath={.metadata.uid}"])? == uid {
            t.read(&["delete", "configmap", LOCK])?;
        }
        Ok(())
    })();
    if release.is_err() && result.is_err() {
        eprintln!("Could not release the operator lock. Review the tenant before retrying.");
    }
    let value = result?;
    release?;
    Ok(value)
}
