"""Online, encrypted PostgreSQL snapshots for the stateless Goverun profile.

Restore only into a new isolated tenant with an empty database, fresh Secrets,
suspended Core and cron.launch_active_jobs=off. Leave cron disabled for review.
"""

import base64
import hashlib
import ipaddress
import json
import re
import secrets
import subprocess
import tempfile
import time

PENDING_ENROLLMENT = (
    "rootcx_system.native_invitations",
    "rootcx_system.native_ceremonies",
)

# Also clean older backups and physical snapshots. Native auth is optional.
RESET_ENROLLMENT = "\n".join(
    f"DO $$ BEGIN IF to_regclass('{table}') IS NOT NULL THEN TRUNCATE {table}; END IF; END $$;"
    for table in PENDING_ENROLLMENT
)

# Neither source bytes nor pre-restore build grants may survive recovery.
RESET_BUILDS = """DO $$ BEGIN
  IF to_regclass('rootcx_system.build_inputs') IS NOT NULL THEN
    TRUNCATE rootcx_system.build_inputs;
    UPDATE rootcx_system.source_builds SET state='expired' WHERE state IN ('queued','building','ready');
  END IF;
END $$;"""

VOLATILE = (
    "rootcx_system.build_inputs",
    *PENDING_ENROLLMENT,
    "pooled.context",
    "pooled.requests",
    "pooled.web_sessions",
    "pooled.web_tickets",
    "pooled.direct_leases",
    "rootcx_system.sessions",
    "rootcx_system.oidc_state",
    "rootcx_system.auth_nonces",
    "rootcx_system.magic_link_tokens",
)


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def sql(op, text):
    return op.kube(*op.primary(), "psql", "-XqAt", "-v", "ON_ERROR_STOP=1", "-d", "rootcx", body=text)


def image(op):
    return op.kube("get", "clusters.postgresql.cnpg.io", "pg", "-o", "jsonpath={.spec.imageName}")


def metrics(op):
    # Limit work on the primary and report an unavailable probe separately
    # from a legitimate zero. Older incomplete traces remain in the audit export.
    try:
        values = sql(
            op,
            """SET statement_timeout='3s';
            SELECT count(*) FILTER (WHERE backend_type='client backend'),
                current_setting('max_connections')::integer,
                (SELECT count(*) FROM pg_stat_replication
                    WHERE state='streaming' AND sync_state IN ('quorum','sync')),
                (SELECT count(*) FROM pooled.http_audit
                    WHERE started_at BETWEEN now()-interval '1 hour' AND now()-interval '2 minutes'
                    AND finished_at IS NULL)
            FROM pg_stat_activity;""",
        )
        keys = ("sql_clients", "sql_max_connections", "sql_synchronous_replicas", "unfinished_requests_1h")
        return {"sql_probe_success": 1, **dict(zip(keys, map(int, values.split("|")), strict=True))}
    except (RuntimeError, ValueError, subprocess.CalledProcessError):
        return {"sql_probe_success": 0}


def check_roles(roles, apps):
    expected = {"pool_" + config["appId"] for config in apps.values() if config.get("sqlAccess", True)}
    if (
        not isinstance(roles, dict)
        or any(
            not re.fullmatch(r"pool_[a-z][a-z0-9_]{0,40}", name) or type(enabled) is not bool
            for name, enabled in roles.items()
        )
        or {name for name, enabled in roles.items() if enabled} != expected
    ):
        raise ValueError("the managed SQL roles and deployed applications disagree")


