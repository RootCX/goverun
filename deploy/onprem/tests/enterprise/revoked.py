"""Keep a revoked app with its SQL policies and data across disaster recovery."""

import json
import sys
from pathlib import Path

from qualify import fourth

state = Path(sys.argv[1])
(state / "revoked.json").write_text(json.dumps(fourth(state), indent=2))
