SELECT to_jsonb(a) FROM rootcx_system.audit_log a
UNION ALL SELECT to_jsonb(h) FROM pooled.http_audit h
UNION ALL SELECT jsonb_build_object('evidence',to_jsonb(e)) FROM rootcx_system.governance_evidence e
UNION ALL SELECT jsonb_build_object('deployment',to_jsonb(d)-'contract') FROM rootcx_system.oci_deployments d
UNION ALL SELECT jsonb_build_object('revision',to_jsonb(r)) FROM rootcx_system.orm_revisions r;
