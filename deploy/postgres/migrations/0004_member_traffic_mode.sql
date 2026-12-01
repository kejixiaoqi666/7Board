BEGIN;

ALTER TABLE node_members
    ADD COLUMN IF NOT EXISTS traffic_mode text NOT NULL DEFAULT 'legacy'
    CHECK (traffic_mode IN ('legacy', 'batch_v1'));

UPDATE app_settings
SET value = '{"name":"7board","version":4}'::jsonb,
    revision = revision + 1,
    updated_at = now()
WHERE key = 'schema' AND COALESCE((value->>'version')::integer, 0) < 4;

COMMIT;
