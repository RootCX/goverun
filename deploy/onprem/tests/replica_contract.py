"""Offline contracts for the replicated tenant, its recovery and its monitoring."""

import base64
import io
import json
import runpy
import subprocess
import sys
import unittest
from pathlib import Path
from unittest.mock import Mock, patch
from copy import deepcopy

ONPREM = Path(__file__).resolve().parents[1]
recovery = runpy.run_path(ONPREM / "managed_recovery.py")
operator = runpy.run_path(ONPREM.parents[1] / "crates/rootcx-cli/assets/onprem.py")
check_roles = recovery["check_roles"]
metrics = recovery["metrics"]
DIGEST = "@sha256:" + "a" * 64


def render(chart, *settings):
    command = ["helm", "template", "qa", str(ONPREM / chart)]
    for value in settings:
        command.extend(["--set", value])
    return subprocess.run(command, capture_output=True, text=True, check=False)


class Recovery(unittest.TestCase):
    def test_database_client_role_is_independent_of_the_pod_uid(self):
        operations = runpy.run_path(ONPREM / "recovery.py")["Operations"]
        op = Mock()
        op.kube.return_value = "pg-2"
        for tool in ("psql", "pg_dump", "pg_restore"):
            command = operations.primary(op, tool)
            self.assertIn("pg-2", command)
            self.assertEqual(command[command.index("--") + 1:], [tool, "-U", "postgres", "-d", "rootcx"])

    def test_restore_uses_target_routing_and_preserves_sandbox_requirement(self):
        operations = runpy.run_path(ONPREM / "recovery.py")["Operations"]
        op = Mock(h=["helm"], values=dict(podIdentity="assigned", webIngress={"perApp":True}))
        config = dict(runtimeClassName="old", gatewayIP="192.0.2.2", podIdentity="fixed")
        with patch.object(subprocess, "run") as run:
            with self.assertRaises(ValueError):
                operations.restore_workload(op,"rx-orders",config,"192.0.2.3")
            run.assert_not_called()
            op.values["isolation"] = dict(profile="hardened",runtimeClassName="approved")
            operations.restore_workload(op,"rx-orders",config,"192.0.2.3")
            self.assertIs(run.call_args.kwargs["stdout"], sys.stderr)
            restored = json.loads(run.call_args.kwargs["input"])
        self.assertEqual(restored["runtimeClassName"],"approved")
        self.assertEqual(restored["podIdentity"],"assigned")
        self.assertEqual(restored["gatewayIP"],"192.0.2.3")
        self.assertTrue(restored["webIngress"]["perApp"])

    def test_pending_enrollment_is_excluded_and_cleared_on_restore(self):
        for table in ("rootcx_system.native_invitations", "rootcx_system.native_ceremonies"):
            self.assertIn(table, recovery["VOLATILE"])
            self.assertIn(f"TRUNCATE {table};", recovery["RESET_ENROLLMENT"])
        for table in ("rootcx_system.native_accounts", "rootcx_system.native_passkeys"):
            self.assertNotIn(table, recovery["VOLATILE"])
            self.assertNotIn(table, recovery["RESET_ENROLLMENT"])

    def test_only_active_roles_match_releases(self):
        apps = {"rx-expenses": {"appId": "expenses"}}
        check_roles({"pool_expenses": True, "pool_ledger": False}, apps)
        for roles in (
            {},
            {"pool_expenses": False},
            {"pool_expenses": 1},
            {"pool_expenses": True, "pool_other": True},
            {"pool_expenses": True, "admin": False},
            {"pool_expenses": True, "pool_": False},
        ):
            with self.subTest(roles=roles), self.assertRaises(ValueError):
                check_roles(roles, apps)

    def test_sql_probe_distinguishes_failure_from_zero(self):
        with patch.dict(metrics.__globals__, {"sql": Mock(return_value="30|180|0|0")}):
            self.assertEqual(metrics(None)["sql_probe_success"], 1)
            self.assertEqual(metrics(None)["sql_synchronous_replicas"], 0)
        for response in ("", "30|180", "30|180|2|bad"):
            with patch.dict(metrics.__globals__, {"sql": Mock(return_value=response)}):
                self.assertEqual(metrics(None), {"sql_probe_success": 0})


