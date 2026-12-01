-- 分支 B：运维管理（流量重置日志明细、用户重置计数、路由排序、机器 token 哈希）。
-- 上游 V2/Admin/TrafficResetController + v2_traffic_reset_logs，Server/MachineController + v2_server_machine.token。
-- 有意差异：
--   * traffic_reset_logs 沿用 0012 的表，补充上/下行拆分、重置类型、元数据与操作管理员；
--     旧 source 取值（order/admin/schedule/gift_card）保持不变，API 层映射为上游 trigger_source。
--   * 机器 token 只存 SHA-256 哈希；明文仅在创建/重置时生成，并在首次 getToken/installCommand
--     读取前以 token_pending 暂存，读取后立即清空（docs/SCOPE_AND_STATUS.md §5.2 “仅展示一次”）。
BEGIN;

ALTER TABLE traffic_reset_logs ADD COLUMN previous_up_bytes bigint NOT NULL DEFAULT 0 CHECK (previous_up_bytes >= 0);
ALTER TABLE traffic_reset_logs ADD COLUMN previous_down_bytes bigint NOT NULL DEFAULT 0 CHECK (previous_down_bytes >= 0);
ALTER TABLE traffic_reset_logs ADD COLUMN reset_type text NOT NULL DEFAULT 'manual'
    CHECK (reset_type IN ('monthly','first_day_month','yearly','first_day_year','manual','purchase'));
ALTER TABLE traffic_reset_logs ADD COLUMN metadata jsonb NOT NULL DEFAULT '{}'::jsonb
    CHECK (jsonb_typeof(metadata) = 'object' AND octet_length(metadata::text) <= 4096);
ALTER TABLE traffic_reset_logs ADD COLUMN actor_admin_id bigint REFERENCES admin_users(id) ON DELETE SET NULL;
UPDATE traffic_reset_logs SET reset_type = 'purchase' WHERE source IN ('order','gift_card');
CREATE INDEX traffic_reset_logs_time_idx ON traffic_reset_logs (tenant_id, created_at DESC);

ALTER TABLE users ADD COLUMN reset_count integer NOT NULL DEFAULT 0 CHECK (reset_count >= 0);
ALTER TABLE users ADD COLUMN last_reset_at timestamptz;

ALTER TABLE machines ADD COLUMN token_hash bytea CHECK (token_hash IS NULL OR octet_length(token_hash) = 32);
ALTER TABLE machines ADD COLUMN token_pending text
    CHECK (token_pending IS NULL OR token_pending ~ '^[A-Za-z0-9]{32,64}$');
ALTER TABLE machines ADD COLUMN token_rotated_at timestamptz;
ALTER TABLE machines ADD CONSTRAINT machines_pending_has_hash CHECK (token_pending IS NULL OR token_hash IS NOT NULL);
-- 路由列表排序（server/route/sort）；节点级绑定顺序仍在 node_route_bindings.sort。
ALTER TABLE node_route_rules ADD COLUMN sort integer NOT NULL DEFAULT 0 CHECK (sort >= 0);

CREATE UNIQUE INDEX machines_token_hash_idx ON machines (tenant_id, token_hash) WHERE token_hash IS NOT NULL;

UPDATE app_settings SET value='{"name":"7board","version":19}'::jsonb,
    revision=revision+1, updated_at=now()
WHERE key='schema' AND COALESCE((value->>'version')::integer,0)<19;
COMMIT;
