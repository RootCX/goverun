mod common;
use common::{Call, Fixture};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::Output,
    thread,
    time::{Duration, Instant},
};
use url::Url;

const EMAIL: &str = "admin@example.test";
const REVIEWER: &str = "12345678-0000-4000-8000-000000000001";
const REQUESTER: &str = "12345678-0000-4000-8000-000000000002";
const REQUEST: &str = "12345678-0000-4000-8000-000000000003";
const MANDATE: &str = "12345678-0000-4000-8000-000000000004";

fn session(f: &Fixture) -> PathBuf {
    f.root
        .path()
        .join("home/sessions")
        .join(format!("{:x}", Sha256::digest(&f.origin)))
}

fn ok(out: Output) -> String {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().into()
}
fn failure(out: Output, message: &str) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success()
            && out.stdout.is_empty()
            && err.contains(message)
            && !err.contains("private-"),
        "{out:?}"
    );
}
fn input(
    f: &Fixture,
    args: &[&str],
    data: &str,
    replies: Vec<(u16, String)>,
) -> (Output, Vec<Call>) {
    let file = f.root.path().join("stdin");
    fs::write(&file, data).unwrap();
    let mut cmd = f.cli();
    cmd.args(args)
        .args(["--server", &f.origin])
        .stdin(File::open(&file).unwrap());
    f.serve(cmd, |i, _| replies[i].clone())
}

