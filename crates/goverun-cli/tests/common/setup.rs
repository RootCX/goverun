//! Only the client-side preview can reach Helm. All Kubernetes operations
//! and versions come from this isolated directory, including on CI hosts.
use super::terminal::Terminal;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::{TempDir, tempdir};

const KUBE: &str = r#"#!/bin/sh
set -eu
test -z "${GOVERUN_HOME-}${KUBECONFIG-}"
if test "$*" = "version --client"; then exit 0; fi
test "$1" = --kubeconfig
test "$2" = "$HOME/preview config"
shift 2
if test "$*" = "config get-contexts -o name"; then echo preview; exit 0; fi
test "$1 $2 $3" = "--context preview -n"
ns=$4
shift 4
echo "$ns $*" >> calls
case "$ns $*" in
    "preview api-versions") echo v1; if test "$PLATFORM" = "3"; then echo security.openshift.io/v1; fi ;;
    "preview get service core --ignore-not-found -o name"|"preview get deployment core --ignore-not-found -o name") ;;
    "preview get runtimeclass gvisor -o json") echo '{"handler":"runsc"}' ;;
    "preview get runtimeclass kata -o json") echo '{"handler":"kata"}' ;;
    "default get service kubernetes -o json") echo '{"spec":{"clusterIPs":["10.96.0.1","fd00::1"]}}' ;;
    "default get endpointslices -l kubernetes.io/service-name=kubernetes -o json")
        echo '{"items":[{"ports":[{"name":"https","protocol":"TCP","port":6443}],"endpoints":[{"addresses":["192.0.2.1"]}]}]}' ;;
    "ingress-system get services -o json"|"openshift-ingress get services -o json")
        printf '{"items":[{"metadata":{"namespace":"%s","name":"router"},"spec":{"selector":{"app.kubernetes.io/name":"traefik","ingresscontroller.operator.openshift.io/deployment-ingresscontroller":"default"},"ports":[{"protocol":"TCP","name":"https","port":443,"targetPort":"web"}],"clusterIP":"10.96.0.2"}}]}\n' "$ns" ;;
    "ingress-system get endpointslices -l kubernetes.io/service-name=router -o json"|"openshift-ingress get endpointslices -l kubernetes.io/service-name=router -o json")
        echo '{"items":[{"ports":[{"name":"https","protocol":"TCP","port":8443}]}]}' ;;
    "registry get service images -o json")
        echo '{"spec":{"selector":{"app":"registry"},"ports":[{"protocol":"TCP","port":5000,"targetPort":5443}],"clusterIP":"10.96.0.3"}}' ;;
    "preview get namespace preview --ignore-not-found -o name") echo namespace/preview ;;
    "preview get namespace preview -o json")
        echo '{"metadata":{"uid":"test-tenant","labels":{"pod-security.kubernetes.io/enforce":"restricted"}}}' ;;
    "preview get secret "*" -o json --ignore-not-found") ;;
    "preview create -f -") /bin/cat >/dev/null ;;
    "preview get secret "*" --ignore-not-found -o jsonpath={.type}")
        if test ! -f checked; then
            echo "wrong-type"
            echo "changed after preview" > tenant.yaml
            echo 1 > checked
        else
            echo "kubernetes.io/tls"
        fi ;;
    *) exit 99 ;;
esac
"#;
const HELM: &str = r#"#!/bin/sh
set -eu
if test "$*" = "version --short"; then exit 0; fi
test "$1" = --kubeconfig
test "$2" = "$HOME/preview config"
test "$3 $4 $5 $6" = "--kube-context preview -n preview"
if test "$7" = template; then
    test "$8" = goverun
    test "$#" = 12
    test "${10} ${11} ${12}" = "-f - --dry-run=client"
    /bin/cat > values
    if test -n "${TEST_HELM-}"; then
        "$TEST_HELM" "$@" < values > preview 2> helm-error
        /bin/cat preview
    else
        echo 'kind: Deployment'
    fi
    exit 0
fi
test "$7 $8" = "install goverun"
if test "${12}" = --wait; then
    test "${10} ${11} ${12} ${13} ${14}" = "-f - --wait --timeout 10m"
    /bin/cat > install-values
    exit 42
