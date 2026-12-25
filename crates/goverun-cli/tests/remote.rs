mod common;
#[cfg(unix)]
#[path = "common/delivery.rs"]
mod delivery;
#[cfg(unix)]
#[path = "common/inventory.rs"]
mod inventory;
#[cfg(unix)]
#[path = "common/kind.rs"]
mod kind;
#[cfg(unix)]
#[path = "common/setup.rs"]
mod setup;
#[cfg(unix)]
#[allow(dead_code)]
#[path = "common/terminal.rs"]
mod terminal;
use common::Fixture;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, process::Output};

const ID: &str = "00112233-4455-6677-8899-aabbccddeeff";
fn ok(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}
fn failed(output: Output, expected: &str) {
    assert!(!output.status.success(), "{output:?}");
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(
        output.stdout.is_empty() && err.contains(expected) && !err.contains("private-"),
        "{err}"
    );
}

#[test]
fn login_validates_links_and_never_redirects() {
    let f = Fixture::new();
    let code = "a".repeat(43);
    for (host, valid) in [
        ("https://sales-app.apps.example.org", true),
        ("http://sales-app.localhost:9101", true),
        ("https://other.example.org", false),
        ("http://sales-app.example.org", false),
        ("https://private-token@sales-app.example.org", false),
    ] {
        let url = format!("{host}/.goverun/login#{code}");
        let (out, requests) = f.invoke(
            &["login", "sales-app"],
            vec![(200, json!({"url":url,"token":"private-token"}).to_string())],
        );
        assert_eq!(requests.len(), 1, "{out:?}");
        assert_eq!(requests[0].authorization, "Bearer private-test-session");
        assert_eq!(requests[0].route, "POST /api/v1/apps/sales_app/web-session");
        assert_eq!(requests[0].body(), json!({}));
        if valid {
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(err.contains("90 seconds") && !err.contains(&code));
            assert_eq!(ok(out), url);
        } else {
            failed(out, "Invalid app");
        }
    }
    for (status, message) in [
        (200, "Invalid response"),
        (401, "Sign in"),
        (307, "HTTP 307"),
    ] {
        let (out, calls) = f.invoke(
            &["login", "sales-app"],
            vec![(status, "private-token".into())],
        );
        failed(out, message);
        assert_eq!(calls.len(), 1);
    }
}

#[test]
fn audit_paginates_without_disclosing_records() {
    let f = Fixture::new();
    let mut rows:Vec<_>=(1..=101).map(|id|json!({"app_id":"shop","id":id,"allowed":false,"parent_trace":ID,"token":"private-token","details":{"record_id":"42","body":"private-record","status":403}})).collect();
    rows[99]["id"] = json!(9007199254740993_i64);
    let args = ["audit", "--app", "shop", "--trace", ID, "--after", "100"];
    let (out, calls) = f.invoke(&args, vec![(200, json!(rows).to_string())]);
    assert_eq!(
        calls[0].route,
        format!("GET /api/v1/audit/evidence?app_id=shop&limit=101&trace={ID}&after=100")
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("--after 9007199254740993"));
    let text = ok(out);
    assert!(!text.contains("private-"));
    let data: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(data.as_array().unwrap().len(), 100);
    assert_eq!(data[99]["id"], "9007199254740993");
    assert_eq!(data[0]["details"], json!({"status":403,"record_id":"42"}));
    rows[100]["app_id"] = json!("elsewhere");
    failed(
        f.invoke(&args, vec![(200, json!(rows).to_string())]).0,
        "Invalid audit response",
    );
    failed(
        f.invoke(&args, vec![(403, "private-token".into())]).0,
        "admin:audit.read",
    );
}

#[test]
fn approved_actions_are_sent_once_with_exact_ids() {
    let f = Fixture::new();
    let args = [
        "action",
        "send_order",
        "--app",
        "shop",
        "--record",
        "42",
        "--request-id",
        ID,
    ];
    let body = r#"{"id":9223372036854775807}"#;
    for status in [200, 503] {
        let (out, calls) = f.invoke(&args, vec![(status, body.into())]);
        assert_eq!(calls.len(), 1, "{out:?}");
        assert_eq!(calls[0].route, "POST /api/v1/apps/shop/actions/send_order");
        assert_eq!(calls[0].body(), json!({"recordId":"42","requestId":ID}));
        assert!(String::from_utf8_lossy(&out.stderr).contains("Core trace aaaaaaaa"));
        if status == 200 {
            assert_eq!(ok(out), body);
        } else {
            failed(out, "audit trail");
        }
    }
    for invalid in ["01", "0", "9223372036854775808", "anything"] {
        let mut input = args;
        input[5] = invalid;
        failed(f.invoke(&input, vec![]).0, "--record");
    }
}

#[test]
fn mappings_preserve_bigints_and_require_the_reviewed_plan() {
    let f = Fixture::new();
    let plan = "a".repeat(64);
    let customer = "9223372036854775807";
    for cmd in ["link", "unlink"] {
        let op = format!("{cmd}-user");
        let mut input = [&op[..], "--app", "shop", ID, customer, "--plan", &plan];
        let (out, calls) = f.invoke(&input, vec![(200, "{}".into())]);
        assert_eq!(ok(out), "{}");
        assert_eq!(
            calls[0].body(),
            json!({"action":cmd,"plan":plan,"user":ID,"customerId":customer})
        );
        input[6] = "invalid";
        failed(f.invoke(&input, vec![]).0, "--plan");
    }
}

