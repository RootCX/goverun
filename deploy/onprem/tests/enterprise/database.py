import ipaddress
import json
import os
import secrets
import subprocess
import sys
from pathlib import Path
from profile import Profile, image

from verify import TENANTS

for ns in (*TENANTS, "rootcx-poc-restore"):
    p = Profile(Path(sys.argv[1]), ns)
    if not p.run("get", "namespace", ns, "--ignore-not-found", "-o", "name"):
        p.run("create", "namespace", ns)
        p.run("label", "ns", ns, "pod-security.kubernetes.io/enforce=restricted")
        p.tls()
        p.apply(
            "Secret",
            "database",
            type="kubernetes.io/basic-auth",
            stringData={"username": "rootcx", "password": secrets.token_hex(32)},
        )
        p.apply(
            "Secret",
            "core-keys",
            stringData={"jwt": secrets.token_hex(32), "master": secrets.token_hex(32)},
        )
        p.apply("Secret", "rootcx-pool-users", data={"users": ""})

    def api(*args, client=p):
        return subprocess.check_output(client.base + ["-n", "default", "get", *args], text=True)

    ips = [api("svc", "kubernetes", "-o", "jsonpath={.spec.clusterIP}")]
    for item in json.loads(
        api("endpointslices", "-l", "kubernetes.io/service-name=kubernetes", "-o", "json")
    )["items"]:
        for endpoint in item["endpoints"]:
            ips += endpoint["addresses"]
    vals = {
        "recovery": ns == "rootcx-poc-restore",
        "apiCidrs": [str(ipaddress.ip_network(ip)) for ip in ips],
        "image": image("goverun-pg:16.14").replace("@", ":16.14@"),
        "storage": "1Gi",
    }
    subprocess.run(
        p.h
        + ["upgrade", "--install", "goverun-db", os.environ["GP"] + "/deploy/onprem/chart/charts/goverun-database", "-f", "-"],
        input=json.dumps(vals),
        text=True,
        check=True,
    )
