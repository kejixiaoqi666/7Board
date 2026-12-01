//! XBoard-shaped user order endpoints (`/api/v1/user/order/*`) over the `commerce` domain service.
//!
//! `save` calls `commerce::create_order` and `cancel` calls `commerce::act_order`; `fetch`,
//! `detail` and `check` are read-only. Upstream addresses plans by numeric `compat_plan_id` and
//! periods by legacy names (`month_price`, ...); the UUIDs never cross this boundary.
//!
//! Deliberate divergences from upstream:
//!   * `checkout` / `getPaymentMethod` are backed by the `payments` table and the drivers in
//!     `payments.rs` (schema 13). Handling fees are computed at checkout and recorded on the
//!     payment attempt only; `payment_id` / `payment` / `handling_amount` on orders stay `null`.
//!   * Status mapping: pending 0, cancelled/failed 2, paid 3, refunded 4 (upstream "discounted").
//!   * Amounts are minor units: `total_amount` is the cash amount, `balance_amount` the wallet
//!     part, `discount_amount` the coupon part.
// 佣金字段对照上游Http/Resources/OrderResource.php与CheckCommission.php：
// fetch/detail直接读取0014订单佣金列，邀请人仅输出同租户compat_user_id。
// 有意差异：原生佣金整数最小单位，actual_commission_balance未发放为0而非null；
// commission_status=3表示退款作废未发放佣金（原生共享invite服务），不新增状态机。
use super::*;
use axum::body::Bytes;

use super::commerce::{CommerceError, CreateOrder, act_order, create_order};

fn db_down() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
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

/// Legacy (upstream) period name -> canonical period; canonical names are accepted as well.
const PERIOD_NAMES: [(&str, &str); 8] = [
    ("month_price", "monthly"),
    ("quarter_price", "quarterly"),
    ("half_year_price", "half_yearly"),
    ("year_price", "yearly"),
    ("two_year_price", "two_yearly"),
    ("three_year_price", "three_yearly"),
    ("onetime_price", "onetime"),
    ("reset_price", "reset_traffic"),
];

pub(crate) fn order_canonical_period(raw: &str) -> Option<&'static str> {
    PERIOD_NAMES
        .iter()
        .find(|(legacy, canonical)| *legacy == raw || *canonical == raw)
        .map(|(_, canonical)| *canonical)
}

pub(crate) fn order_legacy_period(canonical: &str) -> String {
    PERIOD_NAMES
        .iter()
        .find(|(_, name)| *name == canonical)
        .map_or_else(|| canonical.to_owned(), |(legacy, _)| (*legacy).to_owned())
}

pub(crate) fn order_legacy_status(status: &str) -> i64 {
    match status {
        "pending" => 0,
        "cancelled" | "failed" => 2,
        "paid" => 3,
        "refunded" => 4,
        _ => 2,
    }
}

fn status_filter(raw: &str) -> Option<&'static [&'static str]> {
    match raw {
        "0" => Some(&["pending"]),
        "1" => Some(&[]),
        "2" => Some(&["cancelled", "failed"]),
        "3" => Some(&["paid"]),
        _ => None,
    }
}

