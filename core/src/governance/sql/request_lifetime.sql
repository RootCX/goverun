-- Account revocation must also work before web ingress is enabled or after it is removed.
CREATE TABLE IF NOT EXISTS pooled.web_sessions (
    digest bytea PRIMARY KEY,
    installation uuid NOT NULL REFERENCES pooled.workloads ON DELETE CASCADE,
    subject uuid NOT NULL REFERENCES rootcx_system.users ON DELETE CASCADE,
    redeem_by timestamptz,
    expires timestamptz NOT NULL
);
-- A concurrent launch must not re-create browser access after native logout.
ALTER TABLE pooled.web_sessions ADD COLUMN IF NOT EXISTS session_id uuid
    REFERENCES rootcx_system.sessions(id) ON DELETE CASCADE;
CREATE INDEX IF NOT EXISTS web_sessions_session ON pooled.web_sessions(session_id) WHERE session_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS web_sessions_expire ON pooled.web_sessions(expires);

-- Freeze the subject's grants and customer mapping before the request reaches the app.
-- A grant, revocation or remapping invalidates the ticket rather than expanding it.
ALTER TABLE pooled.requests ADD COLUMN IF NOT EXISTS ceiling text[],
    ADD COLUMN IF NOT EXISTS customer_id bigint, ADD COLUMN IF NOT EXISTS revision uuid;
ALTER TABLE pooled.context ADD COLUMN IF NOT EXISTS ceiling text[],
    ADD COLUMN IF NOT EXISTS customer_id bigint, ADD COLUMN IF NOT EXISTS revision uuid;

CREATE OR REPLACE FUNCTION pooled.authority_at_issue() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE app text; profile text;
BEGIN
    SELECT i.app_id,c.profile_table,m.customer_id,c.revision INTO app,profile,NEW.customer_id,NEW.revision
      FROM rootcx_system.app_installations i
      LEFT JOIN rootcx_system.orm_contracts c ON c.app_id=i.app_id AND c.enabled
      LEFT JOIN rootcx_system.orm_identities m ON m.app_id=c.app_id AND m.user_id=NEW.subject
     WHERE i.id=NEW.installation AND i.active;
    IF NOT FOUND THEN RAISE EXCEPTION 'inactive installation' USING ERRCODE='42501'; END IF;
    IF profile IS NOT NULL AND NEW.customer_id IS NULL THEN
        NEW.customer_id := pooled.provision_profile(app,profile,NEW);
    END IF;
    NEW.ceiling := ARRAY(SELECT p FROM unnest(rootcx_system.resolve_permissions(NEW.subject)) p ORDER BY p COLLATE "C");
    RETURN NEW;
END $$;
REVOKE ALL ON FUNCTION pooled.authority_at_issue() FROM PUBLIC;
CREATE OR REPLACE TRIGGER request_authority BEFORE INSERT ON pooled.requests
    FOR EACH ROW EXECUTE FUNCTION pooled.authority_at_issue();

CREATE OR REPLACE FUNCTION pooled.bind_human(ticket text) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE r pooled.requests; app text;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'invalid transaction isolation' USING ERRCODE='42501';
    END IF;
    DELETE FROM pooled.requests WHERE digest=sha256(convert_to(ticket,'UTF8')) AND expires>clock_timestamp() RETURNING * INTO r;
    SELECT i.app_id INTO app FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation
       JOIN rootcx_system.users u ON u.id=r.subject AND u.disabled_at IS NULL
       WHERE w.installation=r.installation AND i.active AND session_user='pool_'||i.app_id
       AND rootcx_system.has_permission(u.id,'app:'||i.app_id||':invoke');
    IF app IS NULL THEN RAISE EXCEPTION 'invalid request' USING ERRCODE='42501'; END IF;
    INSERT INTO pooled.context(xid,backend,installation,app,actor,trace,expires,ceiling,customer_id,revision)
        VALUES(pg_current_xact_id(),pg_backend_pid(),r.installation,app,r.subject,r.trace,r.expires,
               r.ceiling,r.customer_id,r.revision);
    PERFORM set_config('rootcx.user_id',r.subject::text,true),set_config('rootcx.actor_uid',r.subject::text,true),
       set_config('rootcx.delegator_uid','',true),set_config('rootcx.app_id',app,true),
       set_config('rootcx.trigger_ref',r.trace::text,true),set_config('rootcx.is_delegated','0',true),
       set_config('rootcx.effective_perms','',true);
    RETURN pg_backend_pid();
END
$$;
REVOKE ALL ON FUNCTION pooled.bind_human(text) FROM PUBLIC;

