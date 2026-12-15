"""Check the real cron command in a transaction without retaining synthetic rows."""

import json
import sys
from pathlib import Path
from profile import Profile

from verify import TENANTS

FIXTURE = """
BEGIN;
DO $$
DECLARE
    parent uuid := gen_random_uuid();
    fresh uuid := gen_random_uuid();
    abandoned uuid := gen_random_uuid();
    completed uuid := gen_random_uuid();
    reconcile text;
BEGIN
    SELECT command INTO STRICT reconcile FROM cron.job
        WHERE jobname='goverun-close-direct-audit' AND active;
    INSERT INTO pooled.http_audit(trace,verb,route,parent_trace,started_at,status,finished_at) VALUES
        (parent, 'POST', 'web', NULL, now()-interval '3 minutes', NULL, NULL),
        (fresh, 'POST', '/v1/agents/{target}', parent, now(), NULL, NULL),
        (abandoned, 'POST', '/v1/agents/{target}', parent, now()-interval '3 minutes', NULL, NULL),
        (completed, 'POST', '/v1/agents/{target}', parent, now()-interval '3 minutes', 403, now());
    EXECUTE reconcile;
    EXECUTE reconcile;
    IF NOT EXISTS (SELECT FROM pooled.http_audit WHERE trace=abandoned AND status=499 AND finished_at IS NOT NULL)
        OR NOT EXISTS (SELECT FROM pooled.http_audit WHERE trace=completed AND status=403)
        OR (SELECT count(*) FROM pooled.http_audit WHERE trace IN (parent,fresh) AND finished_at IS NULL) <> 2
    THEN RAISE EXCEPTION 'incomplete request reconciliation failed'; END IF;
END $$;
ROLLBACK;
"""

state = Path(sys.argv[1])
for ns in TENANTS:
    Profile(state, ns).t.sql(FIXTURE)
result = {
    "tenants": TENANTS,
    "interrupted": 499,
    "denied_preserved": 403,
    "parent_unchanged": True,
    "active_unchanged": True,
    "idempotent": True,
}
(state / "audit-recovery.json").write_text(json.dumps(result, indent=2))
