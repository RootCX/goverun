BEGIN READ ONLY;
SET LOCAL statement_timeout='10s';
SELECT json_build_object(
  'apps', ARRAY(
    SELECT json_build_object('appId',a.id,'status',a.status,'version',a.version,
      'active',i.id IS NOT NULL,'installation',i.id,'workloadRegistered',w.installation IS NOT NULL,
      'revision',c.revision,'digest',r.digest,'reviewed',r.reviewer IS NOT NULL,'enabled',c.enabled)
    FROM rootcx_system.apps a
    LEFT JOIN rootcx_system.app_installations i ON i.app_id=a.id AND i.active
    LEFT JOIN pooled.workloads w ON w.installation=i.id
    LEFT JOIN rootcx_system.orm_contracts c ON c.app_id=a.id
    LEFT JOIN rootcx_system.orm_revisions r ON r.app_id=a.id AND r.id=c.revision
    ORDER BY a.id),
  'pending', ARRAY(
    SELECT json_build_object('appId',d.app_id,'id',d.id,'state',d.state,'digest',d.digest,
      'reviewed',d.reviewer IS NOT NULL,'expiresAt',d.expires_at)
    FROM rootcx_system.oci_deployments d
    WHERE d.state='applying' OR (d.state='pending' AND d.expires_at>now())
    ORDER BY d.app_id),
  'agents', ARRAY(
    SELECT json_build_object('appId',g.app_id,'name',g.name)
    FROM rootcx_system.agents g ORDER BY g.app_id)
);
COMMIT;