class Inventory(unittest.TestCase):
    argv = ["operator","--kubeconfig","private","--context","test","--namespace","tenant","inventory"]

    def test_inventory_separates_registrations_and_running_images(self):
        app = {"appId":"shop","status":"installed","version":"1","active":True,"installation":"installed-id",
               "workloadRegistered":False,"revision":"reviewed-id","digest":DIGEST[1:],"reviewed":True,"enabled":False}
        pending = {"appId":"new","id":"pending-id","state":"pending","digest":DIGEST[1:],
                   "reviewed":False,"expiresAt":"2026-01-01T00:00:00Z"}
        agent = {"appId":"assistant","name":"Advisor"}
        db = {"apps":[dict(app,manifest="sensitive")],"pending":[dict(pending,actor="sensitive")],
              "agents":[dict(agent,config="sensitive")],"auth":"sensitive"}
        deployment = {"metadata":{"name":"rx-old","uid":"d","labels":{"rootcx.io/workload":"old"}},
                      "spec":{"replicas":2,"template":{"metadata":{"labels":{"goverun.io/rollout":"next"}},
                         "spec":{"containers":[{"name":"app","image":"shop"+DIGEST,"env":["sensitive"]},
                             {"name":"bad","image":"user:sensitive@registry.invalid/repo"+DIGEST}]}}},
                      "status":{"readyReplicas":1,"updatedReplicas":1,"conditions":[{"message":"sensitive"}]}}
        def owner(kind,uid):
            return [{"kind":kind,"controller":True,"uid":uid}]
        replica = {"metadata":{"name":"rs","uid":"rs-uid","ownerReferences":owner("Deployment","d")}}
        pod = {"metadata":{"name":"rx-old-pod","ownerReferences":owner("ReplicaSet","rs-uid"),
                           "labels":{"goverun.io/rollout":"old"},"annotations":{"token":"sensitive"}},
               "spec":{"containers":[{"args":["sensitive"]}]},
               "status":{"phase":"Running","containerStatuses":[
                   {"name":"app","imageID":"docker-pullable://previous"+DIGEST,"ready":True,"state":{"running":{}}},
                   {"name":"connector","imageID":"sensitive","state":{"waiting":{"message":"sensitive"}}}]}}
        orphan = deepcopy(pod)
        orphan["metadata"].update(name="rx-old-stale",ownerReferences=owner("ReplicaSet","missing"),deletionTimestamp="now")
        failed = deepcopy(pod)
        failed["status"]["phase"] = "Failed"
        responses = [{"spec":{"selector":{}}},db,{"items":[deployment]},{"items":[replica]},{"items":[orphan,pod,failed]}]
        with patch("sys.argv",self.argv), patch("sys.stdout",new_callable=io.StringIO) as stdout, \
                patch("subprocess.check_output",side_effect=map(json.dumps,responses)) as read:
            operator["main"]()
        observed = {"pod":"rx-old-pod","deployment":"rx-old","container":"app","rolloutId":"old",
                    "imageId":"docker-pullable://previous"+DIGEST,"ready":True,"terminating":False}
        self.assertEqual(json.loads(stdout.getvalue()),{
            "namespace":"tenant","apps":[app],"pending":[pending],"agents":[agent],
            "deployments":[{"name":"rx-old","appId":"old","rolloutId":"next","desired":2,"ready":1,"updated":1,
                            "images":[{"name":"app","image":"shop"+DIGEST},{"name":"bad","image":None}]}],
            "running":[observed,dict(observed,pod="rx-old-stale",deployment=None,terminating=True)],
        })
        expected = [("get","svc"),("exec","-i"),("get","deployments.apps"),("get","replicasets.apps"),("get","pods")]
        self.assertEqual([tuple(c.args[0][7:9]) for c in read.call_args_list],expected)
        for call in read.call_args_list:
            self.assertEqual(call.args[0][:7],["kubectl","--kubeconfig","private","--context","test","-n","tenant"])
            self.assertEqual(call.kwargs["stderr"],subprocess.DEVNULL)
        sql = read.call_args_list[1].kwargs["input"]
        self.assertTrue(sql.strip().startswith("BEGIN READ ONLY;"))
        self.assertIn("i.active",sql)
        self.assertIn("r.id=c.revision",sql)
        self.assertNotRegex(sql,r"\*|\b(?:config|manifest|actor|contract|users|agent_messages|password)\b")

    def test_inventory_does_not_expose_queries_or_partial_results_on_failure(self):
        failed = subprocess.CalledProcessError(1,["kubectl","sensitive"],stderr="SELECT sensitive")
        for responses in ([failed],['{"spec":{"selector":{}}}',failed],
                          ['{"spec":{"selector":{}}}','{"apps":[],"pending":[],"agents":[]}',failed]):
            with patch("sys.argv",self.argv), patch("sys.stdout",new_callable=io.StringIO) as stdout, \
                    patch("subprocess.check_output",side_effect=responses), self.assertRaises(SystemExit) as exc:
                operator["main"]()
            self.assertEqual(stdout.getvalue(),"")
            self.assertNotIn("sensitive",str(exc.exception))
            self.assertIn("Cannot read tenant inventory",str(exc.exception))


