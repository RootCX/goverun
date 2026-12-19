-- Run as the database owner on a disposable pooled tenant. Uses real logins,
-- transactions, ticket binding, audit triggers and the callback verifier.
\set ON_ERROR_STOP on
SET plpgsql.check_asserts = on;
DO $$
DECLARE assigned text[];
BEGIN
  SELECT array_agg('scope_' || i) INTO assigned FROM generate_series(1,200) i;
  IF cardinality(rootcx_system.expand_roles(assigned || assigned)) IS DISTINCT FROM 200 THEN
    RAISE EXCEPTION 'role expansion dropped or duplicated an assigned role';
  END IF;
END $$;
CREATE ROLE pool_evidence NOLOGIN;
CREATE SCHEMA evidence;
CREATE TABLE evidence.notes(id uuid PRIMARY KEY, body text, secret text);
SELECT rootcx_system.enable_tracking('evidence.notes');
INSERT INTO rootcx_system.sensitive_fields(app_id,entity,fields) VALUES ('evidence','notes','{secret}');
GRANT USAGE ON SCHEMA evidence,pooled,rootcx_system TO pool_evidence;
GRANT SELECT,INSERT,UPDATE ON evidence.notes TO pool_evidence;
GRANT EXECUTE ON FUNCTION pooled.bind(text) TO pool_evidence;

\set user '00000000-0000-4000-8000-000000000101'
\set agent '00000000-0000-4000-8000-000000000102'
\set admin '00000000-0000-4000-8000-000000000103'
\set install '00000000-0000-4000-8000-000000000104'
\set revision '00000000-0000-4000-8000-000000000105'
\set mutation '00000000-0000-4000-8000-000000000106'
\set human '00000000-0000-4000-8000-000000000107'
\set child '00000000-0000-4000-8000-000000000108'
\set denied '00000000-0000-4000-8000-000000000109'
\set interrupted '00000000-0000-4000-8000-000000000110'
\set note '00000000-0000-4000-8000-000000000111'

INSERT INTO rootcx_system.users(id,email,kind) VALUES
    (:'user','private-identity@test.invalid','human'),
    (:'admin','admin@test.invalid','human'),(:'agent','agent@test.invalid','agent');
BEGIN;
SELECT set_config('rootcx.actor_uid',:'admin',true),set_config('rootcx.request_trace',:'mutation',true);
INSERT INTO rootcx_system.rbac_roles(name,inherits,permissions,description) VALUES
    ('proof_access','{}','{app:evidence:invoke,app:evidence:notes.read,app:evidence:notes.update,app:agent:invoke,tool:call_action,admin:workloads.deploy:evidence}','private-description'),
    ('proof_editor','{proof_access}','{}',NULL);
INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES (:'user','proof_editor'),(:'agent','proof_editor');
INSERT INTO rootcx_system.oci_deployments(id,app_id,request_id,actor,plan,digest,expires_at,contract)
    VALUES(:'revision','evidence',gen_random_uuid(),:'admin','reviewed-plan','local',now()+interval '1 hour','{"private-contract":true}');
UPDATE rootcx_system.oci_deployments SET state='deployed' WHERE id=:'revision';
INSERT INTO rootcx_system.orm_revisions(id,app_id,actor,executor,plan,digest,contract)
    VALUES(:'revision','evidence',:'admin',:'admin','reviewed-plan','local','{"private-contract":true}');
INSERT INTO rootcx_system.orm_contracts(app_id,revision,enabled) VALUES ('evidence',:'revision',true);
INSERT INTO rootcx_system.app_installations(id,app_id,generation) VALUES(:'install','evidence',1);
INSERT INTO rootcx_system.orm_identities(app_id,user_id,customer_id) VALUES('evidence',:'user',42);
INSERT INTO pooled.workloads(installation,address) VALUES(:'install','127.0.0.1');
INSERT INTO pooled.routes(installation,method,entity,write_field,address)
    VALUES (:'install','review','notes','body','127.0.0.1');
COMMIT;

INSERT INTO pooled.http_audit(trace,verb,route,source_app) VALUES
    (:'human','POST','/api/v1/native/pooled/{app}/{*path}','evidence'),
    (:'interrupted','POST','/api/v1/native/pooled/{app}/{*path}','evidence');
