//! Exercise the managed database path without Kubernetes or PostgreSQL.
//! The disposable kind suite checks OpenSSL and real encrypted exports.
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};

const KUBE: &str = r#"#!/bin/sh
set -eu
test "$1" = "--kubeconfig" && test "$2" -ef config && test "$3 $4 $5 $6" = "--context test -n demo"
shift 6
echo "$*" >> called
echo "private diagnostic" >&2
case "$*" in
    "get svc core -o json") echo '{"metadata":{"annotations":{"meta.helm.sh/release-name":"tenant"}}}' ;;
    "get deploy core -o json") echo '{"metadata":{"name":"core"},"spec":{"replicas":3}}' ;;
    "get deploy -l rootcx.io/workload -o json")
        if test "$MODE" = unavailable; then exit 1;fi
        echo '{"items":[{"metadata":{"name":"rx-app"},"spec":{"replicas":2},"status":{"readyReplicas":1}}]}' ;;
    "get clusters.postgresql.cnpg.io pg -o json") echo '{"spec":{"instances":3},"status":{"readyInstances":2}}' ;;
    "get clusters.postgresql.cnpg.io pg -o jsonpath={.status.currentPrimary}") echo pg-2 ;;
    "exec -i pg-2 -c postgres -- psql -U postgres -d rootcx -XqAt -v ON_ERROR_STOP=1")
        stmt=$(/bin/cat)
        case "$stmt" in
            "SET statement_timeout="*)
                if test "$MODE" = fail; then exit 1;fi
                echo "31|180|0|1" ;;
            "SELECT to_jsonb(a)"*)
                printf 'private record'
                if test "$MODE" = incomplete; then exit 1;fi ;;
            *) exit 20 ;;
        esac ;;
    *) exit 21 ;;
esac
"#;
const HELM: &str = r#"#!/bin/sh
set -eu
test "$1" = "--kubeconfig"
test "$2" -ef config
shift 2
test "$*" = "--kube-context test -n demo get values tenant --all -o json"
echo '{"cloudNativePG":true,"replicatedCore":true}'
"#;
const OPENSSL: &str = r#"#!/bin/sh
set -eu
test "$1 $2 $3 $4 $5 $6 $7" = "cms -encrypt -binary -stream -outform DER -aes-256-gcm"
test "$8" -ef cert
test "$(/bin/cat)" = "private record"
echo 'simulated CMS'
test ! -f consumer-error
"#;

fn fixture() -> TempDir {
    let dir = tempdir().unwrap();
    let root = dir.path();
    for (name, script) in [("kubectl", KUBE), ("helm", HELM), ("openssl", OPENSSL)] {
        let file = root.join(name);
        fs::write(&file, script).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(root.join("config"), "{}").unwrap();
    fs::write(root.join("cert"), "test").unwrap();
    dir
}

fn cli(root: &Path, mode: &str, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_goverun"))
        .current_dir(root)
        .env_clear()
        .env("PATH", root)
        .env("HOME", root)
        .env("MODE", mode)
        .args([
            "operator",
            "recover",
            "--kubeconfig",
            "config",
            "--context",
            "test",
            "--namespace",
            "demo",
        ])
        .args(args)
        .output()
        .unwrap();
    for stream in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains("private"));
    }
    out
}

#[test]
fn managed_metrics_distinguish_zero_and_preserve_last_complete_observation() {
    let dir = fixture();
    let root = dir.path();
    let read = || fs::read_to_string(root.join("health.prom")).unwrap();
    let run = |mode| cli(root, mode, &["metrics", "--textfile", "health.prom"]);
    let good = run("");
    assert!(good.status.success(), "{good:?}");
    let receipt: Value = serde_json::from_slice(&good.stdout).unwrap();
    assert_eq!(receipt["samples"], 12);
    let observations = read();
    for sample in [
        "ready_replicas{tenant=\"demo\",component=\"core\"} 0",
        "ready_replicas{tenant=\"demo\",component=\"postgres\"} 2",
        "desired_replicas{tenant=\"demo\",component=\"rx-app\"} 2",
        "sql_clients{tenant=\"demo\"} 31",
        "sql_probe_success{tenant=\"demo\"} 1",
        "sql_synchronous_replicas{tenant=\"demo\"} 0",
    ] {
        assert!(observations.contains(&format!("rootcx_tenant_{sample}\n")));
    }
    assert_eq!(
        fs::metadata(root.join("health.prom"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    assert!(!run("unavailable").status.success());
    assert_eq!(read(), observations);
    assert!(run("fail").status.success());
    let partial = read();
    assert!(partial.contains("rootcx_tenant_sql_probe_success{tenant=\"demo\"} 0\n"));
    assert!(!partial.contains("sql_clients"));
}

#[test]
fn audit_publishes_only_after_both_programs_succeed() {
    let dir = fixture();
    let root = dir.path();
    let archive = root.join("audit.cms");
    let run = |mode| {
        cli(
            root,
            mode,
            &["audit", "--certificate", "cert", "--output", "audit.cms"],
        )
    };
    let failed = run("incomplete");
    assert!(!failed.status.success() && failed.stdout.is_empty() && !archive.exists());
    fs::write(root.join("consumer-error"), "").unwrap();
    let failed = run("");
    assert!(!failed.status.success() && failed.stdout.is_empty() && !archive.exists());
    fs::remove_file(root.join("consumer-error")).unwrap();
    let ok = run("");
    assert!(ok.status.success(), "{ok:?}");
    assert_eq!(fs::read_to_string(&archive).unwrap(), "simulated CMS\n");
    let receipt: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(receipt["encrypted_bytes"], 14);
    assert_eq!(receipt["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(
        fs::metadata(&archive).unwrap().permissions().mode() & 0o077,
        0
    );
    assert!(!run("").status.success());
    assert_eq!(fs::read_to_string(&archive).unwrap(), "simulated CMS\n");
    assert!(
        !fs::read_to_string(root.join("called"))
            .unwrap()
            .contains("SELECT")
    );
}