#[test]
fn old_profile_sign_in_recovery_and_logout() {
    let f = Fixture::new();
    let body = json!({"email":EMAIL,"password":"private-password","code":"123456"});
    for (command, path) in [
        ("setup", "bootstrap"),
        ("activate", "activate"),
        ("recover", "recover"),
        ("login", "login"),
    ] {
        let mut replies = vec![];
        if command == "login" {
            replies.push((200, json!({"native":true}).to_string()))
        }
        replies.push((
            200,
            json!({"email":EMAIL,"accessToken":"private-session","recovery":"one-use"}).to_string(),
        ));
        let (out, calls) = input(&f, &[command, "--stdin"], &body.to_string(), replies);
        assert!(calls.iter().all(|c| c.authorization.is_empty()));
        assert_eq!(calls.last().unwrap().body(), body);
        assert_eq!(
            calls.last().unwrap().route,
            format!("POST /api/v1/auth/native/{path}")
        );
        assert!(out.stderr.is_empty());
        let reply: Value = serde_json::from_str(&ok(out)).unwrap();
        assert_eq!(
            reply,
            json!({"session":session(&f),"email":EMAIL,"recovery":"one-use"})
        );
        assert_eq!(fs::read_to_string(session(&f)).unwrap(), "private-session");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(session(&f)).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    let (out, calls) = f.invoke(
        &["whoami", "--json"],
        vec![(200, json!({"email":EMAIL}).to_string())],
    );
    assert_eq!(calls[0].authorization, "Bearer private-session");
    assert_eq!(
        serde_json::from_str::<Value>(&ok(out)).unwrap(),
        json!({"email":EMAIL,"canDeployLocally":false})
    );
    for (code, reply, expected) in [
        (401, "private-data", "HTTP 401"),
        (200, r#"{"email":"private-email"}"#, "Missing access token"),
    ] {
        let (out, _) = input(
            &f,
            &["recover", "--stdin"],
            "{}",
            vec![(code, reply.into())],
        );
        failure(out, expected);
        assert_eq!(fs::read_to_string(session(&f)).unwrap(), "private-session");
    }
    let (out, calls) = f.invoke(
        &["logout"],
        vec![(200, r#"{"native":true}"#.into()), (200, "{}".into())],
    );
    assert_eq!(calls[0].authorization, "");
    assert_eq!(calls[1].route, "POST /api/v1/auth/native/logout");
    assert_eq!(calls[1].authorization, "Bearer private-session");
    assert!(ok(out).contains("all native sessions"));
    assert!(!session(&f).exists());
}

#[test]
fn local_deployment_requires_implicit_profile_and_admin_permission() {
    let f = Fixture::new();
    let dir = f.root.path().join("home/.goverun");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("accounts.json"), "{}").unwrap();
    for admin in [false, true] {
        let mut cmd = f.cli();
        cmd.args(["whoami", "--json"])
            .env("GOVERUN_CORE_PORT", f.origin.rsplit(':').next().unwrap());
        let (out, calls) = f.serve(cmd, |i, _| match i {
            0 => (200, json!({"email":EMAIL}).to_string()),
            1 => (
                200,
                json!({"permissions":[if admin{"*"}else{"read"}]}).to_string(),
            ),
            _ => panic!(),
        });
        assert_eq!(calls[1].route, "GET /api/v1/permissions");
        assert_eq!(
            serde_json::from_str::<Value>(&ok(out)).unwrap()["canDeployLocally"],
            admin
        );
    }
}

#[test]
fn account_admin_commands_and_policy() {
    let f = Fixture::new();
    for (args, path, data) in [
        (
            vec!["users", "invite", EMAIL],
            "accounts/invite",
            json!({"email":EMAIL}),
        ),
        (
            vec!["users", "disable", EMAIL],
            "accounts/disable",
            json!({"email":EMAIL}),
        ),
        (
            vec!["roles", "create", "ops", "read", "write"],
            "roles",
            json!({"name":"ops","permissions":["read","write"]}),
        ),
        (
            vec!["roles", "revoke", "ops", EMAIL],
            "roles/revoke",
            json!({"role":"ops","email":EMAIL}),
        ),
        (
            vec!["access", "sales-app", "editor-delete", EMAIL],
            "console/apps/sales_app/grants",
            json!({"role":"editor-delete","email":EMAIL}),
        ),
    ] {
        let (out, calls) = f.invoke(
            &args,
            vec![(
                200,
                json!({"email":EMAIL,"invitation":"one-use"}).to_string(),
            )],
        );
        ok(out);
        assert_eq!(calls[0].route, format!("POST /api/v1/{path}"));
        assert_eq!(calls[0].body(), data);
        assert_eq!(calls[0].authorization, "Bearer private-test-session");
    }
    let (out,_)=f.invoke(&["users"],vec![(200,json!({"organization":"Team","users":[{"email":"a\u{1b}b","status":"enabled","admin":true,"method":"Passkey"}]}).to_string())]);
    let list = ok(out);
    assert!(list.contains("Administrator") && list.contains("ab") && !list.contains('\x1b'));
    let policy = json!({"policy":"passkey-only","passkeys":true}).to_string();
    let (out, calls) = f.invoke(&["auth", "policy"], vec![(200, policy.clone())]);
    assert_eq!(ok(out), "passkey-only");
    assert!(calls[0].authorization.is_empty());
    let (out, calls) = f.invoke(&["activate", "--totp"], vec![(200, policy)]);
    failure(out, "requires a passkey");
    assert_eq!(calls.len(), 1);
}

fn link(file: &Path, index: usize) -> Url {
    let start = Instant::now();
    loop {
        let s = fs::read_to_string(file).unwrap_or_default();
        if let Some(line) = s.lines().filter(|l| l.starts_with("http://")).nth(index)
            && line.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            && s.ends_with('\n')
        {
            return Url::parse(line).unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(8), "No link");
        thread::sleep(Duration::from_millis(10))
    }
}
fn callback(url: &Url, host: &str, query: &str, status: u16) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", url.port().unwrap())).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET {}?{query} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n",
        url.path()
    )
    .unwrap();
    let mut page = String::new();
    stream.read_to_string(&mut page).unwrap();
    assert!(
        page.starts_with(&format!("HTTP/1.1 {status}"))
            && page.contains("no-store")
            && page.contains("no-referrer")
    );
    page
}
#[test]
fn oidc_uses_private_loopback_nonce_and_local_logout() {
    let f = Fixture::new();
    let log = f.root.path().join("sign-in.log");
    let mut cmd = f.cli();
    cmd.args(["login", "--server", &f.origin, "--provider", "company"])
        .stderr(File::create(&log).unwrap());
    let browser = thread::spawn(move || {
        let url = link(&log, 0);
        assert_eq!(url.path(), "/api/v1/auth/oidc/company/authorize");
        let params = url
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(params["token_delivery"], "nonce");
        let url = Url::parse(&params["redirect_uri"]).unwrap();
        assert!(url.path().starts_with("/callback/"));
        let host = format!("127.0.0.1:{}", url.port().unwrap());
        callback(&url, "example.test", "auth_nonce=bad", 400);
        callback(&url, &host, "nonce=wrong", 400);
        callback(&url, &host, "auth_nonce=only-once", 200);
    });
    let (out, calls) = f.serve(cmd, |i, _| match i {
        0 => (200, json!({"native":false}).to_string()),
        1 => (200, json!({"accessToken":"private-oidc"}).to_string()),
        _ => panic!(),
    });
    browser.join().unwrap();
    assert_eq!(calls[1].route, "POST /api/v1/auth/nonce-exchange");
    assert_eq!(calls[1].body(), json!({"nonce":"only-once"}));
    assert_eq!(Path::new(&ok(out)), session(&f));
    assert_eq!(fs::read_to_string(session(&f)).unwrap(), "private-oidc");
    let (out, calls) = f.invoke(&["logout"], vec![(200, r#"{"native":false}"#.into())]);
    assert_eq!(calls.len(), 1);
    assert!(ok(out).contains("identity provider session is unchanged"));
    assert!(!session(&f).exists());
}

#[test]
fn backup_passkey_and_cancel_preserve_private_verifier_and_session() {
    let f = Fixture::new();
    for cancel in [true, false] {
        let log = f.root.path().join("browser.log");
        let mut cmd = f.cli();
        cmd.args(["passkey", "add", "--no-browser", "--server", &f.origin])
            .stderr(File::create(&log).unwrap());
        let browser = thread::spawn(move || {
            for i in 0..if cancel { 1 } else { 2 } {
                let url = link(&log, i);
                assert_eq!(url.path(), "/api/v1/auth/native/passkey");
                let fields = url.fragment().unwrap().split('.').collect::<Vec<_>>();
                assert_eq!(fields[0], ["a", "d"][i].repeat(43));
                assert!(!url.as_str().contains(&"b".repeat(43)));
                let host = format!("127.0.0.1:{}", fields[1]);
                let url = Url::parse(&format!("http://{host}/{}", fields[2])).unwrap();
                callback(&url, &host, "code=bad", 400);
                let mut wrong = url.clone();
                wrong.set_path("/wrong");
                callback(&wrong, &host, &format!("code={}", "c".repeat(43)), 400);
                if cancel {
                    callback(&url, &host, "cancel=1", 200);
                } else {
                    callback(&url, &host, &format!("code={}", "c".repeat(43)), 200);
                }
            }
        });
        let (out,calls)=f.serve(cmd,|i,_|{
            (200,match i {
                0=>json!({"passkeys":true}),
                1|2=>json!({"ticket":if i==1{"a"}else{"d"}.repeat(43),"verifier":"b".repeat(43),"origin":f.origin.replace("127.0.0.1","localhost")}),
                3=>json!({"email":EMAIL,"accessToken":"private-new"}),
                _=>panic!(),
            }.to_string())
        });
        browser.join().unwrap();
        assert_eq!(
            calls[1].body(),
            json!({"action":"authenticate","purpose":"add"})
        );
        assert!(calls.iter().all(|c| c.authorization.is_empty()));
        if cancel {
            assert!(!out.status.success());
            assert_eq!(calls.len(), 2);
            assert_eq!(
                fs::read_to_string(session(&f)).unwrap(),
                "private-test-session"
            );
        } else {
            ok(out);
            for call in &calls[2..] {
                assert_eq!(call.route, "POST /api/v1/auth/native/passkey/finish");
                assert_eq!(
                    call.body(),
                    json!({"verifier":"b".repeat(43),"code":"c".repeat(43)})
                );
            }
            assert_eq!(fs::read_to_string(session(&f)).unwrap(), "private-new");
        }
    }
}

#[test]
fn review_and_confirm_keep_exact_numbers_and_escape_hidden_characters() {
    let f = Fixture::new();
    let reviewer = json!({"id":REVIEWER,"email":EMAIL});
    let record = json!({"id":"9223372036854775807","version":"d".repeat(64)});
    let values = r#"{"amount":1.23000000000000009e+2,"id":900719925474099312345,"text":"\u202e"}"#;
    let review = format!(
        r#"{{"status":"pending","mandateId":"{MANDATE}","requestId":"{REQUEST}","requesterId":"{REQUESTER}","operation":"expenses","values":{values},"record":{record}}}"#
    );
    let context = format!(
        r#"{{"server":"{}","reviewer":{reviewer},"review":{review}}}"#,
        f.origin
    )
    .replace("\\u202e", "\u{202e}");
    let expected = format!("{:x}", Sha256::digest(context));
    let replies = vec![(200, reviewer.to_string()), (200, review.clone())];
    let (out, calls) = input(
        &f,
        &["approvals", "review", "--json"],
        values,
        replies.clone(),
    );
    assert_eq!(calls[1].bytes, values.as_bytes());
    assert_eq!(calls[1].route, "POST /api/v1/mcp/approvals/review");
    let report = ok(out);
    for fragment in [
        "1.23000000000000009e+2",
        "900719925474099312345",
        "\\u202e",
        &expected,
    ] {
        assert!(report.contains(fragment), "{report}");
    }
    assert!(!report.contains('\u{202e}'));
    let (out, calls) = input(
        &f,
        &["approvals", "approve", "--confirm", &"c".repeat(64)],
        values,
        replies.clone(),
    );
    assert_eq!(calls.len(), 2);
    failure(out, "differs");
    for action in ["approve", "reject"] {
        let approve = action == "approve";
        let result = json!({"status":if approve{"created"}else{"rejected"},"requestId":REQUEST,"mandateId":MANDATE,"record":record});
        let mut replies = replies.clone();
        replies.push((200, result.to_string()));
        let (out, calls) = input(
            &f,
            &["approvals", action, "--json", "--confirm", &expected],
            values,
            replies,
        );
        let receipt: Value = serde_json::from_str(&ok(out)).unwrap();
        assert_eq!(receipt["status"], result["status"]);
        assert_eq!(receipt["reviewer"], reviewer);
        assert!(
            calls
                .iter()
                .all(|c| c.authorization == "Bearer private-test-session")
        );
        assert_eq!(calls[2].route, "POST /api/v1/mcp/approvals");
        assert!(
            String::from_utf8_lossy(&calls[2].bytes)
                .contains(&values.replace("\\u202e", "\u{202e}"))
        );
        assert_eq!(calls[2].body()["approve"], approve);
    }
    let (out, calls) = input(&f, &["approvals", "review"], &"x".repeat(32769), vec![]);
    assert!(calls.is_empty());
    failure(out, "32 KiB");
}

#[test]
fn revoke_targets_are_unambiguous_and_use_one_credential() {
    let f = Fixture::new();
    let (out, calls) = f.invoke(
        &["connections", "revoke", "--admin", "--all", "--json"],
        vec![
            (200, json!({"email":EMAIL,"id":REVIEWER}).to_string()),
            (
                200,
                json!({"plan":"d".repeat(64),"count":1,"revoked":false}).to_string(),
            ),
        ],
    );
    assert_eq!(calls[1].body(), json!({"target":{"kind":"all"}}));
    assert!(
        calls
            .iter()
            .all(|c| c.authorization == "Bearer private-test-session")
    );
    assert_eq!(
        serde_json::from_str::<Value>(&ok(out)).unwrap()["operator"]["id"],
        REVIEWER
    );
    for extra in [
        vec!["--user", REQUESTER, "--user", REVIEWER],
        vec!["--all", "--policy", "pilot"],
        vec!["--confirm", "bad"],
        vec!["--client="],
    ] {
        let mut args = vec!["connections", "revoke", "--admin"];
        args.extend(extra);
        let (out, calls) = f.invoke(&args, vec![]);
        failure(out, "--help");
        assert!(calls.is_empty());
    }
    let (out, calls) = f.invoke(
        &["connections", "revoke", MANDATE],
        vec![(200, "[]".into())],
    );
    failure(out, "your account");
    assert_eq!(calls.len(), 1);
    let (out, calls) = f.invoke(
        &["connections", "revoke", MANDATE, "--json"],
        vec![(200, json!([{"id":MANDATE}]).to_string()), (204, "".into())],
    );
    assert_eq!(
        calls[1].route,
        format!("DELETE /api/v1/mcp/grants/{MANDATE}")
    );
    assert_eq!(
        serde_json::from_str::<Value>(&ok(out)).unwrap(),
        json!({"id":MANDATE,"active":false})
    );
}
