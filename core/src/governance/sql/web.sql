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

-- A disconnected HTTP request must not leave a usable ticket, even if a
-- database transaction locked the ticket first and rolls back later.
CREATE OR REPLACE FUNCTION pooled.web_bound() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
BEGIN
    IF EXISTS (SELECT FROM pooled.http_audit a WHERE a.trace=NEW.trace AND a.route='web'
        AND (a.finished_at IS NOT NULL OR a.actor IS DISTINCT FROM NEW.actor OR a.installation IS DISTINCT FROM NEW.installation
        OR NEW.expires <= clock_timestamp() OR NOT EXISTS (
            SELECT FROM pooled.web_tickets t JOIN pooled.web_sessions s ON s.digest=t.session_digest
            JOIN rootcx_system.app_installations i ON i.id=s.installation
            JOIN rootcx_system.users u ON u.id=s.subject
            WHERE t.trace=NEW.trace AND s.subject=NEW.actor AND s.installation=NEW.installation
            AND i.active AND u.disabled_at IS NULL AND s.expires>clock_timestamp()
            AND rootcx_system.has_permission(u.id,'app:'||i.app_id||':invoke'))))
    THEN RAISE EXCEPTION 'closed web request' USING ERRCODE='42501'; END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION pooled.web_bound() FROM PUBLIC;
DROP TRIGGER IF EXISTS web_open ON pooled.context;
CREATE TRIGGER web_open AFTER INSERT ON pooled.context
    FOR EACH ROW EXECUTE FUNCTION pooled.web_bound();
DROP TRIGGER IF EXISTS web_bound ON pooled.context;
CREATE CONSTRAINT TRIGGER web_bound AFTER INSERT ON pooled.context
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION pooled.web_bound();