def backup(op):
    if not op.values.get("replicatedCore"):
        raise ValueError("use the stateless replicated profile")
    dst = op.a.directory
    dst.mkdir(mode=0o700, exist_ok=False)
    started = time.monotonic()
    with op.lock():
        snap = op.snapshot()
        # pg_dump contains policies referencing cluster-wide roles, even after
        # an application has been revoked. Archive only our own role names and
        # login state. Never copy passwords or import global role attributes.
        roles = json.loads(
            sql(
                op,
                """SELECT coalesce(json_object_agg(rolname,rolcanlogin),'{}'::json)
            FROM pg_roles WHERE shobj_description(oid,'pg_authid')='RootCX native workload'""",
            )
        )
        check_roles(roles, snap["apps"])
        meta = {
            "format": 3,
            "pool_roles": roles,
            "orm_apps": json.loads(sql(op, "SELECT coalesce(json_agg(app_id ORDER BY app_id),'[]') FROM rootcx_system.orm_contracts")),
            "source": op.a.namespace,
            "core": op.values["coreImage"],
            "postgres": image(op),
            "master": snap["secrets"]["core-keys"]["master"],
            "apps": snap["apps"],
            "started_unix": time.time(),
        }
        dump = (
            op.k
            + op.primary()
            + ["pg_dump", "-Fc", "-d", "rootcx", "--no-subscriptions", "--no-publications"]
            + ["--exclude-table-data=" + name for name in VOLATILE]
        )
        target = dst / "database.cms"
        with subprocess.Popen(dump, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE) as stream:
            try:
                subprocess.run(op.encrypt(target), stdin=stream.stdout, check=True)
            finally:
                stream.stdout.close()
            if stream.wait():
                raise RuntimeError("database snapshot failed")
        meta["database_sha256"] = sha(target)
        subprocess.run(op.encrypt(dst / "manifest.cms"), input=json.dumps(meta).encode(), check=True)
    return {
        "manifest_sha256": sha(dst / "manifest.cms"),
        "encrypted_bytes": target.stat().st_size,
        "elapsed_seconds": round(time.monotonic() - started, 2),
        "workloads": len(meta["apps"]),
    }


