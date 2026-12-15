-- Operator registrations tie a native callback to one immutable installation.
CREATE TABLE pooled.routes (
    installation uuid NOT NULL REFERENCES rootcx_system.app_installations(id),
    method text NOT NULL, entity name NOT NULL, write_field name NOT NULL, address inet NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    PRIMARY KEY (installation, method)
);
CREATE TABLE pooled.commands (
    trace uuid PRIMARY KEY, digest bytea NOT NULL UNIQUE,
    installation uuid NOT NULL, method text NOT NULL, subject uuid NOT NULL,
    actor uuid NOT NULL, chain uuid[] NOT NULL, agent_apps text[] NOT NULL,
    ceiling text[], target uuid NOT NULL, deadline timestamptz NOT NULL,
    queue_id bigint, input_value text NOT NULL, xid xid8 UNIQUE, backend integer,
    UNIQUE (installation,queue_id), FOREIGN KEY (installation, method) REFERENCES pooled.routes
);

-- A broad grant includes the owner-only projection when another principal or
-- the original delegated ceiling is narrower. A subsequent grant never expands it.
CREATE FUNCTION pooled.command_perms(c pooled.commands, app text, entity name) RETURNS text[]
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
    SELECT ARRAY(SELECT base || suffix FROM
      (SELECT 'app:' || app || ':' || entity || '.' || verb AS base FROM unnest(ARRAY['read','update']) verb) p,
      unnest(ARRAY['','.own']) suffix
      WHERE NOT EXISTS (SELECT 1 FROM unnest(array_prepend(c.subject,c.chain)) who
          WHERE NOT (rootcx_system.has_permission(who,base) OR rootcx_system.has_permission(who,base || suffix)))
        AND (c.ceiling IS NULL OR rootcx_system.match_permission(c.ceiling,base)
             OR rootcx_system.match_permission(c.ceiling,base || suffix))
      ORDER BY 1)
$$;

CREATE FUNCTION pooled.command_allowed(c pooled.commands, app text) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
    SELECT c.deadline > statement_timestamp() AND EXISTS (SELECT FROM pooled.routes r WHERE r.installation=c.installation AND r.method=c.method AND r.enabled) AND EXISTS
        (SELECT FROM rootcx_system.app_installations i WHERE i.id=c.installation AND i.app_id=app AND i.active)
      AND NOT EXISTS (SELECT FROM unnest(array_prepend(c.subject,c.chain)) who
            WHERE NOT EXISTS (SELECT FROM rootcx_system.users u WHERE u.id=who AND u.disabled_at IS NULL)
               OR NOT (rootcx_system.has_permission(who,'app:' || app || ':invoke')
                   OR (c.method <> '@job' AND rootcx_system.has_permission(who,'app:' || app || ':action:' || c.method))))
      AND (c.ceiling IS NULL OR rootcx_system.match_permission(c.ceiling,'app:' || app || ':invoke')
            OR (c.method <> '@job' AND rootcx_system.match_permission(c.ceiling,'app:' || app || ':action:' || c.method)))
      AND NOT EXISTS (SELECT FROM generate_subscripts(c.agent_apps,1) n
           WHERE EXISTS (SELECT FROM unnest(array_prepend(c.subject,c.chain[1:n-1])) parent
               WHERE NOT rootcx_system.has_permission(parent,'app:' || c.agent_apps[n] || ':invoke')))
      AND (cardinality(c.chain)=0 OR NOT EXISTS (SELECT FROM unnest(array_prepend(c.subject,c.chain)) who
           WHERE NOT rootcx_system.has_permission(who,'tool:call_action')))
$$;

ALTER FUNCTION pooled.bind(text) RENAME TO bind_human;
ALTER FUNCTION pooled.live() RENAME TO human_live;

CREATE FUNCTION pooled.bind(ticket text) RETURNS integer
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE c pooled.commands; app text; entity name; perms text[];
BEGIN
    IF EXISTS (SELECT FROM pooled.commands WHERE xid=pg_current_xact_id_if_assigned())
        OR EXISTS (SELECT FROM pooled.context WHERE xid=pg_current_xact_id_if_assigned()) THEN
        RAISE EXCEPTION 'transaction already bound' USING ERRCODE='42501';
    END IF;
    IF left(ticket,4) <> 'cmd:' THEN RETURN pooled.bind_human(ticket); END IF;
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'invalid transaction isolation' USING ERRCODE='42501';
    END IF;
    UPDATE pooled.commands SET xid=pg_current_xact_id(), backend=pg_backend_pid()
        WHERE digest=sha256(convert_to(ticket,'UTF8')) AND xid IS NULL RETURNING * INTO c;
    SELECT i.app_id,r.entity INTO app,entity FROM pooled.routes r JOIN rootcx_system.app_installations i ON i.id=r.installation
        WHERE r.installation=c.installation AND r.method=c.method;
    IF app IS NULL OR session_user <> 'pool_' || app OR NOT pooled.command_allowed(c,app) THEN
        RAISE EXCEPTION 'invalid callback context' USING ERRCODE='42501';
    END IF;
    perms := pooled.command_perms(c,app,entity);
    PERFORM set_config('rootcx.user_id',c.subject::text,true),set_config('rootcx.app_id',app,true),
            set_config('rootcx.actor_uid',c.actor::text,true),
            set_config('rootcx.delegator_uid',CASE WHEN cardinality(c.chain)>0 THEN c.subject::text ELSE '' END,true),
            set_config('rootcx.trigger_ref',c.trace::text,true),set_config('rootcx.is_delegated','1',true),
            set_config('rootcx.effective_perms',array_to_string(perms,','),true);
    RETURN pg_backend_pid();