fi
test "${10} ${11} ${12} ${13} ${14}" = "-f - --dry-run=client -o json"
/bin/cat > values
test -z "${TEST_HELM-}"
printf '{"config":'
/bin/cat values
printf '}\n'
"#;

fn script(root: &Path, name: &str, content: &str) {
    let file = root.join(name);
    fs::write(&file, content).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
}

fn fixture() -> TempDir {
    let dir = tempdir().unwrap();
    let root = dir.path();
    // A client that attempts discovery can only talk to a closed loopback port.
    fs::write(root.join("preview config"),r#"{"apiVersion":"v1","kind":"Config","contexts":[{"name":"preview","context":{"cluster":"local"}}],"clusters":[{"name":"local","cluster":{"server":"https://127.0.0.1:1"}}]}"#).unwrap();
    script(root, "kubectl", KUBE);
    script(root, "helm", HELM);
    script(root, "openssl", "#!/bin/sh\ntest \"$*\" = version\n");
    dir
}

fn cli(root: &Path, platform: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_goverun"));
    cmd.env_clear()
        .env("PATH", root)
        .env("HOME", root)
        .env("GOVERUN_HOME", root.join("profile"))
        .env("KUBECONFIG", root.join("preview config"))
        .env("PLATFORM", platform)
        .current_dir(root);
    cmd
}

fn select(cmd: Command, platform: &str) -> Terminal {
    Terminal::new(cmd)
        .answer("3  OpenShift", platform)
        .answer("Kubeconfig [", "\n")
        .answer("Cluster context [preview]", "\n")
        .answer("Dedicated namespace [goverun]", "preview\n")
}

fn guided(cmd: Command, platform: &str, registry: &str) -> Terminal {
    select(cmd, platform)
        .answer("Use a Helm values file", "1")
        .answer(
            "Core hostname (e.g. core.example.com)",
            "core.example.com\n",
        )
        .answer("App domain (e.g. apps.example.com)", "apps.example.com\n")
        .answer(
            if platform == "3" {
                "Ingress class [openshift-default]"
            } else {
                "Ingress class [traefik]"
            },
            "\n",
        )
        .answer("Ingress controller namespace [", "\n")
        .answer("Controller pod label (key=value) [", "\n")
        .answer(
            "Private registry project (e.g. registry.example.com/team)",
            &format!("{registry}\n"),
        )
}

#[test]
fn welcome_cancellation_and_organization_never_start_docker() {
    let dir = fixture();
    for choice in ["q", "4"] {
        let term =
            Terminal::new(cli(dir.path(), "")).answer("4  Connect to your organization", choice);
        let term = if choice == "4" {
            term.answer("Organization URL: ", "\n")
        } else {
            term
        };
        term.run().success();
    }
    assert!(!dir.path().join("calls").exists());
    assert!(!dir.path().join("profile").exists());
}

#[test]
fn no_cluster_read_or_pki_before_approval() {
    for platform in ["2", "3"] {
        let dir = fixture();
        let mut cmd = cli(dir.path(), platform);
        cmd.arg("up");
        let result = guided(cmd, platform, "registry.example.com/finance")
            .answer("Check prerequisites on preview? [Y/n]", "n\n")
            .run();
        result.success();
        assert!(result.text.contains("Core  https://core.example.com"));
        assert!(result.text.contains(if platform == "3" {
            "Git builds  kata"
        } else {
            "Git builds  gvisor"
        }));
        assert!(result.text.contains("Independent approval required"));
        assert!(!result.text.contains("Connect to your organization"));
        assert!(!dir.path().join("calls").exists());
        assert!(!dir.path().join("profile/pki").exists());
    }
}

#[test]
fn refuse_overrides_wrong_context_and_system_namespaces() {
    let dir = fixture();
    let mut cmd = cli(dir.path(), "2");
    cmd.env("HELM_KUBEAPISERVER", "https://wrong.invalid");
    Terminal::new(cmd)
        .answer("3  OpenShift", "2")
        .run()
        .failed("Remove Helm connection overrides");
    Terminal::new(cli(dir.path(), "2"))
        .answer("3  OpenShift", "2")
        .answer("Kubeconfig [", "\n")
        .answer("Cluster context [preview]", "other\n")
        .run()
        .failed("Choose a listed cluster context");
    Terminal::new(cli(dir.path(), "2"))
        .answer("3  OpenShift", "2")
        .answer("Kubeconfig [", "\n")
        .answer("Cluster context [preview]", "\n")
        .answer("Dedicated namespace [goverun]", "kube-system\n")
        .run()
        .failed("Choose a dedicated namespace");
    assert!(!dir.path().join("calls").exists());
}

#[test]
fn file_preview_checks_sso_and_actual_platform() {
    let dir = fixture();
    let values = json!({"coreIngress":{"host":"core.example.com","tlsSecret":"core-tls"},"webIngress":{"domain":"apps.example.com","tlsSecret":"apps-tls"},"delivery":true,"identitySecret":"my-oidc"});
    fs::write(dir.path().join("tenant.yaml"), values.to_string()).unwrap();
    let enter = |platform: &str| {
        select(cli(dir.path(), platform), "2")
            .answer("Use a Helm values file", "2")
            .answer("Helm values file [tenant.yaml]", "\n")
            .answer("Check prerequisites on preview? [Y/n]", "\n")
    };
    enter("3").run().failed("Cluster type does not match");
    let result = enter("2")
        .answer(
            "Prepare the namespace and create Goverun credentials?",
            "\n",
        )
        .run();
    result.success();
    assert!(result.text.contains("Identity  SSO"));
    assert!(result.text.contains("core-tls, apps-tls, my-oidc"));
    assert!(!dir.path().join("profile/pki").exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("values")).unwrap(),
        values.to_string()
    );
}

