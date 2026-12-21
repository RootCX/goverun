"""Tenant operator for disposable, single-build Kubernetes Jobs.

Only the operator selects the Job spec and target repository. Neither the
builder nor the requesting employee receives a Kubernetes or push credential.
"""
import base64
import hashlib
import http.client
import io
import json
import os
import shutil
import ssl
from pathlib import Path
import re
import resource
import subprocess
import tarfile
import tempfile
import threading
import time
from uuid import UUID

MAX_SOURCE = 16 * 1024 * 1024
MAX_IMAGE = 1024 * 1024 * 1024
DIGEST = re.compile(r"sha256:[0-9a-f]{64}")
PREFIX = re.compile(r"[a-z0-9][a-z0-9.-]*(?::[0-9]+)?(?:/[a-z0-9][a-z0-9._-]*)+")


def archive(source, expected):
    """No client-supplied tar headers, symlinks, filesystem reads or local extraction."""
    if len(source) > MAX_SOURCE or hashlib.sha256(source).hexdigest() != expected:
        raise ValueError("invalid source digest")
    payload = json.loads(source)
    if not isinstance(payload, dict) or set(payload) != {"commit", "files"} or not re.fullmatch(
            r"[0-9a-f]{40}(?:[0-9a-f]{24})?", str(payload["commit"])):
        raise ValueError("invalid build context")
    files = payload["files"]
    if not isinstance(files, list) or not 1 <= len(files) <= 4096:
        raise ValueError("invalid file count")
    result = io.BytesIO()
    names = set()
    with tarfile.open(fileobj=result, mode="w") as tar:
        for item in files:
            if not isinstance(item, list) or len(item) != 3:
                raise ValueError("invalid build file")
            name, executable, data = item
            if (not isinstance(name, str) or not isinstance(executable, bool) or not isinstance(data, str)
                    or not 1 <= len(name.encode()) <= 1024 or name in names
                    or re.search(r"[\x00-\x1f\\\x7f]", name)
                    or any(p.lower() in ("", ".", "..", ".git", ".goverun") for p in name.split("/"))):
                raise ValueError("invalid build path")
            names.add(name)
            content = base64.b64decode(data, validate=True)
            file = tarfile.TarInfo(name)
            file.size, file.mode = len(content), 0o755 if executable else 0o644
            tar.addfile(file, io.BytesIO(content))
    if "Dockerfile" not in names:
        raise ValueError("missing Dockerfile")
    return result.getvalue()


def bound_output():
    resource.setrlimit(resource.RLIMIT_FSIZE, (MAX_IMAGE, MAX_IMAGE))


