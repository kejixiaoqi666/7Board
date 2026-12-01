BEGIN;
CREATE TABLE auth_attempts (
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    key_hash bytea NOT NULL CHECK (octet_length(key_hash) = 32),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 11),
    window_started_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, key_hash)
);
CREATE INDEX auth_attempts_cleanup_idx ON auth_attempts (tenant_id, updated_at);
ALTER TABLE auth_attempts ENABLE ROW LEVEL SECURITY;
ALTER TABLE auth_attempts FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON auth_attempts
    USING (tenant_id = sevenboard_tenant_or_null())
    WITH CHECK (tenant_id = sevenboard_tenant_or_null());
CREATE TRIGGER tenant_immutable BEFORE UPDATE ON auth_attempts
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_immutable();
UPDATE app_settings SET value = '{"name":"7board","version":11}'::jsonb,
    revision = revision + 1, updated_at = now()
WHERE key = 'schema' AND COALESCE((value->>'version')::integer, 0) < 11;
COMMIT;
