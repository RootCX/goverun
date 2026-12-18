CREATE TABLE IF NOT EXISTS rootcx_system.native_organization (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    name text NOT NULL
);
CREATE TABLE IF NOT EXISTS rootcx_system.native_accounts (
    user_id uuid PRIMARY KEY REFERENCES rootcx_system.users ON DELETE CASCADE,
    password_hash text NOT NULL,
    nonce bytea NOT NULL,
    encrypted_seed bytea NOT NULL,
    last_step bigint NOT NULL,
    recovery_hash bytea NOT NULL,
    failures integer NOT NULL DEFAULT 0,
    locked_until timestamptz
);
CREATE TABLE IF NOT EXISTS rootcx_system.native_invitations (
    email text PRIMARY KEY,
    digest bytea NOT NULL UNIQUE,
    issuer uuid NOT NULL REFERENCES rootcx_system.users ON DELETE CASCADE,
    expires_at timestamptz NOT NULL
);
REVOKE ALL ON rootcx_system.native_accounts, rootcx_system.native_invitations,
    rootcx_system.native_organization FROM PUBLIC;
