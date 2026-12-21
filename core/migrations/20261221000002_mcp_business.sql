-- A retry keeps its original identity, target, contract and parameters.  Never
-- delete the uniqueness guard just because the grant or approval time elapsed.
CREATE TABLE rootcx_system.mcp_writes (
    requester_id uuid NOT NULL,
    request_id uuid NOT NULL,
    mandate_id uuid NOT NULL,
    installation_id uuid NOT NULL,
    operation text NOT NULL,
    binding bytea NOT NULL CHECK (octet_length(binding) = 32),
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','created','rejected')),
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    expires_at timestamptz NOT NULL,
    decided_by uuid CHECK (decided_by <> requester_id),
    decided_at timestamptz,
    effect_id uuid,
    PRIMARY KEY (requester_id, request_id),
    CHECK ((status = 'created') = (effect_id IS NOT NULL)),
    CHECK ((status = 'pending') = (decided_at IS NULL)),
    CHECK (status <> 'rejected' OR decided_by IS NOT NULL)
);
CREATE INDEX mcp_writes_mandate ON rootcx_system.mcp_writes(mandate_id);

REVOKE ALL ON rootcx_system.mcp_writes FROM PUBLIC;
