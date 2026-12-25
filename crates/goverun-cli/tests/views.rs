mod common;
use common::Fixture;
use serde_json::{Value, json};
use std::{fs, process::Output};

const TRACE: &str = "00112233-4455-6677-8899-aabbccddeeff";
fn ok(out: Output) -> String {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}
fn failed(out: Output, text: &str) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success()
            && err.contains(text)
            && !err.contains("private-")
            && out.stdout.is_empty(),
        "{out:?}"
    );
}

#[test]
fn views_share_one_origin_and_keep_logs_out_of_json() {
    let f = Fixture::new();
    let app = json!({"app":"sales_app","status":"running","components":{"connector":"configured"},"replicas":{"ready":1,"desired":1,"updated":1},"metadataAvailable":true,"registered":true,"tables":[{"name":"orders","scope":"mapped","owner":"customer_id","enforced":true}]});
    let user = "lea+finance@example.org";
    let reply = |data: Value| vec![(200, json!({"namespace":"tenant-a","data":data}).to_string())];
    let (out, calls) = f.invoke(
        &["ps"],
        reply(json!([app,{"app":"other","status":"stopped"}])),
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("tenant-a"));
    assert_eq!(calls[0].authorization, "Bearer private-test-session");
    assert_eq!(calls[0].route, "GET /api/v1/console/apps");
    assert!(calls[0].bytes.is_empty());
    let list = ok(out);
    assert!(list.contains("Running 1/1") && !list.contains("other"));
    let (out, _) = f.invoke(&["ls", "-a", "--json"], reply(json!([app])));
    assert!(out.stderr.is_empty());
    assert_eq!(
        serde_json::from_str::<Value>(&ok(out)).unwrap(),
        json!([app])
    );
    fs::write(
        f.root.path().join("manifest.json"),
        r#"{"appId":"sales_app"}"#,
    )
    .unwrap();
    let (out, calls) = f.invoke(&["describe"], reply(app));
    assert_eq!(
        calls[0].route,
        "GET /api/v1/console/apps/sales_app/describe"
    );
    let description = ok(out);
    assert!(
        description.contains("1 of 1 tables with forced RLS")
            && description.contains("Linked customer")
    );
    assert!(description.contains(&format!("goverun access sales_app --server {}", f.origin)));
    let (out,calls)=f.invoke(&["access","sales-app","--user",user],reply(json!({"app":"sales_app","needsLink":true,"autoProvision":true,"users":[{"user":user,"invoke":true,"grants":["orders.read.own"]}]})));
    assert_eq!(
        calls[0].route,
        "GET /api/v1/console/apps/sales_app/access?who=lea%2Bfinance%40example.org"
    );
    let report = ok(out);
    for marker in [
        "Company accounts",
        "Own rows",
        "Pending",
        "first authorized use",
    ] {
        assert!(report.contains(marker), "{report}")
    }
    assert!(!report.contains("Missing"));
    let event = json!({"app_id":"sales_app","parent_trace":TRACE,"kind":"decision","allowed":false,"email":user,"permission":"app:sales_app:invoke"});
    let (out, calls) = f.invoke(
        &[
            "audit",
            "--user",
            user,
            "--denied",
            "--trace",
            &TRACE.to_ascii_uppercase(),
            "--since",
            "1h",
            "-n",
            "3",
        ],
        reply(json!([event])),
    );
    assert_eq!(
        calls[0].route,
        format!(
            "GET /api/v1/console/apps/sales_app/audit?count=3&seconds=3600&who=lea%2Bfinance%40example.org&trace={TRACE}&mode=denied"
        )
    );
    assert!(ok(out).contains("Denied by Goverun"));
    let (out, calls) = f.invoke(
        &["logs", "sales_app", "-n", "2"],
        reply(json!([["stamp", "pod", "\u{1b}[31mhello\r\u{202e}"]])),
    );
    assert_eq!(
        calls[0].route,
        "GET /api/v1/console/apps/sales_app/logs?count=2"
    );
    assert!(out.stderr.is_empty());
    assert_eq!(ok(out), "stamp  pod  [31mhello");
    let (out, calls) = f.invoke(&["logs", "sales_app", "-n2"], reply(json!([])));
    assert!(out.status.success());
    assert_eq!(
        calls[0].route,
        "GET /api/v1/console/apps/sales_app/logs?count=2"
    );
}

