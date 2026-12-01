//! Order-level exceptions never claim a normal receipt or mutate an attempt.
//! The order lock serializes exceptions with webhook/reconcile settlement. Only first insert
//! emits an audit event; retries, other instances and later evidence cannot duplicate it.
use super::settlement::SettlementSource;
use super::*;
use sqlx_core::transaction::Transaction;
use sqlx_postgres::Postgres;

pub(super) fn evidence(payment_id: Uuid, attempt_id: Uuid, paid: &Verified) -> Value {
    json!({"payment_id":payment_id,"attempt_id":attempt_id,"callback_no":paid.callback_no,
        "amount_minor":paid.amount_minor,"currency":paid.currency})
}

pub(super) async fn exists(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
) -> Result<bool, PaymentError> {
    Ok(db_query("SELECT order_id FROM payment_reconcile_anomalies WHERE order_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(order_id).fetch_optional(&mut **tx).await?.is_some())
}

pub(super) async fn record_tx(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
    reason: &str,
    source: SettlementSource,
    actor: Option<i64>,
    evidence: Value,
) -> Result<(), PaymentError> {
    let inserted=db_query("INSERT INTO payment_reconcile_anomalies(tenant_id,order_id,reason,source,evidence) SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4 WHERE sevenboard_tenant_or_null() IS NOT NULL ON CONFLICT(tenant_id,order_id) DO NOTHING")
        .bind(order_id).bind(reason).bind(source.as_str()).bind(&evidence).execute(&mut **tx).await?.rows_affected();
    if inserted == 1 {
        db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) SELECT sevenboard_tenant_or_null(),$1,'payment.manual_review','order',$2,'success',$3 WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(actor).bind(order_id.to_string()).bind(json!({"source":source.as_str(),"reason":reason,"evidence":evidence}))
            .execute(&mut **tx).await?;
    }
    Ok(())
}

pub(super) async fn record(
    pool: &PgPool,
    trade_no: &str,
    reason: &str,
    actor: Option<i64>,
    evidence: Vec<Value>,
) -> Result<(), PaymentError> {
    let mut tx = pool.begin().await?;
    let order = super::super::commerce::lock_gateway_order(&mut tx, trade_no)
        .await
        .map_err(|_| PaymentError::Settlement)?;
    record_tx(
        &mut tx,
        order.try_get("id")?,
        reason,
        SettlementSource::Reconcile,
        actor,
        json!(evidence),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