#[test]
fn import_posts_original_bytes_only_after_matching_the_plan() {
    let f = Fixture::new();
    let bytes = r#"{"table":"tasks", "rows":[{"id":9223372036854775807}]}"#;
    fs::write(f.root.path().join("batch.json"), bytes).unwrap();
    let args = ["import", ID, "batch.json", "--app", "shop"];
    let (out, calls) = f.invoke(&args, vec![(200, "{}".into())]);
    failed(out, "does not match");
    assert_eq!(calls.len(), 1);
    assert!(calls[0].bytes.is_empty());
    let summary = json!({"sha256":format!("{:x}",Sha256::digest(bytes)),"table":"tasks","rows":1});
    let (out, calls) = f.invoke(
        &args,
        vec![
            (200, summary.to_string()),
            (200, r#"{"imported":1}"#.into()),
        ],
    );
    assert_eq!(ok(out), r#"{"imported":1}"#);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].bytes, bytes.as_bytes());
}

#[test]
fn image_deployments_send_only_an_immutable_digest_and_request_id() {
    let f = Fixture::new();
    let image = format!("sha256:{}", "a".repeat(64));
    let tagged = format!("registry.example.org/team/shop@{image}");
    let args = [
        "deploy",
        "--app",
        "shop",
        "--image",
        &tagged,
        "--request-id",
        ID,
    ];
    let (out, calls) = f.invoke(
        &args,
        vec![(202, json!({"id":ID,"state":"pending"}).to_string())],
    );
    assert_eq!(ok(out), format!("{ID} pending"));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].route, "POST /api/v1/apps/shop/deployments");
    assert_eq!(calls[0].body(), json!({"digest":image,"requestId":ID}));
    failed(f.invoke(&args, vec![(307, String::new())]).0, "HTTP 307");
    failed(
        f.invoke(
            &[
                "deploy",
                "--app",
                "shop",
                "--image",
                "registry/team/shop:latest",
            ],
            vec![],
        )
        .0,
        "immutable",
    );
}

#[test]
fn source_deployments_bind_the_reviewed_build_to_the_actual_commit() {
    let f = Fixture::new();
    let project = f.root.path().join("checkout");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("Dockerfile"), "FROM scratch\n").unwrap();
    fs::write(project.join("data"), [0, 1, 255]).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=Local",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&project)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let run = |cmd: &[&str]| {
        let mut c = f.cli();
        c.current_dir(&project).args(cmd);
        c
    };
    ok(run(&["link", "--server", &f.origin, "--app", "shop"])
        .output()
        .unwrap());
    let hash = ok(run(&["source-hash"]).output().unwrap());
    let image = format!("sha256:{}", "a".repeat(64));
    let build = "11223344-5566-7788-99aa-bbccddeeff00";
    for tampered in [true, false] {
        let (out,calls)=f.serve(run(&["deploy","--request-id",ID]),|index,req|{
            let response=match index {
                0=>{
                    assert_eq!(req.route,format!("POST /api/v1/apps/shop/deployments/builds/{ID}"));
                    assert_eq!(format!("{:x}",Sha256::digest(&req.bytes)),hash);
                    assert_eq!(req.body()["files"][1],json!(["data",false,"AAH/"]));
                    json!({"id":build,"sha256":hash})
                }
                1=>{
                    assert_eq!(req.route,format!("GET /api/v1/apps/shop/deployments/builds/{build}"));
                    json!({"id":build,"sha256":if tampered{"wrong"}else{&hash},"digest":image,"state":"ready"})
                }
                2=>{
                    assert_eq!(req.route,"POST /api/v1/apps/shop/deployments");
                    assert_eq!(req.body(),json!({"requestId":ID,"buildId":build,"digest":image}));
                    json!({"id":ID,"state":"deployed"})
                }
                _=>panic!("duplicate request"),
            };
            (200,response.to_string())
        });
        if tampered {
            failed(out, "mismatch");
            assert_eq!(calls.len(), 2);
        } else {
            assert_eq!(ok(out), format!("{ID} deployed"));
            assert_eq!(calls.len(), 3);
        }
    }
}

#[test]
fn reviews_require_the_exact_plan_and_status_checks_the_id() {
    let f = Fixture::new();
    let plan = "a".repeat(64);
    for cmd in ["review", "approve", "reject"] {
        let mut args = vec![cmd, ID, "--app", "shop"];
        if cmd != "review" {
            failed(f.invoke(&args, vec![]).0, "--plan");
            args.extend(["--plan", &plan]);
        }
        let (out, calls) = f.invoke(&args, vec![(200, "{}".into())]);
        assert_eq!(ok(out), "{}");
        assert_eq!(calls.len(), 1);
        if cmd == "review" {
            assert!(calls[0].bytes.is_empty());
        } else {
            assert_eq!(
                calls[0].body(),
                json!({"plan":plan,"approve":cmd=="approve"})
            );
        }
    }
    let args = ["status", ID, "--app", "shop"];
    failed(
        f.invoke(
            &args,
            vec![(200, json!({"id":"other","state":"deployed"}).to_string())],
        )
        .0,
        "mismatch",
    );
}

#[cfg(unix)]
#[path = "common/workload.rs"]
mod workload;

#[cfg(unix)]
#[path = "common/recovery.rs"]
mod recovery;
