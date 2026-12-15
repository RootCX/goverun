import json
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from profile import ROOT, Profile, image

from verify import TENANTS

state = Path(sys.argv[1])


def install(ns):
    p = Profile(state, ns)
    p.refresh_token()
    p.app_tls("tasks")
    manifest = json.loads((ROOT / "next/manifest.json").read_text().replace("__APP_ID__", "tasks"))
    p.workload(
        "tasks",
        manifest,
        {
            "image": image("goverun-tasks:qualification"),
            "collections": [
                {
                    "entity": "tasks",
                    "select": ["id", "owner_id", "title", "done"],
                    "insert": ["owner_id", "title", "done"],
                    "update": ["done"],
                }
            ],
        },
    )
    subprocess.run(
        p.h
        + [
            "upgrade",
            "rx-tasks",
            str(p.app_chart),
            "--reuse-values",
            "--set",
            "replicas=2",
            "--wait",
            "--timeout",
            "3m",
        ],
        check=True,
    )
    p.run("rollout", "status", "deploy/rx-tasks", "--timeout=140s")
    admin = p.refresh_token().read_text()
    p.t.api(
        "/api/v1/roles",
        {
            "name": "web-edit",
            "permissions": [
                "app:tasks:invoke",
                "app:tasks:tasks.read.own",
                "app:tasks:tasks.create.own",
                "app:tasks:tasks.update.own",
            ],
        },
        admin,
    )


with ThreadPoolExecutor(max_workers=2) as workers:
    list(workers.map(install, TENANTS))
