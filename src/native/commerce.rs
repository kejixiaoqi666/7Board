//! Transactional commerce domain for schema 12.
//!
//! This module intentionally has no router knowledge.  HTTP and legacy XBoard
//! handlers must adapt to these functions rather than implementing another
//! order state machine.
//!
//! Invariants:
//! * money is an integer in minor units, bounded by `MAX_AMOUNT_MINOR`;
//! * every statement is scoped with `tenant_id = sevenboard_tenant_or_null()`
//!   in addition to the row level security policy;
//! * an order freezes price, balance reservation, upgrade credit and the
//!   granted entitlement when it is created; settlement only replays that
//!   snapshot and never reads live plan terms.

use super::*;
use sqlx_core::{Error as SqlxError, row::Row, transaction::Transaction};
use sqlx_postgres::Postgres;
use std::fmt;

const MAX_AMOUNT_MINOR: i64 = 1_000_000_000_000;
const MAX_IDEMPOTENCY_KEY: usize = 160;
const PERIODS: [&str; 8] = [
    "monthly",
    "quarterly",
    "half_yearly",
    "yearly",
    "two_yearly",
    "three_yearly",
    "onetime",
    "reset_traffic",
];

#[derive(Debug)]
pub(crate) enum CommerceError {
    Invalid(&'static str),
    NotFound(&'static str),
    Conflict(&'static str),
    LegacyMappingRequired,
    /// The source error is kept for `Debug` only; it is never sent to clients.
    Database(#[allow(dead_code)] SqlxError),
}

impl From<SqlxError> for CommerceError {
    fn from(error: SqlxError) -> Self {
        Self::Database(error)
    }
}

impl CommerceError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Invalid(code) => code,
            Self::NotFound(code) => code,
            Self::Conflict(code) => code,
            Self::LegacyMappingRequired => "legacy_mapping_required",
            Self::Database(_) => "database_unavailable",
        }
    }
}

impl fmt::Display for CommerceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for CommerceError {}

#[derive(Debug, Clone)]
pub(crate) struct CreateOrder {
    pub(crate) user_id: Uuid,
    pub(crate) plan_id: Uuid,
    pub(crate) period: String,
    pub(crate) coupon_code: Option<String>,
    pub(crate) idempotency_key: String,
}

fn checked_money(value: i64) -> Result<i64, CommerceError> {
    if (0..=MAX_AMOUNT_MINOR).contains(&value) {
        Ok(value)
    } else {
        Err(CommerceError::Invalid("amount_out_of_bounds"))
    }
}

fn valid_period(period: &str) -> bool {
    PERIODS.contains(&period)
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_IDEMPOTENCY_KEY && !key.chars().any(char::is_control)
}

fn request_hash(request: &CreateOrder) -> Vec<u8> {
    let coupon = request.coupon_code.as_deref().unwrap_or("");
    Sha256::digest(
        format!(
            "commerce_v1\0{}\0{}\0{}\0{}",
            request.user_id, request.plan_id, request.period, coupon
        )
        .as_bytes(),
    )
    .to_vec()
}

fn discount_for_coupon(kind: &str, value: i64, base: i64) -> Result<i64, CommerceError> {
    if value < 0 {
        return Err(CommerceError::Invalid("coupon_value_invalid"));
    }
    let discount = match kind {
        "fixed" => value.min(base),
        "percent" if value <= 100 => ((base as i128 * value as i128) / 100) as i64,
        "percent" => return Err(CommerceError::Invalid("coupon_value_invalid")),
        _ => return Err(CommerceError::Invalid("coupon_kind_invalid")),
    };
    checked_money(discount)
}

/// Calendar months granted by a recurring period.  `onetime` is a lifetime
/// grant and `reset_traffic` grants no time, so neither has a month count.
fn months_for_period(period: &str) -> Option<i32> {
    match period {
        "monthly" => Some(1),
        "quarterly" => Some(3),
        "half_yearly" => Some(6),
        "yearly" => Some(12),
        "two_yearly" => Some(24),
        "three_yearly" => Some(36),
        _ => None,
    }
}

fn i128_to_money(value: i128) -> Result<i64, CommerceError> {
    if !(0..=MAX_AMOUNT_MINOR as i128).contains(&value) {
        Err(CommerceError::Invalid("amount_out_of_bounds"))
    } else {
        Ok(value as i64)
    }
}

/// Unused share of a subscription in parts per million.
fn remaining_ppm(left_micros: i64, total_micros: i64) -> i128 {
    if total_micros <= 0 {
        0
    } else {
        (i128::from(left_micros.max(0)) * 1_000_000 / i128::from(total_micros)).min(1_000_000)
    }
}

fn db<T>(result: Result<T, SqlxError>) -> Result<T, CommerceError> {
    result.map_err(CommerceError::Database)
}

fn order_value(row: &PgRow) -> Result<Value, CommerceError> {
    let trade_no = db(row.try_get::<String, _>("trade_no"))?;
    let status = db(row.try_get::<String, _>("status"))?;
    let amount_minor = db(row.try_get::<i64, _>("amount_minor"))?;
    let refund_minor = row.try_get::<i64, _>("refund_minor").unwrap_or_default();
    let subscription_id = row
        .try_get::<Option<Uuid>, _>("subscription_id")
        .ok()
        .flatten();
    let ends_at = row.try_get::<Option<String>, _>("ends_at").ok().flatten();
    Ok(json!({
        "trade_no": trade_no,
        "status": status,
        "amount_minor": amount_minor,
        "cash_amount_minor": amount_minor,
        "refund_minor": refund_minor,
        "subscription_id": subscription_id,
        "ends_at": ends_at,
    }))
}

const ORDER_COLUMNS: &str = "o.id, o.trade_no, o.user_id, o.plan_id, o.status, o.amount_minor,
        o.period, o.order_type, o.list_price_minor, o.discount_minor,
        o.balance_reserved_minor, o.surplus_credit_minor, o.coupon_id,
        o.price_snapshot, o.entitlement_snapshot, (o.expires_at <= now()) AS expired,
        o.refund_minor, o.refund_idempotency_key, o.source_subscription_id,
        o.request_sha256, s.id AS subscription_id, s.ends_at::text AS ends_at";

async fn select_order(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
) -> Result<PgRow, CommerceError> {
    db_query(&format!(
        "SELECT {ORDER_COLUMNS}
         FROM orders o
         LEFT JOIN subscriptions s
                ON s.order_id = o.id AND s.tenant_id = o.tenant_id
         WHERE o.id = $1 AND o.tenant_id = sevenboard_tenant_or_null()
         FOR UPDATE OF o"
    ))
    .bind(order_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CommerceError::NotFound("order_not_found"))
}

async fn audit(
    tx: &mut Transaction<'_, Postgres>,
    actor_admin_id: Option<i64>,
    action: &str,
    order_id: Uuid,
    details: Value,
) -> Result<(), CommerceError> {
    db_query(
        "INSERT INTO audit_events
            (actor_admin_id, action, resource_type, resource_id, outcome, details)
         VALUES ($1, $2, 'order', $3, 'success', $4)",
    )
    .bind(actor_admin_id)
    .bind(action)
    .bind(order_id.to_string())
    .bind(details)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Append a wallet movement and apply it to the balance in the same
/// transaction.  Returns false when the idempotency key was already booked.
async fn wallet_credit(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    order_id: Uuid,
    amount: i64,
    reason: &str,
    key: &str,
) -> Result<bool, CommerceError> {
    if amount <= 0 {
        return Ok(false);
    }
    let booked = db_query(
        "SELECT 1 AS present FROM wallet_entries
         WHERE tenant_id = sevenboard_tenant_or_null() AND user_id = $1
           AND wallet = 'balance' AND idempotency_key = $2",
    )
    .bind(user_id)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?;
    if booked.is_some() {
        return Ok(false);
    }
    let balance_after = db(db_query(
        "UPDATE users SET balance_minor = balance_minor + $1, updated_at = now()
         WHERE id = $2 AND tenant_id = sevenboard_tenant_or_null()
         RETURNING balance_minor",
    )
    .bind(amount)
    .bind(user_id)
    .fetch_one(&mut **tx)
    .await?
    .try_get::<i64, _>("balance_minor"))?;
    db_query(
        "INSERT INTO wallet_entries
            (user_id, order_id, wallet, delta_minor, balance_after_minor, reason, idempotency_key)
         VALUES ($1, $2, 'balance', $3, $4, $5, $6)",
    )
    .bind(user_id)
    .bind(order_id)
    .bind(amount)
    .bind(balance_after)
    .bind(reason)
    .bind(key)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

async fn release_one_reservation(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    order: &PgRow,
    actor_admin_id: Option<i64>,
) -> Result<(), CommerceError> {
    let order_id = db(order.try_get::<Uuid, _>("id"))?;
    let reserved = db(order.try_get::<i64, _>("balance_reserved_minor"))?;
    let coupon_id = order.try_get::<Option<Uuid>, _>("coupon_id").ok().flatten();

    if let Some(coupon_id) = coupon_id {
        let redemption = db_query(
            "UPDATE coupon_redemptions
             SET state = 'released', released_at = now()
             WHERE tenant_id = sevenboard_tenant_or_null()
               AND order_id = $1 AND state = 'reserved'
             RETURNING coupon_id",
        )
        .bind(order_id)
        .fetch_optional(&mut **tx)
        .await?;
        if redemption.is_some() {
            db_query(
                "UPDATE coupons SET redeemed_count = GREATEST(redeemed_count - 1, 0)
                 WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
            )
            .bind(coupon_id)
            .execute(&mut **tx)
            .await?;
        }
    }

    wallet_credit(
        tx,
        user_id,
        order_id,
        reserved,
        "order_reservation_release",
        &format!("order:{order_id}:release"),
    )
    .await?;

    db_query(
        "UPDATE orders SET status = 'cancelled', reservation_released_at = now(), updated_at = now()
         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()
           AND status = 'pending' AND reservation_released_at IS NULL",
    )
    .bind(order_id)
    .execute(&mut **tx)
    .await?;
    audit(
        tx,
        actor_admin_id,
        "order.cancel",
        order_id,
        json!({"reason":"reservation_release"}),
    )
    .await
}

async fn release_expired_for_user(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
) -> Result<(), CommerceError> {
    let rows = db_query(
        "SELECT id, user_id, balance_reserved_minor, coupon_id
         FROM orders
         WHERE tenant_id = sevenboard_tenant_or_null()
           AND user_id = $1 AND status = 'pending' AND expires_at <= now()
         ORDER BY id
         FOR UPDATE",
    )
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await?;
    for row in rows {
        release_one_reservation(tx, user_id, &row, None).await?;
    }
    Ok(())
}

async fn existing_idempotent_order(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    key: &str,
    hash: &[u8],
) -> Result<Option<Value>, CommerceError> {
    let Some(row) = db_query(&format!(
        "SELECT {ORDER_COLUMNS}
         FROM orders o
         LEFT JOIN subscriptions s
                ON s.order_id = o.id AND s.tenant_id = o.tenant_id
         WHERE o.tenant_id = sevenboard_tenant_or_null()
           AND o.user_id = $1 AND o.idempotency_key = $2
         FOR UPDATE OF o"
    ))
    .bind(user_id)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    let stored = row
        .try_get::<Option<Vec<u8>>, _>("request_sha256")
        .ok()
        .flatten();
    if stored.as_deref() != Some(hash) {
        return Err(CommerceError::Conflict("idempotency_payload_mismatch"));
    }
    order_value(&row).map(Some)
}

async fn lock_user(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
) -> Result<PgRow, CommerceError> {
    db_query(
        "SELECT id, status, balance_minor, discount_percent, expires_at::text AS expires_at_text,
                current_plan_id, traffic_limit_bytes, traffic_used_bytes, traffic_up_bytes,
                traffic_down_bytes, device_limit, speed_limit_bps
         FROM users WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CommerceError::NotFound("user_not_found"))
}

async fn lock_plan(
    tx: &mut Transaction<'_, Postgres>,
    plan_id: Uuid,
) -> Result<PgRow, CommerceError> {
    db_query(
        "SELECT id, is_active, is_visible, sell, renew, capacity_limit, reset_traffic_method,
                traffic_limit_bytes, speed_limit_bps, device_limit, name, slug
         FROM plans WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() FOR UPDATE",
    )
    .bind(plan_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CommerceError::NotFound("plan_not_found"))
}

const COUPON_COLUMNS: &str = "id, compat_coupon_id, name, code, kind, value, max_redemptions, redeemed_count,
        (( starts_at IS NULL OR starts_at <= now()) AND (ends_at IS NULL OR ends_at > now())) AS in_window,
        (starts_at IS NULL OR starts_at <= now()) AS started,
        (ends_at IS NULL OR ends_at > now()) AS not_ended,
        EXTRACT(EPOCH FROM starts_at)::bigint AS started_at,
        EXTRACT(EPOCH FROM ends_at)::bigint AS ended_at,
        is_active, per_user_limit, allowed_plan_ids, allowed_periods";

pub(crate) async fn lock_coupon(
    tx: &mut Transaction<'_, Postgres>,
    code: &str,
) -> Result<PgRow, CommerceError> {
    db_query(&format!(
        "SELECT {COUPON_COLUMNS} FROM coupons
         WHERE code = $1 AND tenant_id = sevenboard_tenant_or_null() FOR UPDATE"
    ))
    .bind(code)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CommerceError::Conflict("coupon_invalid"))
}

// 用户check与订单预留共用校验；管理编辑锁定同一行，不绕开预留并发语义。
pub(crate) async fn validate_coupon(
    tx: &mut Transaction<'_, Postgres>,
    coupon: &PgRow,
    user_id: Uuid,
    plan_id: Option<Uuid>,
    period: Option<&str>,
) -> Result<(), CommerceError> {
    let coupon_id = db(coupon.try_get::<Uuid, _>("id"))?;
    let max = coupon
        .try_get::<Option<i32>, _>("max_redemptions")
        .ok()
        .flatten();
    let redeemed = coupon
        .try_get::<i32, _>("redeemed_count")
        .unwrap_or_default();
    if !coupon.try_get::<bool, _>("is_active").unwrap_or(false) {
        return Err(CommerceError::Conflict("coupon_inactive"));
    }
    if !coupon.try_get::<bool, _>("in_window").unwrap_or(false) {
        return Err(CommerceError::Conflict("coupon_expired"));
    }
    if max.is_some_and(|limit| redeemed >= limit) {
        return Err(CommerceError::Conflict("coupon_exhausted"));
    }
    let per_user_limit = coupon
        .try_get::<Option<i32>, _>("per_user_limit")
        .ok()
        .flatten();
    if let Some(limit) = per_user_limit {
        let used: i64 = db(db_query(
            "SELECT COUNT(*)::bigint AS count FROM coupon_redemptions
             WHERE tenant_id = sevenboard_tenant_or_null()
               AND coupon_id = $1 AND user_id = $2 AND state <> 'released'",
        )
        .bind(coupon_id)
        .bind(user_id)
        .fetch_one(&mut **tx)
        .await?
        .try_get("count"))?;
        if used >= i64::from(limit) {
            return Err(CommerceError::Conflict("coupon_user_limit"));
        }
    }
    let allowed_plans = coupon
        .try_get::<Vec<Uuid>, _>("allowed_plan_ids")
        .unwrap_or_default();
    if plan_id.is_some_and(|id| !allowed_plans.is_empty() && !allowed_plans.contains(&id)) {
        return Err(CommerceError::Conflict("coupon_plan_not_allowed"));
    }
    let allowed_periods = coupon
        .try_get::<Vec<String>, _>("allowed_periods")
        .unwrap_or_default();
    if period.is_some_and(|period| {
        !allowed_periods.is_empty() && !allowed_periods.iter().any(|value| value == period)
    }) {
        return Err(CommerceError::Conflict("coupon_period_not_allowed"));
    }
    Ok(())
}

async fn reserve_coupon(
    tx: &mut Transaction<'_, Postgres>,
    coupon: &PgRow,
    user_id: Uuid,
    order_id: Uuid,
    plan_id: Uuid,
    period: &str,
) -> Result<(), CommerceError> {
    validate_coupon(tx, coupon, user_id, Some(plan_id), Some(period)).await?;
    let coupon_id = db(coupon.try_get::<Uuid, _>("id"))?;
    let bumped = db_query(
        "UPDATE coupons SET redeemed_count = redeemed_count + 1, updated_at = now()
         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()
           AND (max_redemptions IS NULL OR redeemed_count < max_redemptions)",
    )
    .bind(coupon_id)
    .execute(&mut **tx)
    .await?;
    if bumped.rows_affected() != 1 {
        return Err(CommerceError::Conflict("coupon_exhausted"));
    }
    db_query(
        "INSERT INTO coupon_redemptions (id, coupon_id, user_id, order_id, state)
         VALUES ($1, $2, $3, $4, 'reserved')",
    )
    .bind(Uuid::new_v4())
    .bind(coupon_id)
    .bind(user_id)
    .bind(order_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn reserve_balance(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    order_id: Uuid,
    requested: i64,
) -> Result<(), CommerceError> {
    if requested <= 0 {
        return Ok(());
    }
    let row = db_query(
        "UPDATE users SET balance_minor = balance_minor - $1, updated_at = now()
         WHERE id = $2 AND tenant_id = sevenboard_tenant_or_null() AND balance_minor >= $1
         RETURNING balance_minor",
    )
    .bind(requested)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CommerceError::Conflict("balance_reservation_race"))?;
    let after = db(row.try_get::<i64, _>("balance_minor"))?;
    db_query(
        "INSERT INTO wallet_entries
            (user_id, order_id, wallet, delta_minor, balance_after_minor, reason, idempotency_key)
         VALUES ($1, $2, 'balance', $3, $4, 'order_reservation', $5)",
    )
    .bind(user_id)
    .bind(order_id)
    .bind(-requested)
    .bind(after)
    .bind(format!("order:{order_id}:reserve"))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Seats are allocated per user: a user who already holds an unexpired
/// subscription on the plan, or has a pending order for it, counts once.
/// The requesting user never needs a second seat.
async fn capacity_available(
    tx: &mut Transaction<'_, Postgres>,
    plan_id: Uuid,
    user_id: Uuid,
    capacity_limit: Option<i32>,
) -> Result<(), CommerceError> {
    let Some(limit) = capacity_limit else {
        return Ok(());
    };
    let count: i64 = db(db_query(
        "SELECT COUNT(*)::bigint AS count FROM (
            SELECT user_id FROM subscriptions
             WHERE tenant_id = sevenboard_tenant_or_null() AND plan_id = $1
               AND status IN ('active','pending','paused') AND (lifetime OR ends_at > now())
            UNION
            SELECT user_id FROM orders
             WHERE tenant_id = sevenboard_tenant_or_null() AND plan_id = $1
               AND status = 'pending' AND expires_at > now() AND period <> 'reset_traffic'
         ) seats WHERE user_id <> $2",
    )
    .bind(plan_id)
    .bind(user_id)
    .fetch_one(&mut **tx)
    .await?
    .try_get("count"))?;
    if count >= i64::from(limit) {
        return Err(CommerceError::Conflict("plan_capacity_exhausted"));
    }
    Ok(())
}

/// Credit owed for the unused part of the user's current subscription.  It is
/// computed once, at order creation, and frozen into the order.
async fn upgrade_credit(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    current_plan: Uuid,
) -> Result<(Uuid, i64), CommerceError> {
    let candidates = db_query(
        "SELECT s.id, s.lifetime, s.traffic_limit_bytes, s.traffic_used_bytes,
                (EXTRACT(EPOCH FROM (s.ends_at - GREATEST(now(), s.starts_at))) * 1000000)::bigint AS left_micros,
                (EXTRACT(EPOCH FROM (s.ends_at - s.starts_at)) * 1000000)::bigint AS total_micros,
                o.price_snapshot
         FROM subscriptions s
         JOIN orders o ON o.id = s.order_id AND o.tenant_id = s.tenant_id
         WHERE s.tenant_id = sevenboard_tenant_or_null()
           AND s.user_id = $1 AND s.plan_id = $2 AND s.status = 'active'
           AND o.status = 'paid' AND o.credited_by IS NULL AND o.refunded_at IS NULL
         ORDER BY s.lifetime DESC, s.ends_at DESC NULLS LAST, s.created_at DESC, s.id
         FOR UPDATE OF s",
    )
    .bind(user_id)
    .bind(current_plan)
    .fetch_all(&mut **tx)
    .await?;
    let source = candidates
        .iter()
        .find(|row| {
            row.try_get::<Value, _>("price_snapshot")
                .ok()
                .and_then(|value| {
                    value
                        .get("source")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .as_deref()
                == Some("commerce_v1")
        })
        .ok_or(CommerceError::LegacyMappingRequired)?;
    let snapshot = db(source.try_get::<Value, _>("price_snapshot"))?;
    let net = snapshot
        .get("net_value_minor")
        .and_then(Value::as_i64)
        .ok_or(CommerceError::LegacyMappingRequired)?;
    let ppm = if source.try_get::<bool, _>("lifetime").unwrap_or(false) {
        let limit = source
            .try_get::<i64, _>("traffic_limit_bytes")
            .unwrap_or_default();
        let used = source
            .try_get::<i64, _>("traffic_used_bytes")
            .unwrap_or_default();
        if limit <= 0 {
            0_i128
        } else {
            (i128::from((limit - used).max(0)) * 1_000_000 / i128::from(limit)).min(1_000_000)
        }
    } else {
        remaining_ppm(
            source.try_get::<i64, _>("left_micros").unwrap_or_default(),
            source.try_get::<i64, _>("total_micros").unwrap_or_default(),
        )
    };
    let credit = i128_to_money(i128::from(checked_money(net)?) * ppm / 1_000_000)?;
    Ok((db(source.try_get::<Uuid, _>("id"))?, credit))
}

pub(crate) async fn create_order(
    pool: &PgPool,
    request: CreateOrder,
) -> Result<Value, CommerceError> {
    if !valid_period(&request.period) {
        return Err(CommerceError::Invalid("period_invalid"));
    }
    if !valid_key(&request.idempotency_key) {
        return Err(CommerceError::Invalid("idempotency_key_invalid"));
    }
    let hash = request_hash(&request);
    let mut tx = pool.begin().await?;
    let user = lock_user(&mut tx, request.user_id).await?;
    if user.try_get::<i16, _>("status").unwrap_or_default() <= 0 {
        return Err(CommerceError::Conflict("user_inactive"));
    }
    if let Some(existing) =
        existing_idempotent_order(&mut tx, request.user_id, &request.idempotency_key, &hash).await?
    {
        tx.commit().await?;
        return Ok(existing);
    }
    release_expired_for_user(&mut tx, request.user_id).await?;
    let pending: bool = db(db_query(
        "SELECT EXISTS(SELECT 1 FROM orders
                        WHERE tenant_id = sevenboard_tenant_or_null()
                          AND user_id = $1 AND status = 'pending' AND expires_at > now()) AS pending",
    )
    .bind(request.user_id)
    .fetch_one(&mut *tx)
    .await?
    .try_get("pending"))?;
    if pending {
        return Err(CommerceError::Conflict("pending_order_exists"));
    }

    let plan = lock_plan(&mut tx, request.plan_id).await?;
    let is_reset = request.period == "reset_traffic";
    let current_plan = user
        .try_get::<Option<Uuid>, _>("current_plan_id")
        .ok()
        .flatten();
    let renewing = current_plan == Some(request.plan_id);
    if !plan.try_get::<bool, _>("is_active").unwrap_or(false) {
        return Err(CommerceError::Conflict("plan_inactive"));
    }
    if !is_reset {
        let flag = if renewing { "renew" } else { "sell" };
        if !plan.try_get::<bool, _>(flag).unwrap_or(false) {
            return Err(CommerceError::Conflict(if renewing {
                "plan_renew_disabled"
            } else {
                "plan_sell_disabled"
            }));
        }
        if !plan.try_get::<bool, _>("is_visible").unwrap_or(false) {
            return Err(CommerceError::Conflict("plan_not_visible"));
        }
    } else {
        if current_plan.is_none() {
            return Err(CommerceError::Conflict("reset_plan_unavailable"));
        }
        if !renewing {
            return Err(CommerceError::Conflict("reset_plan_mismatch"));
        }
        let method = plan
            .try_get::<Option<i16>, _>("reset_traffic_method")
            .ok()
            .flatten()
            .unwrap_or_default();
        if method == 0 {
            return Err(CommerceError::Conflict("reset_traffic_unavailable"));
        }
    }
    if !is_reset {
        capacity_available(
            &mut tx,
            request.plan_id,
            request.user_id,
            plan.try_get::<Option<i32>, _>("capacity_limit")
                .ok()
                .flatten(),
        )
        .await?;
    }

    let list_price = checked_money(db(db_query(
        "SELECT amount_minor FROM plan_prices
         WHERE tenant_id = sevenboard_tenant_or_null() AND plan_id = $1 AND period = $2",
    )
    .bind(request.plan_id)
    .bind(&request.period)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(CommerceError::Conflict("period_price_unavailable"))?
    .try_get::<i64, _>("amount_minor"))?)?;

    let mut coupon_discount = 0_i64;
    let mut coupon_row = None;
    if let Some(code) = request
        .coupon_code
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let coupon = lock_coupon(&mut tx, code).await?;
        coupon_discount = discount_for_coupon(
            db(coupon.try_get::<String, _>("kind"))?.as_str(),
            db(coupon.try_get::<i64, _>("value"))?,
            list_price,
        )?;
        coupon_row = Some(coupon);
    }
    let after_coupon = list_price - coupon_discount;
    let user_discount_percent = i64::from(
        user.try_get::<Option<i16>, _>("discount_percent")
            .ok()
            .flatten()
            .unwrap_or_default(),
    );
    let user_discount =
        i128_to_money((after_coupon as i128 * user_discount_percent as i128) / 100)?;
    let discount = checked_money(coupon_discount + user_discount)?;
    let net = list_price - discount;

    // Upgrade credit is frozen here; settlement never recomputes it.
    let upgrading = !is_reset && current_plan.is_some() && !renewing;
    let (source_subscription_id, credit_total) = if upgrading {
        let (source_id, credit) = upgrade_credit(
            &mut tx,
            request.user_id,
            current_plan.expect("upgrading implies a current plan"),
        )
        .await?;
        (Some(source_id), credit)
    } else {
        (None, 0)
    };
    let credit_applied = credit_total.min(net);
    let credit_excess = credit_total - credit_applied;
    let payable = net - credit_applied;
    let available_balance = user.try_get::<i64, _>("balance_minor").unwrap_or_default();
    let reserved = payable.min(available_balance).max(0);
    let amount = payable - reserved;

    let order_type: i16 = if is_reset {
        4
    } else if upgrading {
        3
    } else if renewing {
        2
    } else {
        1
    };
    let order_id = Uuid::new_v4();
    let trade_no = format!("7b-{}", Uuid::new_v4().simple());
    let entitlement_snapshot = json!({
        "source": "commerce_v1",
        "previous": {
            "current_plan_id": current_plan,
            "expires_at": user.try_get::<Option<String>, _>("expires_at_text").ok().flatten(),
            "traffic_limit_bytes": user.try_get::<i64, _>("traffic_limit_bytes").unwrap_or_default(),
            "traffic_used_bytes": user.try_get::<i64, _>("traffic_used_bytes").unwrap_or_default(),
            "traffic_up_bytes": user.try_get::<i64, _>("traffic_up_bytes").unwrap_or_default(),
            "traffic_down_bytes": user.try_get::<i64, _>("traffic_down_bytes").unwrap_or_default(),
            "device_limit": user.try_get::<Option<i32>, _>("device_limit").ok().flatten(),
            "speed_limit_bps": user.try_get::<i64, _>("speed_limit_bps").unwrap_or_default()
        },
        "plan": {
            "plan_id": request.plan_id,
            "traffic_limit_bytes": plan.try_get::<i64, _>("traffic_limit_bytes").unwrap_or_default(),
            "speed_limit_bps": plan.try_get::<i64, _>("speed_limit_bps").unwrap_or_default(),
            "device_limit": plan.try_get::<Option<i32>, _>("device_limit").ok().flatten()
        },
        "grant": {
            "lifetime": request.period == "onetime",
            "months": months_for_period(&request.period)
        }
    });
    let price_snapshot = json!({
        "source": "commerce_v1",
        "period": request.period,
        "list_price_minor": list_price,
        "coupon_discount_minor": coupon_discount,
        "user_discount_minor": user_discount,
        "discount_minor": discount,
        "net_value_minor": net,
        "upgrade_credit_minor": credit_total,
        "upgrade_credit_applied_minor": credit_applied,
        "upgrade_credit_excess_minor": credit_excess,
        "cash_amount_minor": amount,
        "balance_reserved_minor": reserved,
        "plan_id": request.plan_id,
        "plan_slug": plan.try_get::<String, _>("slug").unwrap_or_default(),
        "plan_name": plan.try_get::<String, _>("name").unwrap_or_default()
    });
    let coupon_id = coupon_row
        .as_ref()
        .and_then(|row| row.try_get::<Uuid, _>("id").ok());
    db_query(
        "INSERT INTO orders
            (id, user_id, plan_id, trade_no, amount_minor, status, payment_method,
             period, order_type, list_price_minor, discount_minor, balance_reserved_minor,
             surplus_credit_minor, coupon_id, price_snapshot, entitlement_snapshot,
             idempotency_key, request_sha256, source_subscription_id, expires_at)
         VALUES ($1, $2, $3, $4, $5, 'pending', NULL, $6, $7, $8, $9, $10, $11, $12, $13, $14,
                 $15, $16, $17, now() + interval '30 minutes')",
    )
    .bind(order_id)
    .bind(request.user_id)
    .bind(request.plan_id)
    .bind(&trade_no)
    .bind(amount)
    .bind(&request.period)
    .bind(order_type)
    .bind(list_price)
    .bind(discount)
    .bind(reserved)
    .bind(credit_total)
    .bind(coupon_id)
    .bind(price_snapshot)
    .bind(entitlement_snapshot)
    .bind(&request.idempotency_key)
    .bind(hash)
    .bind(source_subscription_id)
    .execute(&mut *tx)
    .await?;
    reserve_balance(&mut tx, request.user_id, order_id, reserved).await?;
    if let Some(coupon) = coupon_row.as_ref() {
        reserve_coupon(
            &mut tx,
            coupon,
            request.user_id,
            order_id,
            request.plan_id,
            &request.period,
        )
        .await?;
    }
    audit(
        &mut tx,
        None,
        "order.create",
        order_id,
        json!({"trade_no":trade_no,"period":request.period,"amount_minor":amount}),
    )
    .await?;
    let row = select_order(&mut tx, order_id).await?;
    let value = order_value(&row)?;
    tx.commit().await?;
    Ok(value)
}

/// Admin-assigned order (upstream `OrderController::assign`).
#[derive(Debug, Clone)]
pub(crate) struct AssignOrder {
    pub(crate) actor_admin_id: i64,
    pub(crate) user_id: Uuid,
    pub(crate) plan_id: Uuid,
    pub(crate) period: String,
    pub(crate) total_amount_minor: i64,
}

/// Creates a pending order on behalf of a user at an admin-entered price.
///
/// Like upstream it skips sell/visibility/capacity checks and coupon/balance
/// handling, but refuses while the user has a live pending order, freezes the
/// admin price and entitlement into the same `commerce_v1` snapshots that
/// settlement replays, and writes an `order.assign` audit row. Upstream
/// computes no upgrade credit for assigned orders, so none is frozen here.
pub(crate) async fn assign_order(
    pool: &PgPool,
    request: AssignOrder,
) -> Result<Value, CommerceError> {
    if !valid_period(&request.period) {
        return Err(CommerceError::Invalid("period_invalid"));
    }
    let amount = checked_money(request.total_amount_minor)?;
    let mut tx = pool.begin().await?;
    let user = lock_user(&mut tx, request.user_id).await?;
    if user.try_get::<i16, _>("status").unwrap_or_default() <= 0 {
        return Err(CommerceError::Conflict("user_inactive"));
    }
    release_expired_for_user(&mut tx, request.user_id).await?;
    let pending: bool = db(db_query(
        "SELECT EXISTS(SELECT 1 FROM orders
                        WHERE tenant_id = sevenboard_tenant_or_null()
                          AND user_id = $1 AND status = 'pending' AND expires_at > now()) AS pending",
    )
    .bind(request.user_id)
    .fetch_one(&mut *tx)
    .await?
    .try_get("pending"))?;
    if pending {
        return Err(CommerceError::Conflict("pending_order_exists"));
    }
    let plan = lock_plan(&mut tx, request.plan_id).await?;
    let current_plan = user
        .try_get::<Option<Uuid>, _>("current_plan_id")
        .ok()
        .flatten();
    let active: bool = db(db_query(
        "SELECT COALESCE(expires_at > now(), false) AS active FROM users
         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(request.user_id)
    .fetch_one(&mut *tx)
    .await?
    .try_get("active"))?;
    let is_reset = request.period == "reset_traffic";
    // Upstream order: reset > upgrade (other plan) > renewal (same, unexpired) > new.
    let order_type: i16 = if is_reset {
        4
    } else if current_plan.is_some() && current_plan != Some(request.plan_id) {
        3
    } else if active && current_plan == Some(request.plan_id) {
        2
    } else {
        1
    };
    if is_reset && current_plan != Some(request.plan_id) {
        // Settlement can only reset traffic on the user's current plan.
        return Err(CommerceError::Conflict("reset_plan_mismatch"));
    }
    let order_id = Uuid::new_v4();
    let trade_no = format!("7b-{}", Uuid::new_v4().simple());
    let entitlement_snapshot = json!({
        "source": "commerce_v1",
        "origin": "admin_assign",
        "previous": {
            "current_plan_id": current_plan,
            "expires_at": user.try_get::<Option<String>, _>("expires_at_text").ok().flatten(),
            "traffic_limit_bytes": user.try_get::<i64, _>("traffic_limit_bytes").unwrap_or_default(),
            "traffic_used_bytes": user.try_get::<i64, _>("traffic_used_bytes").unwrap_or_default(),
            "traffic_up_bytes": user.try_get::<i64, _>("traffic_up_bytes").unwrap_or_default(),
            "traffic_down_bytes": user.try_get::<i64, _>("traffic_down_bytes").unwrap_or_default(),
            "device_limit": user.try_get::<Option<i32>, _>("device_limit").ok().flatten(),
            "speed_limit_bps": user.try_get::<i64, _>("speed_limit_bps").unwrap_or_default()
        },
        "plan": {
            "plan_id": request.plan_id,
            "traffic_limit_bytes": plan.try_get::<i64, _>("traffic_limit_bytes").unwrap_or_default(),
            "speed_limit_bps": plan.try_get::<i64, _>("speed_limit_bps").unwrap_or_default(),
            "device_limit": plan.try_get::<Option<i32>, _>("device_limit").ok().flatten()
        },
        "grant": {
            "lifetime": request.period == "onetime",
            "months": months_for_period(&request.period)
        }
    });
    let price_snapshot = json!({
        "source": "commerce_v1",
        "origin": "admin_assign",
        "assigned_by_admin_id": request.actor_admin_id,
        "period": request.period,
        "list_price_minor": amount,
        "coupon_discount_minor": 0,
        "user_discount_minor": 0,
        "discount_minor": 0,
        "net_value_minor": amount,
        "upgrade_credit_minor": 0,
        "upgrade_credit_applied_minor": 0,
        "upgrade_credit_excess_minor": 0,
        "cash_amount_minor": amount,
        "balance_reserved_minor": 0,
        "plan_id": request.plan_id,
        "plan_slug": plan.try_get::<String, _>("slug").unwrap_or_default(),
        "plan_name": plan.try_get::<String, _>("name").unwrap_or_default()
    });
    // Upstream auto-cancels unpaid orders after two hours (check:order).
    db_query(
        "INSERT INTO orders
            (id, user_id, plan_id, trade_no, amount_minor, status, payment_method,
             period, order_type, list_price_minor, discount_minor, balance_reserved_minor,
             surplus_credit_minor, price_snapshot, entitlement_snapshot, expires_at)
         VALUES ($1, $2, $3, $4, $5, 'pending', NULL, $6, $7, $5, 0, 0, 0, $8, $9,
                 now() + interval '2 hours')",
    )
    .bind(order_id)
    .bind(request.user_id)
    .bind(request.plan_id)
    .bind(&trade_no)
    .bind(amount)
    .bind(&request.period)
    .bind(order_type)
    .bind(price_snapshot)
    .bind(entitlement_snapshot)
    .execute(&mut *tx)
    .await?;
    audit(
        &mut tx,
        Some(request.actor_admin_id),
        "order.assign",
        order_id,
        json!({"trade_no":trade_no,"period":request.period,"amount_minor":amount,"order_type":order_type}),
    )
    .await?;
    let row = select_order(&mut tx, order_id).await?;
    let value = order_value(&row)?;
    tx.commit().await?;
    Ok(value)
}

/// Settle a pending order from its frozen snapshot.  Live plan terms, live
/// prices and the current clock-based proration are deliberately not read.
async fn settle_paid(
    tx: &mut Transaction<'_, Postgres>,
    row: &PgRow,
    actor_admin_id: Option<i64>,
    payment_method: Option<&str>,
) -> Result<(), CommerceError> {
    let order_id = db(row.try_get::<Uuid, _>("id"))?;
    let user_id = db(row.try_get::<Uuid, _>("user_id"))?;
    let plan_id = row
        .try_get::<Option<Uuid>, _>("plan_id")
        .ok()
        .flatten()
        .ok_or(CommerceError::Invalid("order_plan_missing"))?;
    let period = db(row.try_get::<String, _>("period"))?;
    let order_type = row.try_get::<i16, _>("order_type").unwrap_or(1);
    let snapshot = db(row.try_get::<Value, _>("entitlement_snapshot"))?;
    let price = db(row.try_get::<Value, _>("price_snapshot"))?;
    if snapshot.get("source").and_then(Value::as_str) != Some("commerce_v1")
        || price.get("source").and_then(Value::as_str) != Some("commerce_v1")
    {
        return Err(CommerceError::LegacyMappingRequired);
    }
    let user = lock_user(tx, user_id).await?;
    if user.try_get::<i16, _>("status").unwrap_or_default() <= 0 {
        return Err(CommerceError::Conflict("user_inactive"));
    }
    let amount = row.try_get::<i64, _>("amount_minor").unwrap_or_default();
    let payment_method = payment_method.unwrap_or(if amount == 0 { "free" } else { "manual" });
    if payment_method != "manual" && payment_method != "free" {
        return Err(CommerceError::Invalid("payment_method_invalid"));
    }
    if payment_method == "free" && amount != 0 {
        return Err(CommerceError::Invalid("payment_method_invalid"));
    }

    if period == "reset_traffic" {
        if user
            .try_get::<Option<Uuid>, _>("current_plan_id")
            .ok()
            .flatten()
            != Some(plan_id)
        {
            return Err(CommerceError::Conflict("reset_plan_mismatch"));
        }
        let previous = user
            .try_get::<i64, _>("traffic_used_bytes")
            .unwrap_or_default();
        db_query(
            "INSERT INTO traffic_reset_logs (user_id, order_id, previous_used_bytes, source)
             VALUES ($1, $2, $3, 'order')",
        )
        .bind(user_id)
        .bind(order_id)
        .bind(previous)
        .execute(&mut **tx)
        .await?;
        db_query(
            "UPDATE users SET traffic_used_bytes = 0, traffic_up_bytes = 0, traffic_down_bytes = 0,
                    updated_at = now()
             WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
        )
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    } else {
        // `onetime` is a lifetime grant and is resolved before any month lookup.
        let lifetime = period == "onetime";
        let months = if lifetime {
            None
        } else {
            Some(months_for_period(&period).ok_or(CommerceError::Invalid("period_invalid"))?)
        };
        let plan = snapshot.get("plan").cloned().unwrap_or_else(|| json!({}));
        let traffic_limit = plan
            .get("traffic_limit_bytes")
            .and_then(Value::as_i64)
            .ok_or(CommerceError::Invalid("snapshot_incomplete"))?;
        let speed_limit = plan
            .get("speed_limit_bps")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        let device_limit = plan
            .get("device_limit")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());

        let source_id = row
            .try_get::<Option<Uuid>, _>("source_subscription_id")
            .ok()
            .flatten();
        if let Some(source_id) = source_id {
            let source = db_query(
                "SELECT s.id, s.order_id, s.status, o.status AS source_order_status,
                        o.credited_by, (o.refunded_at IS NOT NULL) AS refunded
                 FROM subscriptions s
                 JOIN orders o ON o.id = s.order_id AND o.tenant_id = s.tenant_id
                 WHERE s.id = $1 AND s.tenant_id = sevenboard_tenant_or_null()
                 FOR UPDATE OF s",
            )
            .bind(source_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(CommerceError::LegacyMappingRequired)?;
            if source.try_get::<String, _>("status").unwrap_or_default() != "active"
                || source
                    .try_get::<String, _>("source_order_status")
                    .unwrap_or_default()
                    != "paid"
                || source
                    .try_get::<Option<Uuid>, _>("credited_by")
                    .ok()
                    .flatten()
                    .is_some()
                || source.try_get::<bool, _>("refunded").unwrap_or(true)
            {
                return Err(CommerceError::Conflict("source_subscription_unavailable"));
            }
            let source_order_id = db(source.try_get::<Uuid, _>("order_id"))?;
            db_query(
                "UPDATE subscriptions SET status = 'cancelled', updated_at = now()
                 WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
            )
            .bind(source_id)
            .execute(&mut **tx)
            .await?;
            db_query(
                "UPDATE orders SET credited_by = $1, updated_at = now()
                 WHERE id = $2 AND tenant_id = sevenboard_tenant_or_null()",
            )
            .bind(order_id)
            .bind(source_order_id)
            .execute(&mut **tx)
            .await?;
            // Credit beyond the new order's price goes to the wallet, using the
            // amount frozen at creation.
            let excess = price
                .get("upgrade_credit_excess_minor")
                .and_then(Value::as_i64)
                .unwrap_or_default();
            wallet_credit(
                tx,
                user_id,
                order_id,
                checked_money(excess)?,
                "upgrade_credit",
                &format!("order:{order_id}:upgrade-credit"),
            )
            .await?;
        }

        let starts_expr = if order_type == 2 {
            "GREATEST(now(), COALESCE(u.expires_at, now()))"
        } else {
            "now()"
        };
        let sub_id = Uuid::new_v4();
        db_query(&format!(
            "INSERT INTO subscriptions
                (id, user_id, plan_id, status, starts_at, ends_at, lifetime,
                 traffic_limit_bytes, metadata, order_id)
             SELECT $1, u.id, $2, 'active', {starts_expr},
                    CASE WHEN $3::boolean THEN NULL
                         ELSE {starts_expr} + make_interval(months => $4::int) END,
                    $3::boolean, $5::bigint,
                    jsonb_build_object('source','commerce_v1','trade_no',$6::text),
                    $7
             FROM users u WHERE u.id = $8 AND u.tenant_id = sevenboard_tenant_or_null()"
        ))
        .bind(sub_id)
        .bind(plan_id)
        .bind(lifetime)
        .bind(months)
        .bind(traffic_limit)
        .bind(db(row.try_get::<String, _>("trade_no"))?)
        .bind(order_id)
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
        db_query(
            "UPDATE users SET current_plan_id = $1,
                    expires_at = (SELECT ends_at FROM subscriptions
                                  WHERE id = $2 AND tenant_id = sevenboard_tenant_or_null()),
                    traffic_limit_bytes = $4, device_limit = $5, speed_limit_bps = $6,
                    updated_at = now()
             WHERE id = $3 AND tenant_id = sevenboard_tenant_or_null()",
        )
        .bind(plan_id)
        .bind(sub_id)
        .bind(user_id)
        .bind(traffic_limit)
        .bind(device_limit)
        .bind(speed_limit)
        .execute(&mut **tx)
        .await?;
    }
    db_query(
        "UPDATE coupon_redemptions SET state = 'consumed'
         WHERE tenant_id = sevenboard_tenant_or_null() AND order_id = $1 AND state = 'reserved'",
    )
    .bind(order_id)
    .execute(&mut **tx)
    .await?;
    let paid = db_query(
        "UPDATE orders SET status = 'paid', payment_method = $1, paid_at = now(),
                settled_at = now(), updated_at = now()
         WHERE id = $2 AND tenant_id = sevenboard_tenant_or_null() AND status = 'pending'",
    )
    .bind(payment_method)
    .bind(order_id)
    .execute(&mut **tx)
    .await?;
    if paid.rows_affected() != 1 {
        return Err(CommerceError::Conflict("order_state_not_actionable"));
    }
    super::xboard_invite::record_order_commission(tx, order_id, user_id, amount).await?;
    audit(
        tx,
        actor_admin_id,
        "order.paid",
        order_id,
        json!({"payment_method":payment_method}),
    )
    .await
}

async fn refund_paid(
    tx: &mut Transaction<'_, Postgres>,
    row: &PgRow,
    owner: Uuid,
    actor_admin_id: Option<i64>,
    refund_minor: Option<i64>,
    idempotency_key: Option<&str>,
) -> Result<(), CommerceError> {
    let order_id = db(row.try_get::<Uuid, _>("id"))?;
    let key = idempotency_key
        .filter(|value| valid_key(value))
        .ok_or(CommerceError::Invalid("refund_idempotency_key_invalid"))?;
    let requested =
        checked_money(refund_minor.ok_or(CommerceError::Invalid("refund_amount_required"))?)?;
    let amount = db(row.try_get::<i64, _>("amount_minor"))?;
    let reserved = db(row.try_get::<i64, _>("balance_reserved_minor"))?;
    if requested > amount || (requested == 0 && amount > 0) {
        return Err(CommerceError::Conflict("refund_amount_exceeds_cash"));
    }
    if row.try_get::<i16, _>("order_type").unwrap_or(1) == 3
        || row.try_get::<String, _>("period").unwrap_or_default() == "reset_traffic"
    {
        return Err(CommerceError::Conflict("refund_unsupported_order"));
    }
    let sub_id = row
        .try_get::<Option<Uuid>, _>("subscription_id")
        .ok()
        .flatten()
        .ok_or(CommerceError::Conflict("refund_entitlement_missing"))?;
    let sub = db_query(
        "SELECT id, status
         FROM subscriptions
         WHERE id = $1 AND order_id = $2 AND tenant_id = sevenboard_tenant_or_null() FOR UPDATE",
    )
    .bind(sub_id)
    .bind(order_id)
    .fetch_one(&mut **tx)
    .await?;
    if sub.try_get::<String, _>("status").unwrap_or_default() != "active" {
        return Err(CommerceError::Conflict("refund_entitlement_consumed"));
    }
    // A later paid entitlement builds on this one and would be orphaned.
    let later: i64 = db(db_query(
        "SELECT COUNT(*)::bigint AS count FROM subscriptions
         WHERE tenant_id = sevenboard_tenant_or_null() AND user_id = $1 AND id <> $2
           AND created_at >= (SELECT created_at FROM subscriptions
                              WHERE id = $2 AND tenant_id = sevenboard_tenant_or_null())
           AND status IN ('active','pending')",
    )
    .bind(owner)
    .bind(sub_id)
    .fetch_one(&mut **tx)
    .await?
    .try_get("count"))?;
    if later > 0 {
        return Err(CommerceError::Conflict("refund_later_entitlement_exists"));
    }
    let snapshot = db(row.try_get::<Value, _>("entitlement_snapshot"))?;
    let previous = snapshot
        .get("previous")
        .cloned()
        .unwrap_or_else(|| json!({}));
    // Any traffic burned since the order was created counts as consumption.
    let used_now: i64 = db(db_query(
        "SELECT traffic_used_bytes FROM users WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(owner)
    .fetch_one(&mut **tx)
    .await?
    .try_get("traffic_used_bytes"))?;
    let used_before = previous
        .get("traffic_used_bytes")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    if used_now > used_before {
        return Err(CommerceError::Conflict("refund_entitlement_consumed"));
    }
    db_query(
        "UPDATE subscriptions SET status = 'cancelled', updated_at = now()
         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(sub_id)
    .execute(&mut **tx)
    .await?;
    db_query(
        "UPDATE users SET current_plan_id = $1, expires_at = NULLIF($2::text, '')::timestamptz,
                traffic_limit_bytes = $3, device_limit = $4, speed_limit_bps = $5,
                updated_at = now()
         WHERE id = $6 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(
        previous
            .get("current_plan_id")
            .and_then(Value::as_str)
            .and_then(|v| Uuid::parse_str(v).ok()),
    )
    .bind(previous.get("expires_at").and_then(Value::as_str))
    .bind(
        previous
            .get("traffic_limit_bytes")
            .and_then(Value::as_i64)
            .unwrap_or_default(),
    )
    .bind(
        previous
            .get("device_limit")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok()),
    )
    .bind(
        previous
            .get("speed_limit_bps")
            .and_then(Value::as_i64)
            .unwrap_or_default(),
    )
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    super::xboard_invite::void_unpaid_commission(tx, order_id).await?;
    // The wallet-funded part of the price goes back to the balance.
    wallet_credit(
        tx,
        owner,
        order_id,
        reserved,
        "order_refund_balance",
        &format!("order:{order_id}:refund-balance"),
    )
    .await?;
    db_query(
        "UPDATE orders SET status = 'refunded', refund_minor = $1, refund_idempotency_key = $2,
                refunded_at = now(), updated_at = now()
         WHERE id = $3 AND tenant_id = sevenboard_tenant_or_null() AND status = 'paid'",
    )
    .bind(requested)
    .bind(key)
    .bind(order_id)
    .execute(&mut **tx)
    .await?;
    audit(
        tx,
        actor_admin_id,
        "order.refund",
        order_id,
        json!({"refund_minor":requested,"balance_returned_minor":reserved}),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
#[derive(Debug, Clone, Copy)]
pub(crate) enum GatewaySettlement {
    Settled,
    AlreadySettled,
    ManualReview,
}

/// Gateway confirmation shares the same user/order locks and settle_paid implementation.
/// Caller owns the transaction so attempt receipt and audit cannot commit separately.
pub(crate) async fn lock_gateway_order(
    tx: &mut Transaction<'_, Postgres>,
    trade_no: &str,
) -> Result<PgRow, CommerceError> {
    let located = db_query(
        "SELECT id,user_id FROM orders WHERE trade_no=$1 AND tenant_id=sevenboard_tenant_or_null()",
    )
    .bind(trade_no)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(CommerceError::NotFound("order_not_found"))?;
    lock_user(tx, located.try_get("user_id")?).await?;
    select_order(tx, located.try_get("id")?).await
}

pub(crate) async fn settle_gateway_order(
    tx: &mut Transaction<'_, Postgres>,
    order: &PgRow,
    actor: Option<i64>,
) -> Result<GatewaySettlement, CommerceError> {
    match order.try_get::<String, _>("status")?.as_str() {
        "paid" => Ok(GatewaySettlement::AlreadySettled),
        "cancelled" => Ok(GatewaySettlement::ManualReview),
        "pending" => {
            if order.try_get::<bool, _>("expired")? {
                // Preserve existing expiry semantics, but do not lose the confirmed receipt.
                release_one_reservation(tx, order.try_get("user_id")?, order, actor).await?;
                Ok(GatewaySettlement::ManualReview)
            } else {
                settle_paid(tx, order, actor, Some("manual")).await?;
                Ok(GatewaySettlement::Settled)
            }
        }
        _ => Err(CommerceError::Conflict("order_state_not_actionable")),
    }
}

pub(crate) async fn act_order(
    pool: &PgPool,
    trade_no: &str,
    user_id: Option<Uuid>,
    action: &str,
    actor_admin_id: Option<i64>,
    payment_method: Option<&str>,
    refund_minor: Option<i64>,
    idempotency_key: Option<&str>,
) -> Result<Value, CommerceError> {
    if trade_no.is_empty() || !matches!(action, "paid" | "cancel" | "refund") {
        return Err(CommerceError::Invalid("order_action_invalid"));
    }
    let mut tx = pool.begin().await?;
    let located = db_query(
        "SELECT id, user_id FROM orders
         WHERE trade_no = $1 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(trade_no)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(CommerceError::NotFound("order_not_found"))?;
    let order_id = db(located.try_get::<Uuid, _>("id"))?;
    let owner = db(located.try_get::<Uuid, _>("user_id"))?;
    if user_id.is_some_and(|id| id != owner) {
        return Err(CommerceError::NotFound("order_not_found"));
    }
    // The user row is the serialisation point for every action on its orders.
    let _user = lock_user(&mut tx, owner).await?;
    let row = select_order(&mut tx, order_id).await?;
    let status = row.try_get::<String, _>("status").unwrap_or_default();
    match action {
        "cancel" => {
            if status == "cancelled" {
                tx.commit().await?;
                return order_value(&row);
            }
            if status != "pending" {
                return Err(CommerceError::Conflict("order_state_not_actionable"));
            }
            release_one_reservation(&mut tx, owner, &row, actor_admin_id).await?;
        }
        "paid" => {
            if status == "paid" {
                tx.commit().await?;
                return order_value(&row);
            }
            if status != "pending" {
                return Err(CommerceError::Conflict("order_state_not_actionable"));
            }
            if row.try_get::<bool, _>("expired").unwrap_or(true) {
                release_one_reservation(&mut tx, owner, &row, actor_admin_id).await?;
                tx.commit().await?;
                return Err(CommerceError::Conflict("order_expired"));
            }
            settle_paid(&mut tx, &row, actor_admin_id, payment_method).await?;
        }
        _ => {
            if status == "refunded" {
                let old_key = row
                    .try_get::<Option<String>, _>("refund_idempotency_key")
                    .ok()
                    .flatten();
                let old_amount = row.try_get::<i64, _>("refund_minor").unwrap_or_default();
                if old_key.as_deref() == idempotency_key
                    && refund_minor.unwrap_or(old_amount) == old_amount
                {
                    tx.commit().await?;
                    return order_value(&row);
                }
                return Err(CommerceError::Conflict("refund_already_processed"));
            }
            if status != "paid" {
                return Err(CommerceError::Conflict("order_not_refundable"));
            }
            refund_paid(
                &mut tx,
                &row,
                owner,
                actor_admin_id,
                refund_minor,
                idempotency_key,
            )
            .await?;
        }
    }
    let result = select_order(&mut tx, order_id).await?;
    let value = order_value(&result)?;
    tx.commit().await?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_and_months_are_closed() {
        assert!(PERIODS.iter().all(|period| valid_period(period)));
        assert_eq!(months_for_period("monthly"), Some(1));
        assert_eq!(months_for_period("three_yearly"), Some(36));
        assert_eq!(months_for_period("reset_traffic"), None);
        assert_eq!(months_for_period("onetime"), None);
    }

    #[test]
    fn discounts_are_bounded_and_integer() {
        assert_eq!(discount_for_coupon("fixed", 25, 100).unwrap(), 25);
        assert_eq!(discount_for_coupon("percent", 33, 100).unwrap(), 33);
        assert_eq!(
            discount_for_coupon("percent", 101, 100).unwrap_err().code(),
            "coupon_value_invalid"
        );
        // A fixed coupon larger than the price is clamped to the price, never an error.
        assert_eq!(
            discount_for_coupon("fixed", MAX_AMOUNT_MINOR + 1, MAX_AMOUNT_MINOR).unwrap(),
            MAX_AMOUNT_MINOR
        );
        assert!(discount_for_coupon("fixed", -1, 100).is_err());
    }

    #[test]
    fn remaining_share_is_clamped() {
        assert_eq!(remaining_ppm(500, 1000), 500_000);
        assert_eq!(remaining_ppm(5000, 1000), 1_000_000);
        assert_eq!(remaining_ppm(-5, 1000), 0);
        assert_eq!(remaining_ppm(5, 0), 0);
    }

    #[test]
    fn request_hash_changes_with_payload() {
        let base = CreateOrder {
            user_id: Uuid::nil(),
            plan_id: Uuid::nil(),
            period: "monthly".into(),
            coupon_code: None,
            idempotency_key: "a".into(),
        };
        let mut changed = base.clone();
        changed.period = "yearly".into();
        assert_ne!(request_hash(&base), request_hash(&changed));
    }
}
