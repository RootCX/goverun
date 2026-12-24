BEGIN;
UPDATE rootcx_system.orm_contracts SET enabled=false WHERE app_id='{app}';
UPDATE pooled.routes SET enabled=false WHERE installation IN (SELECT id FROM rootcx_system.app_installations WHERE app_id='{app}');
UPDATE pooled.commands SET deadline=least(deadline,now()) WHERE xid IS NULL AND installation IN (SELECT id FROM rootcx_system.app_installations WHERE app_id='{app}');
DELETE FROM pooled.workloads WHERE installation IN (SELECT id FROM rootcx_system.app_installations WHERE app_id='{app}');
DO $$ BEGIN IF EXISTS(SELECT FROM pg_roles WHERE rolname='{login}') THEN
  IF shobj_description((SELECT oid FROM pg_roles WHERE rolname='{login}'),'pg_authid') IS DISTINCT FROM 'RootCX native workload' THEN RAISE EXCEPTION 'role name occupied'; END IF;
  ALTER ROLE "{login}" NOLOGIN PASSWORD NULL;
END IF; END $$; COMMIT;
SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename='{login}';
