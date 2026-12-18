"""Exercise the immediate and deferred request checks on synthetic rows only."""

import json
import sys
from pathlib import Path
from profile import Profile

from verify import TENANTS

FIXTURE = """
BEGIN;
DO $$
DECLARE
    app uuid;
    principal uuid;
    owner uuid;
    handle uuid := gen_random_uuid();
    row_context pooled.context;
BEGIN
    SELECT i.id INTO STRICT app FROM pooled.workloads w JOIN rootcx_system.app_installations i
        ON i.id=w.installation WHERE i.app_id='expenses' AND i.active;
    SELECT id INTO STRICT principal FROM rootcx_system.users WHERE email='operator@poc.invalid';
    SELECT substring(application_name from 9)::uuid INTO STRICT owner
        FROM pg_stat_activity WHERE usename='rootcx' AND application_name LIKE 'goverun-%' LIMIT 1;
    INSERT INTO pooled.http_audit(trace,verb,route,actor,installation,issuer)
      VALUES(handle,'POST','/api/v1/native/pooled/{app}/{*path}',principal,app,owner);
    INSERT INTO pooled.requests(digest,installation,subject,trace,expires)
      VALUES(sha256(uuid_send(handle)),app,principal,handle,clock_timestamp()+interval '8 seconds')
      RETURNING pg_current_xact_id(),pg_backend_pid(),installation,'expenses',subject,trace,expires,
                ceiling,customer_id,revision INTO row_context;
    IF NOT pooled.request_open(row_context) THEN RAISE EXCEPTION 'positive control'; END IF;
    BEGIN
        INSERT INTO pooled.context SELECT row_context.*;
        UPDATE pooled.http_audit SET finished_at=clock_timestamp() WHERE trace=handle;
        SET CONSTRAINTS ALL IMMEDIATE;
        RAISE EXCEPTION 'expected closed request at commit to be rejected';
    EXCEPTION WHEN insufficient_privilege THEN
        IF SQLERRM <> 'closed application request' THEN RAISE; END IF;
    END;
    UPDATE pooled.http_audit SET issuer=gen_random_uuid() WHERE trace=handle;
    IF pooled.request_open(row_context) THEN RAISE EXCEPTION 'missing owner'; END IF;
    UPDATE pooled.http_audit SET issuer=owner,finished_at=clock_timestamp() WHERE trace=handle;
    BEGIN
        INSERT INTO pooled.context SELECT row_context.*;
        RAISE EXCEPTION 'expected closed request at bind to be rejected';
    EXCEPTION WHEN insufficient_privilege THEN
        IF SQLERRM <> 'closed application request' THEN RAISE; END IF;
    END;
END $$;
ROLLBACK;
"""
state = Path(sys.argv[1])
for ns in TENANTS:
    p = Profile(state, ns)
    p.t.sql(FIXTURE)
    assert p.t.api_response("/api/v1/roles")[0] == 401
    assert p.t.api_response("/api/v1/roles", token=p.t.operator_token())[0] == 200
(state / "lifetime.json").write_text(
    json.dumps(
        {
            "tenants": list(TENANTS),
            "positive_control": True,
            "issuer_loss_refused": True,
            "closed_at_bind_refused": True,
            "closed_at_commit_refused": True,
            "anonymous_roles_refused": True,
        },
        indent=2,
    )
)
