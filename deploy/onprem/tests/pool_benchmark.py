"""Vary only the three ORM pools inside the local two-tenant qualification."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import os
from uuid import uuid4

from profile import APPS, IMAGES, ROOT, Profile
import direct_check
import pooled_check


def configure(profile, size):
    deployments = ["deploy/rx-" + a["id"] for a in APPS]
    profile.run("set", "env", *deployments, "--containers=app", f"ROOTCX_DEMO_POOL_SIZE={size}")
    for deployment in deployments:
        profile.run("rollout", "status", deployment, "--timeout=180s")


def counters(profile):
    # Pod-wide TCP listening pressure and the connector's CPU throttling.
    read = """
import json
with open("/proc/net/netstat") as net:
    tcp = dict(zip(next(net).split(),next(net).split()))
with open("/sys/fs/cgroup/cpu.stat") as cpu:
    quota = dict(line.split() for line in cpu)
print(json.dumps({"listen_overflows":int(tcp["ListenOverflows"]),
                  "throttled_periods":int(quota["nr_throttled"])}))
"""
    return {a["id"]:json.loads(profile.run("exec","deploy/rx-"+a["id"],"-c","connector",
                                        "--","python3","-B","-c",read)) for a in APPS}


def benchmark(state, output, sizes):
    if output.exists():
        raise FileExistsError(output)
    primary = Profile(state, pooled_check.TENANTS[0])
    token = state / "benchmark-cohort"
    if not token.exists():
        token.write_text(uuid4().hex[:12])
    cohort = token.read_text().strip()
    report = {
        "revision": os.environ.get("ROOTCX_QUALIFICATION_REVISION") or subprocess.check_output(["git","rev-parse","HEAD"], cwd=ROOT, text=True).strip(),
        "scope": "Local kind, 200 simulated employees on tenant A and 8 control identities on B. One shared pod per ORM. The reference tenant keeps one connection.",
        "timing": "Milliseconds after the synchronized client release. ORM includes acquisition or transaction start. HTTPS starts after commit. Segment 'mixed' covers three waves, one dedicated wave per app otherwise.",
        "images": IMAGES,
        "charts_sha256": {p.name:hashlib.sha256(p.read_bytes()).hexdigest() for p in state.glob("*.tgz")},
        "postgres_max_connections": int(primary.t.sql("SHOW max_connections")),
        "resources": {name: json.loads(primary.run("get", "deployment/"+name, "-o","json"))
                      ["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]
                      for name in ["core","postgres",*["rx-"+a["id"] for a in APPS]]},
        "runs": [],
    }
    for i, size in enumerate(sizes):
        print(f"Run {i+1}, pool {size}", flush=True)
        configure(primary, size)
        before = counters(primary)
        result = pooled_check.verify(state, released=True, benchmark_id=cohort, pool_size=size)
        current = result["tenants"][primary.ns]
        for app, values in counters(primary).items():
            current["apps"][app]["pod_counters"] = {key:value-before[app][key] for key,value in values.items()}
        assert current["stable_application_pods"] == 3 and current["identities"] == current["peak_in_flight"] == 200
        assert current["direct"]["matched_audit_pairs"] == 1200 and current["audit_updates_reconciled"] == 300
        assert all(c["unbound_checks"] > 0 for app in current["apps"].values() for c in app["connections"])
        if report["runs"]:
            for ns,tenant in result["tenants"].items():
                assert tenant["cohort_sha256"] == report["runs"][0]["tenants"][ns]["cohort_sha256"]
        report["runs"].append(result)
        print(f'PASS {size} connections, {current["direct"]["p95_ms"]} ms p95, {current["direct"]["requests_per_second"]} req/s', flush=True)
        (state / f"pool-run-{i+1}.json").write_text(json.dumps(result, indent=2))
    report["services"] = direct_check.verify(state)
    with output.open("x") as dest:
        json.dump(report, dest, indent=2)
        dest.write("\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("state", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--sizes", type=int, nargs="+", choices=range(1,17), default=[1,8,1,8])
    args = parser.parse_args()
    benchmark(args.state, args.output, args.sizes)
