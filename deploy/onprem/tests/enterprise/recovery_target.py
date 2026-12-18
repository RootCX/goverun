import json
import subprocess
import sys
from pathlib import Path
from profile import CONNECTOR, CORE_IMAGE, Profile

state = Path(sys.argv[1])
# Only in the disposable source tenant. A logical dump contains column
# grants, but not cluster roles. Prove the restored role can read one
# field under RLS without receiving the other field or the other row.
source = Profile(state, "rootcx-poc-a")
source.t.sql("""
    BEGIN;
    CREATE SCHEMA recovery_probe;
    CREATE TABLE recovery_probe.statements(id int PRIMARY KEY, balance int, private text);
    INSERT INTO recovery_probe.statements VALUES (42,17,'hidden'), (43,83,'hidden');
    ALTER TABLE recovery_probe.statements ENABLE ROW LEVEL SECURITY;
    ALTER TABLE recovery_probe.statements FORCE ROW LEVEL SECURITY;
    CREATE POLICY restricted ON recovery_probe.statements TO goverun_protected_reader USING (id=42);
    GRANT USAGE ON SCHEMA recovery_probe TO goverun_protected_reader;
    GRANT SELECT (balance) ON recovery_probe.statements TO goverun_protected_reader;
    COMMIT;
""")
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
