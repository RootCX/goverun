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

ALTER TABLE rootcx_system.native_organization ADD COLUMN IF NOT EXISTS passkey_only boolean NOT NULL DEFAULT false;
-- Passkey accounts have no password, shared TOTP seed or password recovery code.
ALTER TABLE rootcx_system.native_accounts
  ALTER COLUMN password_hash DROP NOT NULL, ALTER COLUMN nonce DROP NOT NULL,
  ALTER COLUMN encrypted_seed DROP NOT NULL, ALTER COLUMN last_step DROP NOT NULL,
  ALTER COLUMN recovery_hash DROP NOT NULL;

CREATE TABLE IF NOT EXISTS rootcx_system.native_passkeys (
    credential_id bytea PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES rootcx_system.native_accounts ON DELETE CASCADE,
    credential jsonb NOT NULL
);
CREATE INDEX IF NOT EXISTS native_passkeys_user ON rootcx_system.native_passkeys(user_id);
-- The WebAuthn library's private challenge state never travels through the browser.
CREATE TABLE IF NOT EXISTS rootcx_system.native_ceremonies (
    verifier bytea PRIMARY KEY,
    ticket bytea UNIQUE NOT NULL,
    grant_digest bytea UNIQUE,
    subject uuid,
    state jsonb NOT NULL,
    options jsonb NOT NULL,
    response jsonb,
    expires_at timestamptz NOT NULL DEFAULT now() + interval '3 minutes'
);
CREATE INDEX IF NOT EXISTS native_ceremonies_expiry ON rootcx_system.native_ceremonies(expires_at);
REVOKE ALL ON rootcx_system.native_passkeys, rootcx_system.native_ceremonies FROM PUBLIC;

-- Used under the organization lock for reactivation and administrator rotation.
CREATE OR REPLACE FUNCTION rootcx_system.native_credentials_allowed(subject uuid)
RETURNS boolean LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT EXISTS (
        SELECT FROM rootcx_system.native_accounts a CROSS JOIN rootcx_system.native_organization o
        WHERE a.user_id = subject AND (
            (NOT o.passkey_only AND a.password_hash IS NOT NULL)
            OR EXISTS (SELECT FROM rootcx_system.native_passkeys p WHERE p.user_id = a.user_id)
        )
    )
$$;
REVOKE ALL ON FUNCTION rootcx_system.native_credentials_allowed(uuid) FROM PUBLIC;
