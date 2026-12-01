BEGIN;

ALTER TABLE subscription_tokens
    ADD COLUMN IF NOT EXISTS generation integer NOT NULL DEFAULT 0 CHECK (generation >= 0);

WITH ranked AS (
    SELECT id, (row_number() OVER (PARTITION BY user_id ORDER BY issued_at, id) - 1)::integer AS generation
    FROM subscription_tokens
)
UPDATE subscription_tokens t SET generation = ranked.generation
FROM ranked WHERE ranked.id = t.id;

CREATE UNIQUE INDEX IF NOT EXISTS subscription_tokens_user_generation_idx
    ON subscription_tokens (user_id, generation);

UPDATE app_settings
SET value = '{"name":"7board","version":5}'::jsonb,
    revision = revision + 1,
    updated_at = now()
WHERE key = 'schema' AND COALESCE((value->>'version')::integer, 0) < 5;

COMMIT;
