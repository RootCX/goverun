//! Exercise operator failure paths that cannot be reliably timed on a cluster.
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};
use uuid::Uuid;

const ID: &str = "11223344-5566-7788-99aa-bbccddeeff00";
const TOKEN: &str = "test-operator-private";
const KUBE: &str = r#"#!/bin/sh
set -eu
test "$1" = --kubeconfig
test "$2" -ef config
test "$3 $4 $5 $6" = "--context test -n tenant"
shift 6
printf '%s\n' "$*" >> calls
echo "private cluster diagnostic" >&2
case "$*" in
    "get svc core -o json") echo '{"spec":{"clusterIP":"10.1.1.2"},"metadata":{"annotations":{"meta.helm.sh/release-name":"tenant"}}}' ;;
    "get svc postgres -o json") echo '{"spec":{"selector":{}}}' ;;
    "get secret rx-shop-tls -o name") echo secret/rx-shop-tls ;;
    "create configmap rootcx-onprem-operation "*) echo lock ;;
    "get configmap rootcx-onprem-operation -o jsonpath="*) if test "$MODE" = lost; then echo other; else echo lock; fi ;;
    "delete configmap rootcx-onprem-operation") echo deleted ;;
    "exec -i deploy/postgres -- sh -ec "*)
        stmt=$(/bin/cat)
        case "$stmt" in
            "WITH decision AS"*) echo claim >> writes; echo "$ID|applying" ;;
            "SELECT CASE"*) echo ready ;;
            "SELECT contract IS NOT NULL"*) echo f ;;
            "SELECT EXISTS(SELECT FROM rootcx_system.orm_contracts"*) echo f ;;
            "BEGIN; INSERT INTO pooled.workloads"*) echo activate >> writes; echo installation ;;
            "BEGIN;"*) echo close >> writes ;;
            "UPDATE rootcx_system.oci_deployments SET state='failed'"*) echo fail >> writes; echo "$ID" ;;
            *) exit 30 ;;
        esac ;;
    "exec -i deploy/core -c core -- curl "*)
        body=$(/bin/cat)
        case "$body" in *'Bearer test-operator-private'*) ;; *) exit 31 ;; esac
        case "$*" in
            */authorize)
                echo authorize >> writes
                if test "$MODE" = reject; then echo private;echo 403;else printf '{"id":"%s"}\n200\n' "$ID";fi ;;
            */apps) echo manifest >> writes;echo 201 ;;
            *) exit 32 ;;
        esac ;;
    "get secret rootcx-pool-users -o json")
        if test "$MODE" = conflict; then
            if test -f first; then /bin/cat newer; else /bin/cat initial; fi
        else
            echo '{"metadata":{"resourceVersion":"123"},"data":{"users":""}}'
        fi ;;
    "patch secret rootcx-pool-users --type=json --patch-file=/dev/stdin")
        test "$MODE" = conflict
        if ! test -f first; then /bin/cat > first; exit 1;fi
        /bin/cat > second ;;
    "get pods -l component=core -o json") echo '{"items":[{"metadata":{"name":"core-0"}}]}' ;;
    "exec core-0 -c sql-gateway -- /bin/busybox sha256sum /pool-users/users")
        if test "$MODE" = conflict; then /bin/cat mounted;exit 0;fi
        echo "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  /pool-users/users" ;;
    "exec core-0 -c sql-gateway -- /bin/busybox kill -HUP 1") echo reload >> writes ;;
    "get deployment rx-shop -o json --request-timeout=10s") /bin/cat deployment ;;
    "get service rx-shop -o json --request-timeout=10s") /bin/cat service ;;
    "get pods -l component=application,execution=shop-pool "*) /bin/cat pods ;;
    "get endpointslices.discovery.k8s.io -l kubernetes.io/service-name=rx-shop "*) /bin/cat slices ;;
    "get configmap rootcx-onprem-operation -o json --request-timeout=10s")
        if test "$MODE" = retry && ! test -f interrupted; then echo 1 > interrupted;exit 1;fi
        if test "$MODE" = lost;then echo '{"metadata":{"uid":"other"}}';else echo '{"metadata":{"uid":"lock"}}';fi ;;
    *) exit 26 ;;
