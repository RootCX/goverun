DO $$ BEGIN
  UPDATE rootcx_system.oci_deployments d SET state='deployed',finished_at=clock_timestamp()
  WHERE d.id='{id}' AND d.app_id='{app}'
    AND rootcx_system.delivery_allowed(d.id)
    AND (d.build_id IS NULL OR EXISTS (SELECT FROM rootcx_system.source_builds b
         WHERE b.id=d.build_id AND b.published_at IS NOT NULL))
    AND (d.contract IS NULL OR EXISTS (SELECT FROM rootcx_system.orm_revisions r
         WHERE r.id=d.id AND r.app_id=d.app_id AND r.plan=d.plan AND r.digest=d.digest
           AND r.actor=d.actor AND r.reviewer=d.reviewer AND r.executor=d.operator_id));
  IF NOT FOUND THEN RAISE EXCEPTION 'Deployment expired or authority withdrawn'; END IF;
END $$;
