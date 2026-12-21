-- Installed in the pooled bootstrap transaction on fresh and upgraded tenants.
-- No FK to ephemeral requests, users, installations, or grants. Removing them
-- must not erase the evidence an operator needs to investigate a decision.
CREATE TABLE IF NOT EXISTS rootcx_system.governance_evidence (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    at timestamptz NOT NULL DEFAULT clock_timestamp(),
    kind text NOT NULL, trace uuid, parent_trace uuid,
    actor uuid, delegator uuid, subject uuid, app_id text, installation uuid,
    revision uuid, plan text, action text NOT NULL, permission text, allowed boolean,
    authority jsonb, authority_sha256 text, details jsonb NOT NULL,
    db_principal name NOT NULL DEFAULT session_user
);
CREATE INDEX IF NOT EXISTS evidence_trace ON rootcx_system.governance_evidence(trace,id);
CREATE INDEX IF NOT EXISTS evidence_parent ON rootcx_system.governance_evidence(parent_trace,id)
    WHERE parent_trace IS NOT NULL;
CREATE INDEX IF NOT EXISTS evidence_app ON rootcx_system.governance_evidence(app_id,id);
REVOKE ALL ON rootcx_system.governance_evidence, rootcx_system.audit_log FROM PUBLIC;
REVOKE ALL ON SEQUENCE rootcx_system.governance_evidence_id_seq FROM PUBLIC;
CREATE OR REPLACE FUNCTION rootcx_system.reject_evidence_edit() RETURNS trigger
LANGUAGE plpgsql SET search_path=pg_catalog AS $$
BEGIN
    RAISE EXCEPTION 'governance evidence is append-only' USING ERRCODE='42501';
END $$;
CREATE OR REPLACE TRIGGER evidence_immutable BEFORE UPDATE OR DELETE OR TRUNCATE
    ON rootcx_system.governance_evidence FOR EACH STATEMENT
    EXECUTE FUNCTION rootcx_system.reject_evidence_edit();
CREATE OR REPLACE TRIGGER evidence_immutable BEFORE UPDATE OR DELETE OR TRUNCATE
    ON rootcx_system.audit_log FOR EACH STATEMENT
    EXECUTE FUNCTION rootcx_system.reject_evidence_edit();

CREATE OR REPLACE FUNCTION rootcx_system.evidence_principal(uid uuid) RETURNS jsonb
LANGUAGE sql STABLE STRICT SET search_path=pg_catalog AS $$
    SELECT jsonb_build_object('id',uid,'kind',u.kind,'enabled',u.id IS NOT NULL AND u.disabled_at IS NULL,
        'assigned',a.roles,
        'roles',ARRAY(SELECT unnest(rootcx_system.expand_roles(a.roles)) ORDER BY 1),
        'permissions',ARRAY(SELECT unnest(rootcx_system.resolve_permissions(uid)) ORDER BY 1))
    FROM (SELECT ARRAY(SELECT role FROM rootcx_system.rbac_assignments WHERE user_id=uid ORDER BY role) roles) a
    LEFT JOIN rootcx_system.users u ON u.id=uid
$$;

-- An allow or deny only describes the indicated gate. A response is transport
-- evidence. Only a separate, transactional write event proves a row effect.
CREATE OR REPLACE FUNCTION rootcx_system.append_evidence(
    event text, link uuid, who uuid, principal uuid, operation text,
    verdict boolean, required text, data jsonb
) RETURNS void LANGUAGE plpgsql SET search_path=pg_catalog AS $$
DECLARE
    app text := data->>'app_id';
    instance uuid := (data->>'installation')::uuid;
    rev uuid := (data->>'revision')::uuid;
    policy text := data->>'plan';
    auth jsonb;
