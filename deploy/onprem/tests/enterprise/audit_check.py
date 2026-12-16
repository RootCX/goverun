"""Check both decrypted streams and publish only counts, never records."""

import hashlib
import json
import sys
from pathlib import Path

archive = Path(sys.argv[1])
receipt = json.loads(Path(sys.argv[2]).read_text())
with archive.open("rb") as stream:
    assert hashlib.file_digest(stream, "sha256").hexdigest() == receipt["sha256"]
assert archive.stat().st_size == receipt["encrypted_bytes"]
mutations = http = links = deployments = revisions = 0
for line in sys.stdin:
    row = json.loads(line)
    if "deployment" in row:
        assert row["deployment"]["actor"] and "contract" not in row["deployment"]
        deployments += 1
    elif "revision" in row:
        change = row["revision"]
        assert len({change["actor"], change["reviewer"], change["executor"]}) == 3
        assert change["plan"] and change["digest"] and change["contract"]
        revisions += 1
    elif "operation" in row:
        assert row["id"] and row["changed_at"]
        mutations += 1
    else:
        assert row["trace"] and row["started_at"]
        http += 1
        links += int(row["parent_trace"] is not None)
assert mutations > 0 and http > 0 and links > 0
print(
    json.dumps(
        {
            "digest_verified": True,
            "mutations": mutations,
            "http": http,
            "child_requests": links,
            "deployments": deployments,
            "revisions": revisions,
            "decrypted_rows": mutations + http + deployments + revisions,
        },
        indent=2,
    )
)
