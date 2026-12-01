-- Tenant isolation: every tenant-owned row carries tenant_id and is protected
-- by forced row level security that fails closed when no tenant is bound.
-- The process binds its tenant at connection start through the startup option
-- sevenboard.tenant_id; existing single-tenant data lands in the default tenant.
BEGIN;

CREATE TABLE IF NOT EXISTS tenants (
    id uuid PRIMARY KEY,
    slug text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    name text NOT NULL DEFAULT '',
    status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'suspended')),
    created_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO tenants (id, slug, name)
VALUES ('00000000-0000-0000-0000-000000000001', 'default', 'Default tenant')
ON CONFLICT (id) DO NOTHING;

-- NULL when no tenant is bound, which makes every policy predicate unknown.
CREATE OR REPLACE FUNCTION sevenboard_tenant_or_null() RETURNS uuid
LANGUAGE sql STABLE AS $$
    SELECT NULLIF(current_setting('sevenboard.tenant_id', true), '')::uuid
$$;

-- Column default for inserts: refuse to guess a tenant.
CREATE OR REPLACE FUNCTION sevenboard_current_tenant() RETURNS uuid
LANGUAGE plpgsql STABLE AS $$
DECLARE
    bound uuid := sevenboard_tenant_or_null();
BEGIN
    IF bound IS NULL THEN
        RAISE EXCEPTION 'tenant_context_missing' USING ERRCODE = '42501';
    END IF;
    RETURN bound;
END;
$$;

CREATE OR REPLACE FUNCTION sevenboard_tenant_immutable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.tenant_id IS DISTINCT FROM OLD.tenant_id THEN
        RAISE EXCEPTION 'tenant_id_immutable' USING ERRCODE = '42501';
    END IF;
    RETURN NEW;
END;
$$;

-- Foreign keys are checked without row security, so a child row could point at
-- another tenant's parent.  TG_ARGV: child column, parent table, parent id type.
CREATE OR REPLACE FUNCTION sevenboard_tenant_parent_match() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    child_value text := to_jsonb(NEW) ->> TG_ARGV[0];
    found integer;
BEGIN
    IF child_value IS NULL THEN
        RETURN NEW;
    END IF;
    EXECUTE format('SELECT 1 FROM %I WHERE id = ($1)::%s AND tenant_id = $2', TG_ARGV[1], TG_ARGV[2])
        INTO found USING child_value, NEW.tenant_id;
    IF found IS NULL THEN
        RAISE EXCEPTION 'tenant_parent_mismatch' USING ERRCODE = '23503';
    END IF;
    RETURN NEW;
END;
$$;

DO $$
DECLARE
    scoped text[] := ARRAY[
        'admin_users', 'admin_sessions', 'users', 'user_sessions', 'plans', 'subscriptions',
        'orders', 'payment_attempts', 'coupons', 'coupon_redemptions', 'logical_nodes',
        'node_members', 'node_protocols', 'node_certificates', 'online_sessions',
        'traffic_batches', 'traffic_ledger_entries', 'audit_events', 'job_runs',
        'node_user_credentials', 'node_user_bindings', 'subscription_tokens'];
    t text;
BEGIN
    FOREACH t IN ARRAY scoped LOOP
        EXECUTE format('ALTER TABLE %I ADD COLUMN IF NOT EXISTS tenant_id uuid NOT NULL '
                       'DEFAULT ''00000000-0000-0000-0000-000000000001'' REFERENCES tenants(id)', t);
        EXECUTE format('ALTER TABLE %I ALTER COLUMN tenant_id SET DEFAULT sevenboard_current_tenant()', t);
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('DROP POLICY IF EXISTS tenant_isolation ON %I', t);
        EXECUTE format('CREATE POLICY tenant_isolation ON %I USING (tenant_id = sevenboard_tenant_or_null()) '
                       'WITH CHECK (tenant_id = sevenboard_tenant_or_null())', t);
        EXECUTE format('DROP TRIGGER IF EXISTS tenant_immutable ON %I', t);
        EXECUTE format('CREATE TRIGGER tenant_immutable BEFORE UPDATE ON %I '
                       'FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_immutable()', t);
    END LOOP;
END $$;

DO $$
DECLARE
    link record;
