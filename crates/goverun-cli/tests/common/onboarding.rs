use super::{Tenant, browser::Browser, terminal::Terminal};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

type Device = Arc<Mutex<Browser>>;

fn device(chrome: &std::ffi::OsStr) -> Device {
    let mut browser = Browser::launch(chrome);
    browser.call("WebAuthn.enable", json!({}));
    browser.call(
        "WebAuthn.addVirtualAuthenticator",
        json!({"options":{
            "protocol":"ctap2","transport":"internal","hasResidentKey":true,
            "hasUserVerification":true,"isUserVerified":true,"automaticPresenceSimulation":true
        }}),
    );
    Arc::new(Mutex::new(browser))
}
fn enroll(device: &Device) -> impl FnOnce(&str) + Send + 'static {
    passkey_step(device, "You’re signed in")
}

fn passkey_step(device: &Device, heading: &'static str) -> impl FnOnce(&str) + Send + 'static {
    let device = Arc::clone(device);
    move |url| {
        let mut b = device.lock().unwrap();
        b.call("Page.navigate", json!({"url":url}));
        b.wait("document.querySelector('#go')?.hidden === false");
        b.run("document.querySelector('#go').click()");
        b.wait(&format!("location.hostname==='127.0.0.1' && document.querySelector('h1')?.textContent==='{heading}'"));
    }
}

fn terminal(t: &Tenant, args: &[&str]) -> Terminal {
    let mut cmd = t.cli();
    cmd.args(args);
    Terminal::new(cmd).timeout(240)
}

#[test]
#[ignore = "requires local Docker, Compose and the Core and SQL images"]
fn developer_and_direct_example_use_the_existing_local_organization() {
    let t = Tenant::new();
    let mut admin = super::enrollment("owner@example.test");
    admin["organization"] = "Example team".into();
    t.success(&["up", "--stdin"], Some(admin));
    let out = t.success(&["example", "expenses"], None);
    assert!(out.contains("Deployed expenses") && out.contains("goverun login expenses"));
    assert!(!out.contains("/.goverun/login#"));
    let dir = t.root.path().join("expenses");
    for name in [
        "app.py",
        "Dockerfile",
        "index.html",
        ".dockerignore",
        "manifest.json",
    ] {
        assert!(dir.join(name).is_file());
    }
    t.success(
        &["create", "My App", "--app", "probe", "--template", "hello"],
        None,
    );
    let args = ["guide", "--no-browser"];
    // Supply the ID through the folder name as for any manifest-free app.
    std::fs::rename(t.root.path().join("My App"), t.root.path().join("probe")).unwrap();
    let out = terminal(&t, &args)
        .answer("Finish setup", "2")
        .answer("App directory (Enter to cancel)", "missing\n")
        .answer("App directory (Enter to cancel)", "'probe'\n")
        .answer("Deploy probe locally?", "n\n")
        .run();
    out.success();
    assert!(
        out.text.contains("No Dockerfile in") && !t.home().join(".goverun/probe/app.yaml").exists()
    );
    let out = terminal(&t, &args)
        .answer("Finish setup", "2")
        .answer("App directory (Enter to cancel)", "probe\n")
        .answer("Deploy probe locally?", "y\n")
        .run();
    out.success();
    assert!(
        out.text
            .contains(&format!("http://probe.localhost:{}/.goverun/login#", t.web))
    );
    let out = terminal(&t, &args)
        .answer("Finish setup", "2")
        .answer("App directory (Enter to cancel)", "probe\n")
        .answer("Replace the local deployment of probe?", "\n")
        .run();
    out.success();
    assert!(!out.text.contains("/.goverun/login#"));
    assert!(t.success(&["whoami"], None).contains("owner@example.test"));
}

#[test]
#[ignore = "requires local Docker, Core and a Chrome or Chromium executable"]
fn passkey_backup_and_policy_changes_require_administrator_verification() {
    let chrome = std::env::var_os("GOVERUN_TEST_CHROMIUM").expect("Set GOVERUN_TEST_CHROMIUM");
    let t = Tenant::new();
    let owner = device(&chrome);
    let backup = device(&chrome);
    let staff = device(&chrome);
    let url = format!("http://localhost:{}/api/v1/auth/native/passkey#", t.port);
    terminal(&t, &["up", "--no-browser"])
        .answer("3  OpenShift", "1")
        .answer("Organization name: ", "Local test\n")
        .answer("Administrator email: ", "admin@example.test\n")
        .line(&url, enroll(&owner))
        .answer("Finish setup", "3")
        .run()
        .success();
    terminal(&t, &["passkey", "add", "--no-browser"])
        .line(&url, passkey_step(&owner, "Identity verified"))
        .line(&url, enroll(&backup))
        .run()
        .success();
    t.success(&["logout"], None);
    terminal(&t, &["login", "--no-browser"])
        .line(&url, enroll(&backup))
        .run()
        .success();
    assert!(t.success(&["whoami"], None).contains("admin@example.test"));
    let email = "employee@example.test";
    let invite: Value =
        serde_json::from_str(&t.success(&["users", "invite", email, "--json"], None)).unwrap();
    let token = invite["invitation"].as_str().unwrap();
    let employee = |args: &[&str]| {
        let mut cmd = t.cli();
        cmd.env("GOVERUN_HOME", t.root.path().join("employee home"))
            .args(args);
        Terminal::new(cmd)
    };
    let out = employee(&["activate", "--no-browser"])
        .answer("Email: ", &format!("{email}\n"))
        .answer("Invitation code [hidden]: ", &format!("{token}\n"))
        .line(&url, enroll(&staff))
        .run();
    out.success();
    assert!(!out.text.contains(token));
    employee(&["auth", "policy", "passkey-only", "--no-browser"])
        .line(&url, passkey_step(&staff, "Could not complete the request"))
        .run()
        .failed("cannot perform this action");
    assert_eq!(
        t.success(&["auth", "policy"], None).trim(),
        "passkey-preferred"
    );
    t.success(&["users", "disable", email], None);
    employee(&["login", "--no-browser"])
        .line(&url, passkey_step(&staff, "Could not complete the request"))
        .run()
        .failed("Passkey verification failed");
    t.success(&["users", "enable", email], None);
    for policy in ["passkey-only", "passkey-preferred"] {
        terminal(&t, &["auth", "policy", policy, "--no-browser"])
            .line(&url, enroll(&owner))
            .run()
            .success();
        assert_eq!(t.success(&["auth", "policy"], None).trim(), policy);
    }
    let log: Vec<Value> =
        serde_json::from_str(&t.success(&["users", "audit", "--json"], None)).unwrap();
    assert!(
        log.iter()
            .filter(|e| e["action"] == "mfa-policy" && e["actor"] == "admin@example.test")
            .count()
            >= 2
    );
}

#[test]
#[ignore = "requires local Docker, Core, SQL and a Chrome or Chromium executable"]
fn passkey_onboarding_with_two_private_browsers_and_live_revocation() {
    let chrome = std::env::var_os("GOVERUN_TEST_CHROMIUM")
        .expect("Set GOVERUN_TEST_CHROMIUM to a Chrome or Chromium executable.");
    let t = Tenant::new();
    let admin = device(&chrome);
    let passkey = format!("http://localhost:{}/api/v1/auth/native/passkey#", t.port);
    let app = format!("http://expenses.localhost:{}/.goverun/login#", t.web);
    let member = device(&chrome);
    let second = Arc::clone(&member);
    let after = Arc::clone(&member);
    let revoked = Arc::clone(&member);
    let owner = Arc::clone(&admin);
    let out = terminal(&t, &["up", "--no-browser"])
        .answer("3  OpenShift", "1")
        .answer("Organization name: ", "Local test\n")
        .answer("Administrator email: ", "admin@example.test\n")
        .line(&passkey, enroll(&admin))
        .answer("Finish setup", "3")
        .run();
    out.success();
    assert!(t.success(&["whoami"], None).contains("admin@example.test"));
    let out=terminal(&t,&["guide","--no-browser"])
        .answer("Finish setup","\n")
        .answer("Deploy Expenses locally?","\n")
        .line(&app,move|url|{
            let mut b=owner.lock().unwrap();
            b.call("Page.navigate",json!({"url":url}));
            b.wait("document.querySelector('header span')?.textContent === 'admin@example.test'");
            b.run("document.querySelector('[name=description]').value='Train ticket';document.querySelector('[name=amount]').value='42';document.querySelector('form button').click()");
            b.wait("document.querySelector('.row span')?.textContent === 'Train ticket'");
        })
        .answer("Second email (Enter to skip)","traveler@example.test\n")
        .answer("grant read access to Expenses?","yes\n")
        .line(&passkey,enroll(&member))
        .line(&app,move|url|{
            let mut b=second.lock().unwrap();
            b.call("Page.navigate",json!({"url":url}));
            b.wait("document.querySelector('header span')?.textContent === 'traveler@example.test' && !document.querySelector('.row span')");
            b.run("document.querySelector('[name=description]').value='Taxi';document.querySelector('[name=amount]').value='15.50';document.querySelector('form button').click()");
            b.wait("document.querySelector('[role=alert]')?.textContent.includes('Permission denied')");
        })
        .answer("save their own expenses?", "y\n")
        .action("Revoke access",move||{
            let mut b=after.lock().unwrap();
            b.run("document.querySelector('form button').click()");
            b.wait("document.querySelector('.row span')?.textContent === 'Taxi' && document.querySelectorAll('.row').length===1");
        })
        .answer("to Expenses for traveler@example.test?", "y\n")
        .action("Refresh the private window",move||{
            revoked.lock().unwrap().run("fetch('/').then(r=>{if(r.status!==403) throw Error('Expected HTTP 403')})");
        })
        .answer("Enter to inspect the audit log","\n")
        .run();
    out.success();
    assert!(out.text.contains("Review activity in the audit log"));
    assert!(!t.root.path().join("expenses").exists());
    assert!(t.success(&["whoami"], None).contains("admin@example.test"));
    let audit = |filter| {
        t.success(
            &[
                "audit",
                "expenses",
                "--user",
                "traveler@example.test",
                filter,
                "--json",
            ],
            None,
        )
    };
    let changes: Vec<Value> = serde_json::from_str(&audit("--changes")).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["action"], "INSERT");
    assert!(
        !serde_json::from_str::<Vec<Value>>(&audit("--denied"))
            .unwrap()
            .is_empty()
    );
    let refused = t.run(&["example", "expenses"], None);
    assert!(
        !refused.status.success()
            && String::from_utf8_lossy(&refused.stderr)
                .contains("already has an Expenses deployment")
    );
    assert!(!t.root.path().join("expenses").exists());
    t.success(&["logout"], None);
    let out = terminal(&t, &["login", "--no-browser"])
        .line(&passkey, enroll(&admin))
        .run();
    out.success();
    let identity: Value = serde_json::from_str(&t.success(&["whoami", "--json"], None)).unwrap();
    assert_eq!(identity["email"], "admin@example.test");
    assert_eq!(identity["canDeployLocally"], true);
    let out=terminal(&t,&["guide","--no-browser"])
        .answer("Finish setup","1")
        .answer("Open it without redeploying?","y\n")
        .line(&app,move|url|{
            let mut b=admin.lock().unwrap();
            b.call("Page.navigate",json!({"url":url}));
            // The first account has '*'. Only the employee's grant is scoped to own rows.
            b.wait("document.querySelector('header span')?.textContent === 'admin@example.test' && [...document.querySelectorAll('.row span')].map(e=>e.textContent).sort().join(',') === 'Taxi,Train ticket'");
        })
        .answer("Second email (Enter to skip)","\n")
        .run();
    out.success();
}
