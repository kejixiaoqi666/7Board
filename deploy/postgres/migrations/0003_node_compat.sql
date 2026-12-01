-- Stable compatibility identities for XBoard/7Node wire adapters.
-- These are projections, not a second business schema.  UUIDs remain the
-- canonical internal identifiers; the numeric values exist only at the wire.
BEGIN;

CREATE SEQUENCE IF NOT EXISTS sevenboard_compat_node_id_seq START WITH 1;
CREATE SEQUENCE IF NOT EXISTS sevenboard_compat_machine_id_seq START WITH 1;
CREATE SEQUENCE IF NOT EXISTS sevenboard_compat_user_id_seq START WITH 1;

ALTER TABLE logical_nodes ADD COLUMN IF NOT EXISTS compat_node_id bigint;
ALTER TABLE node_members ADD COLUMN IF NOT EXISTS compat_machine_id bigint;
ALTER TABLE users ADD COLUMN IF NOT EXISTS compat_user_id bigint;

UPDATE logical_nodes
SET compat_node_id = nextval('sevenboard_compat_node_id_seq')
WHERE compat_node_id IS NULL;
UPDATE node_members
SET compat_machine_id = nextval('sevenboard_compat_machine_id_seq')
WHERE compat_machine_id IS NULL;
UPDATE users
SET compat_user_id = nextval('sevenboard_compat_user_id_seq')
WHERE compat_user_id IS NULL;

SELECT setval(
    'sevenboard_compat_node_id_seq',
    GREATEST(COALESCE((SELECT MAX(compat_node_id) FROM logical_nodes), 0) + 1, 1),
    false
);
SELECT setval(
    'sevenboard_compat_machine_id_seq',
    GREATEST(COALESCE((SELECT MAX(compat_machine_id) FROM node_members), 0) + 1, 1),
    false
);
SELECT setval(
    'sevenboard_compat_user_id_seq',
    GREATEST(COALESCE((SELECT MAX(compat_user_id) FROM users), 0) + 1, 1),
    false
);

ALTER TABLE logical_nodes
    ALTER COLUMN compat_node_id SET DEFAULT nextval('sevenboard_compat_node_id_seq');
ALTER TABLE node_members
    ALTER COLUMN compat_machine_id SET DEFAULT nextval('sevenboard_compat_machine_id_seq');
ALTER TABLE users
    ALTER COLUMN compat_user_id SET DEFAULT nextval('sevenboard_compat_user_id_seq');

CREATE UNIQUE INDEX IF NOT EXISTS logical_nodes_compat_node_id_idx
    ON logical_nodes (compat_node_id);
-- A machine may host more than one logical node.  Drop the early canary
-- index if it was created as UNIQUE, then keep the lookup non-unique.
DROP INDEX IF EXISTS node_members_compat_machine_id_idx;
CREATE INDEX node_members_compat_machine_id_idx
    ON node_members (compat_machine_id, logical_node_id);
CREATE UNIQUE INDEX IF NOT EXISTS users_compat_user_id_idx
    ON users (compat_user_id);

CREATE TABLE IF NOT EXISTS node_user_credentials (
    user_id uuid PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    credential_uuid uuid NOT NULL UNIQUE,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- Existing accounts keep a deterministic credential projection.  New users
-- receive the same stable UUID at registration time; this is a node protocol
-- credential and never a password or a panel session token.
INSERT INTO node_user_credentials (user_id, credential_uuid)
SELECT id, id FROM users
ON CONFLICT (user_id) DO NOTHING;

CREATE TABLE IF NOT EXISTS node_user_bindings (
    logical_node_id uuid NOT NULL REFERENCES logical_nodes(id) ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    enabled boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (logical_node_id, user_id)
);
CREATE INDEX IF NOT EXISTS node_user_bindings_user_idx
    ON node_user_bindings (user_id, logical_node_id)
    WHERE enabled;

DROP TRIGGER IF EXISTS node_user_bindings_updated_at ON node_user_bindings;
CREATE TRIGGER node_user_bindings_updated_at
    BEFORE UPDATE ON node_user_bindings
    FOR EACH ROW EXECUTE FUNCTION sevenboard_set_updated_at();

-- Subscription URLs are bearer credentials, but the raw value is never
-- stored.  The user endpoint rotates the active row and returns the raw
-- value once; nodes/clients submit only its SHA-256 digest for lookup.
CREATE TABLE IF NOT EXISTS subscription_tokens (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash bytea NOT NULL UNIQUE,
    issued_at timestamptz NOT NULL DEFAULT now(),
    revoked_at timestamptz
);
CREATE INDEX IF NOT EXISTS subscription_tokens_user_active_idx
    ON subscription_tokens (user_id, issued_at DESC)
    WHERE revoked_at IS NULL;

INSERT INTO app_settings (key, value)
VALUES ('schema', '{"name":"7board","version":3}'::jsonb)
ON CONFLICT (key) DO UPDATE
SET value = EXCLUDED.value, revision = app_settings.revision + 1, updated_at = now();

COMMIT;