class Deployment(unittest.TestCase):
    def test_gateway_replaces_only_the_target_password_even_after_a_conflict(self):
        tenant = Mock(k=["kubectl"])
        current = '"pool_shop" "'+"1"*64+'"\n"pool_other" "'+"2"*64+'"\n'
        registry = {"metadata":{"resourceVersion":"123"},"data":{"users":base64.b64encode(current.encode()).decode()}}
        tenant.read.side_effect = [json.dumps(registry),json.dumps(registry),
                                   '{"items":[{"metadata":{"name":"core"}}]}']
        with patch("time.sleep"), patch("subprocess.run",side_effect=[
                Mock(returncode=1),Mock(returncode=0),Mock(returncode=0)]) as run:
            password = operator["Tenant"].credentials(tenant,"pool_shop")
        self.assertRegex(password,r"^[a-f0-9]{64}$")
        self.assertNotEqual(password,"1"*64)
        for call in run.call_args_list[:2]:
            changes = json.loads(call.kwargs["input"])
            self.assertEqual(changes[0],{"op":"test","path":"/metadata/resourceVersion","value":"123"})
            lines = base64.b64decode(changes[1]["value"]).decode().splitlines()
            self.assertEqual(lines,['"pool_other" "'+"2"*64+'"','"pool_shop" "'+password+'"'])
        for call in run.call_args_list:
            self.assertNotIn(password,str(call.args))

    def rollout(self):
        config = {"appId":"shop","rolloutId":"a"*32,"replicas":2,"image":"shop"+DIGEST,"connectorImage":"sql"+DIGEST}
        labels = {"component":"application","execution":"shop-pool","goverun.io/rollout":config["rolloutId"]}
        service = {"spec":{"clusterIP":"10.1.1.1","selector":dict(labels)}}
        deployment = {"metadata":{"generation":4},"spec":{"replicas":2,"template":{"metadata":{"labels":dict(labels)}}},
                      "status":{"observedGeneration":4,"replicas":2,"updatedReplicas":2,"availableReplicas":2,"readyReplicas":2}}
        pods, endpoints = [], []
        for i in ("1","2"):
            ip = "10.1.2."+i
            pods.append({"metadata":{"uid":i,"labels":dict(labels)},
                         "spec":{"containers":[{"name":"app","image":config["image"]},
                                               {"name":"connector","image":config["connectorImage"]}]},
                         "status":{"phase":"Running","conditions":[{"type":"Ready","status":"True"}],"podIPs":[{"ip":ip}]}})
            endpoints.append({"targetRef":{"kind":"Pod","uid":i},"addresses":[ip],"conditions":{"ready":True}})
        slices = [{"addressType":"IPv4","ports":[{"port":8443,"protocol":"TCP"}],"endpoints":endpoints}]
        return config, deployment, service, pods, slices

    def test_rollout_restarts_observation_after_api_loss(self):
        config, deployment, service, pods, slices = self.rollout()
        owner = {"metadata":{"uid":"lock"}}
        tenant = Mock()
        snapshot = [json.dumps(x) for x in (deployment,service,{"items":pods},{"items":slices},owner)]
        # Lose the API just before confirming ownership. Re-read all objects.
        tenant.read.side_effect = snapshot[:-1] + [subprocess.CalledProcessError(1,"kubectl")] + snapshot
        with patch("time.sleep") as wait, patch("sys.stderr",io.StringIO()):
            self.assertEqual(operator["verify_rollout"](tenant,"rx-shop",config,"lock"),"10.1.1.1")
        wait.assert_called_once()
        reads = [call.args[:2] for call in tenant.read.call_args_list]
        self.assertEqual(reads,[("get",kind) for kind in (
            "deployment","service","pods","endpointslices.discovery.k8s.io","configmap")] * 2)

    def test_rollout_refuses_a_lost_lock_or_expired_deadline(self):
        config, deployment, service, pods, slices = self.rollout()
        tenant = Mock()
        for owner in ({"uid":"other"},{"uid":"lock","deletionTimestamp":"now"}):
            tenant.read.side_effect = [json.dumps(x) for x in (
                deployment,service,{"items":pods},{"items":slices},{"metadata":owner})]
            with self.assertRaisesRegex(RuntimeError,"lock changed"):
                operator["verify_rollout"](tenant,"rx-shop",config,"lock")
        tenant.read.side_effect = subprocess.CalledProcessError(1,"kubectl")
        with patch("time.monotonic",side_effect=[0,1,331]), patch("time.sleep"), patch("sys.stderr",io.StringIO()):
            with self.assertRaisesRegex(RuntimeError,"timed out"):
                operator["verify_rollout"](tenant,"rx-shop",config,"lock")

    def test_rollout_must_have_exact_pods_and_ready_endpoints(self):
        config, deployment, service, pods, slices = self.rollout()
        endpoints = slices[0]["endpoints"]
        ready = operator["ready_address"]
        self.assertEqual(ready(config,deployment,service,pods,slices),"10.1.1.1")
        for target,change in [
                (deployment["status"],{"observedGeneration":3}), (deployment["status"],{"updatedReplicas":1}),
                (pods[1]["metadata"],{"deletionTimestamp":"now"}), (pods[1]["metadata"]["labels"],{"goverun.io/rollout":"old"}),
                (pods[1]["status"],{"conditions":[]}), (endpoints[1]["conditions"],{"ready":False}),
                (endpoints[1]["conditions"],{"terminating":True}), (endpoints[0],{"addresses":["10.1.2.2"]}),
                (endpoints[0]["targetRef"],{"uid":"stale"}), (slices[0],{"endpoints":endpoints[:1]})]:
            with self.subTest(change=change), patch.dict(target,change):
                self.assertIsNone(ready(config,deployment,service,pods,slices))
        stale = deepcopy(pods[0])
        stale["metadata"].update(uid="old",deletionTimestamp="now")
        self.assertIsNone(ready(config,deployment,service,pods+[stale],slices))
        with patch.dict(service["spec"],selector={}), self.assertRaises(RuntimeError):
            ready(config,deployment,service,pods,slices)
        with patch.dict(pods[0]["spec"]["containers"][0],image="wrong"), self.assertRaises(RuntimeError):
            ready(config,deployment,service,pods,slices)

    def test_replication_requires_managed_postgres(self):
        args = ["coreImage=core" + DIGEST, "connectorImage=connector" + DIGEST, "replicatedCore=true"]
        failed = render("chart", *args)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("requires the CloudNativePG profile", failed.stderr)
        args.append("cloudNativePG=true")
        active = render("chart", *args)
        self.assertEqual(active.returncode, 0, active.stderr)
        for setting in (
            "GOVERUN_REPLICATED_CORE",
            "replicas: 2",
            "kind: PodDisruptionBudget",
            "sslmode=verify-full",
            "max_db_connections = 50",
            "tcp_user_timeout = 10000",
            "tcp_keepidle = 10",
            "podAntiAffinity",
        ):
            self.assertIn(setting, active.stdout)
        maintenance = render("chart", *args, "maintenance=true")
        self.assertEqual(maintenance.returncode, 0, maintenance.stderr)
        self.assertIn("replicas: 0", maintenance.stdout)
        self.assertNotIn("kind: PodDisruptionBudget", maintenance.stdout)

    def test_autoscaling_reserves_database_capacity_and_yields_to_maintenance(self):
        images = ["coreImage=core" + DIGEST, "connectorImage=connector" + DIGEST]
        settings = [*images, "replicatedCore=true", "cloudNativePG=true",
                    "database.enabled=true", "database.apiCidrs[0]=10.10.1.1/32",
                    "database.maxConnections=322", "autoscaling.enabled=true"]
        active = render("chart", *settings)
        self.assertEqual(active.returncode, 0, active.stderr)
        self.assertNotIn("  replicas:", active.stdout)
        for setting in (
            "apiVersion: autoscaling/v2", "kind: HorizontalPodAutoscaler",
            "type: ContainerResource", "container: core", "minReplicas: 2", "maxReplicas: 3",
            'max_connections: "322"', 'GOVERUN_MIN_PG_CONNECTIONS, value: "322"',
        ):
            self.assertIn(setting, active.stdout)
        maintenance = render("chart", *settings, "maintenance=true")
        self.assertEqual(maintenance.returncode, 0, maintenance.stderr)
        self.assertIn("replicas: 0", maintenance.stdout)
        self.assertNotIn("kind: HorizontalPodAutoscaler", maintenance.stdout)
        for invalid in (
            "database.maxConnections=321", "autoscaling.minReplicas=1",
            "autoscaling.maxReplicas=4", "autoscaling.maxReplicas=1",
            "autoscaling.targetCPUUtilizationPercentage=101", "autoscaling.enabled=maybe",
            "autoscaling.targetCPUUtilizationPercentage=0", "replicatedCore=false",
        ):
            with self.subTest(invalid=invalid):
                self.assertNotEqual(render("chart", *settings, invalid).returncode, 0)

    def test_mcp_limits_and_ingress_timeout(self):
        settings = ["coreImage=core" + DIGEST, "connectorImage=connector" + DIGEST,
                    "mcpSecret=managed", "nativeAuthSecret=auth", "nativeAuthOrigin=https://core.example.com",
                    "ingressPeer.namespaceLabels.name=ingress", "ingressPeer.podLabels.app=router",
                    "coreIngress.host=core.example.com", "coreIngress.className=openshift-default",
                    "coreIngress.tlsSecret=core-tls", "mcpLimits.concurrency=8", "mcpLimits.maxInFlight=256",
                    "mcpLimits.queueTimeoutSeconds=180", "mcpLimits.timeoutSeconds=240"]
        result = render("chart", *settings)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("kind: HorizontalPodAutoscaler", result.stdout)
        self.assertIn("replicas: 1", result.stdout)
        self.assertIn("terminationGracePeriodSeconds: 270", result.stdout)
        self.assertIn('MALLOC_MMAP_THRESHOLD_, value: "1048576"', result.stdout)
        self.assertIn("haproxy.router.openshift.io/timeout: 250s", result.stdout)
        dedicated = render("chart", *settings, "coreIngress.className=openshift-goverun")
        self.assertEqual(dedicated.returncode, 0, dedicated.stderr)
        self.assertIn("haproxy.router.openshift.io/timeout: 250s", dedicated.stdout)
        other = render("chart", *settings, "coreIngress.className=traefik")
        self.assertEqual(other.returncode, 0, other.stderr)
        self.assertNotIn("haproxy.router.openshift.io/timeout", other.stdout)
        value = result.stdout.split("- name: GOVERUN_MCP_LIMITS\n")[1].splitlines()[0]
        self.assertEqual(json.loads(json.loads(value.strip().removeprefix("value: "))),
                         dict(concurrency=8, maxInFlight=256, queueTimeoutSeconds=180, timeoutSeconds=240))
        for invalid in (
            "concurrency=0", "concurrency=129", "maxInFlight=7", "maxInFlight=1025",
            "timeoutSeconds=301", "queueTimeoutSeconds=240", "queueTimeoutSeconds=-1",
            "typo=1", "concurrency=true",
        ):
            with self.subTest(invalid=invalid):
                self.assertNotEqual(render("chart", *settings, "mcpLimits." + invalid).returncode, 0)

    def test_single_release_includes_only_the_selected_database(self):
        images = ["coreImage=core" + DIGEST, "connectorImage=connector" + DIGEST]
        base = render("chart", *images)
        self.assertEqual(base.returncode, 0, base.stderr)
        self.assertIn("name: postgres-data", base.stdout)
        self.assertNotIn("kind: Cluster\n", base.stdout)
        profile = ["database.enabled=true", "database.apiCidrs[0]=10.10.1.1/32"]
        self.assertNotEqual(render("chart", *images, *profile).returncode, 0)
        replicated = render("chart", *images, *profile, "cloudNativePG=true", "replicatedCore=true")
        self.assertEqual(replicated.returncode, 0, replicated.stderr)
        self.assertEqual(replicated.stdout.count("kind: Cluster\n"), 1)
        self.assertIn("instances: 3", replicated.stdout)
        self.assertIn("name: wait-for-postgres", replicated.stdout)
        self.assertNotIn("name: postgres-data", replicated.stdout)

    def test_core_ingress_requires_authentication_and_a_separate_origin(self):
        settings = ["coreImage=core" + DIGEST, "connectorImage=connector" + DIGEST,
                    "ingressPeer.namespaceLabels.name=ingress", "ingressPeer.podLabels.app=traefik",
                    "coreIngress.host=core.example.com", "coreIngress.className=traefik",
                    "coreIngress.tlsSecret=core-tls"]
        self.assertNotEqual(render("chart", *settings).returncode, 0)
        settings += ["nativeAuthSecret=goverun-enrollment", "nativeAuthOrigin=https://core.example.com"]
        active = render("chart", *settings)
        self.assertEqual(active.returncode, 0, active.stderr)
        self.assertIn("name: goverun-core", active.stdout)
        self.assertIn("port: {name: http}", active.stdout)
        self.assertNotEqual(render("chart", *settings, "coreIngress.host=other.example.com").returncode, 0)
        collision = render("chart", *settings, "webIngress.domain=example.com", "webIngress.tlsSecret=wildcard",
                           "webIngress.className=traefik", "webIngress.namespaceLabels.name=ingress",
                           "webIngress.podLabels.app=traefik")
        self.assertNotEqual(collision.returncode, 0)
        self.assertIn("outside the app domain", collision.stderr)

    def test_database_needs_pinned_image_and_api_hosts(self):
        image = "image=postgres:16.13" + DIGEST
        route = "apiCidrs[0]=10.10.1.1/32"
        for settings in ((image,), ("image=postgres:16.13", route), (image, "apiCidrs[0]=10.0.0.0/8")):
            with self.subTest(args=settings):
                self.assertNotEqual(render("chart/charts/goverun-database", *settings).returncode, 0)
        result = render("chart/charts/goverun-database", image, route, "recovery=true")
        self.assertEqual(result.returncode, 0, result.stderr)
        for setting in (
            "instances: 3",
            "number: 1",
            "dataDurability: required",
            "failoverQuorum: true",
            'cron.launch_active_jobs: "off"',
        ):
            self.assertIn(setting, result.stdout)

    def test_ingress_requires_two_nonempty_label_selectors(self):
        for key in ("namespaceLabels", "podLabels"):
            other = "podLabels" if key == "namespaceLabels" else "namespaceLabels"
            result = render("chart", "ingressPeer."+other+".name=router")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("ingress "+key.removesuffix("Labels")+" labels required", result.stderr)

    def test_workload_replica_limits(self):
        args = ["gatewayIP=10.10.1.1", "appId=expenses", "image=app" + DIGEST, "connectorImage=c" + DIGEST]
        for value in ("0", "1.9", "true", "-1", "3"):
            with self.subTest(replicas=value):
                self.assertNotEqual(render("workload", *args, "replicas="+value).returncode, 0)
        rollout = "b"*32
        active = render("workload", *args, "replicas=2", "rolloutId="+rollout)
        self.assertEqual(active.returncode, 0, active.stderr)
        self.assertIn("kind: PodDisruptionBudget", active.stdout)
        self.assertIn("podAntiAffinity", active.stdout)
        self.assertIn("tcp_user_timeout = 10000", active.stdout)
        self.assertIn("tcp_keepidle = 10", active.stdout)
        self.assertEqual(active.stdout.count('goverun.io/rollout: "' + rollout + '"'),2)
        self.assertNotEqual(render("workload", *args, "rolloutId=bad").returncode,0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
