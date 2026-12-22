"""Offline operator contract. These checks do not contact Kubernetes."""
import base64
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ONPREM = Path(__file__).resolve().parents[1]
read_policy = runpy.run_path(ONPREM.parents[1] / "crates/rootcx-cli/assets/onprem.py")["direct_policy"]


def chart(name, enabled, *overrides):
    values = "localImages=true,connectorImage=connector:qa"
    values += ",coreImage=core:qa" if name == "chart" else ",image=app:qa,appId=travel_ledger,gatewayIP=10.10.1.1"
    if enabled:
        values += ",directApi=true"
    return subprocess.check_output(["helm", "template", "qa", str(ONPREM / name), "--set", values, *overrides], text=True)


class BootstrapCertificates(unittest.TestCase):
    def test_postgres_and_core_use_compatible_certificates(self):
        assets = ONPREM.parents[1] / "crates/rootcx-cli/assets"
        with patch.object(sys, "path", [str(assets), *sys.path]):
            bootstrap = runpy.run_path(ONPREM / "bootstrap.py")
        with tempfile.TemporaryDirectory() as folder:
            # Match the operator bootstrap even when the host OpenSSL inherits a permissive umask.
            previous = os.umask(0o077)
            try:
                ca = bootstrap["authority"](Path(folder) / "workloads", "tenant")
            finally:
                os.umask(previous)
            issued = bootstrap["issue"](ca, "postgres", "postgres.tenant.svc", "serverAuth", False)
            for name in ("ca.crt", "tls.crt"):
                info = subprocess.check_output(
                    ["openssl", "x509", "-noout", "-text"], input=base64.b64decode(issued[name])
                )
                self.assertIn(b"ecdsa-with-SHA256", info)
                self.assertIn(b"prime256v1", info)
            client = bootstrap["issue"](ca, "core-ingress", "core-ingress.workload.invalid", "clientAuth", True)
            archive = subprocess.run(
                ["openssl", "pkcs12", "-info", "-nokeys", "-passin", "pass:"],
                input=base64.b64decode(client["client.p12"]), capture_output=True, check=True
            )
            self.assertNotIn(b"RC2", archive.stderr)
            self.assertIn(b"BEGIN CERTIFICATE", archive.stdout)


