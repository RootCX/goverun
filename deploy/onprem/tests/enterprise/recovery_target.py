import json
import subprocess
import sys
from pathlib import Path
from profile import CONNECTOR, CORE_IMAGE, Profile

state = Path(sys.argv[1])
p = Profile(state, "rootcx-poc-restore")
p.tls(["expenses", "procurement", "support", "tasks"])
vals = {
    "coreImage": CORE_IMAGE,
    "connectorImage": CONNECTOR,
    "cloudNativePG": True,
    "replicatedCore": True,
    "directApi": True,
    "maintenance": True,
}
subprocess.run(
    p.h + ["upgrade", "--install", "rootcx", str(p.tenant_chart), "-f", "-"],
    input=json.dumps(vals),
    text=True,
    check=True,
)
print(p.t.sql("show cron.launch_active_jobs"))
