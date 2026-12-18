"""Check cross-report invariants and print a summary without touching a cluster."""

import json
import sys
from pathlib import Path


def check_pool(paired, tenants):
    changes = 0

    assert set(paired["orms"]) == {"SQLAlchemy", "Prisma", "Hibernate"}
    pooled = paired["tenants"]
    assert set(pooled) == tenants
    for result in pooled.values():
        assert result["identities"] == result["peak_in_flight"] == 200
        assert (
            result["unexpected_http_results"] == 0
            and result["transactions_checked"] == 6630
        )
        assert (
            result["connections_per_app"] == 8 and result["containers_per_app_pod"] == 2
        )
        assert result["direct"]["allowed"] == result["direct"]["denied"] == 600
        assert (
            result["rows_reconciled"] == 600
            and result["authenticated_denials_logged"] > 0
        )
        assert (
            result["stable_application_pods"] == 3
            and result["network_paths_denied"] == 15
        )
        assert (
            result["direct"]["requests"]
            == result["direct"]["matched_audit_pairs"]
            == 1200
        )
        assert result["audit_updates_reconciled"] == result["http_trace_links"] == 300
        assert set(result["apps"]) == {"expenses", "procurement", "support"}
        for app in result["apps"].values():
            assert app["profiles"] == {"edit": 50, "own": 50, "all": 50, "empty": 50}
            for operation in ("foreign-write", "rollback", "unbound", "unbound-write"):
                assert app["operations"][operation] >= 200
            assert len(app["connections"]) == 8
            assert app["identity_changes"] == sum(
                c["identity_changes"] for c in app["connections"]
            )
            assert sum(c["transactions"] for c in app["connections"]) == 2210
            for connection in app["connections"]:
                assert connection["employees"] > 1 and connection["unbound_checks"] > 0
                assert (
                    connection["employees"] - 1
                    <= connection["identity_changes"]
                    < connection["transactions"]
                )
                changes += connection["identity_changes"]

    return changes


def check_import(imported, stress):
    assert imported["tenant"] == "rootcx-poc-a"
    assert stress["tenant"] == "rootcx-poc-b" and stress["peak_client_reads"] == 200
    assert set(imported["plans"]).isdisjoint(stress["plans"])
    for report in (imported, stress):
        assert report["employees"] == 200 and report["pods"] == 1
        assert report["http_calls"] == 600 and report["manual_schema_declarations"] == 0
        assert report["profiles"] == {"edit": 50, "own": 50, "all": 50, "empty": 50}
        assert report["foreign_writes_blocked"] == 200 and report["unexpected_rows"] == 0
        assert report["audited_updates"] == 50 and len(set(report["plans"])) == 2
        assert report["destructive_change_denied"] and report["private_column_denied"]
        assert report["wrong_hash_denied"] and report["independent_review"]
        assert report["revoked"] and report["development_rows_copied"] == 0
        assert report["imported_receipts"] == report["import_audit_rows"] == 200
        assert report["changed_batch_denied"] and report["unauthorized_import_denied"]
        assert report["exact_replay_denied"] and report["import_rollback"]


def check_framework(framework, delegation, tenants):
    for test in (
        delegation,
        framework["scenarios"],
        framework["oauth_mcp"],
    ):
        assert len(test) == 2 and {r["tenant"] for r in test} == tenants
    for row in framework["scenarios"]:
        assert len(row["checks"]) >= 20
        assert row["native_outbound"]["general_core_http"] == "blocked"
    for row in framework["oauth_mcp"]:
        assert row["advertised_tools"] >= 4 and row["scopes_and_live_rbac"]
    for row in delegation:
        assert row["agent_write_denied"] and row["revoked_during_request"]
        assert (
            row["workflow_http_attempts"] == 3
            and row["unique_workflow_executions"] == 1
        )
        assert all(v is True for v in row.values() if isinstance(v, bool))


def verify_orm(directory):
    if not __debug__:
        raise RuntimeError("Python assertions must be enabled")

    def read(name):
        return json.loads((directory / (name + ".json")).read_text())

    paired = read("paired")
    tenants = {"rootcx-poc-a", "rootcx-poc-b"}
    changes = check_pool(paired, tenants)
    framework = read("framework-ha")
    check_framework(framework, read("delegation"), tenants)
    imported, stress = read("orm-import"), read("orm-import-stress")
    check_import(imported, stress)
    return {
        "tenants": len(paired["tenants"]),
        "framework_checks": sum(len(t["checks"]) for t in framework["scenarios"]),
        "network_paths_denied": sum(t["network_paths_denied"] for t in paired["tenants"].values()),
        "matched_delegated_calls": sum(t["direct"]["matched_audit_pairs"] for t in paired["tenants"].values()),
        "transactions": sum(t["transactions_checked"] for t in paired["tenants"].values()),
        "identity_changes": changes,
        "unexpected_http_results": 0,
        "employees_per_tenant": stress["employees"],
        "audited_imports": sum(r["import_audit_rows"] for r in (imported, stress)),
        "orm_import_peak_client_reads": stress["peak_client_reads"],
        "orm_import_foreign_writes_blocked": sum(r["foreign_writes_blocked"] for r in (imported, stress)),
    }


