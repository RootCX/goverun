INSERT INTO pooled.routes (installation,method,entity,write_field,address,enabled)
SELECT installation,'{method}','{entity}','{field}',address,true FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation WHERE i.app_id='{app}'
ON CONFLICT(installation,method) DO UPDATE SET address=EXCLUDED.address,enabled=true
WHERE pooled.routes.entity=EXCLUDED.entity AND pooled.routes.write_field=EXCLUDED.write_field;
DO $$ BEGIN IF NOT EXISTS (SELECT FROM pooled.routes r JOIN rootcx_system.app_installations i ON i.id=r.installation
 WHERE i.app_id='{app}' AND i.active AND r.method='{method}' AND r.enabled) THEN RAISE EXCEPTION 'incompatible callback registration'; END IF; END $$;
