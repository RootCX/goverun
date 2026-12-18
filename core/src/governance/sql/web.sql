CREATE TABLE IF NOT EXISTS pooled.web_sessions (
    digest bytea PRIMARY KEY,
    installation uuid NOT NULL REFERENCES pooled.workloads ON DELETE CASCADE,
    subject uuid NOT NULL REFERENCES rootcx_system.users ON DELETE CASCADE,
    redeem_by timestamptz,
    expires timestamptz NOT NULL
);
CREATE INDEX IF NOT EXISTS web_sessions_expire ON pooled.web_sessions(expires);
CREATE TABLE IF NOT EXISTS pooled.web_tickets (
    trace uuid PRIMARY KEY,
    session_digest bytea NOT NULL REFERENCES pooled.web_sessions ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS web_tickets_session ON pooled.web_tickets(session_digest);
ALTER TABLE pooled.http_audit ADD COLUMN IF NOT EXISTS outcome text;
SELECT cron.schedule('goverun-expire-web-sessions','*/5 * * * *',
    'DELETE FROM pooled.web_sessions WHERE least(redeem_by,expires) < now()');

-- Check the session on every governed statement. Logout can precede
-- asynchronous closure of the HTTP trace for an in-flight request.
CREATE OR REPLACE FUNCTION pooled.web_session_open(c pooled.context) RETURNS boolean
LANGUAGE sql STABLE SET search_path=pg_catalog AS $$
    SELECT EXISTS (
        SELECT FROM pooled.web_tickets t JOIN pooled.web_sessions s ON s.digest=t.session_digest
        WHERE t.trace=c.trace AND s.subject=c.actor AND s.installation=c.installation
          AND s.redeem_by IS NULL AND s.expires>clock_timestamp())
$$;
