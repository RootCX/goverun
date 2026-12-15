CREATE TABLE IF NOT EXISTS rootcx_system.native_executions (
    login name PRIMARY KEY,
    app_login name UNIQUE NOT NULL,
    principal uuid NOT NULL REFERENCES rootcx_system.users(id),
    installation uuid NOT NULL REFERENCES rootcx_system.app_installations(id),
    expires_at timestamptz NOT NULL,
    revision bigint NOT NULL DEFAULT 0
);
REVOKE ALL ON rootcx_system.native_executions FROM PUBLIC;

CREATE TABLE rootcx_system.native_launch_tickets (
    digest bytea PRIMARY KEY CHECK (octet_length(digest) = 32),
    principal uuid NOT NULL REFERENCES rootcx_system.users(id),
    installation uuid NOT NULL REFERENCES rootcx_system.app_installations(id),
    redeem_by timestamptz NOT NULL,
    execution_until timestamptz NOT NULL,
    UNIQUE (principal, installation)
);
REVOKE ALL ON rootcx_system.native_launch_tickets FROM PUBLIC;