def build(k, template, data, output, *, probe=False):
    # The entire Job is untrusted. No shell substitution from the request.
    job = subprocess.check_output(k+["create", "--validate=false", "-f", "-", "-o", "name"],
                                  input=template, text=True, timeout=30).strip()
    if not re.fullmatch(r"job.batch/goverun-build-[a-z0-9]+", job):
        raise RuntimeError("unexpected build job")
    try:
        for _ in range(30):
            pod = subprocess.check_output(k+["get", "pods", "-l", "job-name="+job.split("/")[1],
                                              "-o", "name"], text=True, timeout=10).strip()
            if pod:
                break
            time.sleep(1)
        if not re.fullmatch(r"pod/goverun-build-[a-z0-9-]+", pod):
            raise RuntimeError("missing build pod")
        subprocess.run(k+["wait","--for=condition=Ready",pod,"--timeout=100s"],
                       check=True, stdout=subprocess.DEVNULL, timeout=110)
        # All diagnostics from the untrusted build stay off operator terminals.
        # On Kata, closing stdin on a bidirectional exec can stall large stdout streams.
        # Finish uploading the context before opening the output-only image stream.
        command = [pod, "-c", "builder", "--", "sh", "-ec"]
        subprocess.run(k + ["exec", "-i", *command, "mkdir /tmp/src && tar -xf - -C /tmp/src"],
                       input=data, check=True, timeout=60, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL)
        script = "set -eu\n"
        if probe:
            # Use the Job's own static binary. No registry pull or controller files.
            script += 'cp "$(command -v buildctl)" /tmp/src/probe\n'
        script += """buildctl-daemonless.sh build --frontend dockerfile.v0 \
    --local context=/tmp/src --local dockerfile=/tmp/src \
    --output type=docker,name=local/build:output,dest=/tmp/output.tar >&2
cat /tmp/output.tar
touch /tmp/finished"""
        with output.open("xb") as stream:
            subprocess.run(k + ["exec", *command, script],
                           stdin=subprocess.DEVNULL, check=True, timeout=420, stdout=stream,
                           stderr=subprocess.DEVNULL)
        if not 0 < output.stat().st_size < MAX_IMAGE:
            raise ValueError("invalid image size")
        # Let the Job finish after streaming the archive. Deleting a still-running
        # pod records a failed build even when the last byte reached the controller.
        subprocess.run(k+["wait","--for=condition=complete",job,"--timeout=30s"],
                       check=True, stdout=subprocess.DEVNULL, timeout=40)
    finally:
        subprocess.run(k+["delete",job,"--ignore-not-found","--cascade=foreground","--timeout=60s"],
                       check=True, stdout=subprocess.DEVNULL, timeout=70)


def image_digest(image):
    digest = subprocess.check_output(
        ["crane", "digest", "--tarball", str(image)], text=True, timeout=60, stderr=subprocess.DEVNULL
    ).strip()
    if not DIGEST.fullmatch(digest):
        raise ValueError("invalid candidate digest")
    return digest