UPDATE pooled.http_audit SET actor=:'user',installation=:'install',access_allowed=true WHERE trace IN (:'human',:'interrupted');
DO $$
DECLARE person uuid := '00000000-0000-4000-8000-000000000101';
    human uuid := '00000000-0000-4000-8000-000000000107';
BEGIN
    ASSERT rootcx_system.permission_decision(human,person,'app:evidence:invoke',NULL);
    ASSERT rootcx_system.permission_decision(human,person,'admin:workloads.deploy','evidence');
    ASSERT NOT rootcx_system.permission_decision(human,person,'admin:workloads.deploy','other');
    ASSERT NOT rootcx_system.permission_decision(human,person,'*',NULL);
END $$;
INSERT INTO pooled.requests(digest,installation,subject,trace,expires) VALUES
    (sha256('private-ticket'),:'install',:'user',:'human',now()+interval '1 minute'),
    (sha256('private-rollback'),:'install',:'user',:'interrupted',now()+interval '1 minute');

SET SESSION AUTHORIZATION pool_evidence;
BEGIN;
SELECT pooled.bind('private-rollback');
INSERT INTO evidence.notes VALUES(:'note','private-rollback-value','private-secret');
ROLLBACK;
BEGIN;
SELECT pooled.bind('private-ticket');
-- A caller can issue SET even where it cannot call set_config().
SET LOCAL rootcx.request_trace = :'interrupted';
DO $$ BEGIN
    BEGIN
        SET LOCAL rootcx.trigger_ref = '00000000-0000-4000-8000-000000000110';
        INSERT INTO evidence.notes VALUES(gen_random_uuid(),'forged','bad');
        RAISE EXCEPTION 'forged trace accepted';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
    BEGIN
        INSERT INTO rootcx_system.governance_evidence(kind,action,details) VALUES('write','fake','{}');
        RAISE EXCEPTION 'app can forge evidence';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
    BEGIN
        PERFORM rootcx_system.record_decision(NULL,NULL,NULL,'fake',true,'fake','{}');
        RAISE EXCEPTION 'app can forge a decision';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
    BEGIN
        PERFORM * FROM rootcx_system.governance_evidence;
        RAISE EXCEPTION 'app can read evidence';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
END $$;
INSERT INTO evidence.notes VALUES(:'note','private-record','private-secret');
COMMIT;
RESET SESSION AUTHORIZATION;
UPDATE pooled.http_audit SET status=499,finished_at=clock_timestamp() WHERE trace IN (:'human',:'interrupted');

INSERT INTO pooled.commands(trace,parent_trace,digest,installation,method,subject,actor,chain,agent_apps,
    ceiling,target,deadline,input_value)
VALUES(:'child',:'human',sha256('cmd:private-command'),:'install','review',:'user',:'agent',
    ARRAY[:'agent'::uuid],'{agent}','{app:evidence:*}',:'note',now()+interval '1 minute','private-command-input');
SET SESSION AUTHORIZATION pool_evidence;
BEGIN;
SELECT pooled.bind('cmd:private-command');
UPDATE evidence.notes SET body='private-command-input' WHERE id=:'note';
COMMIT;
RESET SESSION AUTHORIZATION;

BEGIN;
SELECT set_config('rootcx.actor_uid',:'admin',true),set_config('rootcx.request_trace',:'mutation',true);
UPDATE rootcx_system.rbac_roles SET permissions='{}' WHERE name='proof_access';
DELETE FROM rootcx_system.rbac_assignments WHERE user_id=:'user';
COMMIT;
INSERT INTO pooled.http_audit(trace,verb,route,source_app) VALUES(:'denied','GET','web','evidence');
UPDATE pooled.http_audit SET actor=:'user',installation=:'install',access_allowed=false WHERE trace=:'denied';
UPDATE pooled.http_audit SET status=403,finished_at=clock_timestamp() WHERE trace=:'denied';

