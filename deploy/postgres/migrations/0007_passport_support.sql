-- Passport support: one-time codes, one-time login tokens and a durable outbound mail queue.
-- Codes and tokens are stored only as keyed digests, never in clear text.
BEGIN;

CREATE TABLE IF NOT EXISTS email_verification_codes (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    email_normalized text NOT NULL,
    code_digest bytea NOT NULL,
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    expires_at timestamptz NOT NULL,
    consumed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
-- Upstream shares one code between registration and password reset; one live code
-- per address, and a new request replaces it.
CREATE UNIQUE INDEX IF NOT EXISTS email_verification_codes_live_idx
    ON email_verification_codes (tenant_id, email_normalized)
    WHERE consumed_at IS NULL;
CREATE INDEX IF NOT EXISTS email_verification_codes_expiry_idx
    ON email_verification_codes (expires_at);

CREATE TABLE IF NOT EXISTS login_tokens (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_digest bytea NOT NULL,
    kind text NOT NULL CHECK (kind IN ('mail_link', 'quick_login')),
    expires_at timestamptz NOT NULL,
    consumed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX IF NOT EXISTS login_tokens_digest_idx ON login_tokens (tenant_id, token_digest);
CREATE INDEX IF NOT EXISTS login_tokens_user_idx ON login_tokens (user_id, kind);

CREATE TABLE IF NOT EXISTS mail_outbox (
    id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    recipient text NOT NULL,
    subject text NOT NULL,
    template text NOT NULL,
    variables jsonb NOT NULL DEFAULT '{}'::jsonb,
    status text NOT NULL DEFAULT 'queued' CHECK (status IN ('queued', 'sending', 'sent', 'failed')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    available_at timestamptz NOT NULL DEFAULT now(),
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    sent_at timestamptz
);
CREATE INDEX IF NOT EXISTS mail_outbox_queue_idx ON mail_outbox (status, available_at);

DO $$
DECLARE
    t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['email_verification_codes', 'login_tokens', 'mail_outbox'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('DROP POLICY IF EXISTS tenant_isolation ON %I', t);
        EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = sevenboard_tenant_or_null()) '
                       'WITH CHECK (tenant_id = sevenboard_tenant_or_null())', t);
        EXECUTE format('DROP TRIGGER IF EXISTS tenant_immutable ON %I', t);
        EXECUTE format('CREATE TRIGGER tenant_immutable BEFORE UPDATE ON %I '
                       'FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_immutable()', t);
    END LOOP;
END $$;

DROP TRIGGER IF EXISTS tenant_match_user_id ON login_tokens;
CREATE TRIGGER tenant_match_user_id BEFORE INSERT OR UPDATE OF user_id, tenant_id ON login_tokens
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_parent_match('user_id', 'users', 'uuid');

UPDATE app_settings
SET value = '{"name":"7board","version":7}'::jsonb,
    revision = revision + 1,
    updated_at = now()
WHERE key = 'schema' AND COALESCE((value->>'version')::integer, 0) < 7;

COMMIT;