BEGIN
    IF instance IS NOT NULL AND app IS NULL THEN
        SELECT app_id INTO app FROM rootcx_system.app_installations WHERE id=instance;
    ELSIF app IS NOT NULL AND instance IS NULL AND event <> 'deployment' THEN
        SELECT id INTO instance FROM rootcx_system.app_installations WHERE app_id=app AND active;
    END IF;
    IF rev IS NOT NULL AND policy IS NULL AND to_regclass('rootcx_system.orm_revisions') IS NOT NULL THEN
        SELECT plan INTO policy FROM rootcx_system.orm_revisions WHERE id=rev AND app_id=app;
    ELSIF app IS NOT NULL AND rev IS NULL AND event <> 'deployment'
       AND to_regclass('rootcx_system.orm_contracts') IS NOT NULL THEN
        SELECT c.revision,r.plan INTO rev,policy
        FROM rootcx_system.orm_contracts c JOIN rootcx_system.orm_revisions r ON r.id=c.revision
        WHERE c.app_id=app;
    END IF;
    IF event <> 'response' AND (who IS NOT NULL OR principal IS NOT NULL) THEN
        auth := jsonb_strip_nulls(jsonb_build_object(
            'actor',coalesce(data->'rbac_snapshot',rootcx_system.evidence_principal(who)),
            'subject',CASE WHEN who IS DISTINCT FROM principal THEN rootcx_system.evidence_principal(principal) END,
            'chain',data->'chain','ceiling',data->'ceiling','effective',data->'effective',
            'policy_revision',data->'policy_revision','customer_id',data->'customer_id',
            'installation',instance,'revision',rev,'plan',policy));
    END IF;
    INSERT INTO rootcx_system.governance_evidence
        (kind,trace,parent_trace,actor,delegator,subject,app_id,installation,revision,plan,
         action,permission,allowed,authority,authority_sha256,details)
    VALUES (event,link,(data->>'parent_trace')::uuid,who,
        CASE WHEN who IS DISTINCT FROM principal AND data->>'import_owner' IS NULL THEN principal END,
        principal,app,instance,rev,policy,
        operation,required,verdict,auth,encode(sha256(convert_to(auth::text,'UTF8')),'hex'),
        jsonb_strip_nulls(data - ARRAY['app_id','installation','revision','plan','parent_trace',
            'chain','ceiling','effective','policy_revision','customer_id','rbac_snapshot']));
END $$;

CREATE OR REPLACE FUNCTION rootcx_system.record_decision(
    trace uuid, subject uuid, actor uuid, permission text, allowed boolean, action text, metadata jsonb
) RETURNS void LANGUAGE sql SET search_path=pg_catalog AS $$
    SELECT rootcx_system.append_evidence('decision',trace,actor,subject,action,allowed,permission,metadata)
$$;

-- Evaluate against the same snapshot we retain, including inherited rights.
-- A check is recorded even if a later check or transaction fails.
CREATE OR REPLACE FUNCTION rootcx_system.permission_decision(
    link uuid, uid uuid, required text, app text
) RETURNS boolean LANGUAGE plpgsql SET search_path=pg_catalog AS $$
DECLARE
    snapshot jsonb := rootcx_system.evidence_principal(uid);
    rights text[] := ARRAY(SELECT jsonb_array_elements_text(snapshot->'permissions'));
    scoped text := required||':'||app;
    allowed boolean := rootcx_system.match_permission(rights,required)
        OR (scoped IS NOT NULL AND rootcx_system.match_permission(rights,scoped));
BEGIN
    PERFORM rootcx_system.record_decision(link,uid,uid,
        CASE WHEN required ~ '^[A-Za-z0-9._:*-]{1,250}$' THEN required END,allowed,'permission',
        jsonb_build_object('app_id',app,'scoped',scoped,'rbac_snapshot',snapshot));
    RETURN allowed;
END $$;

ALTER TABLE pooled.http_audit ADD COLUMN IF NOT EXISTS outcome text,
    ADD COLUMN IF NOT EXISTS access_allowed boolean;
ALTER TABLE pooled.commands ADD COLUMN IF NOT EXISTS parent_trace uuid;