def restore(op):
    a = op.a
    started = time.monotonic()
    if not op.values.get("replicatedCore") or not op.values.get("maintenance"):
        raise ValueError("install the target in maintenance mode with replicatedCore")
    manifest = a.directory / "manifest.cms"
    if not a.manifest_sha256 or sha(manifest) != a.manifest_sha256:
        raise ValueError("verify the backup receipt before restoring")
    meta = json.loads(subprocess.check_output(op.decrypt(manifest)))
    if meta["format"] != 3 or meta["postgres"] != image(op) or meta["core"] != op.values["coreImage"]:
        raise ValueError("restore requires the archived profile and image digests")
    check_roles(meta["pool_roles"], meta["apps"])
    dump = a.directory / "database.cms"
    if sha(dump) != meta["database_sha256"]:
        raise ValueError("archive digest mismatch")
    with op.lock(), tempfile.TemporaryFile() as clear:
        # GCM authentication completes before any restored SQL is executed.
        subprocess.run(op.decrypt(dump), stdout=clear, check=True)
        clear.seek(0)
        if (
            op.kube("get", "deploy", "-l", "rootcx.io/workload", "-o", "name")
            or op.kube("get", "deploy", "core", "-o", "jsonpath={.spec.replicas}") != "0"
        ):
            raise RuntimeError("target must contain no running Core or workloads")
        if sql(op, "SHOW cron.launch_active_jobs") != "off":
            raise RuntimeError("disable scheduled jobs before recovery")
        if (
            sql(
                op,
                """SELECT count(*) FROM pg_namespace WHERE nspname NOT LIKE 'pg_%'
                    AND nspname NOT IN ('information_schema','public')""",
            )
            != "0"
            or sql(op, "SELECT count(*) FROM pg_class WHERE relnamespace='public'::regnamespace") != "0"
        ):
            raise RuntimeError("refusing to restore over an existing database")
        logins = []
        # pg_restore restores column ACLs before Core starts. Use the same
        # fixed, unprivileged role as ORM bootstrap, never archived attributes.
        roles = [
            "CREATE ROLE rootcx_app_executor NOLOGIN NOINHERIT NOBYPASSRLS;",
            "CREATE ROLE goverun_protected_reader NOLOGIN NOINHERIT NOSUPERUSER NOBYPASSRLS;",
            "COMMENT ON ROLE goverun_protected_reader IS 'Goverun protected projection';",
        ]
        for app in meta.get("orm_apps",[]):
            if not re.fullmatch(r"[a-z][a-z0-9_]{0,30}", app):
                raise ValueError("unexpected ORM schema")
            roles.append(f'CREATE ROLE "gv_owner_{app}" NOLOGIN NOSUPERUSER NOINHERIT NOBYPASSRLS;')
        for name in sorted(meta["pool_roles"]):
            roles.extend(
                [
                    f'CREATE ROLE "{name}" NOLOGIN NOSUPERUSER NOINHERIT NOBYPASSRLS;',
                    f"""COMMENT ON ROLE "{name}" IS 'RootCX native workload';""",
                ]
            )
        access = [RESET_ENROLLMENT, RESET_BUILDS, """DO $$ BEGIN IF to_regclass('rootcx_system.oci_deployments') IS NOT NULL THEN
            UPDATE rootcx_system.oci_deployments SET state='expired',finished_at=now() WHERE state IN ('pending','applying');
            END IF; END $$;"""]
        for release, config in meta["apps"].items():
            app = config["appId"]
            if not re.fullmatch("[a-z][a-z0-9_]{0,40}", app) or release != "rx-" + app.replace("_", "-"):
                raise ValueError("unknown application release")
            op.kube("get", "secret", release + "-tls", "-o", "name")
            if config.get("directApi"):
                if not op.values.get("directApi"):
                    raise ValueError("target must support the archived delegation policy")
                op.kube("get", "secret", release + "-direct", "-o", "name")
            if not config.get("sqlAccess", True):
                continue
            password = secrets.token_hex(32)
            logins.append(f'"pool_{app}" "{password}"\n')
            access.append(f"""ALTER ROLE "pool_{app}" LOGIN PASSWORD '{password}';""")
        sql(op, "BEGIN;\n" + "\n".join(roles) + "\nCOMMIT;")
        subprocess.run(
            op.k + op.primary() + ["pg_restore", "--single-transaction", "--exit-on-error", "-d", "rootcx"],
            stdin=clear,
            check=True,
        )
        for name, data in [
            ("core-keys", {"master": meta["master"]}),
            ("rootcx-pool-users", {"users": base64.b64encode("".join(logins).encode()).decode()}),
        ]:
            op.kube(
                "patch",
                "secret",
                name,
                "--type=merge",
                "--patch-file=/dev/stdin",
                body=json.dumps({"data": data}),
            )
        gateway = str(
            ipaddress.ip_address(op.kube("get", "svc", "core", "-o", "jsonpath={.spec.clusterIP}"))
        )
        for release, config in meta["apps"].items():
            op.restore_workload(release, config, gateway)
            address = str(
                ipaddress.ip_address(op.kube("get", "svc", release, "-o", "jsonpath={.spec.clusterIP}"))
            )
            for table in ("workloads", "routes"):
                access.append(f"""UPDATE pooled.{table} SET address='{address}'
                    FROM rootcx_system.app_installations i WHERE installation=i.id AND i.active
                    AND i.app_id='{config["appId"]}';""")
        sql(
            op,
            "BEGIN;\n"
            + "\n".join(access)
            + """
            UPDATE pooled.commands SET deadline=now() WHERE xid IS NULL;
            UPDATE pooled.http_audit SET status=499,finished_at=clock_timestamp() WHERE finished_at IS NULL;
            COMMIT;""",
        )
    # Keep both the scheduler and stateless Core stopped pending operator cutover.
    return {
        "elapsed_seconds": round(time.monotonic() - started, 2),
        "workloads": len(meta["apps"]),
        "maintenance": True,
        "cron": False,
        "source": meta["source"],
    }
