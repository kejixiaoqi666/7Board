-- Branch C: complete upstream user/admin compatibility constraints.
-- Machine names are text in upstream XBoard with max length 255.
BEGIN;

ALTER TABLE machines DROP CONSTRAINT IF EXISTS machines_name_check;
ALTER TABLE machines ADD CONSTRAINT machines_name_check
    CHECK (length(btrim(name)) BETWEEN 1 AND 255);

UPDATE app_settings SET value='{"name":"7board","version":20}'::jsonb,
    revision=revision+1, updated_at=now()
WHERE key='schema' AND COALESCE((value->>'version')::integer,0)<20;

COMMIT;
