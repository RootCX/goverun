//! Only run via tests/distribution/kind.sh. No access to a developer kubeconfig
//! or CLI profile. Test accounts enroll through the native account API.
#[path = "enrollment.rs"]
mod registration;
use registration::{authenticate_enrollment, enrollment};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
};
use uuid::Uuid;

fn managed() -> bool {
    env::var("TEST_KIND_MANAGED").as_deref() == Ok("1")
}

struct Forward(Child);
impl Drop for Forward {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Cluster {
    root: PathBuf,
    context: String,
    namespace: &'static str,
}

fn ok(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

impl Cluster {
    fn new() -> Self {
        let name = env::var("TEST_KIND").expect("Use tests/distribution/kind.sh.");
        assert!(
            regex::Regex::new("^gv-check-[0-9a-f]{12}$")
                .unwrap()
                .is_match(&name)
        );
        let root = PathBuf::from(env::var_os("TEST_KIND_STATE").unwrap());
        assert!(root.is_absolute() && root.join("config").is_file());
        let tenant = Self {
            root,
            context: format!("kind-{name}"),
            namespace: "gv-test",
        };
        let address = ok(tenant
            .kube()
            .args([
                "config",
                "view",
                "--minify",
                "-o",
                "jsonpath={.clusters[0].cluster.server}",
            ])
            .output()
            .unwrap());
        assert!(
            address
                .strip_prefix("https://127.0.0.1:")
                .is_some_and(|s| s.parse::<u16>().is_ok())
        );
        tenant
    }
    fn cmd(&self, program: &str, home: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("HOME", &self.root)
            .env("GOVERUN_HOME", self.root.join(home))
            .current_dir(&self.root);
        cmd
    }
    fn options(&self, cmd: &mut Command) {
        cmd.arg("--kubeconfig").arg(self.root.join("config")).args([
            "--context",
            &self.context,
            "--namespace",
            self.namespace,
        ]);
    }
    fn kube(&self) -> Command {
        let mut cmd = self.cmd("kubectl", "platform");
        self.options(&mut cmd);
        cmd
    }
    fn operator(&self, args: &[&str]) -> Output {
        let mut cmd = self.cmd(env!("CARGO_BIN_EXE_goverun"), "platform");
        cmd.arg("operator");
        if matches!(args[0], "bootstrap" | "recover") {
            cmd.arg(args[0]);
            self.options(&mut cmd);
            cmd.args(&args[1..]);
        } else {
            self.options(&mut cmd);
            cmd.args(args);
        }
        cmd.output().unwrap()
    }
    fn forward(&self, port: u16) -> (Forward, String) {
        let mut child = Forward(
            self.kube()
                .args([
                    "port-forward",
                    "--address=127.0.0.1",
                    "service/core",
                    &format!(":{port}"),
                ])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut line = String::new();
        let mut reader = BufReader::new(child.0.stdout.take().unwrap());
        reader.read_line(&mut line).unwrap();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        });
        let addr = line
            .strip_prefix("Forwarding from ")
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        assert!(addr.starts_with("127.0.0.1:"));
        (child, format!("http://{addr}"))
    }
    fn account(&self, home: &str, server: &str, args: &[&str], input: Option<Value>) -> Output {
        let mut child = self
            .cmd(env!("CARGO_BIN_EXE_goverun"), home)
            .args(args)
            .args(["--server", server])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(data) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(data.to_string().as_bytes())
                .unwrap();
        }
        child.wait_with_output().unwrap()
    }
    fn bootstrap(&self, args: &[&str]) {
        let mut args = args.to_vec();
        if managed() {
            args.push("--replicated");
        }
        ok(self.operator(&args));
    }
    fn wait_db(&self) {
        ok(self
            .kube()
            .args([
                "wait",
                "--for=condition=Ready",
                "cluster.postgresql.cnpg.io/pg",
                "--timeout=300s",
            ])
            .output()
            .unwrap());
    }
    fn sql(&self, query: &str) -> String {
        let mut cmd = self.kube();
        if managed() {
            let primary = ok(self
                .kube()
                .args([
                    "get",
                    "clusters.postgresql.cnpg.io",
                    "pg",
                    "-o",
                    "jsonpath={.status.currentPrimary}",
                ])
                .output()
                .unwrap());
            assert!(
                primary
                    .strip_prefix("pg-")
                    .is_some_and(|s| s.parse::<u32>().is_ok())
            );
            cmd.args([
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
            ]);
        } else {
            cmd.args(["exec", "-i", "deploy/postgres", "--", "sh", "-ec",
            r#"export PGPASSWORD="$POSTGRES_PASSWORD"; exec psql -XqAt -v ON_ERROR_STOP=1 -h /tmp -U rootcx -d rootcx"#]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(query.as_bytes())
            .unwrap();
        ok(child.wait_with_output().unwrap())
    }
    fn check_portal(&self, link: &str, revoke: impl FnOnce()) {
        let url = url::Url::parse(link).unwrap();
        let host = "portal.apps.example.test";
        assert_eq!(url.host_str(), Some(host));
        let (_proxy, web) = self.forward(9101);
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .unwrap();
        // Keep the advertised Host and Origin, but only connect to our port-forward.
        let exchange = || {
            client
                .post(format!("{web}{}", url.path()))
                .header("Host", host)
                .header("Origin", format!("https://{host}"))
                .body(url.fragment().unwrap().to_owned())
                .send()
                .unwrap()
        };
        let response = exchange();
        assert_eq!(response.status(), 204);
        let cookie = response.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        assert!(!exchange().status().is_success());
        let visit = || {
            client
                .get(format!("{web}/"))
                .header("Host", host)
                .header("Origin", format!("https://{host}"))
                .header("Cookie", cookie)
                .send()
                .unwrap()
        };
        let response = visit();
        assert_eq!(response.status(), 200);
        assert!(response.text().unwrap().trim() == "Hello, dev@example.test!");
        revoke();
        assert_eq!(visit().status(), 403);
    }
    fn image(&self, name: &str) -> String {
        fs::read_to_string(self.root.join(format!("{name}.image"))).unwrap()
    }
    fn write(&self, file: &str, data: Value) {
        fs::write(self.root.join(file), data.to_string()).unwrap();
    }
    fn exports(&self, deployment: Uuid) {
        use sha2::{Digest, Sha256};
        let receipt: Value = serde_json::from_str(&ok(self.operator(&[
            "recover",
            "metrics",
            "--textfile",
            "health.prom",
        ])))
        .unwrap();
        assert_eq!(receipt["samples"], if managed() { 14 } else { 9 });
        let metrics = fs::read_to_string(self.root.join("health.prom")).unwrap();
        for (deployment, ready) in [
            ("core", if managed() { 2 } else { 1 }),
            ("postgres", if managed() { 3 } else { 1 }),
            ("rx-portal", 2),
            ("rx-expenses", 1),
        ] {
            assert!(metrics.contains(&format!("rootcx_tenant_ready_replicas{{tenant=\"gv-test\",component=\"{deployment}\"}} {ready}\n")));
        }
        ok(self
            .cmd("openssl", "platform")
            .args([
                "req",
                "-new",
                "-x509",
                "-newkey",
                "rsa:3072",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=Disposable kind tenant",
                "-keyout",
                "backup.key",
                "-out",
                "backup.crt",
            ])
            .output()
            .unwrap());
        let export = || {
            self.operator(&[
                "recover",
                "audit",
                "--certificate",
                "backup.crt",
                "--output",
                "audit.cms",
            ])
        };
        let receipt: Value = serde_json::from_str(&ok(export())).unwrap();
        assert!(!export().status.success());
        let encrypted = fs::read(self.root.join("audit.cms")).unwrap();
        assert_eq!(receipt["encrypted_bytes"], encrypted.len());
        assert_eq!(receipt["sha256"], hex::encode(Sha256::digest(&encrypted)));
        let rows = ok(self
            .cmd("openssl", "platform")
            .args([
                "cms",
                "-decrypt",
                "-binary",
                "-inform",
                "DER",
                "-recip",
                "backup.crt",
                "-inkey",
                "backup.key",
                "-in",
                "audit.cms",
            ])
            .output()
            .unwrap());
        let items: Vec<Value> = rows
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(
            items
                .iter()
                .any(|row| row["trace"] == deployment.to_string() && row["status"] == 202)
        );
        assert!(
            items
                .iter()
                .any(|row| row["deployment"]["id"] == deployment.to_string()
                    && row["deployment"]["state"] == "deployed"
                    && row["deployment"].get("contract").is_none())
        );
    }
    fn backup(&self) -> Value {
        use sha2::{Digest, Sha256};
        let run = || {
            self.operator(&[
                "recover",
                "backup",
                "snapshot",
                "--certificate",
                "backup.crt",
            ])
        };
        let receipt: Value = serde_json::from_str(&ok(run())).unwrap();
        assert!(!run().status.success());
        let meta: Value = serde_json::from_str(&ok(self
            .cmd("openssl", "platform")
            .args([
                "cms",
                "-decrypt",
                "-binary",
                "-inform",
                "DER",
                "-recip",
                "backup.crt",
                "-inkey",
                "backup.key",
                "-in",
                "snapshot/manifest.cms",
            ])
            .output()
            .unwrap()))
        .unwrap();
        if managed() {
            assert_eq!(meta["format"], 3);
            assert_eq!(meta["apps"].as_object().unwrap().len(), 2);
            assert_eq!(meta["pool_roles"]["pool_expenses"], true);
            assert!(meta["pool_roles"].get("pool_portal").is_none());
            let manifest = fs::read(self.root.join("snapshot/manifest.cms")).unwrap();
            assert_eq!(
                receipt["manifest_sha256"],
                hex::encode(Sha256::digest(manifest))
            );
            return receipt;
        }
        assert_eq!(meta["format"], 1);
        assert_eq!(meta["apps"].as_object().unwrap().len(), 2);
        assert_eq!(meta["checkpoint_unix"], receipt["checkpoint_unix"]);
        let dir = self.root.join("snapshot");
        let mut size = dir.join("manifest.cms").metadata().unwrap().len();
        for component in ["postgres", "core"] {
            let mut file = fs::File::open(dir.join(format!("{component}.cms"))).unwrap();
            let mut h = Sha256::new();
            size += std::io::copy(&mut file, &mut h).unwrap();
            assert_eq!(meta["sha256"][component], hex::encode(h.finalize()));
        }
        assert_eq!(receipt["encrypted_archive_bytes"], size);
        receipt
    }
    fn restore(&self, deployment: Uuid, receipt: &Value) {
        let target = Self {
            root: self.root.clone(),
            context: self.context.clone(),
            namespace: "gv-restore",
        };
        target.bootstrap(&[
            "bootstrap",
            "--pki",
            "secondary",
            "--direct",
            "--enroll",
            "--app",
            "expenses",
            "--app",
            "portal",
        ]);
        ok(target
            .cmd(env!("CARGO_BIN_EXE_goverun"), "platform")
            .args(["resources", "bundle"])
            .output()
            .unwrap());
        let tenant = concat!("bundle/goverun-", env!("CARGO_PKG_VERSION"), ".tgz");
        let workload = concat!(
            "bundle/goverun-workload-",
            env!("CARGO_PKG_VERSION"),
            ".tgz"
        );
        ok(target
            .cmd("helm", "platform")
            .arg("--kubeconfig")
            .arg(self.root.join("config"))
            .args([
                "--kube-context",
                &target.context,
                "-n",
                target.namespace,
                "install",
                "goverun",
                tenant,
                "-f",
                "tenant.json",
                "--set",
                if managed(){"maintenance=true,directApi=true,webIngress.domain=restored.example.test,database.recovery=true"}
                else{"maintenance=true,directApi=true,webIngress.domain=restored.example.test"},
            ])
            .output()
            .unwrap());
        if managed() {
            target.wait_db();
        }
        let restore = |source: &str| {
            let mut args = vec![
                "recover",
                "restore",
                source,
                "--certificate",
                "backup.crt",
                "--key",
                "backup.key",
                "--tenant-chart",
                tenant,
                "--workload-chart",
                workload,
            ];
            if managed() {
                args.extend([
                    "--manifest-sha256",
                    receipt["manifest_sha256"].as_str().unwrap(),
                ]);
            }
            target.operator(&args)
        };
        // Tampering with the *last* envelope must not populate the first PVC.
        let damaged = self.root.join("damaged");
        fs::create_dir(&damaged).unwrap();
        let files: &[&str] = if managed() {
            &["manifest.cms"]
        } else {
            &["manifest.cms", "postgres.cms"]
        };
        for file in files {
            fs::hard_link(self.root.join("snapshot").join(file), damaged.join(file)).unwrap();
        }
        fs::write(
            damaged.join(if managed() {
                "database.cms"
            } else {
                "core.cms"
            }),
            "damaged",
        )
        .unwrap();
        let bad = restore("damaged");
        assert!(
            !bad.status.success()
                && String::from_utf8_lossy(&bad.stderr).contains("digest mismatch"),
            "{}",
            String::from_utf8_lossy(&bad.stderr)
        );
        let result: Value = serde_json::from_str(&ok(restore("snapshot"))).unwrap();
        assert_eq!(result["workloads"], 2);
        let trace = format!(
            "SELECT count(*) FROM pooled.http_audit WHERE trace='{deployment}' AND status=202;"
        );
        assert_eq!(target.sql(&trace), "1");
        assert_eq!(
            target.sql("SELECT count(*) FROM rootcx_system.sessions;"),
            "0"
        );
        assert_eq!(target.sql("SELECT count(*) FROM pooled.web_sessions;"), "0");
        assert_eq!(
            target.sql("SELECT count(*) FROM rootcx_system.native_accounts;"),
            self.sql("SELECT count(*) FROM rootcx_system.native_accounts;")
        );
        let registrations = target.report();
        for app in ["expenses", "portal"] {
            assert!(
                registrations["apps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|a| a["appId"] == app && a["workloadRegistered"] == true)
            );
            let addr = ok(target
                .kube()
                .args([
                    "get",
                    "svc",
                    &format!("rx-{app}"),
                    "-o",
                    "jsonpath={.spec.clusterIP}",
                ])
                .output()
                .unwrap());
            assert_eq!(target.sql(&format!("SELECT host(address) FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation WHERE i.app_id='{app}' AND i.active;")),addr);
        }
        if managed() {
            assert_eq!(result["maintenance"], true);
            assert_eq!(result["cron"], false);
            assert_eq!(target.sql("SHOW cron.launch_active_jobs;"), "off");
            assert_eq!(
                target.sql(
                    "SELECT count(*) FROM pg_roles WHERE rolname='pool_expenses' AND rolcanlogin;"
                ),
                "1"
            );
            assert_eq!(
                ok(target
                    .kube()
                    .args(["get", "deploy", "core", "-o", "jsonpath={.spec.replicas}"])
                    .output()
                    .unwrap()),
                "0"
            );
            return;
        }
        let repeat = restore("snapshot");
        assert!(
            !repeat.status.success()
                && String::from_utf8_lossy(&repeat.stderr).contains("maintenance=true")
        );
    }
    fn report(&self) -> Value {
        serde_json::from_str(&ok(self.operator(&["inventory"]))).unwrap()
    }
}

#[test]
#[ignore = "uses the private disposable kind cluster from tests/distribution/kind.sh"]
fn native_deploy_sync_revoke() {
    let t = Cluster::new();
    let mut values = json!({
        "coreImage":t.image("core"), "connectorImage":t.image("connector"), "postgresImage":t.image("postgres"),
        "coreStorage":"1Gi","postgresStorage":"1Gi","delivery":true,"nativeAuthSecret":"goverun-enrollment",
        "webIngress":{"domain":"apps.example.test","className":"test","tlsSecret":"wildcard",
            "namespaceLabels":{"kubernetes.io/metadata.name":"ingress-system"},"podLabels":{"app":"ingress"}}
    });
    if managed() {
        let api: Vec<_> = fs::read_to_string(t.root.join("addresses"))
            .unwrap()
            .split_whitespace()
            .map(|s| {
                let ip = s.parse::<std::net::IpAddr>().unwrap();
                format!("{ip}/{}", if ip.is_ipv4() { 32 } else { 128 })
            })
            .collect();
        assert!(api.len() >= 2);
        values["cloudNativePG"] = true.into();
        values["replicatedCore"] = true.into();
        values["database"] = json!({"enabled":true,"storage":"1Gi","image":t.image("postgres").replace('@',":16.14@"),"apiCidrs":api});
    }
    t.write("tenant.json", values);
    eprintln!("Provisioning isolated tenant and two workload identities.");
    t.bootstrap(&[
        "bootstrap",
        "--pki",
        "pki",
        "--direct",
        "--app",
        "expenses",
        "--app",
        "portal",
        "--enroll",
        "--install",
        "--values",
        "tenant.json",
    ]);
    if managed() {
        t.wait_db();
    }
    let (_api, server) = t.forward(9100);
    let mut data = enrollment("admin@example.test");
    data["organization"] = "Operator integration".into();
    data["token"] = fs::read_to_string(t.root.join("pki/installation-key"))
        .unwrap()
        .trim()
        .into();
    authenticate_enrollment(&mut data);
    let receipt: Value = serde_json::from_str(&ok(t.account(
        "admin",
        &server,
        &["setup", "--stdin"],
        Some(data),
    )))
    .unwrap();
    let token = receipt["session"].as_str().unwrap();
    assert!(std::path::Path::new(token).starts_with(t.root.join("admin")));
    let admin = |args: &[&str]| ok(t.account("admin", &server, args, None));
    let developer = |args: &[&str]| t.account("developer", &server, args, None);
    let email = "dev@example.test";
    let invite: Value =
        serde_json::from_str(&admin(&["users", "invite", email, "--json"])).unwrap();
    let mut data = enrollment(email);
    data["token"] = invite["invitation"].clone();
    authenticate_enrollment(&mut data);
    ok(t.account("developer", &server, &["activate", "--stdin"], Some(data)));
    let image = t.image("portal");
    fs::create_dir(t.root.join("portal")).unwrap();
    t.write("portal/workload.json", json!({"image":image}));
    let submit = |image: &str, request: &str| {
        developer(&[
            "deploy",
            "--app",
            "portal",
            "--image",
            image,
            "--request-id",
            request,
        ])
    };
    let sync = |id: &str| {
        t.operator(&[
            "sync",
            "portal",
            "--token-file",
            token,
            "--deployment",
            id,
            "--replicas",
            "2",
        ])
    };
    let status = |id: &str| developer(&["status", id, "--app", "portal"]);
    eprintln!("Checking scoped delivery, approval, role withdrawal and request IDs.");
    let denied = submit(&image, &Uuid::new_v4().to_string());
    assert!(!denied.status.success() && String::from_utf8_lossy(&denied.stderr).contains("403"));
    admin(&[
        "roles",
        "create",
        "ops-delivery",
        "admin:workloads.deploy:portal",
        "app:portal:invoke",
    ]);
    let grant = || admin(&["roles", "assign", "ops-delivery", email]);
    let revoke = || admin(&["roles", "revoke", "ops-delivery", email]);
    grant();
    let out_of_scope = developer(&["deploy", "--app", "tasks", "--image", &image]);
    assert!(
        !out_of_scope.status.success()
            && String::from_utf8_lossy(&out_of_scope.stderr).contains("403")
    );
    for wrong in [true, false] {
        let bad = format!("sha256:{}", "0".repeat(64));
        let pending = ok(submit(
            if wrong { &bad } else { &image },
            &Uuid::new_v4().to_string(),
        ));
        let id = pending.strip_suffix(" pending").unwrap();
        if !wrong {
            revoke();
        }
        let rejected = sync(id);
        assert!(
            !rejected.status.success()
                && String::from_utf8_lossy(&rejected.stdout).contains("denied"),
            "{}",
            String::from_utf8_lossy(&rejected.stderr)
        );
        if !wrong {
            grant();
        }
        assert_eq!(
            String::from_utf8(status(id).stdout).unwrap().trim(),
            format!("{id} denied")
        );
    }
    let request = Uuid::new_v4().to_string();
    let pending = ok(submit(&image, &request));
    let id = pending.strip_suffix(" pending").unwrap();
    assert_eq!(ok(submit(&image, &request)), pending);
    let conflict = submit(&image, &Uuid::new_v4().to_string());
    assert!(
        !conflict.status.success() && String::from_utf8_lossy(&conflict.stderr).contains("409")
    );
    eprintln!("Synchronizing two approved replicas with the embedded workload chart.");
    assert_eq!(ok(sync(id)), format!("{id} applying\n{id} deployed"));
    assert!(!sync(id).status.success());
    assert_eq!(ok(status(id)), format!("{id} deployed"));
    assert_eq!(ok(submit(&image, &request)), format!("{id} deployed"));
    let report = t.report();
    assert_eq!(
        report["running"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["deployment"] == "rx-portal"
                && c["container"] == "app"
                && c["ready"] == true)
            .count(),
        2
    );
    eprintln!("Checking audit, web sign-in, one-time use and live role revocation.");
    let deployment = Uuid::parse_str(id).unwrap();
    assert_eq!(t.sql(&format!(
        "SELECT count(*) FROM rootcx_system.oci_deployments d JOIN pooled.http_audit a ON a.trace=d.id
         WHERE d.id='{deployment}' AND d.actor=a.actor AND a.status=202;"
    )), "1");
    assert_eq!(
        t.sql("SELECT count(*) FROM pg_roles WHERE rolname='pool_portal' AND rolcanlogin;"),
        "0"
    );
    t.check_portal(&ok(developer(&["login", "portal"])), || {
        revoke();
    });
    fs::create_dir(t.root.join("expenses")).unwrap();
    fs::write(
        t.root.join("expenses/manifest.json"),
        include_str!("../../../../examples/onprem-governance/apps/expenses/manifest.json"),
    )
    .unwrap();
    t.write("expenses/workload.json",json!({
        "image":t.image("expenses"),"command":["python3","-B","/sample/pooled.py"],
        "collections":[{"entity":"notes","select":["id","note_no","tenant","body"],"update":["body"]}],
        "callbacks":[{"method":"review","entity":"notes","field":"body"}]
    }));
    t.write(
        "routes.json",
        json!({"POST services":{"permissions":["tool:describe_app"],"tools":["describe_app"]}}),
    );
    eprintln!("Installing the SQL application and its explicit direct policy.");
    ok(t.operator(&[
        "deploy",
        "expenses",
        "--token-file",
        token,
        "--direct-policy",
        "routes.json",
    ]));
    let report = t.report();
    for name in ["expenses", "portal"] {
        assert!(
            report["apps"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["appId"] == name
                    && a["active"] == true
                    && a["workloadRegistered"] == true)
        );
    }
    eprintln!("Verifying tenant metrics and a CMS audit export with an ephemeral recipient.");
    t.exports(deployment);
    drop(_api);
    eprintln!("Checking the encrypted backup and manifest.");
    let receipt = t.backup();
    eprintln!("Restoring into a second namespace and comparing accounts, routes and audit.");
    t.restore(deployment, &receipt);
    eprintln!("Revoking both workloads and checking the resulting inventory.");
    for app in ["expenses", "portal"] {
        ok(t.operator(&["revoke", app]));
    }
    let report = t.report();
    assert!(
        !report["apps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["workloadRegistered"] == true)
    );
    assert!(
        !report["deployments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["name"].as_str().unwrap().starts_with("rx-"))
    );
}
