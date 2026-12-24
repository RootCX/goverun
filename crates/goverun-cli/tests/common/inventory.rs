//! Exercise the real child process boundary and check the full JSON contract.
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

const KUBE: &str = r#"#!/bin/sh
set -eu
test "$1" = --kubeconfig
test "$2" -ef "$HOME/private"
test "$3 $4 $5 $6" = "--context inventory -n tenant"
test -z "${GOVERUN_TOKEN-}${ROOTCX_MASTER_KEY-}"
shift 6
echo "private fixture diagnostic" >&2
echo "$1 $2" >> calls
if test "$2" = "$FAIL"; then echo 'private fixture response'; exit 1; fi
case "$*" in
    "get svc postgres -o json")
        if test "$MODE" = standalone; then echo '{"spec":{"selector":{}}}'
        else echo '{"spec":{"selector":{"cnpg.io/cluster":"pg"}}}'; fi ;;
    "get clusters.postgresql.cnpg.io pg -o jsonpath={.status.currentPrimary}") echo "$MODE" ;;
    "exec -i deploy/postgres -- sh -ec "*)
        test "$MODE" = standalone
        /bin/cat > query
        /bin/cat data ;;
    "exec -i pg-2 -c postgres -- psql -XqAt -v ON_ERROR_STOP=1 -U postgres -d rootcx")
        test "$MODE" = pg-2
        /bin/cat > query
        /bin/cat data ;;
    "get deployments.apps -o json --request-timeout=15s"|"get replicasets.apps -o json --request-timeout=15s"|"get pods -o json --request-timeout=15s")
        /bin/cat "$2" ;;
    *) exit 99 ;;
esac
"#;

fn cli(root: &Path, mode: &str) -> Command {
    fs::write(root.join("private"), "{}").unwrap();
    let script = root.join("kubectl");
    fs::write(&script, KUBE).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_goverun"));
    cmd.env_clear()
        .env("PATH", root)
        .env("HOME", root)
        .env("MODE", mode)
        .env("FAIL", "")
        .env("GOVERUN_TOKEN", "private")
        .env("ROOTCX_MASTER_KEY", "private")
        .current_dir(root)
        .args([
            "operator",
            "--kubeconfig",
            "private",
            "--context",
            "inventory",
            "--namespace=tenant",
            "inventory",
        ]);
    cmd
}

fn write(root: &Path, name: &str, v: Value) {
    fs::write(root.join(name), v.to_string()).unwrap()
}

