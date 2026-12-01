-- Import accounting and compatibility evidence for a staged legacy migration.
-- These tables are deliberately append-only and contain no source credentials.
BEGIN;

CREATE TABLE IF NOT EXISTS migration_runs (
    id uuid PRIMARY KEY,
    source_name text NOT NULL,
    source_snapshot text NOT NULL DEFAULT '',
    status text NOT NULL CHECK (status IN ('planned', 'running', 'succeeded', 'partial', 'failed')),
    source_rows bigint NOT NULL DEFAULT 0 CHECK (source_rows >= 0),
    imported_rows bigint NOT NULL DEFAULT 0 CHECK (imported_rows >= 0),
    skipped_rows bigint NOT NULL DEFAULT 0 CHECK (skipped_rows >= 0),
    report jsonb NOT NULL DEFAULT '{}'::jsonb,
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);

CREATE TABLE IF NOT EXISTS migration_table_stats (
    run_id uuid NOT NULL REFERENCES migration_runs(id) ON DELETE CASCADE,
    source_table text NOT NULL,
    source_rows bigint NOT NULL DEFAULT 0 CHECK (source_rows >= 0),
    imported_rows bigint NOT NULL DEFAULT 0 CHECK (imported_rows >= 0),
    skipped_rows bigint NOT NULL DEFAULT 0 CHECK (skipped_rows >= 0),
    strategy text NOT NULL,
    reason text NOT NULL DEFAULT '',
    PRIMARY KEY (run_id, source_table)
);

CREATE TABLE IF NOT EXISTS legacy_id_map (
    source_name text NOT NULL,
    source_table text NOT NULL,
    source_id text NOT NULL,
    target_table text NOT NULL,
    target_id text NOT NULL,
    source_fingerprint text NOT NULL DEFAULT '',
    imported_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (source_name, source_table, source_id),
    UNIQUE (source_name, target_table, target_id)
);

CREATE TABLE IF NOT EXISTS legacy_records (
    source_name text NOT NULL,
    source_table text NOT NULL,
    source_id text NOT NULL,
    data_class text NOT NULL,
    payload jsonb NOT NULL DEFAULT '{}'::jsonb,
    source_created_at timestamptz,
    imported_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (source_name, source_table, source_id)
);
CREATE INDEX IF NOT EXISTS legacy_records_class_idx
    ON legacy_records (source_name, data_class, source_table);

CREATE TABLE IF NOT EXISTS legacy_traffic_samples (
    id uuid PRIMARY KEY,
    source_name text NOT NULL,
    source_table text NOT NULL,
    source_id text NOT NULL,
    user_id uuid,
    logical_node_id uuid,
    bytes_up bigint NOT NULL DEFAULT 0 CHECK (bytes_up >= 0),
    bytes_down bigint NOT NULL DEFAULT 0 CHECK (bytes_down >= 0),
    record_type text NOT NULL DEFAULT '',
    recorded_at timestamptz NOT NULL,
    metadata jsonb NOT NULL DEFAULT '{}'::jsonb,
    UNIQUE (source_name, source_table, source_id)
);
CREATE INDEX IF NOT EXISTS legacy_traffic_samples_user_time_idx
    ON legacy_traffic_samples (user_id, recorded_at DESC);
CREATE INDEX IF NOT EXISTS legacy_traffic_samples_node_time_idx
    ON legacy_traffic_samples (logical_node_id, recorded_at DESC);

CREATE TABLE IF NOT EXISTS legacy_machine_load_samples (
    id uuid PRIMARY KEY,
    source_name text NOT NULL,
    source_table text NOT NULL,
    source_id text NOT NULL,
    source_machine_id text NOT NULL,
    recorded_at timestamptz NOT NULL,
    load_status jsonb NOT NULL DEFAULT '{}'::jsonb,
    UNIQUE (source_name, source_table, source_id)
);
CREATE INDEX IF NOT EXISTS legacy_machine_load_time_idx
    ON legacy_machine_load_samples (source_machine_id, recorded_at DESC);

INSERT INTO app_settings (key, value)
VALUES ('schema', '{"name":"7board","version":2}'::jsonb)
ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, revision = app_settings.revision + 1, updated_at = now();

COMMIT;