BEGIN
    FOR link IN SELECT * FROM (VALUES
        ('admin_sessions', 'admin_user_id', 'admin_users', 'bigint'),
        ('user_sessions', 'user_id', 'users', 'uuid'),
        ('subscriptions', 'user_id', 'users', 'uuid'),
        ('subscriptions', 'plan_id', 'plans', 'uuid'),
        ('orders', 'user_id', 'users', 'uuid'),
        ('orders', 'plan_id', 'plans', 'uuid'),
        ('payment_attempts', 'order_id', 'orders', 'uuid'),
        ('coupon_redemptions', 'coupon_id', 'coupons', 'uuid'),
        ('coupon_redemptions', 'user_id', 'users', 'uuid'),
        ('coupon_redemptions', 'order_id', 'orders', 'uuid'),
        ('node_members', 'logical_node_id', 'logical_nodes', 'uuid'),
        ('node_protocols', 'logical_node_id', 'logical_nodes', 'uuid'),
        ('node_certificates', 'logical_node_id', 'logical_nodes', 'uuid'),
        ('online_sessions', 'node_member_id', 'node_members', 'uuid'),
        ('online_sessions', 'user_id', 'users', 'uuid'),
        ('traffic_batches', 'node_member_id', 'node_members', 'uuid'),
        ('traffic_ledger_entries', 'batch_id', 'traffic_batches', 'uuid'),
        ('traffic_ledger_entries', 'user_id', 'users', 'uuid'),
        ('node_user_credentials', 'user_id', 'users', 'uuid'),
        ('node_user_bindings', 'logical_node_id', 'logical_nodes', 'uuid'),
        ('node_user_bindings', 'user_id', 'users', 'uuid'),
        ('subscription_tokens', 'user_id', 'users', 'uuid'),
        ('audit_events', 'actor_admin_id', 'admin_users', 'bigint')
    ) AS v(child, col, parent, id_type) LOOP
        EXECUTE format('DROP TRIGGER IF EXISTS %I ON %I',
                       'tenant_match_' || link.col, link.child);
        EXECUTE format('CREATE TRIGGER %I BEFORE INSERT OR UPDATE OF %I, tenant_id ON %I '
                       'FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_parent_match(%L, %L, %L)',
                       'tenant_match_' || link.col, link.col, link.child,
                       link.col, link.parent, link.id_type);
    END LOOP;
END $$;

-- Natural keys become unique per tenant instead of globally.
ALTER TABLE admin_users DROP CONSTRAINT IF EXISTS admin_users_email_normalized_key;
ALTER TABLE users DROP CONSTRAINT IF EXISTS users_email_normalized_key;
ALTER TABLE plans DROP CONSTRAINT IF EXISTS plans_slug_key;
ALTER TABLE orders DROP CONSTRAINT IF EXISTS orders_trade_no_key;
ALTER TABLE coupons DROP CONSTRAINT IF EXISTS coupons_code_key;
ALTER TABLE payment_attempts DROP CONSTRAINT IF EXISTS payment_attempts_provider_provider_trade_no_key;
DROP INDEX IF EXISTS logical_nodes_compat_node_id_idx;
DROP INDEX IF EXISTS users_compat_user_id_idx;

CREATE UNIQUE INDEX IF NOT EXISTS admin_users_tenant_email_idx ON admin_users (tenant_id, email_normalized);
CREATE UNIQUE INDEX IF NOT EXISTS users_tenant_email_idx ON users (tenant_id, email_normalized);
CREATE UNIQUE INDEX IF NOT EXISTS plans_tenant_slug_idx ON plans (tenant_id, slug);
CREATE UNIQUE INDEX IF NOT EXISTS orders_tenant_trade_no_idx ON orders (tenant_id, trade_no);
CREATE UNIQUE INDEX IF NOT EXISTS coupons_tenant_code_idx ON coupons (tenant_id, code);
CREATE UNIQUE INDEX IF NOT EXISTS payment_attempts_tenant_provider_trade_idx
    ON payment_attempts (tenant_id, provider, provider_trade_no);
CREATE UNIQUE INDEX IF NOT EXISTS logical_nodes_tenant_compat_idx ON logical_nodes (tenant_id, compat_node_id);
CREATE UNIQUE INDEX IF NOT EXISTS users_tenant_compat_idx ON users (tenant_id, compat_user_id);

UPDATE app_settings
SET value = '{"name":"7board","version":6}'::jsonb,
    revision = revision + 1,
    updated_at = now()
WHERE key = 'schema' AND COALESCE((value->>'version')::integer, 0) < 6;

COMMIT;
