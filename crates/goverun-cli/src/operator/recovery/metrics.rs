use super::Operations;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const DESCRIPTIONS: [(&str, &str); 8] = [
    ("ready_replicas", "Ready replicas by tenant and component."),
    (
        "desired_replicas",
        "Configured replicas by tenant and component.",
    ),
    (
        "sql_clients",
        "PostgreSQL client connections on the primary.",
    ),
    (
        "sql_max_connections",
        "Configured PostgreSQL connection limit.",
    ),
    ("sql_probe_success", "Whether the primary returned metrics."),
    (
        "sql_synchronous_replicas",
        "Streaming replicas eligible for synchronous acknowledgements.",
    ),
    (
        "unfinished_requests_1h",
        "Unfinished requests started between two minutes and one hour ago.",
    ),
    (
        "observed_timestamp_seconds",
        "Unix time of the last tenant observation.",
    ),
];

const PROBE: &str = "SET statement_timeout='3s';
    SELECT count(*) FILTER (WHERE backend_type='client backend'),
        current_setting('max_connections')::integer,
        (SELECT count(*) FROM pg_stat_replication
            WHERE state='streaming' AND sync_state IN ('quorum','sync')),
        (SELECT count(*) FROM pooled.http_audit
            WHERE started_at BETWEEN now()-interval '1 hour' AND now()-interval '2 minutes'
            AND finished_at IS NULL)
    FROM pg_stat_activity;";

fn probe(text: &str) -> Option<[u64; 4]> {
    text.split('|')
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .try_into()
        .ok()
}

struct Gauge<'a> {
    label: &'a str,
    component: Option<&'a str>,
    value: u64,
}

fn emit(path: &Path, namespace: &str, samples: &[Gauge<'_>]) -> Result<()> {
    let path = std::path::absolute(path)?;
    let mut file =
        tempfile::NamedTempFile::new_in(path.parent().context("Choose a metrics file.")?)?;
    for (label, help) in DESCRIPTIONS {
        let mut group = samples.iter().filter(|s| s.label == label).peekable();
        if group.peek().is_none() {
            continue;
        }
        let key = format!("rootcx_tenant_{label}");
        writeln!(file, "# HELP {key} {help}\n# TYPE {key} gauge")?;
        for sample in group {
            write!(file, "{key}{{tenant=\"{namespace}\"")?;
            if let Some(component) = sample.component {
                ensure!(
                    component.split('.').all(super::super::cluster::label),
                    "Invalid deployment name."
                );
                write!(file, ",component=\"{component}\"")?;
            }
            writeln!(file, "}} {}", sample.value)?;
        }
    }
    #[cfg(unix)]
    {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};
        file.as_file()
            .set_permissions(Permissions::from_mode(0o644))?;
    }
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub(super) fn export(op: &Operations<'_>, path: &Path) -> Result<Value> {
    let t = op.t;
    let core = t.json(&["get", "deploy", "core", "-o", "json"])?;
    let apps = t.json(&["get", "deploy", "-l", "rootcx.io/workload", "-o", "json"])?;
    let mut samples = Vec::new();
    let mut replicas = |component, ready: &Value, desired: &Value| -> Result<()> {
        let ready = if ready.is_null() {
            0
        } else {
            ready.as_u64().context("Invalid ready count.")?
        };
        let desired = desired.as_u64().context("Invalid desired count.")?;
        for (label, value) in [("ready_replicas", ready), ("desired_replicas", desired)] {
            samples.push(Gauge {
                label,
                component: Some(component),
                value,
            });
        }
        Ok(())
    };
    for d in
        std::iter::once(&core).chain(apps["items"].as_array().context("Missing workload list.")?)
    {
        replicas(
            d["metadata"]["name"]
                .as_str()
                .context("Missing deployment name.")?,
            &d["status"]["readyReplicas"],
            &d["spec"]["replicas"],
        )?;
    }
    if op.managed {
        let db = t.json(&["get", "clusters.postgresql.cnpg.io", "pg", "-o", "json"])?;
        replicas(
            "postgres",
            &db["status"]["readyInstances"],
            &db["spec"]["instances"],
        )?;
        let observed = op.sql(PROBE, 15).ok().and_then(|s| probe(&s));
        samples.push(Gauge {
            label: "sql_probe_success",
            component: None,
            value: u64::from(observed.is_some()),
        });
        if let Some(values) = observed {
            for (label, value) in [
                "sql_clients",
                "sql_max_connections",
                "sql_synchronous_replicas",
                "unfinished_requests_1h",
            ]
            .into_iter()
            .zip(values)
            {
                samples.push(Gauge {
                    label,
                    component: None,
                    value,
                });
            }
        }
    } else {
        let db = t.json(&["get", "deploy", "postgres", "-o", "json"])?;
        replicas(
            "postgres",
            &db["status"]["readyReplicas"],
            &db["spec"]["replicas"],
        )?;
    }
    samples.push(Gauge {
        label: "observed_timestamp_seconds",
        component: None,
        value: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
    });
    emit(path, &t.namespace, &samples)?;
    Ok(json!({"samples":samples.len()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zero_is_distinct_from_failed_probe() {
        assert_eq!(probe("30|180|0|0"), Some([30, 180, 0, 0]));
        for bad in ["", "30|180", "30|180|2|bad", "30|180|-1|2", "30|180|2|1|0"] {
            assert_eq!(probe(bad), None);
        }
    }
}
