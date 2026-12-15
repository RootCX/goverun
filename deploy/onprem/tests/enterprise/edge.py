import json
import sys
from pathlib import Path
from profile import Profile

from verify import TENANTS

state = Path(sys.argv[1])
edge = Profile(state, "edge")
if not edge.run("get", "namespace", "edge", "--ignore-not-found", "-o", "name"):
    edge.run("create", "namespace", "edge")
    edge.run("label", "ns", "edge", "pod-security.kubernetes.io/enforce=restricted")
cfg = {"http": {"routers": {}, "services": {}}, "tls": {"certificates": []}}
files = {}
for ns in TENANTS:
    p = Profile(state, ns)
    spec = json.loads(p.run("get", "ingress", "goverun-apps", "-o", "json"))["spec"]
    host = spec["rules"][0]["host"]
    assert spec["tls"][0]["hosts"] == [host] and spec["rules"][0]["http"]["paths"][0]["backend"][
        "service"
    ] == {"name": "core", "port": {"name": "web"}}
    cfg["http"]["routers"][ns] = {
        "rule": "Host(`tasks." + host[2:] + "`)",
        "service": ns,
        "entryPoints": ["secure"],
        "tls": {},
    }
    cfg["http"]["services"][ns] = {
        "loadBalancer": {"servers": [{"url": "http://core." + ns + ".svc:9101"}]}
    }
    cfg["tls"]["certificates"].append(
        {"certFile": "/config/" + ns + ".crt", "keyFile": "/config/" + ns + ".key"}
    )
    for ext in (".key", ".crt"):
        files[ns + ext] = (p.private / ("web-cert" + ext)).read_text()
files["dynamic.yaml"] = json.dumps(cfg)
edge.apply("Secret", "edge", stringData=files)
pod = {
    "apiVersion": "apps/v1",
    "kind": "Deployment",
    "metadata": {"name": "traefik"},
    "spec": {
        "replicas": 1,
        "selector": {"matchLabels": {"app": "traefik"}},
        "template": {
            "metadata": {"labels": {"app": "traefik"}},
            "spec": {
                "automountServiceAccountToken": False,
                "securityContext": {
                    "seccompProfile": {"type": "RuntimeDefault"},
                    "runAsNonRoot": True,
                    "runAsUser": 1000,
                    "fsGroup": 1000,
                },
                "containers": [
                    {
                        "name": "traefik",
                        "image": "traefik:v3.6",
                        "imagePullPolicy": "IfNotPresent",
                        "args": [
                            "--entryPoints.secure.address=:8443",
                            "--providers.file.filename=/config/dynamic.yaml",
                            "--global.checknewversion=false",
                            "--global.sendanonymoususage=false",
                        ],
                        "securityContext": {
                            "allowPrivilegeEscalation": False,
                            "readOnlyRootFilesystem": True,
                            "capabilities": {"drop": ["ALL"]},
                        },
                        "volumeMounts": [{"name": "files", "mountPath": "/config", "readOnly": True}],
                    }
                ],
                "volumes": [{"name": "files", "secret": {"secretName": "edge", "defaultMode": 288}}],
            },
        },
    },
}
edge.run("apply", "--server-side", "-f", "-", body=json.dumps(pod))
edge.run("rollout", "status", "deploy/traefik", "--timeout=90s")
