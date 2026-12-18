"""Compare database pod identities at two checkpoints, before deliberate faults."""
import json
import sys
from pathlib import Path

from profile import Profile
from verify import TENANTS

state = Path(sys.argv[1])
phase = sys.argv[2]
assert phase in ("start", "verify")
baseline = state / "initial-postgres.json"
previous = json.loads(baseline.read_text()) if phase == "verify" else {}
result = {}
for ns in TENANTS:
    profile = Profile(state, ns)
    pods = json.loads(profile.run("get", "pods", "-l", "cnpg.io/cluster=pg", "-o", "json"))["items"]
    current = {}
    for pod in pods:
        name = pod["metadata"]["name"]
        if not name.startswith("pg-") or not name[3:].isdigit():
            continue
        status, = [c for c in pod["status"]["containerStatuses"] if c["name"] == "postgres"]
        assert status["ready"] and status["restartCount"] == 0, (ns, name, status["restartCount"])
        uid = pod["metadata"]["uid"]
        if phase == "start":
            current[name] = uid
            continue
        assert previous[ns][name] == uid
        memory = profile.run(
            "exec", name, "-c", "postgres", "--", "sh", "-ec",
            "if test -r /sys/fs/cgroup/memory.peak; then cat /sys/fs/cgroup/memory.peak; fi",
        )
        current[name] = {
            "unchanged": True, "restarts": status["restartCount"],
            "peak_bytes": int(memory) if memory.isdigit() else None,
        }
    assert len(current) == 3
    result[ns] = current
target = baseline if phase == "start" else state / "database-stability.json"
target.write_text(json.dumps(result, indent=2))
