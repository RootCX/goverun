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

-- A crashed Core cannot finish its own top-level audit row. Time alone
-- cannot distinguish a lost request from a healthy, long-running stream.
-- A replica's session UUID is never reused, including after failover.
ALTER TABLE pooled.http_audit ADD COLUMN IF NOT EXISTS outcome text;
CREATE INDEX IF NOT EXISTS unfinished_replica ON pooled.http_audit(started_at)
    WHERE parent_trace IS NULL AND finished_at IS NULL;
SELECT cron.schedule('goverun-close-lost-replica-audit','* * * * *',
    $$UPDATE pooled.http_audit a SET status=499,outcome='interrupted',finished_at=clock_timestamp()
      WHERE a.parent_trace IS NULL AND a.finished_at IS NULL
        AND a.started_at < now()-interval '2 minutes'
        AND ((a.issuer IS NOT NULL AND NOT EXISTS (SELECT FROM pg_stat_activity s
            WHERE s.application_name='goverun-'||a.issuer::text
              AND s.usename=current_user AND s.datname=current_database()))
          -- Older replicas only tagged the request after authentication.
          -- A registered web request with no actor or installation has
          -- never reached the application and cannot be a live stream.
          OR (a.issuer IS NULL AND a.route='web' AND a.source_app IS NOT NULL
              AND a.actor IS NULL AND a.installation IS NULL))$$);
