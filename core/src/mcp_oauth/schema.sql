CREATE TABLE IF NOT EXISTS rootcx_system.mcp_policy (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    revision text NOT NULL
);

CREATE TABLE IF NOT EXISTS rootcx_system.mcp_requests (
    browser bytea PRIMARY KEY,
    csrf bytea NOT NULL,
    revision text NOT NULL,
    request_data jsonb NOT NULL,
    passkey jsonb,
    oidc_state bytea,
    session_id uuid REFERENCES rootcx_system.sessions ON DELETE CASCADE,
    expires_at timestamptz NOT NULL DEFAULT clock_timestamp() + interval '10 minutes'
);
CREATE INDEX IF NOT EXISTS mcp_requests_expiry ON rootcx_system.mcp_requests(expires_at);

CREATE TABLE IF NOT EXISTS rootcx_system.mcp_grants (
    id uuid PRIMARY KEY,
    session_id uuid NOT NULL REFERENCES rootcx_system.sessions ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES rootcx_system.users ON DELETE CASCADE,
    client_id text NOT NULL,
    policy text NOT NULL,
    revision text NOT NULL,
    resource text NOT NULL,
    scope text NOT NULL,
    redirect_uri text NOT NULL,
    challenge text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz
);
-- expires_at is the current deadline. Older grants have no renewable
-- window and keep their original, session-bound expiry.
ALTER TABLE rootcx_system.mcp_grants ADD COLUMN IF NOT EXISTS absolute_expires_at timestamptz;
CREATE INDEX IF NOT EXISTS mcp_grants_session ON rootcx_system.mcp_grants(session_id);
CREATE INDEX IF NOT EXISTS mcp_grants_owner ON rootcx_system.mcp_grants(user_id);
CREATE INDEX IF NOT EXISTS mcp_grants_expiry ON rootcx_system.mcp_grants(expires_at);

-- Consumed credentials identify their family until expiry, including after a replica restart.
CREATE TABLE IF NOT EXISTS rootcx_system.mcp_credentials (
    digest bytea PRIMARY KEY,
    grant_id uuid NOT NULL REFERENCES rootcx_system.mcp_grants ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('code','access','refresh')),
    expires_at timestamptz NOT NULL,
    consumed boolean NOT NULL DEFAULT false
);
CREATE INDEX IF NOT EXISTS mcp_credentials_grant ON rootcx_system.mcp_credentials(grant_id,kind)
    WHERE NOT consumed;
CREATE INDEX IF NOT EXISTS mcp_credentials_family ON rootcx_system.mcp_credentials(grant_id);
REVOKE ALL ON rootcx_system.mcp_policy, rootcx_system.mcp_requests,
    rootcx_system.mcp_grants, rootcx_system.mcp_credentials FROM PUBLIC;
