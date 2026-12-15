-- Executed once by the installer in a fresh tenant DB.
CREATE SCHEMA pooled;
REVOKE ALL ON SCHEMA pooled FROM PUBLIC;
CREATE EXTENSION IF NOT EXISTS pgcrypto WITH SCHEMA public;
CREATE TABLE pooled.authority (tenant text PRIMARY KEY, signing_key text NOT NULL);
INSERT INTO pooled.authority VALUES (:'tenant', :'secret');
-- Only the definer can insert a context. Backend PID alone is never an identity.
CREATE TABLE pooled.context (
    xid xid8 PRIMARY KEY, backend integer NOT NULL, app text NOT NULL, actor uuid NOT NULL,
    trace uuid UNIQUE NOT NULL, expires timestamptz NOT NULL
);
CREATE INDEX ON pooled.context (expires);
CREATE FUNCTION pooled.bind(ticket text) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog AS $$
DECLARE
    f text[] := string_to_array(ticket, '|');
    authority pooled.authority%ROWTYPE;
    valid_until timestamptz;
BEGIN
    SELECT * INTO STRICT authority FROM pooled.authority;
    IF array_length(f,1) IS DISTINCT FROM 6 OR f[1] <> authority.tenant
       OR session_user <> 'pool_' || f[2]
       OR f[6] <> encode(public.hmac(array_to_string(f[1:5], '|'), authority.signing_key, 'sha256'),'hex')
       OR current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'Invalid execution context' USING ERRCODE='42501';
    END IF;
    valid_until := to_timestamp(f[4]::bigint);
    IF valid_until <= clock_timestamp() OR valid_until > clock_timestamp() + interval '65 seconds' THEN
        RAISE EXCEPTION 'Expired execution context' USING ERRCODE='42501';
    END IF;
    DELETE FROM pooled.context WHERE expires < statement_timestamp();
    INSERT INTO pooled.context VALUES (pg_current_xact_id(), pg_backend_pid(), f[2], f[3]::uuid, f[5]::uuid, valid_until);
    PERFORM set_config('rootcx.user_id',f[3],true), set_config('rootcx.actor_uid',f[3],true),
            set_config('rootcx.app_id',f[2],true), set_config('rootcx.trigger_ref',f[5],true),
            set_config('rootcx.is_delegated','0',true), set_config('rootcx.effective_perms','',true);
    RETURN pg_backend_pid();
END
$$;
CREATE FUNCTION pooled.live() RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog AS $$
    SELECT EXISTS (SELECT 1 FROM pooled.context c
        JOIN rootcx_system.users u ON u.id=c.actor AND u.disabled_at IS NULL
        JOIN rootcx_system.app_installations i ON i.app_id=c.app AND i.active
        WHERE c.xid=pg_current_xact_id_if_assigned() AND c.backend=pg_backend_pid()
          AND session_user='pool_' || c.app AND c.expires>statement_timestamp()
          AND c.actor::text=current_setting('rootcx.user_id',true)
          AND c.actor::text=current_setting('rootcx.actor_uid',true)
          AND c.app=current_setting('rootcx.app_id',true)
          AND c.trace::text=current_setting('rootcx.trigger_ref',true)
          AND current_setting('rootcx.is_delegated',true)='0'
          AND coalesce(current_setting('rootcx.cross_app_grant_id',true),'')=''
          AND coalesce(current_setting('rootcx.publication_id',true),'')=''
          AND coalesce(current_setting('rootcx.approved_action_id',true),'')=''
          AND rootcx_system.has_permission(u.id, 'app:' || c.app || ':invoke'))
$$;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA pooled FROM PUBLIC;