fn exercise_routes(dir: &Path, cmd: Command, platform: &str, ca: bool) {
    let term = guided(cmd, platform, "images.registry.svc:5000/finance")
        .answer("Check prerequisites on preview? [Y/n]", "\n")
        .answer("Mirrors (host=IPv4", "mirror.test=10.96.0.2\n")
        .answer("Mirrors (host=IPv4", "mirror.example.org=192.0.2.2\n");
    let term = if ca {
        term.answer("Public CA bundle for build mirrors", "key.pem\n")
            .answer("Public CA bundle for build mirrors", "mirror.pem\n")
            .answer("Public CA bundle for Core and registry", "controller.pem\n")
    } else {
        term.answer("Public CA bundle for build mirrors", "\n")
            .answer("Public CA bundle for Core and registry", "\n")
    };
    let result = term
        .answer("Have you verified network policy enforcement", "y\n")
        .answer(
            "Prepare the namespace and create Goverun credentials?",
            "n\n",
        )
        .run();
    result.success();
    assert!(result.text.contains("Use dedicated mirror addresses"));
    assert!(
        result
            .text
            .contains("core-tls, wildcard-apps, build-push, build-pull")
    );
    assert!(!dir.join("profile/pki").exists());
    let v: Value = serde_json::from_slice(&fs::read(dir.join("values")).unwrap()).unwrap();
    assert_eq!(v["webIngress"]["perApp"], platform == "3");
    assert_eq!(v["builds"]["ingressPort"], 8443);
    assert_eq!(
        v["builds"]["https"],
        json!([{"host":"mirror.example.org","ip":"192.0.2.2"}])
    );
    assert_eq!(
        v["builds"]["controllerEgress"],
        json!([
            {"namespace":"registry","podLabels":{"app":"registry"},"port":5443},
            {"cidr":"10.96.0.1/32","port":443},{"cidr":"fd00::1/128","port":443},
            {"cidr":"192.0.2.1/32","port":6443},{"cidr":"10.96.0.2/32","port":443},{"cidr":"10.96.0.3/32","port":5000}
        ])
    );
    if ca {
        assert!(
            result
                .text
                .contains("Choose a PEM file containing only public CA certificates.")
        );
    }
}

#[test]
fn routing_preview_keeps_registry_and_api_separate_from_mirrors() {
    for platform in ["2", "3"] {
        let dir = fixture();
        exercise_routes(dir.path(), cli(dir.path(), platform), platform, false)
    }
}

fn program(name: &str) -> PathBuf {
    env::split_paths(&env::var_os("PATH").unwrap())
        .map(|p| p.join(name))
        .find(|p| p.is_absolute() && p.is_file())
        .unwrap()
}

