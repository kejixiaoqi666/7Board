-- 分支 A：系统配置、邮件模板、主题包与内置插件状态。
-- 上游 V2/Admin/{Config,MailTemplate,Theme,Plugin}Controller 与 v2_mail_templates / v2_plugins。
-- 有意差异：
--   * mail_templates 仅允许上游 MailTemplate::TEMPLATES 的五个名称，按租户唯一。
--   * plugin_states 只记录内置注册表插件（不执行第三方 PHP），缺行即按上游 installDefaultPlugins
--     的默认状态解释；enabled 必须以 installed 为前提。
--   * theme_packages 只保存上传主题包的已校验清单与摘要，不解压、不渲染 Blade 模板。
-- 邮件发送日志沿用 0007 的 mail_outbox，不新建平行日志表。
BEGIN;

CREATE TABLE mail_templates (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    name text NOT NULL CHECK (name IN ('verify','notify','remindExpire','remindTraffic','mailLogin')),
    subject text NOT NULL CHECK (length(btrim(subject)) BETWEEN 1 AND 255),
    content text NOT NULL CHECK (octet_length(content) BETWEEN 1 AND 65536),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id,id),
    UNIQUE (tenant_id,name)
);

CREATE TABLE plugin_states (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    code text NOT NULL CHECK (code ~ '^[a-z0-9_]{1,64}$'),
    installed boolean NOT NULL DEFAULT false,
    enabled boolean NOT NULL DEFAULT false,
    version text NOT NULL CHECK (version ~ '^[0-9]+(\.[0-9]+){0,3}$'),
    config jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(config) = 'object' AND octet_length(config::text) <= 65536),
    installed_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (installed OR NOT enabled),
    UNIQUE (tenant_id,id),
    UNIQUE (tenant_id,code)
);

CREATE TABLE theme_packages (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    name text NOT NULL CHECK (name ~ '^[A-Za-z0-9_-]{1,64}$' AND name NOT IN ('Xboard','v2board')),
    version text NOT NULL CHECK (version ~ '^[0-9]+(\.[0-9]+){0,3}$'),
    description text CHECK (description IS NULL OR length(description) <= 1000),
    manifest jsonb NOT NULL CHECK (jsonb_typeof(manifest) = 'object' AND octet_length(manifest::text) <= 65536),
    package_sha256 bytea NOT NULL CHECK (octet_length(package_sha256) = 32),
    package_bytes bigint NOT NULL CHECK (package_bytes BETWEEN 1 AND 10485760),
    entry_count integer NOT NULL CHECK (entry_count BETWEEN 1 AND 2000),
    uploaded_by bigint REFERENCES admin_users(id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id,id),
    UNIQUE (tenant_id,name)
);

DO $$
DECLARE t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['mail_templates','plugin_states','theme_packages'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY',t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY',t);
        EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = sevenboard_tenant_or_null()) WITH CHECK (tenant_id = sevenboard_tenant_or_null())',t);
        EXECUTE format('CREATE TRIGGER tenant_immutable BEFORE UPDATE ON %I FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_immutable()',t);
        EXECUTE format('CREATE TRIGGER %I BEFORE UPDATE ON %I FOR EACH ROW EXECUTE FUNCTION sevenboard_set_updated_at()',t || '_updated_at',t);
    END LOOP;
END $$;

UPDATE app_settings SET value='{"name":"7board","version":18}'::jsonb,
    revision=revision+1, updated_at=now()
WHERE key='schema' AND COALESCE((value->>'version')::integer,0)<18;
COMMIT;
