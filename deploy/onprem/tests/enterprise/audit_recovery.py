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
    live_stream uuid := gen_random_uuid();
    lost_stream uuid := gen_random_uuid();
    before_auth uuid := gen_random_uuid();
    live_issuer uuid;
    reconcile text;
    close_lost text;
BEGIN
    SELECT command INTO STRICT reconcile FROM cron.job
        WHERE jobname='goverun-close-direct-audit' AND active;
    INSERT INTO pooled.http_audit(trace,verb,route,parent_trace,started_at,status,finished_at) VALUES
        (parent, 'POST', 'web', NULL, now()-interval '3 minutes', NULL, NULL),
        (fresh, 'POST', '/v1/agents/{target}', parent, now(), NULL, NULL),
        (abandoned, 'POST', '/v1/agents/{target}', parent, now()-interval '3 minutes', NULL, NULL),
        (completed, 'POST', '/v1/agents/{target}', parent, now()-interval '3 minutes', 403, now());
    SELECT command INTO STRICT close_lost FROM cron.job
        WHERE jobname='goverun-close-lost-replica-audit' AND active;
    SELECT substring(application_name from 9)::uuid INTO STRICT live_issuer
        FROM pg_stat_activity WHERE usename=current_user AND datname=current_database()
        AND application_name LIKE 'goverun-%' LIMIT 1;
    INSERT INTO pooled.http_audit(trace,verb,route,issuer,started_at) VALUES
        (live_stream,'GET','web',live_issuer,now()-interval '1 hour'),
        (lost_stream,'GET','web',gen_random_uuid(),now()-interval '3 minutes');
    INSERT INTO pooled.http_audit(trace,verb,route,source_app,started_at)
        VALUES (before_auth,'GET','web','tasks',now()-interval '3 minutes');
    UPDATE pooled.http_audit SET issuer=gen_random_uuid() WHERE trace IN (fresh,completed);
    EXECUTE close_lost;
    EXECUTE close_lost;
    IF (SELECT count(*) FROM pooled.http_audit WHERE trace IN (lost_stream,before_auth) AND status=499
        AND outcome='interrupted' AND finished_at IS NOT NULL) <> 2
        OR NOT EXISTS (SELECT FROM pooled.http_audit WHERE trace=live_stream AND finished_at IS NULL)
    THEN RAISE EXCEPTION 'lost replica reconciliation failed'; END IF;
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
    "lost_replica_closed": True,
    "legacy_pre_auth_closed": True,
    "live_stream_preserved": True,
    "parent_unchanged": True,
    "active_unchanged": True,
    "idempotent": True,
}
(state / "audit-recovery.json").write_text(json.dumps(result, indent=2))
