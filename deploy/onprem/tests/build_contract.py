"""Offline regression checks for build admission and the Helm trust boundary."""
import base64
import hashlib
import io
import json
from pathlib import Path
import runpy
import subprocess
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch
from uuid import UUID

ROOT = Path(__file__).resolve().parents[1]
worker = runpy.run_path(ROOT / "builder/worker.py")
operator = runpy.run_path(ROOT.parents[1] / "crates/rootcx-cli/assets/onprem.py")
recovery = runpy.run_path(ROOT / "managed_recovery.py")
PIN = "@sha256:" + "a" * 64
FILE = ["Dockerfile", False, base64.b64encode(b"FROM scratch").decode()]


def source(*files, expected=None):
    data = json.dumps({"commit":"c"*40, "files":files}).encode()
    return worker["archive"](data, expected or hashlib.sha256(data).hexdigest())


class Build(unittest.TestCase):
    def test_sandbox_probe_uses_the_real_build_path_without_any_credentials(self):
        check = worker["check_sandbox"]
        action, verify = Mock(), Mock()
        with patch.object(Path, "read_text", return_value="job"), \
             patch.dict(check.__globals__, build=action, check_probe_image=verify):
            check(["kubectl"])
            k, job, data, output = action.call_args.args
            self.assertEqual((k, job), (["kubectl"], "job"))
            self.assertEqual(action.call_args.kwargs, {"probe": True})
            self.assertFalse(output.parent.exists())
            verify.assert_called_once_with(output)
            with tarfile.open(fileobj=io.BytesIO(data)) as tar:
                self.assertEqual(tar.getnames(), ["Dockerfile"])
                dockerfile = tar.extractfile("Dockerfile").read()
                self.assertTrue(dockerfile.startswith(b"FROM scratch\n"))
                self.assertIn(b"COPY --chown=1001:1001 Dockerfile /marker\nUSER 1001:1001\n", dockerfile)
                self.assertIn(b'RUN --mount=type=bind,target=/check ["/check/probe", "--version"]', dockerfile)

    def test_sandbox_requires_exported_uid_and_gid_before_claiming_work(self):
        main = worker["main"]
        def build(k, template, data, image, *, probe):
            self.assertTrue(probe)
            image.write_bytes(b"probe")

        def export(args, **opts):
            self.assertEqual(args, ["crane", "export", "-", "-"])
            self.assertEqual(opts["stdin"].read(), b"probe")
            with tarfile.open(fileobj=opts["stdout"], mode="w") as archive:
                marker = tarfile.TarInfo("marker")
                marker.uid, marker.gid = owner
                archive.addfile(marker)

        for owner in [(1001, 1001), (0, 1001), (1001, 0)]:
            claim = Mock(side_effect=StopIteration)
            with self.subTest(owner=owner), \
                 patch.dict(main.__globals__, bound_output=Mock(), build=build, exchange=claim), \
                 patch.object(Path, "read_text", side_effect=["finance-builds", "registry/team", "job"]), \
                 patch.object(Path, "glob", return_value=[]), patch.object(Path, "unlink"), \
                 patch.object(subprocess, "check_output", return_value=PIN[1:]), \
                 patch.object(subprocess, "run", side_effect=export):
                if owner == (1001, 1001):
                    with self.assertRaises(StopIteration):
                        main()
                    claim.assert_called_once_with("claim")
                else:
                    with self.assertRaisesRegex(ValueError, "preserve file ownership"):
                        main()
                    claim.assert_not_called()

    def test_failed_buildkit_startup_does_not_log_untrusted_output(self):
        check = worker["check_sandbox"]
        failed = subprocess.CalledProcessError(1, ["kubectl", "untrusted"])
        with patch.object(Path, "read_text", return_value="job"), \
             patch.dict(check.__globals__, build=Mock(side_effect=failed)), \
             self.assertRaisesRegex(RuntimeError, "newuidmap") as error:
            check(["kubectl"])
        self.assertNotIn("untrusted", str(error.exception))

    def test_context_upload_and_image_download_use_separate_streams(self):
        def run(args, **kwargs):
            if "exec" in args and "-i" not in args:
                kwargs["stdout"].write(b"image")

        with tempfile.TemporaryDirectory() as directory, \
             patch.object(subprocess, "check_output", side_effect=["job.batch/goverun-build-a", "pod/goverun-build-a-b"]), \
             patch.object(subprocess, "run", side_effect=run) as commands:
            path = Path(directory) / "output.tar"
            worker["build"](["kubectl"], "job", b"context", path)
            self.assertEqual(path.read_bytes(), b"image")
            upload, download = [call for call in commands.call_args_list if "exec" in call.args[0]]
            self.assertIn("-i", upload.args[0])
            self.assertEqual(upload.kwargs["input"], b"context")
            self.assertEqual(upload.kwargs["stdout"], subprocess.DEVNULL)
            self.assertNotIn("-i", download.args[0])
            self.assertEqual(download.kwargs["stdin"], subprocess.DEVNULL)
            self.assertEqual(download.kwargs["stderr"], subprocess.DEVNULL)

    def test_failed_probe_cannot_claim_a_request(self):
        main = worker["main"]
        exchange = Mock(side_effect=AssertionError("unexpected claim"))
        with patch.object(Path, "read_text", side_effect=["finance-builds", "registry.example.com/apps", "job"]), \
             patch.object(Path, "glob", return_value=[]), patch.object(Path, "unlink"), \
             patch.dict(main.__globals__, bound_output=Mock(), build=Mock(), exchange=exchange), \
             patch.object(subprocess, "check_output", return_value="invalid"):
            with self.assertRaisesRegex(ValueError, "invalid candidate digest"):
                main()
            exchange.assert_not_called()

    def test_only_regular_files_and_normalized_modes(self):
        data = source(FILE, ["src/run", True, "AAH/"])
        with tarfile.open(fileobj=io.BytesIO(data)) as tar:
            self.assertEqual(tar.getnames(), ["Dockerfile","src/run"])
            self.assertEqual(tar.getmember("src/run").mode, 0o755)
            self.assertTrue(all(f.isfile() for f in tar))
            self.assertEqual(tar.extractfile("src/run").read(), b"\x00\x01\xff")

    def test_reject_unsafe_paths_and_duplicates(self):
        for path in ["", "/", "../target", "/etc", "./a", "foo//bar", ".git/config",
                     "a/../b", "foo\nbar", "a\\b", ".goverun/local", "Dockerfile"]:
            with self.subTest(path=path), self.assertRaises(ValueError):
                source(FILE,[path,False,""])

    def test_reject_mismatch_and_malformed_source(self):
        with self.assertRaises(ValueError):
            source(FILE, expected="0"*64)
        for files in [[], [["other",False,""]], [FILE,["x",False,"!"]], [FILE,["x","True",""]]]:
            with self.assertRaises(ValueError):
                source(*files)

    def test_source_data_is_not_restored(self):
        self.assertIn("rootcx_system.build_inputs", recovery["VOLATILE"])
        self.assertIn("TRUNCATE rootcx_system.build_inputs", recovery["RESET_BUILDS"])
        self.assertIn("SET state='expired'", recovery["RESET_BUILDS"])

    def test_claim_requires_same_build_actor_app_request_and_digest(self):
        class Tenant:
            def sql(self, stmt):
                self.stmt = stmt
        tenant = Tenant()
        operator["claim"](tenant, "portal", "registry.example.com/apps/portal"+PIN, deployment="f"*32, require_build=True)
        for field in ("b.id=d.build_id","b.actor=d.actor","b.request_id=d.request_id",
                      "b.app_id=d.app_id","b.digest=d.digest","b.state='ready'"):
            self.assertIn(field, tenant.stmt)


    def test_wait_for_job_completion_and_clean_up_on_failure(self):
        for fail in (True, False):
            commands = []
            def run(args, **opts):
                commands.append(args[1:3])
                if args[1] == "exec":
                    self.assertNotIn("/tmp/src/probe", args[-1])
                    if "-i" not in args:
                        opts["stdout"].write(b"image")
                if fail and "--for=condition=complete" in args:
                    raise subprocess.CalledProcessError(1, args)

            with self.subTest(fail=fail), tempfile.TemporaryDirectory() as work, \
                 patch.object(subprocess, "check_output", side_effect=[
                     "job.batch/goverun-build-a", "pod/goverun-build-a-b"]), \
                 patch.object(subprocess, "run", side_effect=run):
                args = (["kubectl"], "job", b"archive", Path(work)/"image.tar")
                if fail:
                    with self.assertRaises(subprocess.CalledProcessError):
                        worker["build"](*args)
                else:
                    worker["build"](*args)
                self.assertEqual(commands[-2:], [["wait","--for=condition=complete"],
                                                  ["delete","job.batch/goverun-build-a"]])

    def test_publication_requires_live_authorization_and_registry_receipt(self):
        uid = UUID(int=1)
        for states in (["discard"], ["publish","published"]):
            with self.subTest(states=states):
                release = worker["release"]
                directory, slots = Mock(name="/tmp"), Mock()
                directory.name = "/tmp"
                exchange = Mock(side_effect=states)
                publish = Mock(return_value=PIN[1:])
                with patch.dict(release.__globals__, exchange=exchange, publish=publish, slots=slots):
                    release(uid, "registry/team/app", PIN[1:], directory)
                self.assertEqual(publish.call_count, len(states)-1)
                self.assertEqual([c.args[1] for c in exchange.call_args_list],
                                 [dict(digest=PIN[1:],published=i>0) for i in range(len(states))])
                directory.cleanup.assert_called_once()
                slots.release.assert_called_once()

    def test_http_agent_pin_belongs_to_the_current_rollout(self):
        uid = UUID(int=1)
        for request, expected in ((uid, f"'{uid}'::uuid"), (None, "NULL::uuid")):
            with self.subTest(request=request):
                tenant = Mock()
                operator["activate"](tenant, "travel_agent", None, "192.0.2.1", {}, {}, None,
                                     request_id=request)
                sql = " ".join(tenant.sql.call_args.args[0].split())
                self.assertIn("INSERT INTO pooled.workloads(installation,address,deployment_id) "
                              f"SELECT id,'192.0.2.1'::inet,{expected}", sql)

    def test_http_and_sql_open_in_the_final_approval_transaction(self):
        class Tenant:
            def sql(self, stmt):
                self.stmt = stmt
                return "1"
        projection = {"tasks": (["id"], [], [], False)}
        request_id = UUID(int=1)
        for grants, revision in (({}, None), (projection, None), (projection, request_id)):
            tenant = Tenant()
            operator["activate"](tenant, "portal", "password", "192.0.2.1", grants, {}, None,
                                 revision=revision, request_id=request_id)
            sql = tenant.stmt
            self.assertLess(sql.index("INSERT INTO pooled.workloads"), sql.index("delivery_allowed"))
            self.assertLess(sql.index("delivery_allowed"), sql.index("COMMIT"))
            self.assertIn(str(request_id), sql)
            self.assertIn("b.published_at IS NOT NULL", sql)


