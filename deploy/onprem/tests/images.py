"""Register content-addressed references for the images imported into this kind node."""
import json
from pathlib import Path
import re
import subprocess
import sys
state=Path(sys.argv[1])
cluster=(state/"name").read_text().strip()
if not re.fullmatch(r"rootcx-poc-[a-f0-9]{12}",cluster): raise ValueError("private kind name required")
ctr=["docker","exec",cluster+"-control-plane","ctr","-n","k8s.io","images"]
out={}
for tag in sys.argv[2:]:
    source="docker.io/library/"+tag
    rows=subprocess.check_output(ctr+["ls","name=="+source],text=True).splitlines()
    if len(rows)!=2: raise ValueError("missing kind image "+source)
    digest=rows[1].split()[2]
    if not re.fullmatch(r"sha256:[a-f0-9]{64}",digest): raise ValueError("invalid digest")
    ref=source.split(":")[0]+"@"+digest
    subprocess.run(ctr+["tag","--force",source,ref],stdout=subprocess.DEVNULL,check=True)
    out[tag]=ref
(state/"images.json").write_text(json.dumps(out,indent=2)+"\n")