CREATE OR REPLACE FUNCTION pooled.request_evidence() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE
    data jsonb := jsonb_build_object('app_id',NEW.source_app,'installation',NEW.installation,
        'parent_trace',NEW.parent_trace,'verb',NEW.verb,'target',NEW.target,'execution',NEW.execution);
BEGIN
    IF TG_OP='INSERT' THEN
        PERFORM rootcx_system.append_evidence('request',NEW.trace,NEW.actor,NEW.actor,
            NEW.route,NULL,NULL,data);
    END IF;
    IF NEW.access_allowed IS NOT NULL AND NEW.access_allowed IS DISTINCT FROM OLD.access_allowed THEN
        PERFORM rootcx_system.record_decision(NEW.trace,NEW.actor,NEW.actor,
            'app:'||NEW.source_app||':invoke',NEW.access_allowed,NEW.route,data);
    END IF;
    IF NEW.finished_at IS NOT NULL AND OLD.finished_at IS NULL THEN
        -- A proxied application can choose its own status. Only a rejection
        -- before admission can be attributed to Core at this boundary.
        IF NEW.status IN (401,403) AND NEW.access_allowed IS NULL AND NEW.parent_trace IS NULL
           AND (NEW.route LIKE '/api/%' OR NEW.route LIKE '/mcp%' OR NEW.route LIKE 'web%') THEN
            PERFORM rootcx_system.record_decision(NEW.trace,NEW.actor,NEW.actor,NULL,false,
                NEW.route,data || jsonb_build_object('status',NEW.status));
        END IF;
        PERFORM rootcx_system.append_evidence('response',NEW.trace,NEW.actor,NEW.actor,
            NEW.route,NULL,NULL,data || jsonb_build_object('status',NEW.status,
            'outcome',coalesce(NEW.outcome,CASE
                WHEN NEW.status=499 THEN 'interrupted'
                WHEN NEW.status IN (401,403) THEN 'rejected'
                WHEN NEW.status>=500 THEN 'error'
                ELSE 'complete' END)));
    END IF;
    RETURN NULL;
END $$;
CREATE OR REPLACE TRIGGER request_evidence AFTER INSERT OR UPDATE ON pooled.http_audit
    FOR EACH ROW EXECUTE FUNCTION pooled.request_evidence();

CREATE OR REPLACE FUNCTION pooled.binding_evidence() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE data jsonb;
BEGIN
    IF TG_TABLE_NAME='context' THEN
        PERFORM rootcx_system.append_evidence('binding',NEW.trace,NEW.actor,NEW.actor,
            'pooled.bind',true,'app:'||NEW.app||':invoke',jsonb_build_object(
            'installation',NEW.installation,'ceiling',NEW.ceiling,
            'customer_id',NEW.customer_id,'revision',NEW.revision));
    ELSE
        -- Never copy digests, the input value, request payloads or credentials.
        data := jsonb_build_object('installation',NEW.installation,'parent_trace',NEW.parent_trace,
            'queue_id',NEW.queue_id,'target',NEW.target,'ceiling',NEW.ceiling,
            'chain',(SELECT jsonb_agg(rootcx_system.evidence_principal(uid) ORDER BY n)
                     FROM unnest(NEW.chain) WITH ORDINALITY AS agent(uid,n)));
        IF NEW.xid IS NULL THEN
            PERFORM rootcx_system.append_evidence('callback',NEW.trace,NEW.actor,NEW.subject,
                NEW.method,NULL,NULL,data);
        ELSE
            PERFORM rootcx_system.append_evidence('binding',NEW.trace,NEW.actor,NEW.subject,
                NEW.method,true,NULL,data || jsonb_build_object('effective',
                (SELECT pooled.command_perms(NEW,i.app_id,r.entity) FROM pooled.routes r
                 JOIN rootcx_system.app_installations i ON i.id=r.installation
                 WHERE r.installation=NEW.installation AND r.method=NEW.method)));
        END IF;
    END IF;
    RETURN NULL;
