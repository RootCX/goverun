-- Request and row context must agree even after a rollback restores a ticket.
ALTER TABLE pooled.http_audit ADD COLUMN IF NOT EXISTS issuer uuid;
CREATE OR REPLACE FUNCTION pooled.request_open(c pooled.context) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
    SELECT EXISTS (
        SELECT FROM pooled.http_audit a
        JOIN rootcx_system.app_installations i ON i.id=a.installation
        JOIN rootcx_system.users u ON u.id=a.actor
        WHERE a.trace=c.trace AND a.finished_at IS NULL AND a.actor=c.actor
          AND a.installation=c.installation AND i.active AND i.app_id=c.app
          AND u.disabled_at IS NULL AND c.expires>statement_timestamp()
          AND (a.issuer IS NULL OR EXISTS (SELECT FROM pg_stat_activity s
              WHERE s.application_name='goverun-'||a.issuer::text
              AND s.usename=current_user AND s.datname=current_database()))
          AND rootcx_system.has_permission(u.id,'app:'||i.app_id||':invoke'))
$$;
REVOKE ALL ON FUNCTION pooled.request_open(pooled.context) FROM PUBLIC;

CREATE OR REPLACE FUNCTION pooled.require_open_request() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
BEGIN
    IF NEW.expires<=clock_timestamp() OR NOT pooled.request_open(NEW) THEN
        RAISE EXCEPTION 'closed application request' USING ERRCODE='42501';
    END IF;
    RETURN NULL;
END $$;
REVOKE ALL ON FUNCTION pooled.require_open_request() FROM PUBLIC;
CREATE OR REPLACE TRIGGER request_start AFTER INSERT ON pooled.context
    FOR EACH ROW EXECUTE FUNCTION pooled.require_open_request();
DROP TRIGGER IF EXISTS request_commit ON pooled.context;
CREATE CONSTRAINT TRIGGER request_commit AFTER INSERT ON pooled.context
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION pooled.require_open_request();

-- Preserve the identity and transaction checks already installed by the pooled schema.
DO $$ BEGIN
    IF to_regprocedure('pooled.bound_identity()') IS NULL THEN
        ALTER FUNCTION pooled.human_live() RENAME TO bound_identity;
    END IF;
END $$;
CREATE OR REPLACE FUNCTION pooled.human_live() RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
    SELECT pooled.bound_identity() AND EXISTS (
        SELECT FROM pooled.context c WHERE c.xid=pg_current_xact_id_if_assigned()
          AND c.backend=pg_backend_pid() AND pooled.request_open(c))
$$;
REVOKE ALL ON FUNCTION pooled.human_live() FROM PUBLIC;