END
$$;
CREATE FUNCTION pooled.live() RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
    SELECT pooled.human_live() OR EXISTS (
        SELECT FROM pooled.commands c JOIN pooled.routes r ON (r.installation,r.method)=(c.installation,c.method)
        JOIN rootcx_system.app_installations i ON i.id=c.installation
        WHERE c.xid=pg_current_xact_id_if_assigned() AND c.backend=pg_backend_pid()
          AND session_user='pool_' || i.app_id AND pooled.command_allowed(c,i.app_id)
          AND current_setting('rootcx.app_id',true)=i.app_id
          AND current_setting('rootcx.user_id',true)=c.subject::text
          AND current_setting('rootcx.actor_uid',true)=c.actor::text
          AND current_setting('rootcx.delegator_uid',true)=CASE WHEN cardinality(c.chain)>0 THEN c.subject::text ELSE '' END
          AND current_setting('rootcx.trigger_ref',true)=c.trace::text
          AND current_setting('rootcx.is_delegated',true)='1'
          AND coalesce(current_setting('rootcx.approved_action_id',true),'')=''
          AND coalesce(current_setting('rootcx.cross_app_grant_id',true),'')=''
          AND coalesce(current_setting('rootcx.publication_id',true),'')=''
          AND current_setting('rootcx.effective_perms',true)=array_to_string(pooled.command_perms(c,i.app_id,r.entity),','))
$$;
CREATE FUNCTION pooled.target() RETURNS uuid
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
    SELECT target FROM pooled.commands WHERE xid=pg_current_xact_id_if_assigned() AND backend=pg_backend_pid()
$$;
CREATE FUNCTION pooled.applied(p_trace uuid) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog AS $$
    SELECT count(*)=1 FROM rootcx_system.audit_log a
        JOIN pooled.commands c ON c.trace::text=a.trigger_ref
        JOIN pooled.routes r ON (r.installation,r.method)=(c.installation,c.method)
        JOIN rootcx_system.app_installations i ON i.id=c.installation
        WHERE c.trace=p_trace AND c.xid IS NOT NULL AND a.table_schema=i.app_id AND a.table_name=r.entity::text
          AND a.operation='UPDATE' AND a.record_id=c.target::text AND a.actor_uid=c.actor
          AND a.delegator_uid IS NOT DISTINCT FROM CASE WHEN cardinality(c.chain)>0 THEN c.subject END
          AND a.new_record->>r.write_field::text=c.input_value
$$;
CREATE FUNCTION pooled.check_columns() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE c pooled.commands; r pooled.routes;
BEGIN
    SELECT * INTO c FROM pooled.commands WHERE xid=pg_current_xact_id_if_assigned();
    IF FOUND THEN
        SELECT * INTO STRICT r FROM pooled.routes WHERE (installation,method)=(c.installation,c.method);
        IF TG_TABLE_NAME<>r.entity OR OLD.id<>c.target OR NEW.id<>c.target
           OR to_jsonb(NEW)->>r.write_field::text IS DISTINCT FROM c.input_value
           OR (to_jsonb(NEW)-r.write_field::text-'updated_at') IS DISTINCT FROM (to_jsonb(OLD)-r.write_field::text-'updated_at')
        THEN RAISE EXCEPTION 'callback column mismatch' USING ERRCODE='42501'; END IF;
    END IF;
    RETURN NEW;
END $$;
CREATE FUNCTION pooled.check_effect() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE c pooled.commands;
BEGIN
    SELECT * INTO c FROM pooled.commands WHERE xid=pg_current_xact_id_if_assigned();
    IF FOUND AND (NOT pooled.live() OR NOT pooled.applied(c.trace)) THEN
        RAISE EXCEPTION 'callback authority or effect mismatch' USING ERRCODE='42501';
    END IF;
    RETURN NULL;
END
$$;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA pooled FROM PUBLIC;