#[test]
fn rejected_console_responses_do_not_redirect_or_print_secrets() {
    let f = Fixture::new();
    for code in [307, 401, 403, 404, 409, 503] {
        let (out, calls) = f.invoke(&["logs", "shop"], vec![(code, "private-body".into())]);
        assert_eq!(calls.len(), 1);
        failed(out, &format!("HTTP {code}"));
    }
    for (args, data) in [
        (
            vec!["audit", "shop", "--json"],
            json!([{"app_id":"other","details":"private-row"}]),
        ),
        (
            vec!["audit", "shop", "--trace", TRACE],
            json!([{"app_id":"shop","trace":"wrong","details":"private-row"}]),
        ),
        (
            vec!["describe", "shop"],
            json!({"app":"other","url":"private-url"}),
        ),
        (
            vec!["logs", "shop"],
            json!([["stamp", "pod", "private-value"], ["bad"]]),
        ),
    ] {
        let (out, _) = f.invoke(&args, vec![(200, json!({"data":data}).to_string())]);
        failed(out, "Invalid")
    }
    let (out, _) = f.invoke(&["access", "shop"], vec![(200, "private-token".into())]);
    failed(out, "Invalid console");
}

#[test]
fn invalid_filters_and_mixed_fixture_profiles_stop_before_io() {
    let f = Fixture::new();
    for args in [
        vec!["audit", "shop", "--since", "yesterday"],
        vec!["audit", "shop", "--limit", "0"],
        vec!["audit", "shop", "--since", "99999d"],
        vec!["audit", "shop", "--changes", "--requests"],
        vec!["audit", "shop", "--trace", "missing"],
        vec!["logs", "shop", "--tail", "1001"],
        vec!["access", "shop", "--user", "dev"],
        vec!["access", "shop", "--user", "dev@example.org", "editor"],
        vec!["describe", "../shop"],
        vec!["ps", "shop"],
    ] {
        let (out, calls) = f.invoke(&args, vec![]);
        assert!(calls.is_empty() && !out.status.success(), "{args:?}");
    }
    let dir = f.root.path().join("home/.goverun");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("accounts.json"), "{}").unwrap();
    for home in [true, false] {
        let mut cmd = f.cli();
        cmd.env("GOVERUN_TEST_FIXTURES", "1")
            .env("GOVERUN_PROJECT", "gvrtest")
            .env("GOVERUN_CORE_PORT", f.origin.rsplit(':').next().unwrap())
            .arg("ps");
        if !home {
            cmd.env_remove("GOVERUN_HOME").env("HOME", f.root.path());
        }
        let (out, calls) = f.serve(cmd, |_, _| {
            panic!("must not use a saved account in fixture mode")
        });
        assert!(calls.is_empty());
        failed(out, "isolated GOVERUN_HOME");
    }
}

#[test]
fn refreshed_log_window_preserves_repeated_lines() {
    let f = Fixture::new();
    let (mut out, calls) = f.invoke(
        &["logs", "shop", "--follow"],
        vec![
            (200, r#"{"data":[["t","pod","a"],["t","pod","a"]]}"#.into()),
            (
                200,
                r#"{"data":[["t","pod","a"],["t","pod","a"],["t","pod","a"],["t","pod","b"]]}"#
                    .into(),
            ),
            (403, "private-body".into()),
        ],
    );
    assert_eq!(calls.len(), 3);
    assert_eq!(
        std::mem::take(&mut out.stdout),
        b"t  pod  a\nt  pod  a\nt  pod  a\nt  pod  b\n"
    );
    failed(out, "admin:workloads.logs");
}

#[cfg(unix)]
#[test]
fn docker_fixture_uses_only_project_services_and_read_only_queries() {
    use std::{env, os::unix::fs::PermissionsExt};
    let f = Fixture::new();
    let docker = f.root.path().join("docker");
    fs::write(&docker,r#"#!/bin/sh
set -eu
test -z "${GOVERUN_TOKEN:-}${GOVERUN_DEV_DATABASE_URL:-}"
case "$1" in
context) echo unix:///test.sock ;;
ps)
  case "$*" in *label=com.docker.compose.project=gvrtest*) ;; *) exit 1 ;; esac
  printf '%064d\tcore\trunning\tUp\t127.0.0.1:9292->9101/tcp\t\n' 1
  printf '%064d\tpostgres\trunning\tUp\t\t\n' 2
  printf '%064d\tweb-sales-app\trunning\tUp\t\tdeployment\n' 3
  printf '%064d\tweb-other\texited\tExited\t\t\n' 4 ;;