pub(crate) fn order_error_status(error: &CommerceError) -> StatusCode {
    match error {
        CommerceError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        CommerceError::NotFound(_) | CommerceError::Conflict(_) => StatusCode::BAD_REQUEST,
        CommerceError::LegacyMappingRequired => StatusCode::CONFLICT,
        CommerceError::Database(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

pub(crate) fn order_error_message(code: &str) -> &'static str {
    match code {
        "pending_order_exists" => "您有未支付或开通中的订单，请稍后再试或取消该订单",
        "order_not_found" => "订单不存在",
        "plan_not_found" | "plan_inactive" | "plan_not_visible" => "该订阅不存在",
        "plan_sell_disabled" | "plan_renew_disabled" => "该订阅当前不可购买",
        "plan_capacity_exhausted" => "该订阅已售罄",
        "period_invalid" | "period_price_unavailable" => "该订阅周期不可购买",
        "order_state_not_actionable" => "只能取消待支付订单",
        "order_expired" => "订单已过期",
        "user_inactive" => "账号已被停用",
        "reset_plan_mismatch" | "reset_plan_unavailable" | "reset_traffic_unavailable" => {
            "当前订阅不可购买流量重置包"
        }
        "database_unavailable" => "服务暂不可用",
        code if code.starts_with("coupon_") => "优惠券不可用",
        _ => "订单操作失败",
    }
}

fn commerce_failure(error: &CommerceError) -> Response {
    passport_fail(order_error_status(error), order_error_message(error.code()))
}

#[derive(Debug, Deserialize)]
pub(crate) struct OrderQuery {
    pub(crate) status: Option<String>,
    pub(crate) trade_no: Option<String>,
}

const ORDER_SELECT: &str = "SELECT o.id, o.trade_no, o.status AS order_status, o.period, \
     o.order_type, o.amount_minor, o.discount_minor, o.balance_reserved_minor, \
     o.surplus_amount_minor, o.refund_minor, o.callback_no, \
     o.commission_balance_minor, o.commission_status, o.actual_commission_minor, \
     i.compat_user_id AS invite_compat_user_id, \
     EXTRACT(EPOCH FROM o.paid_at)::bigint AS paid_at, \
     EXTRACT(EPOCH FROM o.created_at)::bigint AS order_created_at, \
     EXTRACT(EPOCH FROM o.updated_at)::bigint AS order_updated_at, \
     o.compat_order_id, c.compat_coupon_id, \
     p.compat_plan_id, p.name, p.description, p.tags, p.capacity_limit, p.traffic_limit_bytes, \
     p.speed_limit_bps, p.device_limit, p.is_visible, p.sell, p.renew, p.reset_traffic_method, \
     p.sort, EXTRACT(EPOCH FROM p.created_at)::bigint AS created_at, \
     EXTRACT(EPOCH FROM p.updated_at)::bigint AS updated_at, \
     COALESCE((SELECT jsonb_object_agg(pp.period, pp.amount_minor) FROM plan_prices pp \
               WHERE pp.plan_id = p.id AND pp.tenant_id = sevenboard_tenant_or_null()), '{}'::jsonb) AS prices \
     FROM orders o \
     LEFT JOIN plans p ON p.id = o.plan_id AND p.tenant_id = sevenboard_tenant_or_null() \
     LEFT JOIN coupons c ON c.id = o.coupon_id AND c.tenant_id = sevenboard_tenant_or_null() \
     LEFT JOIN users i ON i.id = o.invite_user_id AND i.tenant_id = sevenboard_tenant_or_null()";

/// Column list of `ORDER_SELECT` (everything before `FROM orders o`), for admin queries that
/// join the order owner as well.
pub(crate) fn admin_order_select_head() -> &'static str {
    ORDER_SELECT
        .split_once(" FROM orders o ")
        .map(|(head, _)| head)
        .expect("ORDER_SELECT has FROM orders o")
}

/// Joins of `ORDER_SELECT` after `FROM orders o`.
pub(crate) fn admin_order_select_joins() -> &'static str {
    ORDER_SELECT
        .split_once(" FROM orders o ")
        .map(|(_, joins)| joins)
        .expect("ORDER_SELECT has FROM orders o")
}

/// Admin view of an order: same XBoard resource as the user API.
pub(crate) fn order_resource_admin(row: &PgRow) -> Value {
    order_resource(row)
}

