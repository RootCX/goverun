"""Offline operator contract. These checks do not contact Kubernetes."""
import json
from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest

ONPREM = Path(__file__).resolve().parents[1]
read_policy = runpy.run_path(ONPREM.parents[1] / "crates/rootcx-cli/assets/onprem.py")["direct_policy"]


def chart(name, enabled):
    values = "localImages=true,connectorImage=connector:qa"
    values += ",coreImage=core:qa" if name == "chart" else ",image=app:qa,appId=travel_ledger,gatewayIP=10.10.1.1"
    if enabled:
        values += ",directApi=true"
    return subprocess.check_output(["helm", "template", "qa", str(ONPREM / name), "--set", values], text=True)


class OperatorPolicy(unittest.TestCase):
    def parse(self, policy):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "policy.json"
            path.write_text(json.dumps(policy))
            return read_policy(path)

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
