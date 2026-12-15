"""Offline contracts for the replicated tenant, its recovery and its monitoring."""

import runpy
import subprocess
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

ONPREM = Path(__file__).resolve().parents[1]
recovery = runpy.run_path(ONPREM / "managed_recovery.py")
check_roles = recovery["check_roles"]
metrics = recovery["metrics"]
DIGEST = "@sha256:" + "a" * 64


def render(chart, *settings):
    command = ["helm", "template", "qa", str(ONPREM / chart)]
    for value in settings:
        command.extend(["--set", value])
    return subprocess.run(command, capture_output=True, text=True, check=False)


class Recovery(unittest.TestCase):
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


class Deployment(unittest.TestCase):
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
            "podAntiAffinity",
        ):
            self.assertIn(setting, active.stdout)
        maintenance = render("chart", *args, "maintenance=true")
        self.assertEqual(maintenance.returncode, 0, maintenance.stderr)
        self.assertIn("replicas: 0", maintenance.stdout)
        self.assertNotIn("kind: PodDisruptionBudget", maintenance.stdout)

    def test_database_needs_pinned_image_and_api_hosts(self):
        image = "image=postgres:16.13" + DIGEST
        route = "apiCidrs[0]=10.10.1.1/32"
        for settings in ((image,), ("image=postgres:16.13", route), (image, "apiCidrs[0]=10.0.0.0/8")):
            with self.subTest(args=settings):
                self.assertNotEqual(render("database", *settings).returncode, 0)
        result = render("database", image, route, "recovery=true")
        self.assertEqual(result.returncode, 0, result.stderr)
        for setting in (
            "instances: 3",
            "number: 1",
            "dataDurability: required",
            "failoverQuorum: true",
            'cron.launch_active_jobs: "off"',
        ):
            self.assertIn(setting, result.stdout)

    def test_workload_replica_limits(self):
        args = ["gatewayIP=10.10.1.1", "appId=expenses", "image=app" + DIGEST, "connectorImage=c" + DIGEST]
        self.assertNotEqual(render("workload", *args, "replicas=3").returncode, 0)
        active = render("workload", *args, "replicas=2")
        self.assertEqual(active.returncode, 0, active.stderr)
        self.assertIn("kind: PodDisruptionBudget", active.stdout)
        self.assertIn("podAntiAffinity", active.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