def summarize(directory, duration):
    if not __debug__:
        raise RuntimeError("Python assertions must be enabled")

    def read(name):
        return json.loads((directory / (name + ".json")).read_text())

    tenants = {"rootcx-poc-a", "rootcx-poc-b"}
    paired = read("paired")
    repeated = read("paired-second")
    changes = check_pool(paired, tenants)
    after = check_pool(repeated, tenants)
    pooled = paired["tenants"]
    assert paired["orms"] == repeated["orms"]
    for tenant, row in pooled.items():
        assert row["cohort_sha256"] == repeated["tenants"][tenant]["cohort_sha256"]
    admission = read("admission")
    assert admission["one_core"] and not admission["unexpected_results"]
    assert admission["requests"] == admission["audit_matched"] == 280
    assert admission["successful_reads"] + admission["busy_before_ticket"] == 280
    assert min(admission["successful_reads"], admission["busy_before_ticket"]) > 0
    recovery = read("audit-recovery")
    assert set(recovery["tenants"]) == tenants and recovery["interrupted"] == 499
    assert recovery["denied_preserved"] == 403 and recovery["idempotent"]
    assert recovery["parent_unchanged"] and recovery["active_unchanged"]
    stability = read("database-stability")
    assert set(stability) == tenants
    for pods in stability.values():
        assert len(pods) == 3
        assert all(pod["restarts"] == 0 and pod["unchanged"] for pod in pods.values())
    web = read(f"soak-{duration}")
    agents = read("agent-soak")
    check_framework(read("framework-ha"), read("delegation"), tenants)
    for test in (web, agents):
        assert len(test) == 2 and {r["tenant"] for r in test} == tenants
    for row in web:
        assert row["issuer_sessions"] == 2 and row["reauthenticated"] == (
            200 if duration > 600 else 0
        )
        assert row["identities"] == 200 and row["duration"] >= duration
        assert row["https_ssr"] == row["audit_reconciled"] > 0 and not row["unexpected"]
    for row in agents:
        assert row["duration_target_seconds"] == duration - 30 and row["employees"] == 4
        assert row["duration_including_reconciliation"] >= duration - 30
        assert row["accepted"] + row["denied"] == row["audit_matched"]
        assert row["accepted"] > 0 and row["denied"] == 3 * row["accepted"]
    browser = read("web-ha")
    assert browser["server_actions"] == 8 and browser["origins"] == 2
    assert (
        browser["db_rows_checked"]
        == browser["session_replay_denied"]
        == browser["signed_out_denied"]
        == 4
    )
    lifetime = read("lifetime")
    assert set(lifetime["tenants"]) == tenants
    for key in (
        "positive_control",
        "issuer_loss_refused",
        "closed_at_bind_refused",
        "closed_at_commit_refused",
        "anonymous_roles_refused",
    ):
        assert lifetime[key]
    assert (
        read("revoked")["sql_login_disabled"] and read("revoked")["revoked_http"] == 403
    )
    audit = read("audit-check")
    assert (
        audit["digest_verified"]
        and audit["mutations"] > 0
        and audit["http"] >= audit["child_requests"] > 0
    )
    assert audit["deployments"] >= audit["revisions"] >= 2
    assert audit["evidence"] >= audit["decisions"] > 0 and audit["mutations"] >= audit["writes"] > 0
    assert audit["decrypted_rows"] == sum(audit[k] for k in ("mutations","http","deployments","revisions","evidence"))

    confirmed = unconfirmed = affected = 0
    for component in ("core", "application", "postgres"):
        event = read(component + "-failover")
        assert event["replacement_seen"] and event["revoke_after"]
        assert event["writes_and_traces_verified"] == event["writes_acknowledged"] > 0
        assert (
            event["writes_unconfirmed"]
            == event["unconfirmed_committed_and_audited"] + event["unconfirmed_absent"]
        )
        assert len(event["samples"]) >= 10 and all(
            status == 200 for _, status, _ in event["samples"][-8:]
        )
        assert all(control == 200 for _, _, control in event["samples"])
        if component == "core":
            assert event["leader_before"] != event["leader_after"]
        if component == "postgres":
            assert event["primary_before"] != event["primary_after"]
        confirmed += event["writes_acknowledged"]
        unconfirmed += event["writes_unconfirmed"]
        affected += sum(status != 200 for _, status, _ in event["samples"])

    imported = read("orm-import")
    stress = read("orm-import-stress")
    check_import(imported, stress)
    restore = read("restore-checked")
    assert restore["orm_revision_and_data_verified"]
    assert restore["workloads"] == 4 and restore["old_credentials_rejected"]
    assert restore["volatile_tables_empty"] == 9 and restore["revoke_and_redeploy"]
    assert restore["protected_projection_restored"]
    assert restore["disabled_app_denied"] and restore["disabled_app_data_preserved"]
    return {
        "core_image": read("images")["rootcx-onprem-core:qualification-6"],
        "tenants": len(tenants),
        "protected_projection_restored": restore["protected_projection_restored"],
        "database_restarts_before_failover": sum(
            pod["restarts"] for pods in stability.values() for pod in pods.values()
        ),
        "orm_import_employees_per_tenant": imported["employees"],
        "orm_import_peak_client_reads": stress["peak_client_reads"],
        "orm_import_read_p95_ms": stress["read_p95_ms"],
        "orm_import_foreign_writes_blocked": sum(r["foreign_writes_blocked"] for r in (imported, stress)),
        "orm_transactions": sum(r["transactions_checked"] for r in pooled.values()),
        "pool_identity_changes": changes,
        "orm_transactions_after_failover": sum(
            r["transactions_checked"] for r in repeated["tenants"].values()
        ),
        "pool_identity_changes_after_failover": after,
        "ssr_requests": sum(r["https_ssr"] for r in web),
        "agent_decisions": sum(r["audit_matched"] for r in agents),
        "outage_read_errors": affected,
        "writes_confirmed_and_verified": confirmed,
        "writes_unconfirmed": unconfirmed,
    }


if __name__ == "__main__":
    path = Path(sys.argv[1])
    result = verify_orm(path) if sys.argv[2] == "--orm" else summarize(path, int(sys.argv[2]))
    print(json.dumps(result, indent=2))
