BEGIN;
DO $$ BEGIN
IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='{login}') THEN
  CREATE ROLE "{login}" NOLOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT;
  COMMENT ON ROLE "{login}" IS 'RootCX native workload';
ELSIF NOT EXISTS(SELECT FROM pg_roles r WHERE r.rolname='{login}'
  AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolinherit OR r.rolcreaterole OR r.rolcreatedb OR r.rolreplication)
  AND NOT EXISTS(SELECT FROM pg_auth_members m WHERE m.member=r.oid OR m.roleid=r.oid)
  AND shobj_description(r.oid,'pg_authid')='RootCX native workload')
THEN RAISE EXCEPTION 'Unexpected workload role or membership';
END IF; END $$;
ALTER ROLE "{login}" LOGIN PASSWORD '{secret}';
GRANT USAGE ON SCHEMA pooled,rootcx_system,"{app}" TO "{login}";
GRANT EXECUTE ON FUNCTION pooled.bind(text),pooled.live(),pooled.target(),rootcx_system.check_access(text),
  rootcx_system.check_cross_app_access(text),rootcx_system.check_publication_access(text),
  rootcx_system.check_approved_action_access(text) TO "{login}";
DO $$ DECLARE tab record; BEGIN FOR tab IN SELECT c.oid::regclass rel,
  string_agg(quote_ident(a.attname),',') cols FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
  JOIN pg_attribute a ON c.oid=a.attrelid AND a.attnum>0 AND NOT a.attisdropped
  WHERE n.nspname='{app}' AND c.relkind IN ('r','p') GROUP BY c.oid LOOP
  EXECUTE format('REVOKE ALL PRIVILEGES (%s) ON %s FROM %I',tab.cols,tab.rel,'{login}');
  EXECUTE format('REVOKE ALL PRIVILEGES ON %s FROM %I',tab.rel,'{login}');
  EXECUTE format('DROP POLICY IF EXISTS rootcx_native_insert ON %s',tab.rel);
  EXECUTE format('DROP POLICY IF EXISTS rootcx_native_delete ON %s',tab.rel);
  EXECUTE format('DROP POLICY IF EXISTS rootcx_native_request ON %s',tab.rel);
  EXECUTE format('DROP TRIGGER IF EXISTS rootcx_native_effect ON %s',tab.rel);
  EXECUTE format('DROP TRIGGER IF EXISTS rootcx_native_columns ON %s',tab.rel);
END LOOP; END $$;
INSERT INTO pooled.workloads SELECT id,'{address}'::inet FROM rootcx_system.app_installations WHERE app_id='{app}' AND active;
DO $$ BEGIN IF NOT EXISTS (SELECT FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation WHERE i.app_id='{app}' AND i.active) THEN RAISE EXCEPTION 'active installation required'; END IF; END $$;
