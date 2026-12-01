-- Durable 7Board control-plane audit history.
-- This table is owned by 7Board and is independent of XBoard business tables.
CREATE TABLE IF NOT EXISTS sevenboard_audit_events (
    id BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
    at_unix BIGINT UNSIGNED NOT NULL,
    actor_id BIGINT NOT NULL,
    actor_email VARCHAR(320) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci NOT NULL,
    action VARCHAR(100) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci NOT NULL,
    resource VARCHAR(100) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci NOT NULL,
    resource_id BIGINT NULL,
    outcome VARCHAR(32) CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (id),
    KEY idx_sevenboard_audit_at (at_unix),
    KEY idx_sevenboard_audit_actor (actor_id, at_unix)
) ENGINE=InnoDB;