exec)
  case "$*" in *"$(printf '%064d' 2)"*app=sales_app*) ;; *) exit 1 ;; esac
  sql=$(cat)
  case "$sql" in "BEGIN READ ONLY;"*"ROLLBACK;") ;; *) exit 1 ;; esac
  case "$sql" in
    *new_record*|*old_record*) exit 1 ;;
    *orm_identities*) echo '{"needsLink":true,"users":[{"user":"paul","invoke":true,"linked":true,"grants":["cart.read.own","cart.create.own"]}]}' ;;
    *json_agg*)
      case "$*" in *count=3*seconds=3600*who=paul*) ;; *) exit 1 ;; esac
      echo '[{"kind":"decision","allowed":false,"permission":"app:sales_app:invoke"},{"kind":"response","details":{"status":403}},{"kind":"write","action":"INSERT","details":{"table":"cart","record_id":"42"}}]' ;;
    *) echo '{"registered":true,"tables":[{"name":"cart","scope":"mapped","owner":"customer_id","enforced":true}]}' ;;
  esac ;;
*) exit 1 ;;
esac
"#).unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        f.root.path().join("governance.json"),
        r#"{"appId":"sales_app"}"#,
    )
    .unwrap();
    let run = |args: &[&str]| {
        f.cli()
            .env(
                "PATH",
                env::join_paths([f.root.path(), Path::new("/usr/bin"), Path::new("/bin")]).unwrap(),
            )
            .env_remove("DOCKER_CONTEXT")
            .env_remove("DOCKER_HOST")
            .env("GOVERUN_TEST_FIXTURES", "1")
            .env("GOVERUN_PROJECT", "gvrtest")
            .env("GOVERUN_TOKEN", "private-ignored")
            .env("GOVERUN_DEV_DATABASE_URL", "private-ignored")
            .args(args)
            .output()
            .unwrap()
    };
    use std::path::Path;
    let list: Value = serde_json::from_str(&ok(run(&["ps", "--json"]))).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["status"], "degraded");
    assert_eq!(list[0]["url"], "http://sales-app.localhost:9292");
    assert!(ok(run(&["ls", "-a"])).contains("Stopped"));
    assert!(ok(run(&["describe"])).contains("Linked customer"));
    assert!(ok(run(&["access", "--user", "paul"])).contains("Own rows"));
    let events = ok(run(&[
        "audit", "--user", "paul", "--since", "1h", "-n", "3",
    ]));
    assert_eq!(events.matches("Denied by Goverun").count(), 2);
    assert!(events.contains("Created cart #42") && events.contains("Forbidden response"));
    failed(run(&["describe", "unknown"]), "goverun ps -a");
}

#[test]
fn local_mapping_resolves_account_and_current_plan_from_one_core() {
    let f = Fixture::new();
    let plan = "a".repeat(64);
    let mut cmd = f.cli();
    cmd.env("GOVERUN_CORE_PORT", f.origin.rsplit(':').next().unwrap())
        .args([
            "link-user",
            "--app",
            "shop",
            "Leo@example.org",
            "9223372036854775807",
        ]);
    let (out, calls) = f.serve(cmd, |i, _| {
        (
            200,
            match i {
                0 => json!({"users":[{"email":"leo@example.org","id":TRACE}]}),
                1 => json!({"data":{"app":"shop","plan":plan}}),
                2 => json!({"linked":true}),
                _ => panic!(),
            }
            .to_string(),
        )
    });
    assert_eq!(ok(out), r#"{"linked":true}"#);
    assert_eq!(calls[0].route, "GET /api/v1/accounts");
    assert_eq!(calls[1].route, "GET /api/v1/console/apps/shop/describe");
    assert_eq!(
        calls[2].body(),
        json!({"action":"link","plan":plan,"user":TRACE,"customerId":"9223372036854775807"})
    );
    assert!(
        calls
            .iter()
            .all(|c| c.authorization == "Bearer private-test-session")
    );
}
