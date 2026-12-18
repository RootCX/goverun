CREATE SCHEMA pooled;
REVOKE ALL ON SCHEMA pooled FROM PUBLIC;
CREATE TABLE pooled.version(version integer PRIMARY KEY);
CREATE TABLE pooled.workloads (
    installation uuid PRIMARY KEY REFERENCES rootcx_system.app_installations,
    address inet NOT NULL
);
CREATE TABLE pooled.requests (
    digest bytea PRIMARY KEY, installation uuid NOT NULL REFERENCES pooled.workloads ON DELETE CASCADE,
    subject uuid NOT NULL, trace uuid UNIQUE NOT NULL, expires timestamptz NOT NULL
);
CREATE INDEX ON pooled.requests(expires);
CREATE TABLE pooled.context (
    xid xid8 PRIMARY KEY, backend integer NOT NULL, installation uuid NOT NULL REFERENCES pooled.workloads ON DELETE CASCADE,
    app text NOT NULL, actor uuid NOT NULL, trace uuid UNIQUE NOT NULL, expires timestamptz NOT NULL
);
CREATE INDEX ON pooled.context(expires);

CREATE FUNCTION pooled.live() RETURNS boolean LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
    SELECT EXISTS (SELECT FROM pooled.context c JOIN pooled.workloads w ON w.installation=c.installation
        JOIN rootcx_system.app_installations i ON i.id=w.installation AND i.active
        JOIN rootcx_system.users u ON u.id=c.actor AND u.disabled_at IS NULL
        WHERE c.xid=pg_current_xact_id_if_assigned() AND c.backend=pg_backend_pid()
        AND session_user='pool_'||i.app_id AND c.expires>statement_timestamp()
        AND c.app=current_setting('rootcx.app_id',true) AND c.actor::text=current_setting('rootcx.user_id',true)
        AND c.actor::text=current_setting('rootcx.actor_uid',true) AND c.trace::text=current_setting('rootcx.trigger_ref',true)
        AND current_setting('rootcx.is_delegated',true)='0'
        AND coalesce(current_setting('rootcx.delegator_uid',true),'')=''
        AND coalesce(current_setting('rootcx.effective_perms',true),'')=''
        AND coalesce(current_setting('rootcx.cross_app_grant_id',true),'')=''
        AND coalesce(current_setting('rootcx.publication_id',true),'')=''
        AND coalesce(current_setting('rootcx.approved_action_id',true),'')=''
        AND rootcx_system.has_permission(u.id,'app:'||c.app||':invoke'))
$$;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA pooled FROM PUBLIC;