END $$;
CREATE OR REPLACE TRIGGER binding_evidence AFTER INSERT ON pooled.context
    FOR EACH ROW EXECUTE FUNCTION pooled.binding_evidence();
CREATE OR REPLACE TRIGGER binding_evidence AFTER INSERT OR UPDATE OF xid,digest ON pooled.commands
    FOR EACH ROW EXECUTE FUNCTION pooled.binding_evidence();

CREATE OR REPLACE FUNCTION pooled.write_evidence() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE
    link uuid; parent uuid; instance uuid; effective text[]; customer bigint;
    principal uuid := coalesce(NEW.delegator_uid,NEW.actor_uid);
    owner_uid uuid;
BEGIN
    IF left(session_user,5)='pool_' THEN
        -- GUCs are writable by database clients. Require the authenticated
        -- backend + transaction binding, even if a query changes GUCs mid-write.
        SELECT c.trace,c.installation,NULL::uuid,c.customer_id INTO link,instance,parent,customer
        FROM pooled.context c WHERE c.xid=pg_current_xact_id_if_assigned()
            AND c.backend=pg_backend_pid() AND c.actor=NEW.actor_uid AND NEW.delegator_uid IS NULL
        UNION ALL
        SELECT c.trace,c.installation,c.parent_trace,NULL::bigint FROM pooled.commands c
        WHERE c.xid=pg_current_xact_id_if_assigned() AND c.backend=pg_backend_pid()
            AND c.actor=NEW.actor_uid AND c.subject=principal;
        IF link IS NULL OR link::text IS DISTINCT FROM NEW.trigger_ref OR
           session_user <> 'pool_'||NEW.table_schema OR pooled.live() IS NOT TRUE THEN
            RAISE EXCEPTION 'invalid audit binding' USING ERRCODE='42501';
        END IF;
    ELSE
        link := nullif(current_setting('rootcx.request_trace',true),'')::uuid;
        owner_uid := nullif(current_setting('rootcx.import_subject',true),'')::uuid;
        IF owner_uid IS NOT NULL THEN
            IF session_user <> current_user OR NOT EXISTS (
                 SELECT FROM rootcx_system.orm_imports WHERE app_id=NEW.table_schema
                   AND trace=link AND actor=NEW.actor_uid) THEN
                RAISE EXCEPTION 'invalid importer binding' USING ERRCODE='42501';
            END IF;
            principal := owner_uid;
            SELECT customer_id INTO customer FROM rootcx_system.orm_identities
             WHERE app_id=NEW.table_schema AND user_id=owner_uid;
        END IF;
    END IF;
    IF current_setting('rootcx.is_delegated',true)='1' THEN
        effective := string_to_array(current_setting('rootcx.effective_perms',true),',');
    END IF;
    PERFORM rootcx_system.append_evidence('write',link,NEW.actor_uid,principal,
        NEW.operation,NULL,NULL,jsonb_build_object('app_id',NEW.table_schema,'installation',instance,
            'parent_trace',parent,'table',NEW.table_name,'record_id',NEW.record_id,
            'audit_id',NEW.id,'effective',effective,'customer_id',customer,
            'import_owner',owner_uid,
            'columns',ARRAY(SELECT k FROM jsonb_object_keys(coalesce(NEW.new_record,NEW.old_record)) k
                WHERE NEW.new_record->k IS DISTINCT FROM NEW.old_record->k ORDER BY k)));
    RETURN NULL;
END $$;
CREATE OR REPLACE TRIGGER write_evidence AFTER INSERT ON rootcx_system.audit_log
    FOR EACH ROW EXECUTE FUNCTION pooled.write_evidence();

-- Project only identifiers, grants and lifecycle facts. Descriptions, contact
-- details, contracts, raw routes and user-controlled data stay out of evidence.
CREATE OR REPLACE FUNCTION rootcx_system.control_evidence() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
DECLARE
    link uuid := nullif(current_setting('rootcx.request_trace',true),'')::uuid;
    who uuid := nullif(current_setting('rootcx.actor_uid',true),'')::uuid;
    fields text[] := string_to_array(TG_ARGV[1],',');
    prior jsonb; updated jsonb; item jsonb; data jsonb;
