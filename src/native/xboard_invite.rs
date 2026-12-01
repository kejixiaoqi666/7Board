//! Invite codes, commission accrual/payout and commission-to-balance transfer.
//!
//! Commission lifecycle on `orders.commission_status`: 0 accrued at payment, 1 confirmed
//! (auto after three days when `invite.auto_check` is on), 2 paid out, 3 voided by a refund
//! before payout. `commission_logs` is unique per (order, beneficiary) and every wallet entry
//! carries an idempotency key, so a payout can neither repeat nor split.
//!
//! Settings come from `tenant_settings` (`invite.commission` default 10, `invite.gen_limit` 5,
//! `invite.commission_first_time` 1, `invite.auto_check` 1, `invite.distribution_enable` 0 with
//! `invite.distribution_l1..l3`, `invite.withdraw_close` 0). Amounts are integer minor units and
//! percentages round down.
use super::*;
use axum::body::Bytes;
use sqlx_core::{row::Row, transaction::Transaction};
use sqlx_postgres::Postgres;

use super::commerce::CommerceError;

const PAYOUT_LEVELS: usize = 3;
const SWEEP_BATCH: i64 = 100;

fn db_down() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

fn setting_number(value: Option<Value>, default: i64) -> i64 {
    match value {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(default),
        Some(Value::Bool(flag)) => i64::from(flag),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(default),
        _ => default,
    }
}

async fn setting_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    key: &str,
    default: i64,
) -> Result<i64, CommerceError> {
    let row = db_query("SELECT value FROM tenant_settings WHERE key = $1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(format!("invite.{key}"))
        .fetch_optional(&mut **tx)
        .await?;
    Ok(setting_number(
        row.and_then(|row| row.try_get::<Value, _>("value").ok()),
        default,
    ))
}

async fn setting_in_pool(pool: &PgPool, key: &str, default: i64) -> Result<i64, sqlx_core::Error> {
    let row = db_query("SELECT value FROM tenant_settings WHERE key = $1 AND tenant_id=sevenboard_tenant_or_null()")
        .bind(format!("invite.{key}"))
        .fetch_optional(pool)
        .await?;
    Ok(setting_number(
        row.and_then(|row| row.try_get::<Value, _>("value").ok()),
        default,
    ))
}

/// Looks up an open invite code during registration and returns the inviting user.
pub(crate) async fn resolve_invite_code(
    pool: &PgPool,
    code: &str,
) -> Result<Option<Uuid>, sqlx_core::Error> {
    let row = db_query(
        "SELECT user_id FROM invite_codes
         WHERE code = $1 AND status = 0 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(code)
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|row| row.try_get::<Uuid, _>("user_id").ok()))
}

