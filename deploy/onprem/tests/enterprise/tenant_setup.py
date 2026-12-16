import json
import subprocess
import sys
from pathlib import Path
from profile import CONNECTOR, CORE_IMAGE, Profile

from verify import TENANTS

for ns in TENANTS:
    p = Profile(Path(sys.argv[1]), ns)
    domain = ns[-1] + ".apps.test"
    if not p.run("get", "secret", "wildcard", "--ignore-not-found", "-o", "name"):
        p.cert("web-cert", "*." + domain, ["*." + domain], "serverAuth")
        p.apply(
            "Secret",
            "wildcard",
            type="kubernetes.io/tls",
            stringData={k: (p.private / ("web-cert." + k[4:])).read_text() for k in ("tls.crt", "tls.key")},
        )
    vals = {
        "replicatedCore": True,
        "coreImage": CORE_IMAGE,
        "connectorImage": CONNECTOR,
        "cloudNativePG": True,
        "directApi": True,
        "delivery": True,
        "coreStorage": "1Gi",
        "webIngress": {
            "className": "traefik",
            "domain": domain,
            "tlsSecret": "wildcard",
            "namespaceLabels": {"kubernetes.io/metadata.name": "edge"},
            "podLabels": {"app": "traefik"},
        },
    }
    subprocess.run(
        p.h
        + ["upgrade", "--install", "rootcx", str(p.tenant_chart), "-f", "-", "--wait", "--timeout", "4m"],
        input=json.dumps(vals),
        text=True,
        check=True,
    )
    p.run("rollout", "status", "deploy/core", "--timeout=180s")
