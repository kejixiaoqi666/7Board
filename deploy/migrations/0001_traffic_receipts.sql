-- 7Board restart-safe runtime receipt store.
-- Apply this only to the isolated candidate database before enabling
-- SEVENBOARD_DB_MODE=mysql-write. It is independent of XBoard's PHP tables.
CREATE TABLE IF NOT EXISTS sevenboard_traffic_batches (
    batch_id CHAR(36) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    logical_id BIGINT NOT NULL,
    member_id BIGINT NOT NULL,
    node_epoch BIGINT UNSIGNED NOT NULL,
    first_sequence BIGINT UNSIGNED NOT NULL,
    last_sequence BIGINT UNSIGNED NOT NULL,
    record_count INT UNSIGNED NOT NULL,
    upload_bytes BIGINT UNSIGNED NOT NULL,
    download_bytes BIGINT UNSIGNED NOT NULL,
    accepted_at_unix BIGINT UNSIGNED NOT NULL,
    payload_sha256 CHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (batch_id),
    UNIQUE KEY uq_member_epoch_first (member_id, node_epoch, first_sequence),
    KEY idx_member_epoch_sequence (member_id, node_epoch, last_sequence),
    KEY idx_logical_accepted (logical_id, accepted_at_unix)
) ENGINE=InnoDB;
