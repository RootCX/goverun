"""Register a digest for every local image in all kind nodes."""

import json
import re
import subprocess
import sys
from pathlib import Path

state = Path(sys.argv[1])
name = (state / "name").read_text().strip()
if not re.fullmatch(r"rootcx-poc-[a-f0-9]{12}", name):
    raise ValueError("private cluster required")
images = {}
for node in subprocess.check_output(["kind", "get", "nodes", "--name", name], text=True).split():
    if not node.startswith(name + "-"):
        raise ValueError("wrong cluster")
    ctr = ["docker", "exec", node, "ctr", "-n", "k8s.io", "images"]
    for tag in sys.argv[2:]:
        src = "docker.io/library/" + tag
        digest = subprocess.check_output(ctr + ["ls", "name==" + src], text=True).splitlines()[1].split()[2]
        if not re.fullmatch("sha256:[a-f0-9]{64}", digest):
            raise ValueError("missing image digest")
        ref = src.split(":")[0] + "@" + digest
        if images.setdefault(tag, ref) != ref:
            raise RuntimeError("digest differs across nodes")
        subprocess.run(ctr + ["tag", "--force", src, ref], stdout=subprocess.DEVNULL, check=True)
(state / "images.json").write_text(json.dumps(images, indent=2))
