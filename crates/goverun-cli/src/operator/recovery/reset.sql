DO $$ BEGIN
  IF to_regclass('rootcx_system.native_invitations') IS NOT NULL THEN
    TRUNCATE rootcx_system.native_invitations;
  END IF;
  IF to_regclass('rootcx_system.native_ceremonies') IS NOT NULL THEN
    TRUNCATE rootcx_system.native_ceremonies;
  END IF;
  IF to_regclass('rootcx_system.build_inputs') IS NOT NULL THEN
    TRUNCATE rootcx_system.build_inputs;
    UPDATE rootcx_system.source_builds SET state='expired' WHERE state IN ('queued','building','ready');
  END IF;
  IF to_regclass('rootcx_system.oci_deployments') IS NOT NULL THEN
    UPDATE rootcx_system.oci_deployments SET state='expired',finished_at=now() WHERE state IN ('pending','applying');
  END IF;
  IF to_regclass('rootcx_system.oidc_state') IS NOT NULL THEN
    TRUNCATE rootcx_system.oidc_state;
  END IF;
  IF to_regclass('pooled.version') IS NOT NULL THEN
    TRUNCATE pooled.requests, pooled.context;
    IF to_regclass('pooled.web_sessions') IS NOT NULL THEN TRUNCATE pooled.web_sessions CASCADE; END IF;
    IF to_regclass('pooled.direct_leases') IS NOT NULL THEN TRUNCATE pooled.direct_leases; END IF;
    DELETE FROM rootcx_system.sessions;
    DELETE FROM rootcx_system.auth_nonces;
    DELETE FROM rootcx_system.magic_link_tokens;
    UPDATE pooled.commands SET deadline=now() WHERE xid IS NULL;
    UPDATE pooled.http_audit SET status=499,finished_at=clock_timestamp() WHERE finished_at IS NULL;
  END IF;
END $$;
