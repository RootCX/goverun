import json
import sys
from pathlib import Path
from profile import Profile

import direct_check
import pooled_check
from pool_benchmark import configure
from qualify import framework
from verify import TENANTS

state = Path(sys.argv[1])
if sys.argv[2:] not in ([], ["after-failover"]):
    raise ValueError("unexpected qualification phase")
repeat = len(sys.argv) == 3
if not repeat:
    configure(Profile(state, TENANTS[0]), 8)
    result = pooled_check.verify(
        state, released=True, benchmark_id="firstha", pool_size=8
    )
    (state / "orm.json").write_text(json.dumps(result, indent=2))
    (state / "framework-ha.json").write_text(json.dumps(framework(state), indent=2))
    (state / "delegation.json").write_text(
        json.dumps(direct_check.verify(state), indent=2)
    )
    configure(Profile(state, TENANTS[1]), 8)
result = pooled_check.verify(
    state, released=True, benchmark_id="twinha", pool_size=8, paired=True
)
name = "paired-second.json" if repeat else "paired.json"
(state / name).write_text(json.dumps(result, indent=2))
