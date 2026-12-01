-- Add the canonical payload digest used to reject a reused batch_id with a
-- different set of user counters. Apply after 0001 on an existing canary.
SET @sevenboard_payload_digest_column = (
    SELECT COUNT(*)
    FROM information_schema.COLUMNS
    WHERE TABLE_SCHEMA = DATABASE()
      AND TABLE_NAME = 'sevenboard_traffic_batches'
      AND COLUMN_NAME = 'payload_sha256'
);
SET @sevenboard_payload_digest_sql = IF(
    @sevenboard_payload_digest_column = 0,
    'ALTER TABLE sevenboard_traffic_batches ADD COLUMN payload_sha256 CHAR(64) CHARACTER SET ascii COLLATE ascii_bin NULL AFTER accepted_at_unix',
    'SELECT 1'
);
PREPARE sevenboard_payload_digest_stmt FROM @sevenboard_payload_digest_sql;
EXECUTE sevenboard_payload_digest_stmt;
DEALLOCATE PREPARE sevenboard_payload_digest_stmt;

-- Existing rows from the pre-digest canary are not safe to replay blindly.
-- Keep them explicitly marked for reconciliation; new rows are NOT NULL.
UPDATE sevenboard_traffic_batches
SET payload_sha256 = REPEAT('0', 64)
WHERE payload_sha256 IS NULL;
ALTER TABLE sevenboard_traffic_batches
    MODIFY COLUMN payload_sha256 CHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL;