// 注册事务内读取never_expire，不另开池连接或分离消耗事务。
pub(crate) async fn invite_never_expire_in_tx(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<bool, CommerceError> {
    Ok(setting_in_tx(tx, "never_expire", 0).await? != 0)
}

pub(crate) async fn invite_force_enabled(pool: &PgPool) -> Result<bool, sqlx_core::Error> {
    Ok(setting_in_pool(pool, "force", 0).await? != 0)
}

async fn current_user(headers: &HeaderMap, pool: &PgPool) -> Result<Uuid, Response> {
    require_user(headers, pool).await.map_err(|response| {
        if response.status() == StatusCode::SERVICE_UNAVAILABLE {
            db_down()
        } else {
            passport_fail(StatusCode::FORBIDDEN, "未登录或登陆已过期")
        }
    })
}

fn new_code() -> String {
    Uuid::new_v4().simple().to_string()[..8].to_owned()
}

/// `GET /api/v1/user/invite/save`
pub(crate) async fn xboard_invite_save(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let limit = match setting_in_pool(pool, "gen_limit", 5).await {
        Ok(value) => value.max(0),
        Err(_) => return db_down(),
    };
    let Ok(mut tx) = pool.begin().await else {
        return db_down();
    };
    // Serialising on the user row keeps concurrent saves from exceeding the limit.
    if db_query(
        "SELECT id FROM users WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .ok()
    .flatten()
    .is_none()
    {
        return db_down();
    }
    let open: i64 = match db_query(
        "SELECT COUNT(*)::bigint AS n FROM invite_codes
         WHERE user_id = $1 AND status = 0 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .and_then(|row| row.try_get("n"))
    {
        Ok(value) => value,
        Err(_) => return db_down(),
    };
    if open >= limit {
        return passport_fail(StatusCode::BAD_REQUEST, "已达到创建数量上限");
    }
    for _ in 0..4 {
        let inserted = db_query(
            "INSERT INTO invite_codes (user_id, code) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(new_code())
        .execute(&mut *tx)
        .await;
        match inserted {
            Ok(done) if done.rows_affected() == 1 => {
                return if tx.commit().await.is_ok() {
                    passport_ok(json!(true))
                } else {
                    db_down()
                };
            }
            Ok(_) => continue,
            Err(_) => return db_down(),
        }
    }
    db_down()
}

/// `GET /api/v1/user/invite/fetch`
pub(crate) async fn xboard_invite_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let result = async {
        let default_rate = setting_in_pool(pool, "commission", 10).await?;
        let distribution = setting_in_pool(pool, "distribution_enable", 0).await? != 0;
        let level_one = setting_in_pool(pool, "distribution_l1", 0).await?;
        let user = db_query(
            "SELECT compat_user_id, commission_balance_minor, commission_rate,
                    (SELECT COUNT(*)::bigint FROM users i
                      WHERE i.invite_user_id = users.id AND i.tenant_id = sevenboard_tenant_or_null()) AS invitees,
                    COALESCE((SELECT SUM(get_amount_minor)::bigint FROM commission_logs c
                      WHERE c.invite_user_id = users.id AND c.tenant_id = sevenboard_tenant_or_null()), 0) AS earned,
                    COALESCE((SELECT SUM(commission_balance_minor)::bigint FROM orders o
                      WHERE o.invite_user_id = users.id AND o.status = 'paid' AND o.commission_status = 0
                        AND o.tenant_id = sevenboard_tenant_or_null()), 0) AS unconfirmed
             FROM users WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()",
        )
        .bind(user_id)
        .fetch_one(pool)
        .await?;
        let codes = db_query(
            "SELECT code, pv, status, EXTRACT(EPOCH FROM created_at)::bigint AS created_at,
                    EXTRACT(EPOCH FROM updated_at)::bigint AS updated_at
             FROM invite_codes WHERE user_id = $1 AND status = 0
               AND tenant_id = sevenboard_tenant_or_null() ORDER BY created_at DESC",
        )
        .bind(user_id)
        .fetch_all(pool)
        .await?;
        Ok::<_, sqlx_core::Error>((default_rate, distribution, level_one, user, codes))
    }
    .await;
    let Ok((default_rate, distribution, level_one, user, codes)) = result else {
        return db_down();
    };
    let compat_user_id = user
        .try_get::<Option<i64>, _>("compat_user_id")
        .ok()
        .flatten();
    let rate = user
        .try_get::<Option<i16>, _>("commission_rate")
        .ok()
        .flatten()
        .filter(|rate| *rate > 0)
        .map_or(default_rate, i64::from);
    let mut unconfirmed = user.try_get::<i64, _>("unconfirmed").unwrap_or_default();
    if distribution {
        unconfirmed = unconfirmed.saturating_mul(level_one.clamp(0, 100)) / 100;
    }
    let codes: Vec<Value> = codes
        .iter()
        .map(|row| {
            json!({
                "user_id": compat_user_id,
                "code": row.try_get::<String, _>("code").unwrap_or_default(),
                "pv": row.try_get::<i32, _>("pv").unwrap_or_default(),
                "status": row.try_get::<i16, _>("status").unwrap_or_default(),
                "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
                "updated_at": row.try_get::<i64, _>("updated_at").unwrap_or_default(),
            })
        })
        .collect();
    passport_ok(json!({
        "codes": codes,
        "stat": [
            user.try_get::<i64, _>("invitees").unwrap_or_default(),
            user.try_get::<i64, _>("earned").unwrap_or_default(),
            unconfirmed,
            rate,
            user.try_get::<i64, _>("commission_balance_minor").unwrap_or_default(),
        ],
    }))
}

#[derive(Deserialize, Default)]
pub(crate) struct InviteDetailsQuery {
    current: Option<i64>,
    page_size: Option<i64>,
}

/// `GET /api/v1/user/invite/details`: upstream returns the envelope-less `{data,total}` shape.
pub(crate) async fn xboard_invite_details(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<InviteDetailsQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let current = query.current.filter(|value| *value >= 1).unwrap_or(1);
    let page_size = query
        .page_size
        .filter(|value| *value >= 10)
        .unwrap_or(10)
        .min(100);
    let rows = db_query(
        "SELECT id, order_amount_minor, trade_no, get_amount_minor,
                EXTRACT(EPOCH FROM created_at)::bigint AS created_at,
                COUNT(*) OVER ()::bigint AS total
         FROM commission_logs
         WHERE invite_user_id = $1 AND tenant_id = sevenboard_tenant_or_null()
         ORDER BY created_at DESC, id DESC LIMIT $2 OFFSET $3",
    )
    .bind(user_id)
    .bind(page_size)
    .bind((current - 1).saturating_mul(page_size))
    .fetch_all(pool)
    .await;
    let Ok(rows) = rows else {
        return db_down();
    };
    let total = match rows.first() {
        Some(row) => row.try_get::<i64, _>("total").unwrap_or_default(),
        None => db_query(
            "SELECT COUNT(*)::bigint AS n FROM commission_logs
             WHERE invite_user_id = $1 AND tenant_id = sevenboard_tenant_or_null()",
        )
        .bind(user_id)
        .fetch_one(pool)
        .await
        .ok()
        .and_then(|row| row.try_get::<i64, _>("n").ok())
        .unwrap_or_default(),
    };
    let data: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.try_get::<i64, _>("id").unwrap_or_default(),
                "order_amount": row.try_get::<i64, _>("order_amount_minor").unwrap_or_default(),
                "trade_no": row.try_get::<String, _>("trade_no").unwrap_or_default(),
                "get_amount": row.try_get::<i64, _>("get_amount_minor").unwrap_or_default(),
                "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
            })
        })
        .collect();
    json_response(StatusCode::OK, json!({"data": data, "total": total}))
}

