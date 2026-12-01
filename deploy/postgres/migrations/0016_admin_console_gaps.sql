-- 用户管理字段；沿用 users 已启用的 FORCE RLS、tenant_immutable 和复合租户外键。
-- is_staff/is_admin 是用户属性，不授予独立 admin_users 控制台会话或权限。
BEGIN;
ALTER TABLE users ADD COLUMN remarks text;
ALTER TABLE users ADD COLUMN is_staff boolean NOT NULL DEFAULT false;
ALTER TABLE users ADD CONSTRAINT users_remarks_length CHECK (remarks IS NULL OR octet_length(remarks) <= 10000);
COMMIT;
