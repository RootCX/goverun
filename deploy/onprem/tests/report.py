import hashlib
import json
import os
import shutil
from pathlib import Path
import subprocess
import sys

state,output=map(Path,sys.argv[1:3])
root=Path(__file__).resolve().parents[3]
parts={k:json.loads((state/(k+".json")).read_text()) for k in ("images","load","direct","framework","fourth","rotation","recovery","upgrade")}
parts["source_commit"]=os.environ.get("ROOTCX_QUALIFICATION_REVISION") or subprocess.check_output(["git","rev-parse","HEAD"],cwd=root,text=True).strip()
parts["charts_sha256"]={f.name:hashlib.sha256(f.read_bytes()).hexdigest() for f in state.glob("*.tgz")}
parts["scope"]="One local kind node, tenant-specific Core and PostgreSQL, SHA256-pinned images, three shared ORM pods, external providers simulated locally."
bundles=output.parent/(output.stem+"-charts")
bundles.mkdir(exist_ok=False)
for name in parts["charts_sha256"]: shutil.copyfile(state/name,bundles/name)
with output.open("x") as f: json.dump(parts,f,indent=2);f.write("\n")