-- Web ingress replaces this in the same bootstrap transaction. Without
-- that profile, pending tickets from an earlier web deployment stay closed.
CREATE OR REPLACE FUNCTION pooled.web_session_open(c pooled.context) RETURNS boolean
LANGUAGE sql STABLE SET search_path=pg_catalog AS $$ SELECT false $$;
REVOKE ALL ON FUNCTION pooled.web_session_open(pooled.context) FROM PUBLIC;

-- Request and row context must agree even after a rollback restores a ticket.
ALTER TABLE pooled.http_audit ADD COLUMN IF NOT EXISTS issuer uuid;
CREATE OR REPLACE FUNCTION pooled.request_open(c pooled.context) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
    SELECT EXISTS (
        SELECT FROM pooled.http_audit a
        JOIN rootcx_system.app_installations i ON i.id=a.installation
        JOIN rootcx_system.users u ON u.id=a.actor
        LEFT JOIN rootcx_system.orm_contracts rc ON rc.app_id=i.app_id AND rc.enabled
        LEFT JOIN rootcx_system.orm_identities m ON m.app_id=rc.app_id AND m.user_id=c.actor
        WHERE c.revision IS NOT DISTINCT FROM rc.revision
          AND c.customer_id IS NOT DISTINCT FROM m.customer_id
          AND c.ceiling=ARRAY(SELECT p FROM unnest(rootcx_system.resolve_permissions(c.actor)) p ORDER BY p COLLATE "C")
          AND a.trace=c.trace AND a.finished_at IS NULL AND a.actor=c.actor
          AND a.installation=c.installation AND i.active AND i.app_id=c.app
          AND u.disabled_at IS NULL AND c.expires>clock_timestamp()
          AND (a.route<>'web' OR pooled.web_session_open(c))
          AND (a.issuer IS NULL OR EXISTS (SELECT FROM pg_stat_activity s
              WHERE s.application_name='goverun-'||a.issuer::text
              AND s.usename=current_user AND s.datname=current_database()))
          AND rootcx_system.match_permission(c.ceiling,'app:'||i.app_id||':invoke'))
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

-- Retire the separate bind-only web check on upgraded tenants.
DROP TRIGGER IF EXISTS web_open ON pooled.context;
DROP TRIGGER IF EXISTS web_bound ON pooled.context;
DROP FUNCTION IF EXISTS pooled.web_bound();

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

-- These execution modes belong exclusively to Core. Refresh the existing
-- function in place so already-installed row policies keep the same OID.
CREATE OR REPLACE FUNCTION pooled.live() RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
    SELECT coalesce(current_setting('rootcx.human_data_request',true),'')=''
       AND coalesce(current_setting('rootcx.agent_collection_read_key',true),'')=''
       AND coalesce(current_setting('rootcx.agent_collection_mutation',true),'')=''
       AND coalesce(current_setting('rootcx.cross_app_action',true),'')=''
       AND coalesce(current_setting('rootcx.cross_app_source_app',true),'')=''
       AND coalesce(current_setting('rootcx.publication_read_key',true),'')=''
       AND coalesce(current_setting('rootcx.publication_release_ownership',true),'')=''
       AND (pooled.human_live() OR EXISTS (
        SELECT FROM pooled.commands c JOIN pooled.routes r ON (r.installation,r.method)=(c.installation,c.method)
        JOIN rootcx_system.app_installations i ON i.id=c.installation
        WHERE c.xid=pg_current_xact_id_if_assigned() AND c.backend=pg_backend_pid()
          AND session_user='pool_' || i.app_id AND c.deadline>clock_timestamp() AND pooled.command_allowed(c,i.app_id)
          AND current_setting('rootcx.app_id',true)=i.app_id
          AND current_setting('rootcx.user_id',true)=c.subject::text
          AND current_setting('rootcx.actor_uid',true)=c.actor::text
          AND current_setting('rootcx.delegator_uid',true)=CASE WHEN cardinality(c.chain)>0 THEN c.subject::text ELSE '' END
          AND current_setting('rootcx.trigger_ref',true)=c.trace::text
          AND current_setting('rootcx.is_delegated',true)='1'
          AND coalesce(current_setting('rootcx.approved_action_id',true),'')=''
          AND coalesce(current_setting('rootcx.cross_app_grant_id',true),'')=''
          AND coalesce(current_setting('rootcx.publication_id',true),'')=''
          AND current_setting('rootcx.effective_perms',true)=array_to_string(pooled.command_perms(c,i.app_id,r.entity),',')))
$$;
REVOKE ALL ON FUNCTION pooled.live() FROM PUBLIC;
