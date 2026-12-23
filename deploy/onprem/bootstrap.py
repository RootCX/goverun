"""Idempotent operator bootstrap. CA keys never leave the operator's private directory."""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import tempfile
import time

from onprem import ID, Tenant, checked


def openssl(*args):
    subprocess.run(["openssl", *args], check=True, stdout=subprocess.DEVNULL)


# Keep the certificate format independent of the platform's OpenSSL defaults.
EC_KEY = ("-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-pkeyopt", "ec_param_enc:named_curve")


def authority(path, namespace):
    if not path.exists():
        path.mkdir(mode=0o700)
        openssl("req", "-x509", "-sha256", *EC_KEY,
                "-nodes", "-days", "3650", "-subj", "/CN=" + namespace + "-" + path.name,
                "-addext", "basicConstraints=critical,CA:TRUE,pathlen:0",
                "-addext", "keyUsage=critical,keyCertSign,cRLSign",
                "-keyout", path/"ca.key", "-out", path/"ca.crt")
    if not (path/"ca.key").is_file() or (path/"ca.key").stat().st_mode & 0o077:
        raise ValueError("missing or insecure CA key")
    openssl("x509", "-checkend", str(91*86400), "-noout", "-in", path/"ca.crt")
    return path


def issue(ca, cn, host, usage, pkcs12):
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp)
        openssl("req", "-new", "-sha256", *EC_KEY,
                "-nodes", "-subj", "/CN="+cn, "-keyout", path/"key", "-out", path/"csr")
        (path/"ext").write_text("basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\n"
                                f"extendedKeyUsage={usage}\nsubjectAltName=DNS:{host}\n")
        openssl("x509", "-req", "-sha256", "-in", path/"csr", "-CA", ca/"ca.crt", "-CAkey", ca/"ca.key",
                "-set_serial", "0x"+secrets.token_hex(16), "-days", "90", "-extfile", path/"ext",
                "-out", path/"crt")
        result = {"ca.crt": (ca/"ca.crt").read_bytes()}
        if pkcs12:
            openssl("pkcs12","-export","-in",path/"crt","-inkey",path/"key",
                    "-certpbe","AES-256-CBC","-keypbe","AES-256-CBC","-macalg","SHA256",
                    "-passout","pass:","-out",path/"p12")
            result["client.p12"] = (path/"p12").read_bytes()
        else:
            result.update({"tls.crt": (path/"crt").read_bytes(), "tls.key": (path/"key").read_bytes()})
        return {key: base64.b64encode(data).decode() for key, data in result.items()}