DO $$
DECLARE person uuid := '00000000-0000-4000-8000-000000000101';
    agent uuid := '00000000-0000-4000-8000-000000000102';
    admin uuid := '00000000-0000-4000-8000-000000000103';
    human uuid := '00000000-0000-4000-8000-000000000107';
    child uuid := '00000000-0000-4000-8000-000000000108';
    denied uuid := '00000000-0000-4000-8000-000000000109';
    interrupted uuid := '00000000-0000-4000-8000-000000000110';
BEGIN
    ASSERT (SELECT count(*) FROM rootcx_system.governance_evidence WHERE kind='write' AND app_id='evidence')=2;
    ASSERT NOT EXISTS (SELECT FROM rootcx_system.governance_evidence WHERE trace=interrupted AND kind IN ('write','binding'));
    ASSERT EXISTS (SELECT FROM rootcx_system.governance_evidence WHERE trace=human AND kind='response'
        AND allowed IS NULL AND details->>'outcome'='interrupted');
    ASSERT EXISTS (SELECT FROM rootcx_system.governance_evidence WHERE trace=human AND kind='decision'
        AND allowed AND actor=person AND authority->'actor'->'roles' ? 'proof_access'
        AND authority->'actor'->'permissions' ? 'app:evidence:invoke'
        AND plan='reviewed-plan' AND authority_sha256=encode(sha256(convert_to(authority::text,'UTF8')),'hex'));
    ASSERT EXISTS (SELECT FROM rootcx_system.governance_evidence e JOIN rootcx_system.audit_log a
        ON a.id=(e.details->>'audit_id')::bigint WHERE e.trace=human AND e.kind='write' AND e.actor=person
        AND e.delegator IS NULL AND e.installation IS NOT NULL AND e.plan='reviewed-plan'
        AND a.trigger_ref=human::text AND NOT (a.new_record ? 'secret')
        AND NOT (e.details->'columns' ? 'secret') AND e.authority->>'customer_id'='42');
    ASSERT EXISTS (SELECT FROM rootcx_system.governance_evidence WHERE kind='binding' AND trace=child
        AND parent_trace=human AND actor=agent AND delegator=person AND authority->'chain'->0->>'id'=agent::text);
    ASSERT EXISTS (SELECT FROM rootcx_system.governance_evidence WHERE kind='write' AND trace=child
        AND parent_trace=human AND actor=agent AND delegator=person
        AND authority->'effective' ? 'app:evidence:notes.update');
    ASSERT EXISTS (SELECT FROM rootcx_system.governance_evidence WHERE trace=denied AND kind='decision'
        AND NOT allowed AND actor=person AND authority->'actor'->'permissions'='[]'::jsonb);
    ASSERT EXISTS (SELECT FROM rootcx_system.governance_evidence WHERE trace=human AND kind='decision'
        AND NOT allowed AND actor=person AND permission='*' AND authority->'actor'->'roles' ? 'proof_editor');
    ASSERT EXISTS (SELECT FROM rootcx_system.governance_evidence WHERE actor=admin AND trace IS NOT NULL
        AND action='rbac_assignments.DELETE' AND details->'before'->>'user_id'=person::text);
    ASSERT EXISTS (SELECT FROM rootcx_system.governance_evidence WHERE actor=admin AND kind='deployment'
        AND action='oci_deployments.UPDATE' AND details->'after'->>'state'='deployed');
    ASSERT EXISTS (SELECT FROM rootcx_system.governance_evidence WHERE actor=admin AND kind='identity'
        AND action='orm_identities.INSERT' AND details->'after'->>'customer_id'='42');
    ASSERT NOT EXISTS (SELECT FROM rootcx_system.governance_evidence e WHERE to_jsonb(e)::text LIKE '%private-%');
    BEGIN
        DELETE FROM rootcx_system.governance_evidence WHERE trace=human;
        RAISE EXCEPTION 'evidence deletion accepted';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
    BEGIN
        UPDATE rootcx_system.governance_evidence SET allowed=true WHERE trace=denied;
        RAISE EXCEPTION 'evidence update accepted';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
    BEGIN
        TRUNCATE rootcx_system.governance_evidence;
        RAISE EXCEPTION 'evidence truncation accepted';
    EXCEPTION WHEN insufficient_privilege THEN NULL; END;
END $$;
SELECT 'PASS transactional evidence, archived grants, assignment history, denials, delegation and tamper resistance';