#[test]
#[ignore = "needs Helm, OpenSSL and a build with release image digests"]
fn render_guided_tenants_with_helm() {
    for platform in ["2", "3"] {
        let dir = fixture();
        let root = dir.path();
        let mut cmd = cli(root, platform);
        cmd.env("TEST_HELM", program("helm"));
        fs::remove_file(root.join("openssl")).unwrap();
        std::os::unix::fs::symlink(program("openssl"), root.join("openssl")).unwrap();
        for name in ["mirror", "controller"] {
            let out = Command::new(root.join("openssl"))
                .current_dir(root)
                .args([
                    "req",
                    "-newkey",
                    "ec",
                    "-pkeyopt",
                    "ec_paramgen_curve:P-256",
                    "-x509",
                    "-nodes",
                    "-days",
                    "1",
                    "-subj",
                    &format!("/CN={name}"),
                    "-addext",
                    "basicConstraints=critical,CA:TRUE",
                    "-keyout",
                    "key.pem",
                    "-out",
                    &format!("{name}.pem"),
                ])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        exercise_routes(root, cmd, platform, true);
        let manifest = fs::read_to_string(root.join("preview")).unwrap();
        let lookup = |name: &str| manifest.split("\n---").find(|s| s.contains(name)).unwrap();
        let mirror = lookup("name: build-ca, namespace: preview-builds");
        let controller = lookup("metadata: {name: goverun-builds}");
        let line = |name: &str| {
            fs::read_to_string(root.join(format!("{name}.pem")))
                .unwrap()
                .lines()
                .nth(2)
                .unwrap()
                .to_owned()
        };
        assert!(mirror.contains(&line("mirror")) && !mirror.contains(&line("controller")));
        assert!(controller.contains(&line("controller")) && !controller.contains(&line("mirror")));
        assert!(controller.contains("mirror.example.org"));
        assert!(!manifest.contains("PRIVATE KEY"));
        assert!(manifest.contains("GOVERUN_VERIFY_SOURCE"));
        assert!(manifest.contains(r#"GOVERUN_BUILDS, value: "required""#));
        assert!(manifest.contains(if platform == "3" {
            r#"runtimeClassName: "kata""#
        } else {
            r#"runtimeClassName: "gvisor""#
        }));
        assert_eq!(
            manifest.contains("kind: SecurityContextConstraints"),
            platform == "3"
        );
        assert_eq!(manifest.contains("virtio_fs_extra_args"), platform == "3");
    }
}

#[test]
#[ignore = "uses OpenSSL for disposable tenant certificates"]
fn prepared_namespace_needs_explicit_install_of_unchanged_reviewed_values() {
    for install in [false, true] {
        let dir = fixture();
        let root = dir.path();
        fs::remove_file(root.join("openssl")).unwrap();
        std::os::unix::fs::symlink(program("openssl"), root.join("openssl")).unwrap();
        let config=json!({
            "coreIngress":{"host":"core.example.com","tlsSecret":"core-tls"},
            "webIngress":{"domain":"apps.example.com","tlsSecret":"apps-tls"},
            "delivery":true,"nativeAuthOrigin":"https://core.example.com","nativeAuthSecret":"goverun-enrollment"
        }).to_string();
        fs::write(root.join("tenant.yaml"), &config).unwrap();
        let result = select(cli(root, "2"), "2")
            .answer("Use a Helm values file", "2")
            .answer("Helm values file [tenant.yaml]", "\n")
            .answer("Check prerequisites on preview? [Y/n]", "\n")
            .answer(
                "Prepare the namespace and create Goverun credentials?",
                "yes\n",
            )
            .answer("Check again? [Y/n]", "\n")
            .answer(
                "Install Goverun in preview / preview with Helm?",
                if install { "y\n" } else { "\n" },
            )
            .run();
        let key = fs::read_to_string(root.join("profile/pki/preview/installation-key")).unwrap();
        assert!(!result.text.contains(key.trim()));
        assert!(result.text.contains("core-tls  kubernetes.io/tls"));
        assert_ne!(
            fs::read_to_string(root.join("tenant.yaml")).unwrap(),
            config
        );
        assert_eq!(fs::read_to_string(root.join("values")).unwrap(), config);
        if install {
            result.failed("Helm installation failed");
            assert_eq!(
                fs::read_to_string(root.join("install-values")).unwrap(),
                config
            );
        } else {
            result.success();
            assert!(result.text.contains("Helm did not run"));
            assert!(!root.join("install-values").exists());
        }
    }
}
