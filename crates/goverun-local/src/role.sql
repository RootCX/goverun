DO $$ BEGIN
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname='pool_{app}') THEN
    CREATE ROLE {role} NOLOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT;
    COMMENT ON ROLE {role} IS 'Goverun local app';
  ELSIF NOT EXISTS (SELECT FROM pg_roles WHERE rolname='pool_{app}' AND NOT rolsuper
    AND NOT (rolbypassrls OR rolinherit OR rolcreaterole OR rolcreatedb OR rolreplication)
    AND NOT EXISTS (SELECT FROM pg_auth_members m WHERE m.member=pg_roles.oid OR m.roleid=pg_roles.oid)
    AND shobj_description(oid,'pg_authid')='Goverun local app')
  THEN RAISE EXCEPTION 'Unmanaged database role'; END IF;
END $$;
ALTER ROLE {role} LOGIN PASSWORD '{secret}' CONNECTION LIMIT 8;
ALTER ROLE {role} SET statement_timeout='15s';
ALTER ROLE {role} SET idle_in_transaction_session_timeout='15s';
GRANT USAGE ON SCHEMA pooled,rootcx_system,{schema} TO {role};
GRANT EXECUTE ON FUNCTION pooled.bind(text),pooled.live(),pooled.target(),rootcx_system.check_access(text),
  rootcx_system.check_cross_app_access(text),rootcx_system.check_publication_access(text),
  rootcx_system.check_approved_action_access(text) TO {role};
DO $$ DECLARE tab record; BEGIN FOR tab IN SELECT c.oid::regclass rel,
  string_agg(quote_ident(a.attname),',') cols FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
  JOIN pg_attribute a ON c.oid=a.attrelid AND a.attnum>0 AND NOT a.attisdropped
  WHERE n.nspname='{app}' AND c.relkind IN ('r','p') GROUP BY c.oid LOOP
  EXECUTE format('REVOKE ALL PRIVILEGES (%s) ON %s FROM {role}',tab.cols,tab.rel);
  EXECUTE format('REVOKE ALL PRIVILEGES ON %s FROM {role}',tab.rel);
END LOOP; END $$;