/// `POST /api/v1/user/transfer`: moves commission into the spendable balance.
pub(crate) async fn xboard_user_transfer(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let Some(amount) = field(&map, "transfer_amount")
        .parse::<i64>()
        .ok()
        .filter(|value| *value > 0)
    else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "划转金额有误");
    };
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 120)
        .map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
    match transfer_commission(pool, user_id, amount, &key).await {
        Ok(()) => passport_ok(json!(true)),
        Err(CommerceError::Conflict(_)) => {
            passport_fail(StatusCode::BAD_REQUEST, "推广佣金余额不足")
        }
        Err(CommerceError::NotFound(_)) => passport_fail(StatusCode::BAD_REQUEST, "该用户不存在"),
        Err(_) => db_down(),
    }
}

pub(crate) async fn transfer_commission(
    pool: &PgPool,
    user_id: Uuid,
    amount: i64,
    key: &str,
) -> Result<(), CommerceError> {
    let mut tx = pool.begin().await?;
    let user = db_query(
        "SELECT commission_balance_minor, balance_minor FROM users
         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(CommerceError::NotFound("user_not_found"))?;
    let replayed = db_query(
        "SELECT 1 AS present FROM wallet_entries
         WHERE tenant_id = sevenboard_tenant_or_null() AND user_id = $1
           AND wallet = 'commission' AND idempotency_key = $2",
    )
    .bind(user_id)
    .bind(format!("transfer:{key}"))
    .fetch_optional(&mut *tx)
    .await?;
    if replayed.is_some() {
        return Ok(());
    }
    let commission = user.try_get::<i64, _>("commission_balance_minor")?;
    let balance = user.try_get::<i64, _>("balance_minor")?;
    if amount > commission {
        return Err(CommerceError::Conflict("commission_insufficient"));
    }
    let commission_after = commission - amount;
    let balance_after = balance
        .checked_add(amount)
        .ok_or(CommerceError::Invalid("balance_overflow"))?;
    db_query(
        "UPDATE users SET commission_balance_minor = $1, balance_minor = $2, updated_at = now()
         WHERE id = $3 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(commission_after)
    .bind(balance_after)
    .bind(user_id)
    .execute(&mut *tx)
    .await?;
    for (wallet, delta, after) in [
        ("commission", -amount, commission_after),
        ("balance", amount, balance_after),
    ] {
        db_query(
            "INSERT INTO wallet_entries
                (user_id, wallet, delta_minor, balance_after_minor, reason, idempotency_key)
             VALUES ($1, $2, $3, $4, 'commission_transfer', $5)",
        )
        .bind(user_id)
        .bind(wallet)
        .bind(delta)
        .bind(after)
        .bind(format!("transfer:{key}"))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Called inside the settlement transaction right after an order becomes `paid`.
pub(crate) async fn record_order_commission(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
    buyer_id: Uuid,
    cash_minor: i64,
) -> Result<(), CommerceError> {
    if cash_minor <= 0 {
        return Ok(());
    }
    let inviter = db_query(
        "SELECT i.id, i.commission_type, i.commission_rate
         FROM users u JOIN users i ON i.id = u.invite_user_id AND i.tenant_id = u.tenant_id
         WHERE u.id = $1 AND u.tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(buyer_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(inviter) = inviter else {
        return Ok(());
    };
    let inviter_id = inviter.try_get::<Uuid, _>("id")?;
    let mut kind = inviter.try_get::<i16, _>("commission_type")?;
    if kind == 0 {
        kind = if setting_in_tx(tx, "commission_first_time", 1).await? != 0 {
            2
        } else {
            1
        };
    }
    let eligible = if kind == 1 {
        true
    } else {
        db_query(
            "SELECT 1 AS present FROM orders
             WHERE user_id = $1 AND id <> $2 AND status IN ('paid','refunded')
               AND tenant_id = sevenboard_tenant_or_null() LIMIT 1",
        )
        .bind(buyer_id)
        .bind(order_id)
        .fetch_optional(&mut **tx)
        .await?
        .is_none()
    };
    let default_rate = setting_in_tx(tx, "commission", 10).await?;
    let rate = inviter
        .try_get::<Option<i16>, _>("commission_rate")?
        .filter(|rate| *rate > 0)
        .map_or(default_rate, i64::from)
        .clamp(0, 100);
    let commission = if eligible {
        cash_minor.saturating_mul(rate) / 100
    } else {
        0
    };
    db_query(
        "UPDATE orders SET invite_user_id = $1, commission_balance_minor = $2
         WHERE id = $3 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(inviter_id)
    .bind(commission)
    .bind(order_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Voids commission that has not been paid out yet; payouts already made are kept.
pub(crate) async fn void_unpaid_commission(
    tx: &mut Transaction<'_, Postgres>,
    order_id: Uuid,
) -> Result<(), CommerceError> {
    db_query(
        "UPDATE orders SET commission_status = 3
         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() AND commission_status IN (0, 1)",
    )
    .bind(order_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn credit_commission_level(
    tx: &mut Transaction<'_, Postgres>,
    beneficiary: Uuid,
    order_id: Uuid,
    amount: i64,
    level: usize,
    to_balance: bool,
) -> Result<(), CommerceError> {
    let (column, wallet) = if to_balance {
        ("balance_minor", "balance")
    } else {
        ("commission_balance_minor", "commission")
    };
    let after: i64 = db_query(&format!(
        "UPDATE users SET {column} = {column} + $1, updated_at = now()
         WHERE id = $2 AND tenant_id = sevenboard_tenant_or_null() RETURNING {column} AS after"
    ))
    .bind(amount)
    .bind(beneficiary)
    .fetch_one(&mut **tx)
    .await?
    .try_get("after")?;
    db_query(
        "INSERT INTO wallet_entries
            (user_id, order_id, wallet, delta_minor, balance_after_minor, reason, idempotency_key)
         VALUES ($1, $2, $3, $4, $5, 'commission_payout', $6)",
    )
    .bind(beneficiary)
    .bind(order_id)
    .bind(wallet)
    .bind(amount)
    .bind(after)
    .bind(format!("commission:{order_id}:{level}"))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Pays one confirmed order's commission up the invite chain; returns whether it paid.
pub(crate) async fn pay_order_commission(
    pool: &PgPool,
    order_id: Uuid,
) -> Result<bool, CommerceError> {
    let mut tx = pool.begin().await?;
    let order = db_query(
        "SELECT user_id, invite_user_id, trade_no, amount_minor, commission_balance_minor
         FROM orders
         WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()
           AND status = 'paid' AND commission_status = 1 AND invite_user_id IS NOT NULL
         FOR UPDATE",
    )
    .bind(order_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(order) = order else {
        return Ok(false);
    };
    let buyer = order.try_get::<Uuid, _>("user_id")?;
    let trade_no = order.try_get::<String, _>("trade_no")?;
    let order_amount = order.try_get::<i64, _>("amount_minor")?;
    let accrued = order.try_get::<i64, _>("commission_balance_minor")?;
    let mut beneficiary = order.try_get::<Option<Uuid>, _>("invite_user_id")?;
    let shares: Vec<i64> = if setting_in_tx(&mut tx, "distribution_enable", 0).await? != 0 {
        let mut levels = Vec::new();
        for key in ["distribution_l1", "distribution_l2", "distribution_l3"] {
            levels.push(setting_in_tx(&mut tx, key, 0).await?.clamp(0, 100));
        }
        levels
    } else {
        vec![100]
    };
    let to_balance = setting_in_tx(&mut tx, "withdraw_close", 0).await? != 0;
    let mut paid_total = 0_i64;
    for (index, share) in shares.iter().enumerate().take(PAYOUT_LEVELS) {
        let Some(current) = beneficiary else {
            break;
        };
        let amount = accrued.saturating_mul(*share) / 100;
        let next = db_query(
            "SELECT invite_user_id FROM users
             WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() FOR UPDATE",
        )
        .bind(current)
        .fetch_optional(&mut *tx)
        .await?
        .map(|row| row.try_get::<Option<Uuid>, _>("invite_user_id"))
        .transpose()?
        .flatten();
        if amount > 0 {
            let logged = db_query(
                "INSERT INTO commission_logs
                    (invite_user_id, user_id, order_id, trade_no, level, order_amount_minor, get_amount_minor)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (tenant_id, order_id, invite_user_id) DO NOTHING",
            )
            .bind(current)
            .bind(buyer)
            .bind(order_id)
            .bind(&trade_no)
            .bind(i16::try_from(index + 1).unwrap_or(1))
            .bind(order_amount)
            .bind(amount)
            .execute(&mut *tx)
            .await?;
            if logged.rows_affected() == 1 {
                credit_commission_level(&mut tx, current, order_id, amount, index + 1, to_balance)
                    .await?;
                paid_total += amount;
            }
        }
        beneficiary = next;
    }
    db_query(
        "UPDATE orders SET commission_status = 2, actual_commission_minor = $1
         WHERE id = $2 AND tenant_id = sevenboard_tenant_or_null() AND commission_status = 1",
    )
    .bind(paid_total)
    .bind(order_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Confirms matured commission and pays everything confirmed. Safe to run concurrently and
/// repeatedly: each order is claimed under a row lock and flips to status 2 in one transaction.
/// Returns (confirmed, paid). The nine-task scheduler will call this; nothing schedules it yet.
#[allow(dead_code)]
pub(crate) async fn commission_sweep(pool: &PgPool) -> Result<(u64, u64), CommerceError> {
    let auto_check = setting_in_pool(pool, "auto_check", 1).await? != 0;
    let confirmed = if auto_check {
        db_query(
            "UPDATE orders SET commission_status = 1
             WHERE tenant_id = sevenboard_tenant_or_null() AND commission_status = 0
               AND invite_user_id IS NOT NULL AND status = 'paid'
               AND updated_at <= now() - interval '3 days'",
        )
        .execute(pool)
        .await?
        .rows_affected()
    } else {
        0
    };
    let ids = db_query(
        "SELECT id FROM orders
         WHERE tenant_id = sevenboard_tenant_or_null() AND commission_status = 1
           AND invite_user_id IS NOT NULL AND status = 'paid'
         ORDER BY updated_at LIMIT $1",
    )
    .bind(SWEEP_BATCH)
    .fetch_all(pool)
    .await?;
    let mut paid = 0;
    for row in ids {
        if pay_order_commission(pool, row.try_get::<Uuid, _>("id")?).await? {
            paid += 1;
        }
    }
    Ok((confirmed, paid))
}

// 邀请后台设置对照上游ConfigController invite_*；仅允许公开业务数值，不读写秘密键。
// 有意差异：设置存在tenant_settings invite.*，权限invite.manage或owner；分销比例和<=100。
// 注册提供无效/他租户邀请码即拒绝，即使非强制；一次性码与用户创建同事务并发单胜。
const INVITE_SETTINGS: &[(&str, &str, i64, i64)] = &[
    ("invite_force", "force", 0, 1),
    ("invite_never_expire", "never_expire", 0, 1),
    ("invite_commission", "commission", 10, 100),
    ("invite_gen_limit", "gen_limit", 5, 1000),
    (
        "commission_first_time_enable",
        "commission_first_time",
        1,
        1,
    ),
    ("commission_auto_check_enable", "auto_check", 1, 1),
    ("withdraw_close_enable", "withdraw_close", 0, 1),
    (
        "commission_distribution_enable",
        "distribution_enable",
        0,
        1,
    ),
    ("commission_distribution_l1", "distribution_l1", 0, 100),
    ("commission_distribution_l2", "distribution_l2", 0, 100),
    ("commission_distribution_l3", "distribution_l3", 0, 100),
];
fn validate_invite_settings(
    map: &serde_json::Map<String, Value>,
) -> Result<Vec<(&'static str, i64)>, &'static str> {
    let mut out = Vec::new();
    for (key, value) in map {
        let Some((_, native, _, max)) = INVITE_SETTINGS.iter().find(|(wire, _, _, _)| wire == key)
        else {
            return Err("未知邀请设置");
        };
        let n = value
            .as_i64()
            .or_else(|| value.as_bool().map(i64::from))
            .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
            .filter(|n| *n >= 0 && *n <= *max)
            .ok_or("邀请设置数值无效")?;
        out.push((*native, n));
    }
    Ok(out)
}
pub(crate) async fn read_invite_settings(pool: &PgPool) -> Result<Value, sqlx_core::Error> {
    let mut result = json!({});
    for (wire, native, default, _) in INVITE_SETTINGS {
        result[*wire] = json!(setting_in_pool(pool, native, *default).await?);
    }
    Ok(result)
}
pub(crate) async fn save_invite_settings(
    pool: &PgPool,
    map: &serde_json::Map<String, Value>,
) -> Result<(), CommerceError> {
    let values = validate_invite_settings(map).map_err(CommerceError::Invalid)?;
    let mut tx = pool.begin().await?;
    // 租户行锁保证并发部分更新后的分销总比例仍合法。
    db_query("SELECT id FROM tenants WHERE id=sevenboard_tenant_or_null() FOR UPDATE")
        .fetch_one(&mut *tx)
        .await?;
    let mut shares = Vec::new();
    for key in ["distribution_l1", "distribution_l2", "distribution_l3"] {
        shares.push(
            values
                .iter()
                .find(|(k, _)| *k == key)
                .map_or(setting_in_tx(&mut tx, key, 0).await?, |(_, n)| *n),
        );
    }
    if shares.iter().sum::<i64>() > 100 {
        return Err(CommerceError::Invalid("分销比例合计不能超过100"));
    }
    for (key, n) in values {
        db_query("INSERT INTO tenant_settings(tenant_id,key,value) SELECT sevenboard_tenant_or_null(),$1,$2 WHERE sevenboard_tenant_or_null() IS NOT NULL ON CONFLICT(tenant_id,key) DO UPDATE SET value=EXCLUDED.value,revision=tenant_settings.revision+1,updated_at=now() WHERE tenant_settings.tenant_id=sevenboard_tenant_or_null()").bind(format!("invite.{key}")).bind(json!(n)).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}
pub(crate) async fn xboard_admin_invite_settings(
    State(s): State<AppState>,
    h: HeaderMap,
) -> Response {
    let Some(p) = &s.pool else {
        return db_down();
    };
    if let Err(e) = xboard_admin_access(&h, p, "invite.manage").await {
        return e;
    }
    match read_invite_settings(p).await {
        Ok(v) => passport_ok(v),
        Err(_) => db_down(),
    }
}
pub(crate) async fn xboard_admin_invite_settings_save(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    let Some(p) = &s.pool else {
        return db_down();
    };
    if let Err(e) = xboard_admin_access(&h, p, "invite.manage").await {
        return e;
    }
    let map = parse_body(&h, &b).unwrap_or_default();
    if let Err(m) = validate_invite_settings(&map) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, m);
    }
    match save_invite_settings(p, &map).await {
        Ok(()) => passport_ok(json!(true)),
        Err(CommerceError::Invalid(m)) => passport_fail(StatusCode::UNPROCESSABLE_ENTITY, m),
        Err(_) => db_down(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_settings_validate_public_whitelist_and_ranges() {
        assert!(
            validate_invite_settings(
                json!({"invite_force":true,"invite_commission":100,"invite_gen_limit":0})
                    .as_object()
                    .unwrap()
            )
            .is_ok()
        );
        assert!(
            validate_invite_settings(json!({"invite_commission":101}).as_object().unwrap())
                .is_err()
        );
        assert!(
            validate_invite_settings(json!({"secret_ref":"not-allowed"}).as_object().unwrap())
                .is_err()
        );
        assert!(validate_invite_settings(json!({"invite_force":2}).as_object().unwrap()).is_err());
    }
    #[test]
    fn setting_numbers_accept_numbers_flags_and_text() {
        assert_eq!(setting_number(Some(json!(7)), 1), 7);
        assert_eq!(setting_number(Some(json!(true)), 0), 1);
        assert_eq!(setting_number(Some(json!(" 12 ")), 0), 12);
        assert_eq!(setting_number(Some(json!("x")), 3), 3);
        assert_eq!(setting_number(None, 5), 5);
    }

    #[test]
    fn invite_codes_are_eight_characters() {
        let code = new_code();
        assert_eq!(code.len(), 8);
        assert!(code.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}
