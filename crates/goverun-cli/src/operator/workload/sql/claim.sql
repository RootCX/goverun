WITH decision AS (
    SELECT id, CASE
      WHEN expires_at<=clock_timestamp() THEN 'expired'
      WHEN digest='{digest}' AND (NOT {require_build} OR EXISTS (
        SELECT FROM rootcx_system.source_builds b WHERE b.id=d.build_id AND b.actor=d.actor
          AND b.request_id=d.request_id AND b.digest=d.digest AND b.app_id=d.app_id AND b.state='ready'
      )) AND (
        (d.contract IS NOT NULL AND d.actor<>d.reviewer
          AND (NOT jsonb_path_exists(d.contract,'$.tables.*.provision')
            OR rootcx_system.has_permission(d.reviewer,'admin:workloads.identities')
            OR rootcx_system.has_permission(d.reviewer,'admin:workloads.identities:'||d.app_id))
          AND NOT EXISTS (
            SELECT FROM (VALUES(d.actor,'admin:workloads.deploy'),(d.reviewer,'admin:workloads.approve')) p(uid,perm)
            WHERE NOT EXISTS (
              SELECT FROM rootcx_system.users u
              WHERE u.id=p.uid AND u.disabled_at IS NULL AND u.kind='human' AND NOT u.is_system
                AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
                AND (rootcx_system.has_permission(u.id,p.perm)
                  OR rootcx_system.has_permission(u.id,p.perm||':'||d.app_id))
            )
          )
        ) OR (d.contract IS NULL AND EXISTS (
          SELECT 1 FROM rootcx_system.users u WHERE u.id=d.actor AND u.disabled_at IS NULL
            AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
            AND (rootcx_system.has_permission(u.id, 'admin:workloads.deploy:{app}')
              OR rootcx_system.has_permission(u.id, 'admin:workloads.deploy'))
        ))
      ) THEN 'applying' ELSE 'denied' END result
    FROM rootcx_system.oci_deployments d WHERE app_id='{app}' AND id='{id}' AND state='pending'
      AND (contract IS NULL OR reviewer IS NOT NULL OR expires_at<=clock_timestamp()) FOR UPDATE
)
UPDATE rootcx_system.oci_deployments d SET state=decision.result,
  finished_at=CASE WHEN decision.result<>'applying' THEN clock_timestamp() END
FROM decision WHERE d.id=decision.id RETURNING d.id,d.state;
