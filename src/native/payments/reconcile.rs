//! Single-order reconciliation core; callers provide tenant-bound pool and authorization.
//! There is no scan, scheduler or HTTP handler here. Network timeout never wraps settlement.
use super::settlement::{SettlementOutcome, SettlementSource, apply_verified};
use super::stripe_query::{QueryAttempt, query};
use super::*;
use std::time::Duration;

#[derive(Debug, serde::Serialize)]
pub(crate) struct ReconcileResult {
    pub(crate) trade_no: String,
    pub(crate) outcome: &'static str,
    pub(crate) attempt_id: Option<Uuid>,
}

/// Production callers use `&payments::resolve_secret_ref`; tests inject ephemeral values.
/// At most 8 Stripe attempts are checked in one order, each with at most 9 GETs (link + 8 pages).
/// The supplied timeout bounds ALL channel queries for the order, not each page/attempt.
pub(crate) async fn reconcile_order(
    pool: &PgPool,
    trade_no: &str,
    actor_admin_id: Option<i64>,
    resolver: SecretResolver<'_>,
    timeout: Duration,
) -> Result<ReconcileResult, PaymentError> {
    let order = db_query(
        "SELECT id,status FROM orders WHERE trade_no=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(trade_no)
    .fetch_optional(pool)
    .await?
    .ok_or(PaymentError::OrderNotFound)?;
    let mut result = ReconcileResult {
        trade_no: trade_no.to_owned(),
        outcome: "not_found",
        attempt_id: None,
    };
    let order_id: Uuid = order.try_get("id")?;
    if db_query("SELECT order_id FROM payment_reconcile_anomalies WHERE order_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(order_id).fetch_optional(pool).await?.is_some() {
        result.outcome="manual_review";
        return Ok(result);
    }
    if order.try_get::<String, _>("status")? == "paid" {
        result.outcome = "already_settled";
        return Ok(result);
    }
    if !matches!(
        order.try_get::<String, _>("status")?.as_str(),
        "pending" | "cancelled"
    ) {
        result.outcome = "unsupported";
        return Ok(result);
    }
    let attempts = db_query("SELECT pa.id,pa.amount_minor,pa.currency,pa.request_payload,p.driver,p.config,pa.payment_id,floor(EXTRACT(EPOCH FROM pa.created_at))::bigint AS created FROM payment_attempts pa JOIN payments p ON p.id=pa.payment_id AND p.tenant_id=pa.tenant_id WHERE pa.order_id=$1 AND pa.tenant_id=sevenboard_tenant_or_null() AND pa.status IN ('pending','succeeded') ORDER BY pa.created_at DESC,pa.id DESC LIMIT 9")
        .bind(order.try_get::<Uuid,_>("id")?).fetch_all(pool).await?;
    let mut problem = if attempts.len() > 8 {
        Some(PaymentError::Incomplete)
    } else {
        None
    };
    if attempts.is_empty() {
        result.outcome = "no_attempt";
        return Ok(result);
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let now = unix_now();
    let mut supported = false;
    let mut verified_payments = Vec::new();
    for row in attempts.into_iter().take(8) {
        if !row
            .try_get::<String, _>("driver")?
            .eq_ignore_ascii_case("Stripe")
        {
            continue;
        }
        supported = true;
        let payload: Value = row.try_get("request_payload")?;
        let config: Value = row.try_get("config")?;
        let attempt = QueryAttempt {
            id: row.try_get("id")?,
            trade_no: trade_no.to_owned(),
            amount: row.try_get("amount_minor")?,
            currency: row.try_get("currency")?,
            created: row.try_get("created")?,
            reference: payload
                .get("client_reference_id")
                .and_then(Value::as_str)
                .unwrap_or(trade_no)
                .to_owned(),
            checkout_url: payload
                .get("checkout_url")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    config
                        .get("checkout_url")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                }),
        };
        let Some(remaining) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            problem = Some(PaymentError::Timeout);
            break;
        };
        match query(&config, &attempt, now, resolver, remaining).await {
            Ok(queried) => {
                if queried.problem.is_some() {
                    problem = queried.problem;
                }
                for verified in queried.payments {
                    verified_payments.push((
                        row.try_get::<Uuid, _>("payment_id")?,
                        attempt.id,
                        verified,
                    ));
                }
            }
            Err(error) => {
                problem = Some(error);
            }
        }
    }
    if !verified_payments.is_empty() && (verified_payments.len() > 1 || problem.is_some()) {
        let reason = if verified_payments.len() > 1 {
            "multiple_payments"
        } else {
            "paid_query_incomplete"
        };
        let evidence = verified_payments
            .iter()
            .map(|(gateway, attempt, paid)| super::anomalies::evidence(*gateway, *attempt, paid))
            .collect();
        super::anomalies::record(pool, trade_no, reason, actor_admin_id, evidence).await?;
        result.outcome = "manual_review";
        return Ok(result);
    }
    if let Some(error) = problem {
        return Err(error);
    }
    if let Some((payment_id, attempt_id, verified)) = verified_payments.pop() {
        let (outcome, actual_attempt) = apply_verified(
            pool,
            payment_id,
            &verified,
            Some(attempt_id),
            SettlementSource::Reconcile,
            actor_admin_id,
        )
        .await?;
        result.outcome = match outcome {
            SettlementOutcome::Settled => "settled",
            SettlementOutcome::AlreadySettled => "already_settled",
            SettlementOutcome::ManualReview => "manual_review",
        };
        result.attempt_id = Some(actual_attempt);
    } else {
        result.outcome = if supported { "unpaid" } else { "unsupported" };
    }
    Ok(result)
}

pub(crate) async fn list_manual_reviews(
    pool: &PgPool,
    limit: i64,
    offset: i64,
) -> Result<Value, PaymentError> {
    let rows=db_query(
        "SELECT item FROM ( \
         SELECT jsonb_build_object('attempt_id',m.attempt_id,'order_id',m.order_id,'payment_id',m.payment_id, \
          'trade_no',o.trade_no,'callback_no',m.callback_no,'amount_minor',m.amount_minor,'currency',m.currency, \
          'source',m.source,'created_at',floor(EXTRACT(EPOCH FROM m.created_at))::bigint,'reason','paid_after_cancelled') AS item, \
          m.created_at AS created_at,m.attempt_id::text AS sort_key \
         FROM payment_reconcile_manual_reviews m JOIN orders o ON o.id=m.order_id AND o.tenant_id=m.tenant_id \
         WHERE m.tenant_id=sevenboard_tenant_or_null() \
         UNION ALL \
         SELECT jsonb_build_object('attempt_id',NULL,'order_id',a.order_id,'trade_no',o.trade_no, \
          'source',a.source,'created_at',floor(EXTRACT(EPOCH FROM a.created_at))::bigint, \
          'reason',a.reason,'evidence',a.evidence) AS item,a.created_at AS created_at,a.order_id::text AS sort_key \
         FROM payment_reconcile_anomalies a JOIN orders o ON o.id=a.order_id AND o.tenant_id=a.tenant_id \
         WHERE a.tenant_id=sevenboard_tenant_or_null() \
         ) AS manual_items ORDER BY created_at DESC,sort_key DESC LIMIT $1 OFFSET $2"
    ).bind(limit.clamp(1,200)).bind(offset.max(0)).fetch_all(pool).await?;
    let items = rows
        .iter()
        .map(|row| row.try_get::<Value, _>("item"))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Value::Array(items))
}
