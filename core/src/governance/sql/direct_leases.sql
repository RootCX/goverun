-- Never persist raw credentials. Session presence fences an issuer after
-- primary switch, process failure or scheduler restart.
CREATE TABLE IF NOT EXISTS pooled.direct_leases (
    digest bytea PRIMARY KEY,
    issuer uuid NOT NULL,
    parent uuid NOT NULL UNIQUE REFERENCES pooled.http_audit(trace) ON DELETE CASCADE,
    app text NOT NULL,
    policy jsonb NOT NULL,
    file_id uuid, workflow_id uuid, request_id uuid,
    expires timestamptz NOT NULL,
    remaining smallint NOT NULL DEFAULT 8 CHECK (remaining BETWEEN 0 AND 8),
    agent_used boolean NOT NULL DEFAULT false
);
REVOKE ALL ON pooled.direct_leases FROM PUBLIC;
CREATE INDEX IF NOT EXISTS direct_lease_expiry ON pooled.direct_leases(expires);
CREATE OR REPLACE VIEW pooled.live_leases AS
    SELECT d.* FROM pooled.direct_leases d JOIN pooled.http_audit a ON a.trace=d.parent
    WHERE a.finished_at IS NULL AND d.expires > clock_timestamp()
      AND EXISTS (SELECT FROM pg_stat_activity s
        WHERE s.application_name='goverun-'||d.issuer::text
          AND s.usename=current_user AND s.datname=current_database());
REVOKE ALL ON pooled.live_leases FROM PUBLIC;
SELECT cron.schedule('goverun-expire-direct-grants','* * * * *',
    'DELETE FROM pooled.direct_leases WHERE expires < now()');

-- A lost connection can leave an insert in flight after the HTTP handler exits.
-- Direct calls expire within seven seconds. Keep interrupted records distinct
-- from both policy denials and confirmed successes. Web streams are independent.
CREATE INDEX IF NOT EXISTS unfinished_direct ON pooled.http_audit(started_at)
    WHERE parent_trace IS NOT NULL AND finished_at IS NULL;
SELECT cron.schedule('goverun-close-direct-audit','* * * * *',
    $$UPDATE pooled.http_audit SET status=499,finished_at=clock_timestamp()
      WHERE parent_trace IS NOT NULL AND finished_at IS NULL
        AND started_at<now()-interval '2 minutes'$$);
