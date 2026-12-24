INSERT INTO pooled.direct_policies(installation,routes)
SELECT w.installation,convert_from(decode('{encoded}','base64'),'UTF8')::jsonb
FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation
WHERE i.app_id='{app}' AND i.active;