class Chart(unittest.TestCase):
    def render(self, *, isolation=None, version="1.31.0", local=False, settings=None, **overrides):
        builds = dict(enabled=True, repositoryPrefix="registry.example.com/team", workerImage="worker"+PIN,
                      runtimeClassName="sandbox", pushSecret="writer", controllerEgress=[
                          dict(cidr="192.0.2.1/32",port=443)])
        builds.update(overrides)
        values = dict(builds=builds, delivery=True, coreImage="core"+PIN, connectorImage="connector"+PIN,
            nativeAuthOrigin="https://core.example.com",nativeAuthSecret="enroll",
            ingressPeer=dict(namespaceLabels=dict(name="edge"),podLabels=dict(component="edge")),
            coreIngress=dict(host="core.example.com",className="traefik",tlsSecret="tls"))
        values["localImages"]=local
        values.update(settings or {})
        if isolation is not None:
            values["isolation"]=isolation
        return subprocess.run(["helm","template","tenant",str(ROOT/"chart"),"--kube-version",version,"-n","finance","-f","-"],
                              input=json.dumps(values), text=True, capture_output=True)

    def test_dedicated_job_namespace_and_no_controller_credentials_in_job(self):
        result = self.render()
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn("namespace: finance-builds",result.stdout)
        self.assertIn('GOVERUN_BUILDS, value: "required"',result.stdout)
        job = result.stdout.split("  job: |",1)[1].split("\n---",1)[0]
        for marker in ["automountServiceAccountToken: false","activeDeadlineSeconds:",'runtimeClassName: "sandbox"',
                       "backoffLimit: 0","runAsNonRoot: true","ttlSecondsAfterFinished:"]:
            self.assertIn(marker,job)
        for marker in ["hostPath:", "privileged: true", "secretName:", "secretKeyRef:", "docker.sock", "hostNetwork:"]:
            self.assertNotIn(marker,job)

    def test_reject_unsafe_settings(self):
        for options in [dict(runtimeClassName=""),dict(controllerEgress=[]),dict(pushSecret=""),
                        dict(controllerEgress=[dict(cidr="0.0.0.0/0",port=443)]),
                        dict(repositoryPrefix="https://evil.example.com"), dict(allowExternalImages="false")]:
            with self.subTest(options=options):
                self.assertNotEqual(self.render(**options).returncode,0)

    def test_controller_registry_peer_requires_namespace_labels_and_port(self):
        peer = dict(namespace="registry", podLabels={"app": "store"}, port=5000)
        result = self.render(controllerEgress=[peer])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('kubernetes.io/metadata.name: "registry"', result.stdout)
        self.assertIn('podSelector: {matchLabels: {"app":"store"}}', result.stdout)
        for override in (dict(namespace=""), dict(podLabels={}), dict(port=0),
                         dict(podLabels="*"), dict(cidr="192.0.2.1/32")):
            with self.subTest(override=override):
                self.assertNotEqual(self.render(controllerEgress=[{**peer, **override}]).returncode, 0)

    def test_kata_keeps_build_layers_in_the_vm_and_allows_unchanged_pod_cleanup(self):
        result = self.render(openShiftSandbox=True, runtimeClassName="kata")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("emptyDir: {medium: Memory, sizeLimit: 1Gi}", result.stdout)
        self.assertIn("request.operation == 'UPDATE' && has(oldObject.metadata.deletionTimestamp)", result.stdout)
        self.assertIn("oldObject.spec == object.spec", result.stdout)
        self.assertIn("Only the pinned BuildKit image", result.stdout)
        self.assertIn("emptyDir: {sizeLimit: 6Gi}", self.render().stdout)

    def test_profiles_require_admission_without_a_local_bypass(self):
        for options in (dict(isolation=dict(profile="permissive")),
                        dict(isolation=dict(profile="hardened")),
                        dict(isolation=dict(profile="hardened",runtimeClassName="INVALID")),
                        dict(runtimeClassName="",local=True), dict(version="1.29.2"),
                        dict(allowExternalImages=True,requireSourceApproval=True)):
            with self.subTest(options=options):
                self.assertNotEqual(self.render(**options).returncode,0)
        standard = self.render()
        self.assertEqual(standard.returncode,0,standard.stderr)
        self.assertEqual(standard.stdout.count("kind: ValidatingAdmissionPolicyBinding"),1)
        self.assertNotIn("approved apps sandbox",standard.stdout)
        for runtime in ("", "build-vm"):
            result=self.render(isolation=dict(profile="hardened",runtimeClassName="app-vm"),
                               runtimeClassName=runtime,requireSourceApproval=True)
            self.assertEqual(result.returncode,0,result.stderr)
            for marker in ["approved apps sandbox", "approved builds sandbox", "failurePolicy: Fail",
                           "validationActions: [Deny]", "GOVERUN_VERIFY_SOURCE",
                           "runtimeClassName == 'app-vm'", 'runtimeClassName: "'+(runtime or "app-vm")+'"']:
                self.assertIn(marker,result.stdout)
            self.assertEqual(result.stdout.count("kind: ValidatingAdmissionPolicyBinding"),2)

    def test_tenant_delegates_identity_without_granting_build_rights(self):
        dns = dict(namespace="openshift-dns", podLabels={"dns.operator.openshift.io/daemonset-dns":"default"}, port=5353)
        web = dict(domain="apps.example.com", perApp=True, tlsSecret="web", className="openshift-default",
                   namespaceLabels={"name":"ingress"}, podLabels={"router":"default"})
        settings = {"components":"tenant", "podIdentity":"assigned", "webIngress":web, "global":{"dns":dns}}
        tenant = self.render(settings=settings, runtimeClassName="", requireSourceApproval=True)
        self.assertEqual(tenant.returncode, 0, tenant.stderr)
        for marker in ("runAsUser:", "fsGroup:", "goverun-builder", "finance-builds", "kube-dns",
                       "goverun-apps", "SETUID", "Unconfined", "kind: RoleBinding"):
            self.assertNotIn(marker, tenant.stdout)
        for marker in ("openshift-dns", "port: 5353", "GOVERUN_VERIFY_SOURCE", 'GOVERUN_BUILDS, value: "required"',
                       "GOVERUN_BUILD_WORKER_SHA256", "goverun-core", "runAsNonRoot: true", "RuntimeDefault"):
            self.assertIn(marker, tenant.stdout)
        self.assertEqual(tenant.stdout.count("kind: Deployment"), 2)
        hardened = self.render(settings=settings, isolation=dict(profile="hardened",runtimeClassName="apps"))
        self.assertEqual(hardened.returncode, 0, hardened.stderr)
        self.assertIn("approved apps sandbox", hardened.stdout)
        self.assertNotIn("approved builds sandbox", hardened.stdout)

        app = dict(image="app"+PIN, connectorImage="connector"+PIN, gatewayIP="192.0.2.1",
                   appId="travel_claims", webIngress=web, podIdentity="assigned")
        output = subprocess.check_output(["helm","template","app",str(ROOT/"workload"),"-f","-"],
                                         text=True,input=json.dumps(app))
        for marker in ("fsGroup:", "runAsUser:", "privileged: true", "Unconfined"):
            self.assertNotIn(marker, output)
        for marker in ("runAsNonRoot: true", "allowPrivilegeEscalation: false", "readOnlyRootFilesystem: true",
                       "automountServiceAccountToken: false", "RuntimeDefault"):
            self.assertIn(marker, output)
        ingress = output.split("kind: Ingress\n")[1]
        self.assertIn("travel-claims.apps.example.com", ingress)
        self.assertIn("name: core", ingress)
        self.assertIn("port: {name: web}", ingress)
        self.assertNotIn("name: rx-travel-claims", ingress.split("backend:")[1])

    def test_standalone_builder_only_has_build_resources(self):
        settings = dict(components="builder", delivery=False, coreIngress=dict(host="core.example.com"))
        pool = self.render(settings=settings)
        self.assertEqual(pool.returncode, 0, pool.stderr)
        self.assertEqual(pool.stdout.count("kind: Deployment"), 1)
        for marker in ("kind: Ingress", "kind: PersistentVolumeClaim", "core-keys", "name: database",
                       "kind: Service\n", "name: postgres", "name: core\n"):
            self.assertNotIn(marker, pool.stdout)
        for marker in ("goverun-builder", "namespace: finance-builds", "approved builds sandbox",
                       "automountServiceAccountToken: false", "core.example.com"):
            self.assertIn(marker, pool.stdout)

    def test_openshift_inherits_kata_without_sharing_build_permissions(self):
        config = dict(settings={"podIdentity":"assigned"}, openShiftSandbox=True,
                      isolation=dict(profile="hardened",runtimeClassName="kata"))
        inherited = self.render(runtimeClassName="", **config)
        self.assertEqual(inherited.returncode, 0, inherited.stderr)
        self.assertIn('runtimeClassName: "kata"', inherited.stdout)
        self.assertEqual(inherited.stdout.count("object.spec.runtimeClassName == 'kata'"), 2)
        self.assertEqual(inherited.stdout.count("io.katacontainers.config."), 2)
        self.assertEqual(inherited.stdout.count("kind: SecurityContextConstraints"), 1)
        self.assertNotIn("--xattr", inherited.stdout)
        self.assertNotEqual(self.render(runtimeClassName="runc", **config).returncode, 0)
        config["isolation"]["runtimeClassName"] = "runc"
        self.assertNotEqual(self.render(runtimeClassName="", **config).returncode, 0)

    def test_kata_file_capabilities_require_an_explicit_sandbox_profile(self):
        config = dict(settings={"podIdentity": "assigned"}, runtimeClassName="kata",
                      isolation=dict(profile="hardened", runtimeClassName="kata"),
                      openShiftSandbox=True, kataFileCapabilities=True, requireSourceApproval=True)
        for override in (dict(kataFileCapabilities="true"), dict(kataFileCapabilities="false"),
                         dict(openShiftSandbox=False), dict(runtimeClassName="runc"),
                         dict(isolation=dict(profile="standard")),
                         dict(isolation=dict(profile="hardened", runtimeClassName="other")),
                         dict(requireSourceApproval=False), dict(local=True), dict(enabled=False),
                         dict(settings={"components": "tenant", "podIdentity": "assigned"})):
            with self.subTest(override=override):
                self.assertNotEqual(self.render(**(config | override)).returncode, 0)

    def test_standalone_kata_builder_leaves_approval_to_the_tenant(self):
        settings = dict(components="builder", delivery=False, podIdentity="assigned",
                        coreIngress=dict(host="core.example.com"))
        result = self.render(settings=settings, runtimeClassName="kata", openShiftSandbox=True,
                             kataFileCapabilities=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.count("--xattrmap="), 3)
        self.assertNotIn("approved apps sandbox", result.stdout)

    def test_kata_file_capabilities_pin_the_same_filter_on_jobs_and_admission_only(self):
        opts = dict(settings={"podIdentity": "assigned"}, runtimeClassName="", openShiftSandbox=True,
                    isolation=dict(profile="hardened", runtimeClassName="kata"), requireSourceApproval=True)
        result = self.render(**opts, kataFileCapabilities=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        key = "io.katacontainers.config.hypervisor.virtio_fs_extra_args"
        args = '["--xattr","--xattrmap=:ok:all:security.capability:security.capability: :bad:all:::","--modcaps=-setfcap"]'
        job = result.stdout.split("  job: |", 1)[1].split("\n---", 1)[0]
        policies = [doc for doc in result.stdout.split("\n---") if "kind: ValidatingAdmissionPolicy\n" in doc]
        apps = next(doc for doc in policies if "name: goverun-finance-apps}" in doc)
        builds = next(doc for doc in policies if "name: goverun-finance-builds}" in doc)
        self.assertEqual(result.stdout.count(args), 3)
        self.assertIn(f"{key}: '{args}'", job)
        platform = next(doc for doc in policies if "name: gv-kata-platform}" in doc)
        submission = next(doc for doc in policies if "name: gv-build-submission}" in doc)
        self.assertIn("request.namespace == 'finance-builds'", platform)
        self.assertIn("pods/ephemeralcontainers", platform)
        self.assertIn("system:serviceaccount:kube-system:job-controller", platform)
        self.assertIn("oldObject.metadata.annotations", platform)
        self.assertIn("system:serviceaccount:finance:goverun-builder", submission)
        self.assertIn(f"object.spec.template.metadata.annotations['{key}'] == '{args}'", submission)
        for policy in (builds, submission):
            self.assertIn("readOnlyRootFilesystem", policy)
            self.assertIn("v.emptyDir.medium == 'Memory'", policy)
        self.assertIn("readOnlyRootFilesystem: true", job)
        self.assertEqual(job.count("emptyDir: {medium: Memory"), 3)
        self.assertIn(f"object.metadata.annotations['{key}'] == '{args}'", platform)
        self.assertIn(f"|| k == '{key}'", platform)
        self.assertIn("Only the platform team can configure Kata", apps)
        self.assertNotIn(key, apps)
        default = self.render(**opts)
        disabled = self.render(**opts, kataFileCapabilities=False)
        self.assertEqual(default.returncode, 0, default.stderr)
        self.assertEqual(disabled.stdout, default.stdout)
        self.assertNotIn(key, disabled.stdout)
        self.assertNotIn("gv-kata-platform", disabled.stdout)
        self.assertNotIn("gv-build-submission", disabled.stdout)
        self.assertNotEqual(result.stdout.split("goverun.io/build-config: ")[1].splitlines()[0],
                            disabled.stdout.split("goverun.io/build-config: ")[1].splitlines()[0])

    def test_openshift_uses_only_the_dedicated_sandbox_account(self):
        settings = {"podIdentity": "assigned"}
        result = self.render(settings=settings, runtimeClassName="kata", openShiftSandbox=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        text = result.stdout
        self.assertEqual(text.count("kind: SecurityContextConstraints"), 1)
        for marker in ("allowPrivilegedContainer: false", "allowHostDirVolumePlugin: false",
                       "allowedCapabilities: [SETUID, SETGID]", "requiredDropCapabilities: [ALL]",
                       "volumes: [emptyDir, configMap]", "serviceAccountName: goverun-build\n",
                       "name: goverun-build, namespace: finance-builds", "verbs: [use]",
                       "openshift.io/required-scc: goverun-finance-builds",
                       "resourceNames: [goverun-finance-builds]",
                       "object.spec.serviceAccountName == 'goverun-build'",
                       "object.spec.runtimeClassName == 'kata'", "c.image =="):
            self.assertIn(marker, text)
        self.assertNotIn("kind: ClusterRoleBinding", text)
        self.assertNotIn("appArmorProfile:", text)
        self.assertNotIn("security.openshift.io", self.render().stdout)
        for overrides in (dict(runtimeClassName=""), dict(runtimeClassName="runc"),
                          dict(runtimeClassName="kata", local=True),
                          dict(runtimeClassName="kata", settings=dict(components="tenant"))):
            with self.subTest(overrides=overrides):
                self.assertNotEqual(self.render(openShiftSandbox=True, **overrides).returncode, 0)
        self.assertNotEqual(self.render(openShiftSandbox="false").returncode, 0)

    def test_incomplete_platform_settings_fail_closed(self):
        for settings, options in [
            (dict(components="unsupported"), {}),
            (dict(components="builder",delivery=False), dict(runtimeClassName="")),
            (dict(components="builder",delivery=False,coreIngress=dict(host="bad/path")), {}),
            (dict(components="builder", delivery=False, cloudNativePG=True), {}),
            (dict(components="builder", delivery=False), dict(requireSourceApproval=True)),
            (dict(components="builder", delivery=False), dict(allowExternalImages=True)),
            (dict(components="tenant",delivery=False), {}),
            (dict(components="tenant"), dict(enabled=False)),
            (dict(podIdentity="root"), {}),
            ({"global":{"dns":{"port":0}}}, {}),
        ]:
            with self.subTest(settings=settings,options=options):
                self.assertNotEqual(self.render(settings=settings,**options).returncode, 0)

    def test_builds_disabled_preserve_previous_delivery(self):
        result = self.render(enabled=False)
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertNotIn("goverun-builder",result.stdout)
        self.assertNotIn("GOVERUN_BUILDS",result.stdout)
        self.assertIn("GOVERUN_DELIVERY",result.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
