//! Shared webhook/reconcile transaction. Lock order: user -> order -> attempt.
//! No network I/O belongs inside this transaction. Receipt, attempt, subscription, commission,
//! manual queue and audit all commit together; retries cannot leave a half-settled payment.
use super::super::commerce::{GatewaySettlement, lock_gateway_order, settle_gateway_order};
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettlementSource {
    Webhook,
    Reconcile,
}
impl SettlementSource {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::Reconcile => "reconcile",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SettlementOutcome {
    Settled,
    AlreadySettled,
    ManualReview,
}

/// New Stripe links bind both identifiers; legacy links remain valid only if unambiguous.
pub(super) fn reference_parts(reference: &str) -> (&str, Option<Uuid>) {
    if let Some((trade, raw)) = reference.rsplit_once("__")
        && let Ok(id) = Uuid::parse_str(raw)
    {
        return (trade, Some(id));
    }
    (reference, None)
}

pub(super) async fn apply_verified(
    pool: &PgPool,
    payment_id: Uuid,
    verified: &Verified,
    expected_attempt: Option<Uuid>,
    source: SettlementSource,
    actor: Option<i64>,
) -> Result<(SettlementOutcome, Uuid), PaymentError> {
    if verified.callback_no.is_empty()
        || verified.callback_no.len() > 255
        || verified.amount_minor <= 0
        || verified.currency.len() != 3
    {
        return Err(PaymentError::Mismatch);
    }
    let (trade_no, reference_attempt) = reference_parts(&verified.trade_no);
    if expected_attempt.is_some()
        && reference_attempt.is_some()
        && expected_attempt != reference_attempt
    {
        return Err(PaymentError::Mismatch);
    }
    let mut tx = pool.begin().await?;
    let order = lock_gateway_order(&mut tx, trade_no)
        .await
        .map_err(|_| PaymentError::Settlement)?;
    let order_id: Uuid = order.try_get("id")?;
    let attempts = db_query(
        "SELECT id, status, amount_minor, currency, provider, response_payload FROM payment_attempts \
         WHERE order_id=$1 AND payment_id=$2 AND tenant_id=sevenboard_tenant_or_null() \
         AND status IN ('pending','succeeded') ORDER BY created_at, id FOR UPDATE"
    ).bind(order_id).bind(payment_id).fetch_all(&mut *tx).await?;
    let gateway = db_query(
        "SELECT driver FROM payments WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(payment_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(PaymentError::Unavailable)?;
    let gateway_driver: String = gateway.try_get("driver")?;
    let mut candidates: Vec<_> = attempts
        .iter()
        .filter(|row| {
            row.try_get::<String, _>("provider")
                .is_ok_and(|p| p.eq_ignore_ascii_case(&gateway_driver))
                && row.try_get::<i64, _>("amount_minor").ok() == Some(verified.amount_minor)
                && row
                    .try_get::<String, _>("currency")
                    .is_ok_and(|c| c.eq_ignore_ascii_case(&verified.currency))
                && reference_attempt.is_none_or(|id| row.try_get::<Uuid, _>("id").ok() == Some(id))
        })
        .collect();
    // Prefer the exact receipt for a legacy duplicate, even if checkout was reopened.
    let receipts: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|row| {
            row.try_get::<Value, _>("response_payload")
                .ok()
                .is_some_and(|p| {
                    p.get("callback_no").and_then(Value::as_str)
                        == Some(verified.callback_no.as_str())
                })
        })
        .collect();
    if !receipts.is_empty() {
        candidates = receipts;
    }
    // A legacy order-only reference must never select the newest of several identical attempts.
    if candidates.len() != 1 {
        if !candidates.is_empty() {
            let attempt_id: Uuid = candidates[0].try_get("id")?;
            super::anomalies::record_tx(
                &mut tx,
                order_id,
                "ambiguous_attempt",
                source,
                actor,
                json!([super::anomalies::evidence(payment_id, attempt_id, verified)]),
            )
            .await?;
            tx.commit().await?;
            return Ok((SettlementOutcome::ManualReview, attempt_id));
        }
        return Err(PaymentError::Mismatch);
    }
    let attempt = candidates[0];
    let attempt_id: Uuid = attempt.try_get("id")?;
    if expected_attempt.is_some_and(|id| id != attempt_id) {
        return Err(PaymentError::Mismatch);
    }
    if !attempt
        .try_get::<String, _>("provider")?
        .eq_ignore_ascii_case(&gateway.try_get::<String, _>("driver")?)
    {
        return Err(PaymentError::Mismatch);
    }
    if super::anomalies::exists(&mut tx, order_id).await? {
        tx.commit().await?;
        return Ok((SettlementOutcome::ManualReview, attempt_id));
    }
    if attempt.try_get::<String, _>("status")? == "succeeded" {
        let payload: Value = attempt.try_get("response_payload")?;
        if payload.get("callback_no").and_then(Value::as_str) != Some(verified.callback_no.as_str())
        {
            super::anomalies::record_tx(&mut tx,order_id,"multiple_payments",source,actor,
                json!([super::anomalies::evidence(payment_id,attempt_id,verified),
                    {"payment_id":payment_id,"attempt_id":attempt_id,"callback_no":payload.get("callback_no")}])).await?;
            tx.commit().await?;
            return Ok((SettlementOutcome::ManualReview, attempt_id));
        }
        let manual = db_query("SELECT attempt_id FROM payment_reconcile_manual_reviews WHERE attempt_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
            .bind(attempt_id).fetch_optional(&mut *tx).await?.is_some();
        tx.commit().await?;
        return Ok((
            if manual {
                SettlementOutcome::ManualReview
            } else {
                SettlementOutcome::AlreadySettled
            },
            attempt_id,
        ));
    }
    let prior=db_query("SELECT id,payment_id,response_payload FROM payment_attempts WHERE order_id=$1 AND id<>$2 AND status='succeeded' AND response_payload->>'callback_no' IS NOT NULL AND tenant_id=sevenboard_tenant_or_null() LIMIT 1")
        .bind(order_id).bind(attempt_id).fetch_optional(&mut *tx).await?;
    if let Some(prior) = prior {
        super::anomalies::record_tx(&mut tx,order_id,"multiple_payments",source,actor,
            json!([super::anomalies::evidence(payment_id,attempt_id,verified),{
                "payment_id":prior.try_get::<Option<Uuid>,_>("payment_id")?,"attempt_id":prior.try_get::<Uuid,_>("id")?,
                "callback_no":prior.try_get::<Value,_>("response_payload")?.get("callback_no")
            }])).await?;
        tx.commit().await?;
        return Ok((SettlementOutcome::ManualReview, attempt_id));
    }
    // Claim the provider receipt before crediting. The unique gateway/receipt index prevents
    // one authenticated channel transaction from being used for a second order/attempt.
    db_query("UPDATE payment_attempts SET status='succeeded', response_payload=response_payload || jsonb_build_object('callback_no',$2::text,'source',$3::text) WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(attempt_id).bind(&verified.callback_no).bind(source.as_str()).execute(&mut *tx).await?;
    let result = settle_gateway_order(&mut tx, &order, actor)
        .await
        .map_err(|_| PaymentError::Settlement)?;
    let (outcome, action) = match result {
        GatewaySettlement::Settled => (SettlementOutcome::Settled, "payment.settled"),
        GatewaySettlement::AlreadySettled => {
            (SettlementOutcome::AlreadySettled, "payment.confirmed")
        }
        GatewaySettlement::ManualReview => {
            db_query("INSERT INTO payment_reconcile_manual_reviews(tenant_id,order_id,attempt_id,payment_id,callback_no,amount_minor,currency,source) SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4,$5,$6,$7 WHERE sevenboard_tenant_or_null() IS NOT NULL ON CONFLICT (tenant_id,attempt_id) DO NOTHING")
                .bind(order_id).bind(attempt_id).bind(payment_id).bind(&verified.callback_no)
                .bind(verified.amount_minor).bind(&verified.currency).bind(source.as_str()).execute(&mut *tx).await?;
            (SettlementOutcome::ManualReview, "payment.manual_review")
        }
    };
    db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) SELECT sevenboard_tenant_or_null(),$1,$2,'order',$3,'success',$4 WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(actor).bind(action).bind(order_id.to_string())
        .bind(json!({"source":source.as_str(),"attempt_id":attempt_id,"payment_id":payment_id,"callback_no":verified.callback_no}))
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((outcome, attempt_id))
}