def publish(output, repository, uid):
    # No Docker daemon, image execution, extraction, or mutable-tag lookup.
    refs = output.with_name("refs")
    subprocess.run(["crane", "push", str(output), repository+":"+uid.hex,
                    "--image-refs", str(refs)], check=True, timeout=120,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    repo, _, digest = refs.read_text().strip().partition("@")
    if repo != repository or not DIGEST.fullmatch(digest):
        raise ValueError("registry did not confirm the expected repository")
    return digest


def exchange(path, body=None):
    # Fixed origin, no redirects. A scoped capability is never sent to jobs.
    conn = http.client.HTTPSConnection(os.environ["CORE_HOST"], timeout=45,
                                       context=ssl.create_default_context())
    token = Path("/identity/token").read_text().strip()
    try:
        conn.request("POST", "/api/v1/build-worker/"+path, json.dumps(body).encode(),
                     {"Authorization": "Bearer "+token, "Content-Type": "application/json"})
        response = conn.getresponse()
        if response.status == 204:
            return None
        if response.status != 200:
            raise RuntimeError("Core rejected the worker request")
        data = response.read(MAX_SOURCE + 1)
        if path == "claim":
            return (UUID(response.getheader("x-build-id")), response.getheader("x-build-app"),
                    response.getheader("x-build-sha256"), data)
        return json.loads(data)["state"]
    finally:
        conn.close()


# Keep candidates off the registry until the operator approves this request.
# Bound both local disk use and concurrent access to registry credentials.
slots = threading.BoundedSemaphore(3)
publisher = threading.Lock()


def release(uid, repo, digest, directory):
    try:
        until = time.monotonic() + 900
        while time.monotonic() < until:
            with publisher:
                state = exchange(str(uid)+"/publication", {"digest":digest,"published":False})
                if state == "publish":
                    if publish(Path(directory.name)/"image.tar", repo, uid) != digest:
                        raise ValueError("published digest mismatch")
                    state = exchange(str(uid)+"/publication", {"digest":digest,"published":True})
                    print(uid, state)
                    return
            if state != "wait":
                print(uid, "discarded")
                return
            time.sleep(3)
        print(uid, "expired")
    except (OSError, ValueError, RuntimeError, http.client.HTTPException, subprocess.SubprocessError) as error:
        print(uid, "publication failed", type(error).__name__)
    finally:
        directory.cleanup()
        slots.release()


def process(k, prefix, request):
    uid, app, sha, raw = request
    directory = tempfile.TemporaryDirectory(prefix="candidate-", dir="/tmp")
    try:
        if not re.fullmatch(r"[a-z][a-z0-9_]{0,30}", app):
            raise ValueError("unexpected application")
        repo = prefix+"/"+app.replace("_","-")
        print(uid, app, "building", sha)
        image = Path(directory.name)/"image.tar"
        build(k, Path("/config/job").read_text(), archive(raw, sha), image)
        digest = image_digest(image)
        state = exchange(str(uid), {"digest":digest})
        if state == "ready":
            print(uid, "staged", repo+"@"+digest)
            threading.Thread(target=release, args=(uid,repo,digest,directory), daemon=True).start()
            directory = None
        else:
            print(uid, state)
    except (OSError, ValueError, RecursionError, RuntimeError, subprocess.SubprocessError) as error:
        print(uid, "failed", type(error).__name__)
        exchange(str(uid), {"digest":None})
    finally:
        if directory is not None:
            directory.cleanup()
            slots.release()


def check_probe_image(image):
    # A successful export alone can hide a runtime that flattens file ownership.
    image_digest(image)
    with image.open("rb") as source, tempfile.TemporaryFile() as fs:
        subprocess.run(["crane", "export", "-", "-"], stdin=source, stdout=fs,
                       stderr=subprocess.DEVNULL, check=True, timeout=60)
        fs.seek(0)
        with tarfile.open(fileobj=fs, mode="r:") as archive:
            marker = archive.getmember("marker")
            if not marker.isfile() or (marker.uid, marker.gid) != (1001, 1001):
                raise ValueError("sandbox did not preserve file ownership")


def check_sandbox(k):
    # Exercise the actual Job before claiming any source or publishing an image.
    dockerfile = b"""FROM scratch
COPY --chown=1001:1001 Dockerfile /marker
USER 1001:1001
RUN --mount=type=bind,target=/check ["/check/probe", "--version"]
"""
    context = io.BytesIO()
    with tarfile.open(fileobj=context, mode="w") as tar:
        file = tarfile.TarInfo("Dockerfile")
        file.size = len(dockerfile)
        tar.addfile(file, io.BytesIO(dockerfile))
    with tempfile.TemporaryDirectory(dir="/tmp") as directory:
        image = Path(directory) / "probe.tar"
        try:
            build(k, Path("/config/job").read_text(), context.getvalue(), image, probe=True)
        except subprocess.CalledProcessError:
            raise RuntimeError("Sandbox check failed. Verify Job admission and rootless BuildKit startup, "
                               "including newuidmap and newgidmap on the selected runtime.") from None
        check_probe_image(image)


def main():
    bound_output()
    for path in Path("/tmp").glob("candidate-*"):
        shutil.rmtree(path)
    namespace = Path("/config/namespace").read_text()
    prefix = Path("/config/prefix").read_text()
    if not namespace.endswith("-builds") or not PREFIX.fullmatch(prefix):
        raise ValueError("invalid tenant build settings")
    k = ["kubectl","--namespace",namespace]
    ready = Path("/tmp/connected")
    ready.unlink(missing_ok=True)
    check_sandbox(k)
    print("Build sandbox ready")
    while True:
        try:
            if not slots.acquire(timeout=3):
                continue
            try:
                request = exchange("claim")
            except Exception:
                slots.release()
                raise
            ready.touch()
            if request:
                process(k, prefix, request)
            else:
                slots.release()
                time.sleep(5)
        except (OSError, ValueError, RuntimeError, http.client.HTTPException) as error:
            ready.unlink(missing_ok=True)
            print("Queue unavailable", type(error).__name__)
            time.sleep(10)


if __name__ == "__main__":
    main()
