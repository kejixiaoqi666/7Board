-- Runtime settings are tenant-owned; app_settings remains the historical schema marker.
BEGIN;

CREATE TABLE tenant_settings (
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    key text NOT NULL CHECK (length(key) BETWEEN 1 AND 512 AND key <> 'schema'),
    value jsonb NOT NULL DEFAULT '{}'::jsonb,
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, key)
);
INSERT INTO tenant_settings (tenant_id, key, value, revision, updated_at)
SELECT '00000000-0000-0000-0000-000000000001', key, value, revision, updated_at
FROM app_settings WHERE key <> 'schema';

ALTER TABLE tenant_settings ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_settings FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON tenant_settings
    USING (tenant_id = sevenboard_tenant_or_null())
    WITH CHECK (tenant_id = sevenboard_tenant_or_null());
CREATE TRIGGER tenant_immutable BEFORE UPDATE ON tenant_settings
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_immutable();

UPDATE app_settings SET value = '{"name":"7board","version":8}'::jsonb,
    revision = revision + 1, updated_at = now()
WHERE key = 'schema' AND COALESCE((value->>'version')::integer, 0) < 8;
COMMIT;
