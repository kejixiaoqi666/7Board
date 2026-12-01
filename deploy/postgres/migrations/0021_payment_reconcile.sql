BEGIN;

-- Required targets for tenant-qualified foreign keys (global UUID PK is not sufficient).
CREATE UNIQUE INDEX payment_attempts_tenant_id_idx ON payment_attempts(tenant_id,id);

-- Deduplicate receipts across webhook/reconcile and across orders on the same gateway.
-- Existing duplicated successful receipts deliberately block migration for operator review.
CREATE UNIQUE INDEX payment_attempts_gateway_receipt_idx
    ON payment_attempts (tenant_id, payment_id, (response_payload->>'callback_no'))
    WHERE status='succeeded' AND payment_id IS NOT NULL
      AND response_payload->>'callback_no' IS NOT NULL;

CREATE TABLE payment_reconcile_manual_reviews (
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    order_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    payment_id uuid NOT NULL,
    callback_no text NOT NULL CHECK (length(callback_no) BETWEEN 1 AND 255),
    amount_minor bigint NOT NULL CHECK (amount_minor > 0),
    currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
    source text NOT NULL CHECK (source IN ('webhook','reconcile')),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, attempt_id),
    FOREIGN KEY (tenant_id, order_id) REFERENCES orders(tenant_id,id),
    FOREIGN KEY (tenant_id, attempt_id) REFERENCES payment_attempts(tenant_id,id),
    FOREIGN KEY (tenant_id, payment_id) REFERENCES payments(tenant_id,id)
);
CREATE INDEX payment_reconcile_manual_list_idx
    ON payment_reconcile_manual_reviews(tenant_id, created_at DESC, attempt_id DESC);
ALTER TABLE payment_reconcile_manual_reviews ENABLE ROW LEVEL SECURITY;
ALTER TABLE payment_reconcile_manual_reviews FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON payment_reconcile_manual_reviews
    USING (tenant_id=sevenboard_tenant_or_null()) WITH CHECK (tenant_id=sevenboard_tenant_or_null());
CREATE TRIGGER tenant_immutable BEFORE UPDATE ON payment_reconcile_manual_reviews
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_immutable();
CREATE TRIGGER tenant_match_order_id BEFORE INSERT OR UPDATE OF order_id,tenant_id ON payment_reconcile_manual_reviews
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_parent_match('order_id','orders','uuid');
CREATE TRIGGER tenant_match_attempt_id BEFORE INSERT OR UPDATE OF attempt_id,tenant_id ON payment_reconcile_manual_reviews
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_parent_match('attempt_id','payment_attempts','uuid');
CREATE TRIGGER tenant_match_payment_id BEFORE INSERT OR UPDATE OF payment_id,tenant_id ON payment_reconcile_manual_reviews
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_parent_match('payment_id','payments','uuid');

-- One unresolved exception per order; never consumes the ordinary attempt/receipt identity.
CREATE TABLE payment_reconcile_anomalies (
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    order_id uuid NOT NULL,
    reason text NOT NULL CHECK (reason IN ('multiple_payments','paid_query_incomplete','ambiguous_attempt')),
    source text NOT NULL CHECK (source IN ('webhook','reconcile')),
    evidence jsonb NOT NULL CHECK (jsonb_typeof(evidence)='array'),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id,order_id),
    FOREIGN KEY (tenant_id,order_id) REFERENCES orders(tenant_id,id)
);
CREATE INDEX payment_reconcile_anomalies_list_idx ON payment_reconcile_anomalies(tenant_id,created_at DESC,order_id DESC);
ALTER TABLE payment_reconcile_anomalies ENABLE ROW LEVEL SECURITY;
ALTER TABLE payment_reconcile_anomalies FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON payment_reconcile_anomalies
    USING (tenant_id=sevenboard_tenant_or_null()) WITH CHECK (tenant_id=sevenboard_tenant_or_null());
CREATE TRIGGER tenant_immutable BEFORE UPDATE ON payment_reconcile_anomalies
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_immutable();
CREATE TRIGGER tenant_match_order_id BEFORE INSERT OR UPDATE OF order_id,tenant_id ON payment_reconcile_anomalies
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_parent_match('order_id','orders','uuid');

-- Fair scheduling has its own marker: checking a channel must not modify orders.updated_at.
CREATE TABLE payment_reconcile_checks (
    tenant_id uuid NOT NULL DEFAULT sevenboard_current_tenant() REFERENCES tenants(id),
    order_id uuid NOT NULL,
    checked_at timestamptz NOT NULL DEFAULT now(),
    result text NOT NULL,
    PRIMARY KEY (tenant_id,order_id),
    FOREIGN KEY (tenant_id,order_id) REFERENCES orders(tenant_id,id)
);
CREATE INDEX payment_reconcile_checks_fair_idx ON payment_reconcile_checks(tenant_id,checked_at,order_id);
CREATE INDEX orders_reconcile_candidates_idx ON orders(tenant_id,created_at,id)
    WHERE status IN ('pending','cancelled');
ALTER TABLE payment_reconcile_checks ENABLE ROW LEVEL SECURITY;
ALTER TABLE payment_reconcile_checks FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON payment_reconcile_checks
    USING (tenant_id=sevenboard_tenant_or_null()) WITH CHECK (tenant_id=sevenboard_tenant_or_null());
CREATE TRIGGER tenant_immutable BEFORE UPDATE ON payment_reconcile_checks
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_immutable();
CREATE TRIGGER tenant_match_order_id BEFORE INSERT OR UPDATE OF order_id,tenant_id ON payment_reconcile_checks
    FOR EACH ROW EXECUTE FUNCTION sevenboard_tenant_parent_match('order_id','orders','uuid');

UPDATE app_settings SET value='{"name":"7board","version":21}'::jsonb,
    revision=revision+1,updated_at=now()
WHERE key='schema' AND COALESCE((value->>'version')::integer,0)<21;
COMMIT;
