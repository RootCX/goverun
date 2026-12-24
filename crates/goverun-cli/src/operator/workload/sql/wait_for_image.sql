SELECT CASE
WHEN NOT rootcx_system.delivery_allowed(d.id) THEN 'denied'
WHEN d.build_id IS NULL OR b.published_at IS NOT NULL THEN 'ready'
ELSE 'wait' END FROM rootcx_system.oci_deployments d
LEFT JOIN rootcx_system.source_builds b ON b.id=d.build_id
WHERE d.id='{id}'