esac
"#;
const HELM: &str = r#"#!/bin/sh
set -eu
test "$1" = --kubeconfig
test "$2" -ef config
test "$3 $4 $5 $6" = "--kube-context test -n tenant"
shift 6
printf '%s\n' "$*" >> calls
case "$*" in
    "get values tenant --all -o json") /bin/cat settings ;;
    "template rx-shop "*) /bin/cat > preview ;;
    "upgrade --install rx-shop "*) /bin/cat > applied;echo helm >> writes ;;
    *) exit 22 ;;
esac
"#;

fn write(root: &Path, name: &str, v: Value) {
    fs::write(root.join(name), v.to_string()).unwrap();
}
fn fixture() -> TempDir {
    let dir = tempdir().unwrap();
    let root = dir.path();
    for (name, script) in [("kubectl", KUBE), ("helm", HELM)] {
        let file = root.join(name);
        fs::write(&file, script).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(root.join("config"), "{}").unwrap();
    fs::write(root.join("token"), TOKEN).unwrap();
    fs::create_dir(root.join("shop")).unwrap();
    let image = format!("registry.test/apps/shop@sha256:{}", "a".repeat(64));
    let connector = format!("registry.test/apps/sql@sha256:{}", "b".repeat(64));
    write(
        root,
        "settings",
        json!({"connectorImage":connector,"delivery":true,"builds":{
        "enabled":true,"requireSourceApproval":true,"repositoryPrefix":"registry.test/apps","pullSecret":"private-pull"},
        "isolation":{"profile":"hardened","runtimeClassName":"gvisor"}}),
    );
    write(root, "shop/workload.json", json!({"image":image}));
    let selector = json!({"component":"application","execution":"shop-pool","goverun.io/rollout":Uuid::parse_str(ID).unwrap().simple().to_string()});
    write(
        root,
        "deployment",
        json!({"metadata":{"generation":4},"spec":{"replicas":1,"template":{"metadata":{"labels":selector}}},
        "status":{"observedGeneration":4,"replicas":1,"updatedReplicas":1,"readyReplicas":1,"availableReplicas":1}}),
    );
    write(
        root,
        "service",
        json!({"spec":{"clusterIP":"10.1.1.1","selector":selector}}),
    );
    write(
        root,
        "pods",
        json!({"items":[{"metadata":{"uid":"a","labels":selector},"spec":{"runtimeClassName":"gvisor","containers":[
        {"name":"app","image":image},{"name":"connector","image":connector}]},
        "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}],"podIPs":[{"ip":"10.2.1.1"}]}}]}),
    );
    write(
        root,
        "slices",
        json!({"items":[{"addressType":"IPv4","ports":[{"port":8443,"protocol":"TCP"}],
        "endpoints":[{"targetRef":{"kind":"Pod","uid":"a"},"conditions":{"ready":true},"addresses":["10.2.1.1"]}]}]}),
    );
    dir
}

fn cli(root: &Path, mode: &str, action: &str, options: &[&str]) -> Output {
    let result = Command::new(env!("CARGO_BIN_EXE_goverun"))
        .current_dir(root)
        .env_clear()
        .env("PATH", root)
        .env("HOME", root)
        .env("MODE", mode)
        .env("ID", ID)
        .args([
            "operator",
            "--kubeconfig",
            "config",
            "--context",
            "test",
            "--namespace",
            "tenant",
            action,
            "shop",
            "--token-file",
            "token",
        ])
        .args(options)
        .output()
        .unwrap();
    for bytes in [&result.stdout, &result.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("private"));
    }
    assert!(
        !fs::read_to_string(root.join("calls"))
            .unwrap_or_default()
            .contains(TOKEN)
    );
    result
}

fn sync(root: &Path, mode: &str) -> Output {
    cli(
        root,
        mode,
        "sync",
        &["--deployment", ID, "--source-sha256", &"a".repeat(64)],
    )
}

#[test]
fn retry_after_kubernetes_api_loss_never_repeats_a_write() {
    let dir = fixture();
    let root = dir.path();
    let out = sync(root, "retry");
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{ID} applying\n{ID} deployed\n")
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("Waiting for the Kubernetes API"));
    let calls = fs::read_to_string(root.join("calls")).unwrap();
    for kind in [
        "deployment",
        "service",
        "pods -l component=application",
        "endpointslices.discovery.k8s.io",
        "configmap rootcx-onprem-operation -o json --request-timeout",
    ] {
        assert_eq!(calls.matches(&format!("get {kind}")).count(), 2, "{calls}");
    }
    assert_eq!(
        fs::read_to_string(root.join("writes")).unwrap(),
        "claim\nauthorize\nclose\nmanifest\nreload\nhelm\nactivate\n"
    );
    let config: Value = serde_json::from_slice(&fs::read(root.join("applied")).unwrap()).unwrap();
    assert_eq!(config["pullSecret"], "private-pull");
    assert_eq!(config["sqlAccess"], false);
    assert_eq!(config["runtimeClassName"], "gvisor");
    assert_eq!(config["rolloutId"], ID.replace('-', ""));
}

#[test]
fn gateway_rereads_after_conflict_and_preserves_a_concurrent_login() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    let dir = fixture();
    let root = dir.path();
    let stale = format!("\"pool_shop\" \"{}\"\n", "1".repeat(64));
    let other = format!("\"pool_other\" \"{}\"\n", "2".repeat(64));
    for (name, version, entries) in [
        ("initial", "123", stale.clone()),
        ("newer", "124", format!("{stale}{other}")),
    ] {
        write(
            root,
            name,
            json!({"metadata":{"resourceVersion":version},"data":{"users":STANDARD.encode(entries)}}),
        );
    }
    fs::write(root.join("mounted"), hex::encode(Sha256::digest(&other))).unwrap();
    let out = sync(root, "conflict");
    assert!(out.status.success(), "{out:?}");
    let calls = fs::read_to_string(root.join("calls")).unwrap();
    assert_eq!(calls.matches("patch secret").count(), 2);
    assert!(!calls.contains(&STANDARD.encode(&other)));
    for (name, version, users) in [("first", "123", ""), ("second", "124", other.as_str())] {
        let changes: Value = serde_json::from_slice(&fs::read(root.join(name)).unwrap()).unwrap();
        assert_eq!(
            changes,
            json!([
                {"op":"test","path":"/metadata/resourceVersion","value":version},
                {"op":"replace","path":"/data/users","value":STANDARD.encode(users)}
            ])
        );
    }
}

#[test]
fn separate_authorization_and_lock_loss_leave_no_activation() {
    for mode in ["reject", "lost"] {
        let dir = fixture();
        let root = dir.path();
        let out = sync(root, mode);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("{ID} applying\n{ID} failed\n")
        );
        let calls = fs::read_to_string(root.join("calls")).unwrap();
        assert_eq!(calls.contains("delete configmap"), mode == "reject");
        let writes = fs::read_to_string(root.join("writes")).unwrap();
        assert_eq!(
            writes,
            if mode == "reject" {
                "claim\nauthorize\nfail\n"
            } else {
                "claim\nauthorize\nclose\nmanifest\nreload\nhelm\nfail\n"
            }
        );
    }
}

#[test]
fn image_and_source_requirements_checked_before_any_writes() {
    let dir = fixture();
    let root = dir.path();
    for (action, opts, message) in [
        ("deploy", vec![], "Use sync"),
        ("sync", vec!["--deployment", ID], "trusted checkout"),
        (
            "sync",
            vec!["--deployment", ID, "--source-sha256", "bad"],
            "source hash",
        ),
        (
            "sync",
            vec!["--deployment", ID, "--replicas", "3"],
            "--replicas",
        ),
    ] {
        let out = cli(root, "", action, &opts);
        assert!(
            !out.status.success() && String::from_utf8_lossy(&out.stderr).contains(message),
            "{out:?}"
        );
    }
    write(
        root,
        "shop/workload.json",
        json!({"image":format!("registry.test/apps/elsewhere@sha256:{}","b".repeat(64))}),
    );
    let out = sync(root, "");
    assert!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("tenant build repository")
    );
    assert!(
        !fs::read_to_string(root.join("calls"))
            .unwrap()
            .contains("create configmap")
    );
    assert!(!root.join("writes").exists());
}