BEGIN
    SELECT jsonb_object_agg(key,value) INTO prior FROM jsonb_each(to_jsonb(OLD)) WHERE key=ANY(fields);
    SELECT jsonb_object_agg(key,value) INTO updated FROM jsonb_each(to_jsonb(NEW)) WHERE key=ANY(fields);
    IF prior IS NOT DISTINCT FROM updated THEN RETURN NULL; END IF;
    item := coalesce(updated,prior);
    data := jsonb_build_object('before',prior,'after',updated,'app_id',item->>'app_id',
        'installation',item->>'installation');
    IF TG_TABLE_NAME='orm_imports' THEN
        link := (item->>'trace')::uuid;
        who := (item->>'actor')::uuid;
    ELSIF TG_TABLE_NAME='app_installations' THEN
        data := data || jsonb_build_object('installation',item->>'id');
    ELSIF TG_TABLE_NAME IN ('oci_deployments','orm_revisions','source_builds') THEN
        data := data || jsonb_build_object('revision',item->>'id','plan',item->>'plan');
        IF TG_TABLE_NAME='orm_revisions' THEN who := (item->>'executor')::uuid; END IF;
        IF TG_TABLE_NAME='oci_deployments' AND TG_OP='UPDATE' AND who IS NULL THEN
            who := (item->>'operator_id')::uuid;
            link := (item->>'operator_trace')::uuid;
        END IF;
        IF TG_OP='INSERT' AND TG_TABLE_NAME IN ('oci_deployments','source_builds') THEN
            who := (item->>'actor')::uuid;
            link := (item->>'id')::uuid;
        END IF;
    END IF;
    PERFORM rootcx_system.append_evidence(TG_ARGV[0],link,who,who,TG_TABLE_NAME||'.'||TG_OP,NULL,NULL,data);
    RETURN NULL;
END $$;
DO $$
DECLARE spec record;
BEGIN
    FOR spec IN SELECT * FROM (VALUES
        ('rootcx_system.rbac_assignments','rbac','user_id,role'),
        ('rootcx_system.rbac_roles','rbac','name,inherits,permissions'),
        ('rootcx_system.users','identity','id,kind,disabled_at,owner_of_record'),
        ('rootcx_system.delegations','delegation','id,delegator_uid,delegatee_uid,trigger_type,trigger_ref,expires_at,revoked_at'),
        ('rootcx_system.action_approvals','approval','id,app_id,action_id,installation_id,revision,permissions,approved_by,revoked_at,revoked_by'),
        ('rootcx_system.action_executions','execution','id,approval_id,user_id,actor_id,delegator_id,success'),
        ('rootcx_system.workflow_executions','workflow','id,workflow_id,app_id,status,run_as_user_id'),
        ('rootcx_system.cross_app_collection_grants','grant','id,consumer_app,provider_app,entity,actions,status,version,requested_by,approved_by'),
        ('rootcx_system.orm_identities','identity','app_id,user_id,customer_id'),
        ('rootcx_system.app_installations','installation','app_id,id,generation,active'),
        ('rootcx_system.source_builds','deployment','id,app_id,request_id,actor,state,source_sha256,digest,published_at'),
        ('rootcx_system.oci_deployments','deployment','id,app_id,request_id,actor,reviewer,state,digest,plan,parent,build_id,operator_id,operator_trace,verified_source_sha256'),
        ('rootcx_system.orm_revisions','deployment','id,app_id,actor,reviewer,executor,digest,plan,parent'),
        ('rootcx_system.orm_contracts','activation','app_id,revision,enabled'),
        ('rootcx_system.orm_imports','import','app_id,revision,trace,actor,sha256'),
        ('pooled.direct_policies','policy','installation,revision')
    ) AS rules(tab,kind,fields) LOOP
        IF to_regclass(spec.tab) IS NOT NULL THEN
            EXECUTE format('CREATE OR REPLACE TRIGGER control_evidence AFTER INSERT OR UPDATE OR DELETE
                ON %s FOR EACH ROW EXECUTE FUNCTION rootcx_system.control_evidence(%L,%L)',
                spec.tab,spec.kind,spec.fields);
        END IF;
    END LOOP;