fn order_resource(row: &PgRow) -> Value {
    let status = row.try_get::<String, _>("order_status").unwrap_or_default();
    let period = row.try_get::<String, _>("period").unwrap_or_default();
    let plan = match row.try_get::<Option<i64>, _>("compat_plan_id") {
        Ok(Some(_)) => {
            let prices = row
                .try_get::<Value, _>("prices")
                .unwrap_or_else(|_| json!({}));
            xboard_plan_resource(row, prices)
        }
        _ => Value::Null,
    };
    let mut result = json!({
        "id": row.try_get::<i64, _>("compat_order_id").unwrap_or_default(),
        "plan_id": row.try_get::<Option<i64>, _>("compat_plan_id").ok().flatten(),
        "coupon_id": row.try_get::<Option<i64>, _>("compat_coupon_id").ok().flatten(),
        "payment_id": null,
        "type": i64::from(row.try_get::<i16, _>("order_type").unwrap_or(1)),
        "period": order_legacy_period(&period),
        "trade_no": row.try_get::<String, _>("trade_no").unwrap_or_default(),
        "callback_no": row.try_get::<Option<String>, _>("callback_no").ok().flatten(),
        "total_amount": row.try_get::<i64, _>("amount_minor").unwrap_or_default(),
        "handling_amount": null,
        "discount_amount": row.try_get::<i64, _>("discount_minor").unwrap_or_default(),
        "surplus_amount": row.try_get::<i64, _>("surplus_amount_minor").unwrap_or_default(),
        "refund_amount": row.try_get::<i64, _>("refund_minor").unwrap_or_default(),
        "balance_amount": row.try_get::<i64, _>("balance_reserved_minor").unwrap_or_default(),
        "surplus_order_ids": null,
        "status": order_legacy_status(&status),
        "paid_at": row.try_get::<Option<i64>, _>("paid_at").ok().flatten(),
        "created_at": row.try_get::<i64, _>("order_created_at").unwrap_or_default(),
        "updated_at": row.try_get::<i64, _>("order_updated_at").unwrap_or_default(),
        "plan": plan,
    });
    let fields = commission_fields(
        row.try_get::<Option<i64>, _>("invite_compat_user_id")
            .ok()
            .flatten(),
        row.try_get::<i16, _>("commission_status")
            .unwrap_or_default(),
        row.try_get::<i64, _>("commission_balance_minor")
            .unwrap_or_default(),
        row.try_get::<i64, _>("actual_commission_minor")
            .unwrap_or_default(),
    );
    result
        .as_object_mut()
        .expect("object")
        .extend(fields.as_object().expect("object").clone());
    result
}
fn commission_fields(inviter: Option<i64>, status: i16, balance: i64, actual: i64) -> Value {
    json!({"invite_user_id":inviter,"commission_status":status,"commission_balance":balance,"actual_commission_balance":actual})
}

pub(crate) async fn xboard_order_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OrderQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let statuses = match query.status.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => match status_filter(raw) {
            Some(list) => Some(list),
            None => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "订单状态参数有误"),
        },
    };
    let sql = format!(
        "{ORDER_SELECT} WHERE o.user_id = $1 AND o.tenant_id = sevenboard_tenant_or_null() \
         AND ($2::text[] IS NULL OR o.status = ANY($2)) \
         ORDER BY o.created_at DESC, o.compat_order_id DESC LIMIT 500"
    );
    let filter: Option<Vec<String>> =
        statuses.map(|list| list.iter().map(|item| (*item).to_owned()).collect());
    match db_query(&sql)
        .bind(user_id)
        .bind(filter)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => passport_ok(Value::Array(rows.iter().map(order_resource).collect())),
        Err(_) => db_down(),
    }
}

pub(crate) async fn xboard_order_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OrderQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let trade_no = query.trade_no.unwrap_or_default();
    if trade_no.trim().is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "订单号不能为空");
    }
    let sql = format!(
        "{ORDER_SELECT} WHERE o.user_id = $1 AND o.trade_no = $2 \
         AND o.tenant_id = sevenboard_tenant_or_null() LIMIT 1"
    );
    let row = match db_query(&sql)
        .bind(user_id)
        .bind(trade_no.trim())
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "订单不存在或已支付"),
        Err(_) => return db_down(),
    };
    let mut order = order_resource(&row);
    if order["plan"].is_null() {
        return passport_fail(StatusCode::BAD_REQUEST, "该订阅不存在");
    }
    order["try_out_plan_id"] = json!(0);
    passport_ok(order)
}

