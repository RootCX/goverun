BEGIN; INSERT INTO pooled.workloads(installation,address,deployment_id)
SELECT id,'{address}'::inet,{deployment}
FROM rootcx_system.app_installations WHERE app_id='{app}' AND active RETURNING installation;
DO $$ BEGIN IF NOT EXISTS (SELECT FROM pooled.workloads w JOIN rootcx_system.app_installations i
  ON i.id=w.installation WHERE i.app_id='{app}' AND i.active)
  THEN RAISE EXCEPTION 'active installation required'; END IF; END $$;
{gate} COMMIT;