END $$;

REVOKE ALL ON FUNCTION rootcx_system.reject_evidence_edit(),rootcx_system.control_evidence(),
    rootcx_system.evidence_principal(uuid),rootcx_system.permission_decision(uuid,uuid,text,text),
    rootcx_system.append_evidence(text,uuid,uuid,uuid,text,boolean,text,jsonb),
    rootcx_system.record_decision(uuid,uuid,uuid,text,boolean,text,jsonb),
    pooled.request_evidence(),pooled.binding_evidence(),pooled.write_evidence() FROM PUBLIC;

-- Shared by the publication gate and the transaction opening the workload route.
CREATE OR REPLACE FUNCTION rootcx_system.delivery_allowed(release_id uuid)
RETURNS boolean LANGUAGE sql VOLATILE SET search_path=pg_catalog AS $$
 SELECT EXISTS (
   SELECT FROM rootcx_system.oci_deployments d
   JOIN rootcx_system.users a ON a.id=d.actor
   JOIN rootcx_system.users o ON o.id=d.operator_id
   WHERE d.id=release_id AND d.state='applying' AND d.expires_at>clock_timestamp()
     AND a.disabled_at IS NULL AND o.disabled_at IS NULL AND a.id<>o.id
     AND NOT EXISTS (
       SELECT FROM (VALUES (d.actor,d.actor_session), (d.reviewer,d.reviewer_session),
                           (d.operator_id,d.operator_session)) AS party(principal,session_id)
       WHERE party.session_id IS NOT NULL AND NOT EXISTS (
         SELECT FROM rootcx_system.sessions s WHERE s.user_id=party.principal
           AND s.id=party.session_id AND s.expires_at>clock_timestamp()))
     AND o.kind='human' AND NOT o.is_system AND rootcx_system.has_permission(o.id,'*')
     AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals p
                     WHERE p.user_id IN (a.id,o.id,d.reviewer))
     AND (rootcx_system.has_permission(a.id,'admin:workloads.deploy')
          OR rootcx_system.has_permission(a.id,'admin:workloads.deploy:'||d.app_id))
     AND (d.build_id IS NULL OR EXISTS (
        SELECT FROM rootcx_system.source_builds b WHERE b.id=d.build_id AND b.state='ready'
          AND b.actor=d.actor AND b.request_id=d.request_id AND b.app_id=d.app_id
          AND b.digest=d.digest AND b.expires_at>clock_timestamp()
          AND (b.session_id IS NULL OR EXISTS (SELECT FROM rootcx_system.sessions s
               WHERE s.user_id=a.id AND s.id=b.session_id AND s.expires_at>clock_timestamp()))
          AND a.kind='human' AND NOT a.is_system))
     AND (d.contract IS NULL OR EXISTS (
        SELECT FROM rootcx_system.users r WHERE r.id=d.reviewer AND r.id NOT IN (a.id,o.id)
          AND a.kind='human' AND NOT a.is_system AND r.kind='human' AND NOT r.is_system
          AND r.disabled_at IS NULL
          AND (rootcx_system.has_permission(r.id,'admin:workloads.approve')
               OR rootcx_system.has_permission(r.id,'admin:workloads.approve:'||d.app_id))
          AND (NOT jsonb_path_exists(d.contract,'$.tables.*.provision')
               OR rootcx_system.has_permission(r.id,'admin:workloads.identities')
               OR rootcx_system.has_permission(r.id,'admin:workloads.identities:'||d.app_id))))
 )
$$;
REVOKE ALL ON FUNCTION rootcx_system.delivery_allowed(uuid) FROM PUBLIC;