pub(crate) async fn xboard_order_save(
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
    let Some(compat_plan_id) = field(&map, "plan_id")
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
    else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "订阅参数有误");
    };
    let Some(period) = order_canonical_period(&field(&map, "period")) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "订阅周期参数有误");
    };
    let coupon = field(&map, "coupon_code");
    let plan_id = match db_query(
        "SELECT id FROM plans WHERE compat_plan_id = $1 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(compat_plan_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => match row.try_get::<Uuid, _>("id") {
            Ok(id) => id,
            Err(_) => return db_down(),
        },
        Ok(None) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "该订阅不存在"),
        Err(_) => return db_down(),
    };
    // A client-supplied key makes retries idempotent; without one every save is a fresh attempt
    // (the pending-order guard still prevents duplicates).
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map_or_else(|| Uuid::new_v4().to_string(), str::to_owned);
    let request = CreateOrder {
        user_id,
        plan_id,
        period: period.to_owned(),
        coupon_code: (!coupon.is_empty()).then_some(coupon),
        idempotency_key,
    };
    match create_order(pool, request).await {
        Ok(value) => match value.get("trade_no").and_then(Value::as_str) {
            Some(trade_no) => passport_ok(json!(trade_no)),
            None => db_down(),
        },
        Err(error) => commerce_failure(&error),
    }
}

pub(crate) async fn xboard_order_cancel(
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
    let trade_no = field(&map, "trade_no");
    if trade_no.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数有误");
    }
    match act_order(
        pool,
        &trade_no,
        Some(user_id),
        "cancel",
        None,
        None,
        None,
        None,
    )
    .await
    {
        Ok(_) => passport_ok(json!(true)),
        Err(error) => commerce_failure(&error),
    }
}

pub(crate) async fn xboard_order_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OrderQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let trade_no = query.trade_no.unwrap_or_default();
    match db_query(
        "SELECT status FROM orders WHERE user_id = $1 AND trade_no = $2 \
         AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(user_id)
    .bind(trade_no.trim())
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => {
            let status = row.try_get::<String, _>("status").unwrap_or_default();
            passport_ok(json!(order_legacy_status(&status)))
        }
        Ok(None) => passport_fail(StatusCode::BAD_REQUEST, "订单不存在"),
        Err(_) => db_down(),
    }
}

pub(crate) async fn xboard_order_payment_methods(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    if let Err(response) = current_user(&headers, pool).await {
        return response;
    }
    match super::payments::list_payment_methods(pool).await {
        Ok(methods) => passport_ok(methods),
        Err(_) => db_down(),
    }
}

/// Upstream `checkout` answers `{type, data}` at the top level of the envelope-less body.
pub(crate) async fn xboard_order_checkout(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    use super::payments::{CheckoutError, create_checkout, resolve_secret_ref};
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let trade_no = field(&map, "trade_no");
    if trade_no.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数有误");
    }
    let method = field(&map, "method").parse::<i64>().ok();
    match create_checkout(pool, user_id, &trade_no, method, &resolve_secret_ref).await {
        Ok((kind, data)) => json_response(StatusCode::OK, json!({"type": kind, "data": data})),
        Err(CheckoutError::OrderNotFound) => {
            passport_fail(StatusCode::BAD_REQUEST, "订单不存在或已支付")
        }
        Err(CheckoutError::OrderExpired) => passport_fail(StatusCode::BAD_REQUEST, "订单已过期"),
        Err(CheckoutError::PaymentUnavailable) => {
            passport_fail(StatusCode::BAD_REQUEST, "支付方式不可用")
        }
        Err(CheckoutError::Settlement(_)) => passport_fail(StatusCode::BAD_REQUEST, "支付失败"),
        Err(CheckoutError::Misconfigured) => {
            passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "支付渠道暂不可用")
        }
        Err(CheckoutError::Database) => db_down(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn order_commission_contract_fields_are_real_values() {
        let payload = commission_fields(Some(7), 2, 120, 100);
        assert_eq!(payload["invite_user_id"], 7);
        assert_eq!(payload["commission_status"], 2);
        assert_eq!(payload["commission_balance"], 120);
        assert_eq!(payload["actual_commission_balance"], 100);
        assert!(ORDER_SELECT.contains("o.commission_balance_minor"));
        assert!(ORDER_SELECT.contains("o.commission_status"));
        assert!(ORDER_SELECT.contains("o.actual_commission_minor"));
        assert!(ORDER_SELECT.contains("invite_compat_user_id"));
    }
}