def bootstrap(args):
    os.umask(0o077)
    tenant = Tenant(args)
    ns = checked(args.namespace, re.compile(r"[a-z0-9][a-z0-9-]{0,62}"))
    if not tenant.read("get","namespace",ns,"--ignore-not-found","-o","name"):
        tenant.read("create","namespace",ns)
        tenant.read("label","namespace",ns,"pod-security.kubernetes.io/enforce=restricted")
    namespace = json.loads(tenant.read("get","namespace",ns,"-o","json"))["metadata"]
    if namespace["labels"].get("pod-security.kubernetes.io/enforce") != "restricted":
        raise ValueError("use a dedicated namespace enforcing restricted Pod Security")
    pki = args.pki
    pki.mkdir(mode=0o700,parents=True,exist_ok=True)
    if pki.is_symlink() or pki.stat().st_mode & 0o077 or pki.stat().st_uid != os.getuid():
        raise ValueError("the PKI directory must be private and owned by this user")
    marker = pki/"namespace"
    if not marker.exists():
        if any(pki.iterdir()):
            raise ValueError("use a fresh directory for this namespace")
        with marker.open("x") as f:
            f.write(namespace["uid"])
    if marker.read_text() != namespace["uid"]:
        raise ValueError("PKI belongs to a different namespace")
    def existing(name):
        raw = tenant.read("get","secret",name,"-o","json","--ignore-not-found")
        return json.loads(raw) if raw else None

    def create(name, **fields):
        secret = {"apiVersion":"v1","kind":"Secret","metadata":{"name":name},**fields}
        tenant.read("create","-f","-",body=json.dumps(secret))

    installed = tenant.read("get","service","core","--ignore-not-found","-o","name")
    managed = args.replicated or bool(args.database_values)
    if installed:
        running = bool(tenant.read("get","svc","pg-rw","-o","name","--ignore-not-found"))
        if running != managed and (args.install or managed):
            raise ValueError("keep the tenant's existing PostgreSQL profile")
        managed = running
    if not existing("goverun-build-worker"):
        token = secrets.token_urlsafe(32)
        create("goverun-build-worker", stringData={
            "token":token, "sha256":hashlib.sha256(token.encode()).hexdigest()})
    if args.enroll and not existing("goverun-enrollment"):
        if installed:
            raise ValueError("restore the existing enrollment Secret on an installed tenant")
        key_file = pki / "installation-key"
        if not key_file.exists():
            with key_file.open("x") as output:
                output.write(secrets.token_urlsafe(32) + "\n")
        if (key_file.is_symlink() or not key_file.is_file() or
                key_file.stat().st_mode & 0o077 or key_file.stat().st_uid != os.getuid()):
            raise ValueError("protect the installation key in the private PKI directory")
        key = key_file.read_text().strip()
        if not re.fullmatch(r"[a-zA-Z0-9_-]{43}", key):
            raise ValueError("invalid installation key")
        create("goverun-enrollment", stringData={"sha256":hashlib.sha256(key.encode()).hexdigest()})
        print("Read the one-time setup key privately from", key_file)
    for name in ("database", "core-keys", "rootcx-pool-users"):
        if existing(name):
            continue
        if installed:
            raise ValueError(f"{name} missing on an existing tenant, restore its Secret")
        if name == "database":
            password = secrets.token_hex(32)
            if managed:
                create(name, type="kubernetes.io/basic-auth", stringData={"username":"rootcx","password":password})
            else:
                create(name, stringData={"password":password})
        elif name == "core-keys":
            create(name, stringData={"master":secrets.token_hex(32),"jwt":secrets.token_hex(32)})
        else:
            create(name, stringData={"users":""})

    changes = set()
    def leaf(name, cn, dns, usage, deployment, direct=False):
        current = existing(name)
        ca = authority(pki/("api" if direct else "workloads"), ns)
        if current:
            metadata = current["metadata"]
            expiry = metadata.get("annotations",{}).get("goverun.io/renew-after")
            if not expiry or current["data"].get("ca.crt") != base64.b64encode((ca/"ca.crt").read_bytes()).decode():
                raise ValueError(f"refusing to replace unmanaged credentials for {name}")
            # Older macOS clients wrote RC2 archives that OpenSSL 3 refuses to read.
            legacy = name=="ingress-client" and metadata["annotations"].get("goverun.io/pkcs12") != "aes256"
            if not legacy and not args.rotate and int(expiry) > time.time():
                return
        data = issue(ca,cn,dns,usage,name=="ingress-client")
        metadata = {"name": name, "annotations":{"goverun.io/renew-after":str(int(time.time()+60*86400))}}
        if name=="ingress-client":
            metadata["annotations"]["goverun.io/pkcs12"]="aes256"
        if current:
            metadata["resourceVersion"] = current["metadata"]["resourceVersion"]
        secret = {"apiVersion":"v1","kind":"Secret","metadata":metadata,"data":data}
        tenant.read("replace" if current else "create","-f","-",body=json.dumps(secret))
        changes.add(deployment)

    if not managed:
        leaf("postgres-tls","postgres",f"postgres.{ns}.svc","serverAuth","postgres")
    leaf("gateway","gateway","gateway.rootcx.internal","serverAuth","core")
    leaf("ingress-client","core-ingress","core-ingress.workload.invalid","clientAuth","core")
    if args.direct:
        leaf("core-direct","api","api.direct.rootcx.internal","serverAuth","core",True)
    for app in args.app:
        checked(app,ID)
        host = app.replace("_","-")
        release = "rx-"+host
        leaf(release+"-tls","pool_"+app,"pool-"+host+".workload.invalid","clientAuth,serverAuth",release)
        if args.direct:
            leaf(release+"-direct",host,host+".direct.rootcx.internal","clientAuth",release,True)

    if args.install:
        charts = Path(__file__).parent
        def install(release, chart, values, *options):
            subprocess.run(tenant.h + ["upgrade","--install",release,str(charts/(chart+".tgz")),
                           *(["-f",str(values)] if values else []),*options,"--wait","--timeout","10m"],check=True)
        if args.database_values:
            install("goverun-db","goverun-database",args.database_values)
            tenant.read("wait","--for=condition=Ready","cluster.postgresql.cnpg.io/pg","--timeout=10m")
        install("goverun","goverun",args.values,
                "--set","database.enabled="+str(args.replicated).lower(),
                "--set","cloudNativePG="+str(managed).lower(),
                "--set","replicatedCore="+str(managed).lower(),
                "--set","directApi="+str(args.direct).lower())
    if installed:
        for name in sorted(changes, key=lambda x:(x!="postgres",x)):
            if tenant.read("get","deploy",name,"--ignore-not-found","-o","name"):
                tenant.read("rollout","restart","deploy/"+name)
                tenant.read("rollout","status","deploy/"+name,"--timeout=5m")
    print(f"{ns}: credentials ready. Updated certificate sets: {len(changes)}.")


def main():
    parser = argparse.ArgumentParser(prog="goverun operator bootstrap",description=__doc__)
    for key in ("kubeconfig","context","namespace"):
        parser.add_argument("--"+key, required=True)
    parser.add_argument("--pki", type=Path,required=True,help="Private directory outside the project")
    parser.add_argument("--app", action="append",default=[],help="Provision a workload ID. Repeat for each app.")
    parser.add_argument("--direct",action="store_true",help="Provision the separate delegation CA and certificates")
    parser.add_argument("--rotate",action="store_true",help="Renew leaf certificates now, retaining both CAs")
    parser.add_argument("--install",action="store_true",help="Install or upgrade from the bundled Helm packages")
    parser.add_argument("--values", type=Path,help="Tenant values file")
    parser.add_argument("--enroll", action="store_true",help="Prepare a one-time native setup key in the private PKI directory")
    profile = parser.add_mutually_exclusive_group()
    profile.add_argument("--replicated",action="store_true",help="Use CloudNativePG in the tenant release")
    profile.add_argument("--database-values",type=Path,help="Existing deployments with a separate database release")
    bootstrap(parser.parse_args())


if __name__ == "__main__":
    main()