#[test]
fn report_separates_registrations_desired_and_observed_images() {
    let digest = format!("sha256:{}", "a".repeat(64));
    let image = format!("shop@{digest}");
    let previous = format!("docker-pullable://previous@{digest}");
    let app = json!({"appId":"shop","status":"installed","version":"1","active":true,"installation":"installed-id",
        "workloadRegistered":false,"revision":"reviewed-id","digest":digest,"reviewed":true,"enabled":false});
    let pending = json!({"appId":"new","id":"pending-id","state":"pending","digest":digest,
        "reviewed":false,"expiresAt":"2026-01-01T00:00:00Z"});
    let agent = json!({"appId":"assistant","name":"Advisor"});
    let mut data = json!({"apps":[app],"pending":[pending],"agents":[agent],"auth":"private"});
    data["apps"][0]["manifest"] = "private".into();
    data["pending"][0]["actor"] = "private".into();
    data["agents"][0]["config"] = "private".into();
    let deployment = json!({"metadata":{"name":"rx-old","uid":"d","labels":{"rootcx.io/workload":"old"}},
        "spec":{"replicas":2,"template":{"metadata":{"labels":{"goverun.io/rollout":"next"}},
        "spec":{"containers":[{"name":"app","image":image,"env":["private"]},
            {"name":"bad","image":format!("user:private@registry.invalid/repo@{digest}")}]}}},
        "status":{"readyReplicas":1,"updatedReplicas":1,"conditions":[{"message":"private"}]}});
    let owner = |kind: &str, uid: &str| json!([{"kind":kind,"controller":true,"uid":uid}]);
    let replica =
        json!({"metadata":{"name":"rs","uid":"rs-uid","ownerReferences":owner("Deployment","d")}});
    let pod = json!({"metadata":{"name":"rx-old-pod","ownerReferences":owner("ReplicaSet","rs-uid"),
        "labels":{"goverun.io/rollout":"old"},"annotations":{"token":"private"}},
        "spec":{"containers":[{"args":["private"]}]},"status":{"phase":"Running","containerStatuses":[
            {"name":"app","imageID":previous,"ready":true,"state":{"running":{}}},
            {"name":"connector","imageID":"private","state":{"waiting":{"message":"private"}}}]}});
    let mut orphan = pod.clone();
    orphan["metadata"]["name"] = "rx-old-stale".into();
    orphan["metadata"]["ownerReferences"] = owner("ReplicaSet", "missing");
    orphan["metadata"]["deletionTimestamp"] = "now".into();
    let mut failed = pod.clone();
    failed["status"]["phase"] = "Failed".into();
    let running = json!({"pod":"rx-old-pod","deployment":"rx-old","container":"app","rolloutId":"old",
        "imageId":previous,"ready":true,"terminating":false});
    let mut stale = running.clone();
    stale["pod"] = "rx-old-stale".into();
    stale["deployment"] = Value::Null;
    stale["terminating"] = true.into();
    let expected = json!({"namespace":"tenant","apps":[app],"pending":[pending],"agents":[agent],
        "deployments":[{"name":"rx-old","appId":"old","rolloutId":"next","desired":2,"ready":1,"updated":1,
            "images":[{"name":"app","image":image},{"name":"bad","image":null}]}],
        "running":[running,stale]});
    let private_fields = regex::Regex::new(
        r"\*|\b(?:config|manifest|actor|contract|users|agent_messages|password)\b",
    )
    .unwrap();
    for mode in ["standalone", "pg-2"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "data", data.clone());
        write(root, "deployments.apps", json!({"items":[deployment]}));
        write(root, "replicasets.apps", json!({"items":[replica]}));
        write(root, "pods", json!({"items":[orphan,pod,failed]}));
        let out = cli(root, mode).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            expected
        );
        let query = fs::read_to_string(root.join("query")).unwrap();
        let sql = if mode == "standalone" {
            query.as_str()
        } else {
            query.strip_prefix("SET ROLE rootcx;\n").unwrap()
        };
        assert!(sql.starts_with("BEGIN READ ONLY;") && sql.trim_end().ends_with("COMMIT;"));
        assert!(sql.contains("i.active") && sql.contains("r.id=c.revision"));
        assert!(!private_fields.is_match(sql));
        let calls = fs::read_to_string(root.join("calls")).unwrap();
        assert!(calls.starts_with("get svc\n"));
        assert!(calls.ends_with("exec -i\nget deployments.apps\nget replicasets.apps\nget pods\n"));
    }
}

#[test]
fn failed_reads_never_return_partial_results_or_private_details() {
    for (mode, fail) in [
        ("standalone", "svc"),
        ("standalone", "-i"),
        ("standalone", "deployments.apps"),
        ("standalone", "pods"),
        ("pg-0", ""),
        ("unrecognized", ""),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "data", json!({"apps":[],"pending":[],"agents":[]}));
        for name in ["deployments.apps", "replicasets.apps"] {
            write(root, name, json!({"items":[]}));
        }
        let out = cli(root, mode).env("FAIL", fail).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        let error = String::from_utf8(out.stderr).unwrap();
        assert!(error.contains("Cannot read tenant inventory") && !error.contains("private"));
        if mode != "standalone" {
            assert!(
                !fs::read_to_string(root.join("calls"))
                    .unwrap()
                    .contains("exec")
            );
        }
    }
}

#[test]
fn invalid_arguments_do_not_contact_kubernetes() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli(dir.path(), "standalone").arg("extra").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Usage: goverun operator"));
    assert!(!dir.path().join("calls").exists());
}