class OperatorPolicy(unittest.TestCase):
    def parse(self, policy):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "policy.json"
            path.write_text(json.dumps(policy))
            return read_policy(path)

    def test_numeric_id_orm_projections_are_not_callback_targets(self):
        module = runpy.run_path(ONPREM.parents[1] / "crates/rootcx-cli/assets/onprem.py")
        calls = []
        class Local:
            def sql(self, stmt):
                calls.append(stmt)
        args = (Local(), "tickets", "b" * 64, "127.0.0.1",
                {"issues": (["id","owner_id","title"], ["title"], ["title","owner_id"], False)})
        revision = "00112233-4455-6677-8899-aabbccddeeff"
        module["activate"](*args, {}, {}, revision)
        self.assertIn("pooled.target()) IS NULL", calls[0])
        self.assertNotIn("OR id=(SELECT pooled.target())", calls[0])
        self.assertIn("Unexpected workload role or membership", calls[0])
        self.assertIn("orm_customer_id(text)", calls[0])
        self.assertIn("rootcx_system.delivery_allowed(d.id)", calls[0])
        approval = (ONPREM.parents[1] / "core/src/governance/audit/pooled.sql").read_text().split(
            "CREATE OR REPLACE FUNCTION rootcx_system.delivery_allowed(", 1)[1]
        self.assertIn("$.tables.*.provision", approval)
        self.assertIn("admin:workloads.identities:", approval)
        with self.assertRaises(ValueError):
            module["activate"](*args, {"update":("issues","title")}, {}, revision)
        module["activate"](*args, {}, {})
        self.assertIn("OR id=(SELECT pooled.target())", calls[1])

    def test_scopes_require_review_and_preserve_column_boundaries(self):
        project = runpy.run_path(ONPREM.parents[1] / "crates/rootcx-cli/assets/onprem.py")["projections"]
        fields = [{"name":"id","type":"number","required":True},{"name":"First_Name","type":"text"},
                  {"name":"password","type":"text","sensitive":True},{"name":"customer_id","type":"number","required":True}]
        manifest = {"dataContract":[{"entityName":"customers","fields":fields}]}
        base = {"entity":"customers","select":["id","First_Name"]}
        mapped = dict(base,scope="mapped",owner="id")
        automatic = dict(mapped,provision={"First_Name":"displayName","password":"disabled"})
        self.assertEqual(project(manifest,[automatic],reviewed=True),project(manifest,[mapped],reviewed=True))
        for patch in ({"protectedRead": True},{"provision":"sql"},{"owner":"customer_id"}):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                project(manifest,[dict(automatic,**patch)],reviewed=True)
        for rule in (mapped,automatic,dict(base,scope="shared")):
            with self.assertRaises(ValueError):
                project(manifest,[rule])
            self.assertEqual(project(manifest,[rule],reviewed=True)["customers"][0],base["select"])
            for patch in ({"delete":True},{"update":["First_Name"]},{"select":["password"]}):
                with self.subTest(patch=patch), self.assertRaises(ValueError):
                    project(manifest,[dict(rule,**patch)],reviewed=True)
        private = dict(mapped,owner="customer_id",select=["id","customer_id","First_Name"])
        for patch in ({"update":["customer_id"]},{"insert":["First_Name"]},{"protectedRead":True,"delete":True}):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                project(manifest,[dict(private,**patch)],reviewed=True)
        protected = project(manifest,[dict(private,protectedRead=True)],reviewed=True)
        self.assertEqual(protected["customers"],([],[],[],False))

    def test_only_reviewed_orm_clocks_are_writable(self):
        project = runpy.run_path(ONPREM.parents[1] / "crates/rootcx-cli/assets/onprem.py")["projections"]
        owner = {"name":"owner_id", "type":"number", "required":True}
        created = {"name":"created_at", "type":"timestamp", "required":True}
        updated = dict(created, name="updated_at")
        grant = {"entity":"tickets", "owner":"owner_id", "scope":"mapped",
                 "select":["id","owner_id","created_at","updated_at"],
                 "insert":["owner_id","created_at","updated_at"], "update":["updated_at"]}
        def review(rule, field):
            data = {"dataContract":[{"entityName":"tickets","fields":[owner,created,field]}]}
            return project(data, [rule], reviewed=True)["tickets"]
        self.assertEqual(review(grant,updated)[1:3], (grant["update"],grant["insert"]))
        optional = dict(grant,insert=["owner_id","created_at"])
        self.assertEqual(review(optional,dict(updated,required=False))[2], optional["insert"])
        for patch in ({"default_value":"now()"}, {"type":"text"}, {"sensitive":True}):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                review(grant,dict(updated,**patch))
        for patch in ({"update":["created_at"]}, {"insert":["owner_id","created_at"]}):
            with self.subTest(patch=patch), self.assertRaises(ValueError):
                review(dict(grant,**patch),updated)

    def test_exact_route_with_read_and_invoke(self):
        value = {"POST reports/view": {"permissions": ["tool:describe_app", "app:assistant:invoke"],
                                       "tools": ["describe_app"], "agents": ["assistant"]}}
        self.assertEqual(value, self.parse(value))

    def test_invalid_or_privileged_delegation_fails_closed(self):
        invalid = [{"permissions": [s]} for s in ("*", "admin", "tool:mutate_data",
                   "app:expenses:notes.update.own", "app:expenses:files:write:*")]
        invalid += [{"tools": ["call_action"]}, {"workflows": ["bad-id"]}, {"files":"true"},
                    {"agents": ["app/other"]}, {"tools": "describe_app"}, {"typo": 1}]
        for rule in invalid:
            with self.subTest(rule=rule), self.assertRaises(ValueError):
                self.parse({"POST services": rule})

    def test_no_wildcard_or_ambiguous_route(self):
        for route in ("POST *", "POST /services", "post services", "GET x//y", "GET x?q=y"):
            with self.subTest(route=route), self.assertRaises(ValueError):
                self.parse({route: {"files": True}})

    def test_only_the_app_connector_ignores_the_float_format_hint(self):
        def ignored(config):
            return [line.strip() for line in config.splitlines()
                    if line.strip().startswith("ignore_startup_parameters")]
        self.assertEqual(ignored(chart("workload", False)),
                         ["ignore_startup_parameters = extra_float_digits"])
        self.assertEqual(ignored(chart("chart", False)), [])

    def test_tmp_uses_the_application_storage_budget(self):
        self.assertIn('sizeLimit: "64Mi"', chart("workload", False))
        custom = chart("workload", False, "--set", "resources.application.limits.ephemeral-storage=512Mi")
        self.assertIn('sizeLimit: "512Mi"', custom)

    def test_port_and_credentials_are_opt_in(self):
        for name, markers in [("chart", ("9443", "core-direct", "ROOTCX_DIRECT_API")),
                              ("workload", ("9443", "rx-travel-ledger-direct", "ROOTCX_DIRECT_URL"))]:
            default = chart(name, False)
            enabled = chart(name, True)
            for marker in markers:
                self.assertNotIn(marker, default)
                self.assertIn(marker, enabled)
            if name == "workload":
                self.assertEqual(enabled.count("mountPath: /direct"), 1)
                self.assertNotIn("mountPath: /direct", enabled.split("- name: connector\n", 1)[1])


if __name__ == "__main__":
    unittest.main(verbosity=2)
