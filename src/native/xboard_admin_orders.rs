//! XBoard-shaped admin order endpoints (`/api/v2/{admin}/order/*`).
//!
//! Mirrors upstream `V2/Admin/OrderController` fetch/detail/paid/cancel over the shared
//! `commerce` domain service, so manual settlement goes through the same entitlement,
//! coupon and balance rules as gateway callbacks.
//!
//! Deliberate divergences from upstream:
//!   * Filters are a whitelist (`trade_no`, `email`, `status`, `period`, `type`,
//!     `plan_id`, `commission_status`) bound as parameters; upstream accepts arbitrary
//!     column names.
//!   * `assign` goes through `commerce::assign_order`: like upstream it trusts the
//!     admin-entered `total_amount` (minor units) and skips sell/visibility checks, but
//!     the price/entitlement are frozen into the settlement snapshot, a reset order is
//!     only accepted for the user's current plan (settlement can only reset that), the
//!     unpaid order expires after 2 hours (upstream `check:order`), and it is audited.
//!   * Permission: `orders.manage` or owner.
//!
//! `assign` 对照固定上游 `V2/Admin/OrderController::assign` + `Admin/OrderAssign`：
//!   * 上游 `required` 在全局 `TrimStrings` + `ConvertEmptyStringsToNull` 之后执行，因此
//!     缺省、`null`、空串、仅空白、空数组都算“未提交”，返回 422 与上游文案
//!     （订阅/邮箱/支付金额/订阅周期不能为空）；`0`、`false` 与其他非空值通过校验，
//!     再交由查库分支处理。`period` 只接受八个旧版周期名（`period.in`，区分大小写），
//!     否则 422「订阅周期格式有误」。
//!   * 用户先于订阅解析（上游 `if (!$user)` 在 `if (!$plan)` 之前）：用户不存在时无论
//!     `plan_id` 是什么都只报 400「该用户不存在」；订阅不存在报 400「该订阅不存在」。
//!   * 成功返回 `trade_no` 字符串作为 `data`；上游 `$userService->isNotCompleteOrderByUserId`
//!     拦截 status 0/1 的既有订单，本项目在事务内拦截未过期 pending 订单，文案一致。
//!   * 有意差异：上游在 `assign` 时就写 `invite_user_id`/`commission_balance`（`setInvite`），
//!     本项目由结算时的 `xboard_invite` 服务写入，未结算订单这两列为空/0；另加审计、
//!     价格与权益快照、2 小时过期（上游靠 `check:order`）与租户隔离。
//!
//! `paid` / `cancel` 对照固定上游 `V2/Admin/OrderController::{paid,cancel}`：
//!   * 上游这两个动作**都没有 FormRequest**，请求从不校验。因此缺省、`null`、空串、
//!     仅空白与超长 `trade_no` 都不是校验错误，而是查不到订单，返回
//!     `fail([400202, '订单不存在'])`（HTTP 400）。本项目早先返回 422「订单号不能为空」，
//!     已按上游改为 400「订单不存在」。
//!   * 两者都先判 `$order->status !== STATUS_PENDING` 再动作，非待支付一律
//!     `fail([400, '只能对待支付的订单进行操作'])`（HTTP 400）。所以对已支付订单重复调用
//!     是错误而非幂等成功；本项目早先在 `act` 里直接幂等返回 200，已按上游改为 400。
//!     `commerce::act_order` 自身仍保持幂等（支付回调与用户端复用同一实现，需要重放安全），
//!     上游语义只由本管理入口的前置检查表达。
//!   * 有意差异：上游 `OrderService::paid('manual_operation')` 把 `callback_no` 写成
//!     `manual_operation`；本项目 `callback_no` 只承载网关回调号（`orders_callback_idx`
//!     唯一索引 `(tenant_id, payment_method, callback_no)`），人工结算用
//!     `payment_method='manual'` 与 `order.paid` 审计表达，避免与真实回调号冲突。
//!     上游 `paid` 经同步 `OrderHandleJob` 完成开通；本项目在同一事务内完成权益、佣金与
//!     审计，失败即整体回滚。
//!
//! C3 safety differences: unsupported filters/operators/sorts and malformed pagination are 422,
//! never silently ignored. Array filters use OR/in semantics; repeated fields are ANDed.
//! Assign amounts accept only decimal digits in integer minor units (max 1e12), not f64 casts,
//! exponent notation or decimal tokens; required/missing behavior and legacy periods remain.
//! Detail adds admin-only exact plan.prices (C2), and audit-attributed payment/fee facts. Existing
//! total_amount and all legacy flat fields retain their meaning; no user query/resource changes.
use super::*;
use axum::body::Bytes;

use super::commerce::act_order;

const PAGE_MAX: i64 = 200;

pub(super) async fn order_admin(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(PgPool, i64), Response> {
    let pool = state
        .pool
        .as_ref()
        .ok_or_else(|| passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"))?;
    let admin = xboard_admin_access(headers, pool, "orders.manage").await?;
    Ok((pool.clone(), admin))
}

/// C3: validated predicates are ANDed; SQL identifiers/operators are whitelisted, values bound.
#[derive(Debug, Default)]
pub(crate) struct AdminOrderFilter {
    predicates: Vec<(&'static str, &'static str, Vec<String>, bool)>,
    commission_only: bool,
}

fn filter_column(key: &str) -> Option<(&'static str, bool)> {
    Some(match key {
        "trade_no" => ("lower(o.trade_no)", false),
        "email" | "user.email" => ("u.email_normalized", false),
        "period" => ("o.period", false),
        "status" => (
            "(CASE o.status WHEN 'pending' THEN 0 WHEN 'paid' THEN 3 WHEN 'refunded' THEN 4 ELSE 2 END)",
            true,
        ),
        "type" => ("o.order_type", true),
        "plan_id" => ("p.compat_plan_id", true),
        "user_id" => ("u.compat_user_id", true),
        "id" | "order_id" => ("o.compat_order_id", true),
        "commission_status" => ("o.commission_status", true),
        "commission_balance" => ("o.commission_balance_minor", true),
        _ => return None,
    })
}

pub(super) fn integer_text(value: &Value) -> Option<i64> {
    let text = match value {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

pub(crate) fn admin_order_filter(
    map: &serde_json::Map<String, Value>,
) -> Result<AdminOrderFilter, &'static str> {
    let commission_only = match map.get("is_commission") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(v) => match v
            .as_str()
            .map(str::trim)
            .map(str::to_owned)
            .or_else(|| v.as_i64().map(|n| n.to_string()))
            .as_deref()
        {
            Some("1" | "true") => true,
            Some("0" | "false") => false,
            _ => return Err("佣金筛选参数有误"),
        },
    };
    let mut out = AdminOrderFilter {
        commission_only,
        ..Default::default()
    };
    let mut pairs = Vec::new();
    if let Some(filter) = map.get("filter") {
        for item in filter.as_array().ok_or("筛选参数有误")? {
            let obj = item.as_object().ok_or("筛选参数有误")?;
            if obj.len() != 2 {
                return Err("筛选参数有误");
            }
            pairs.push((
                obj.get("id")
                    .and_then(Value::as_str)
                    .ok_or("筛选参数有误")?,
                obj.get("value").ok_or("筛选参数有误")?,
            ));
        }
    }
    for key in [
        "trade_no",
        "email",
        "status",
        "period",
        "type",
        "plan_id",
        "user_id",
        "order_id",
        "commission_status",
        "commission_balance",
    ] {
        if let Some(v) = map.get(key) {
            pairs.push((key, v));
        }
    }
    if pairs.len() > 32 {
        return Err("筛选参数过多");
    }
    for (key, raw) in pairs {
        let (column, numeric) = filter_column(key).ok_or("不支持的筛选字段")?;
        let array = raw.as_array();
        let values: Vec<&Value> = array.map_or_else(|| vec![raw], |a| a.iter().collect());
        if values.len() > 100 {
            return Err("筛选参数过多");
        }
        let mut parsed = Vec::new();
        let mut operator = if numeric || key == "period" || array.is_some() {
            "="
        } else {
            "LIKE"
        };
        for value in values {
            let text = match value {
                Value::String(s) => s.trim().to_owned(),
                Value::Number(n) => n.to_string(),
                _ => return Err("筛选参数有误"),
            };
            let (op, text) = match text.split_once(':') {
                Some((op, text)) => {
                    if array.is_some() {
                        return Err("筛选参数有误");
                    }
                    (Some(op), text.trim())
                }
                None => (None, text.as_str()),
            };
            if let Some(op) = op {
                operator = match op {
                    "eq" => "=",
                    "like" if !numeric && key != "period" => "LIKE",
                    "gt" if numeric => ">",
                    "gte" if numeric => ">=",
                    "lt" if numeric => "<",
                    "lte" if numeric => "<=",
                    _ => return Err("不支持的筛选运算符"),
                };
            }
            if text.is_empty() || text.chars().count() > 160 {
                return Err("筛选参数有误");
            }
            let text = if numeric {
                let n = integer_text(&json!(text)).ok_or("筛选参数有误")?;
                if key == "status" && n > 4
                    || key == "commission_status" && n > 3
                    || key == "type" && !(1..=4).contains(&n)
                {
                    return Err("筛选参数有误");
                }
                n.to_string()
            } else if key == "period" {
                order_canonical_period(text)
                    .ok_or("订阅周期参数有误")?
                    .to_owned()
            } else if operator == "LIKE" {
                format!(
                    "%{}%",
                    text.to_lowercase()
                        .replace('\\', "\\\\")
                        .replace('%', "\\%")
                        .replace('_', "\\_")
                )
            } else {
                text.to_lowercase()
            };
            parsed.push(text);
        }
        out.predicates.push((column, operator, parsed, numeric));
    }
    Ok(out)
}

fn push_order_filter(
    query: &mut sqlx_core::query_builder::QueryBuilder<'_, sqlx_postgres::Postgres>,
    filter: &AdminOrderFilter,
) {
    query.push(" WHERE o.tenant_id = sevenboard_tenant_or_null()");
    if filter.commission_only {
        query.push(" AND o.invite_user_id IS NOT NULL AND o.status IN ('paid','refunded') AND o.commission_balance_minor > 0");
    }
    for (column, operator, values, numeric) in &filter.predicates {
        query.push(" AND (");
        if values.is_empty() {
            query.push("FALSE");
        }
        for (i, value) in values.iter().enumerate() {
            if i > 0 {
                query.push(" OR ");
            }
            query
                .push(*column)
                .push(" ")
                .push(*operator)
                .push(" ")
                .push_bind(value.clone());
            if *numeric {
                query.push("::bigint");
            }
        }
        query.push(")");
    }
}

pub(super) fn admin_order_sort(
    map: &serde_json::Map<String, Value>,
) -> Result<String, &'static str> {
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if map.contains_key("sort_type") {
        return Err("排序参数有误");
    }
    if let Some(sort) = map.get("sort") {
        let array = sort.as_array().ok_or("排序参数有误")?;
        if array.len() > 8 {
            return Err("排序参数有误");
        }
        for item in array {
            let obj = item.as_object().ok_or("排序参数有误")?;
            if obj.len() != 2 {
                return Err("排序参数有误");
            }
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .ok_or("排序参数有误")?;
            let column = match id {
                "id" => "o.compat_order_id",
                "total_amount" => "o.amount_minor",
                "created_at" => "o.created_at",
                "updated_at" => "o.updated_at",
                "commission_status" => "o.commission_status",
                "commission_balance" => "o.commission_balance_minor",
                "status" => filter_column("status").expect("status").0,
                _ => return Err("不支持的排序字段"),
            };
            if !seen.insert(id) {
                return Err("排序参数有误");
            }
            let desc = obj
                .get("desc")
                .and_then(Value::as_bool)
                .ok_or("排序参数有误")?;
            result.push(format!("{column} {}", if desc { "DESC" } else { "ASC" }));
        }
    }
    result.push("o.created_at DESC".into());
    result.push("o.compat_order_id DESC".into());
    Ok(result.join(", "))
}

fn with_user(row: &PgRow, mut order: Value) -> Value {
    let obj = order.as_object_mut().expect("object");
    obj.insert(
        "user_id".into(),
        json!(row.try_get::<i64, _>("user_compat_id").unwrap_or_default()),
    );
    obj.insert(
        "user".into(),
        json!({
            "id": row.try_get::<i64, _>("user_compat_id").unwrap_or_default(),
            "email": row.try_get::<String, _>("user_email").unwrap_or_default(),
        }),
    );
    order
}

async fn fetch_handler(
    state: AppState,
    headers: HeaderMap,
    map: serde_json::Map<String, Value>,
) -> Response {
    let (pool, _) = match order_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if map.keys().any(|key| {
        !matches!(
            key.as_str(),
            "current"
                | "pageSize"
                | "filter"
                | "sort"
                | "is_commission"
                | "trade_no"
                | "email"
                | "status"
                | "period"
                | "type"
                | "plan_id"
                | "user_id"
                | "order_id"
                | "commission_status"
                | "commission_balance"
        )
    }) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "不支持的查询参数");
    }
    let page = |key: &str, default: i64| map.get(key).map(integer_text).unwrap_or(Some(default));
    let (Some(current), Some(size)) = (page("current", 1), page("pageSize", 10)) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "分页参数无效");
    };
    if current < 1 || !(1..=PAGE_MAX).contains(&size) || (current - 1).checked_mul(size).is_none() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "分页参数无效");
    }
    let filter = match admin_order_filter(&map) {
        Ok(f) => f,
        Err(m) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, m),
    };
    let sort = match admin_order_sort(&map) {
        Ok(s) => s,
        Err(m) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, m),
    };
    let from = " FROM orders o JOIN users u ON u.id = o.user_id \
        AND u.tenant_id = sevenboard_tenant_or_null() ";
    let mut count = sqlx_core::query_builder::QueryBuilder::<sqlx_postgres::Postgres>::new(
        "SELECT count(*)::bigint AS n",
    );
    count.push(from).push(admin_order_select_joins());
    push_order_filter(&mut count, &filter);
    let total: i64 = match count.build().fetch_one(&pool).await {
        Ok(row) => row.get("n"),
        Err(_) => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    };
    let mut list = sqlx_core::query_builder::QueryBuilder::<sqlx_postgres::Postgres>::new(
        admin_order_select_head(),
    );
    list.push(" , u.compat_user_id AS user_compat_id, u.email AS user_email")
        .push(from)
        .push(admin_order_select_joins());
    push_order_filter(&mut list, &filter);
    list.push(" ORDER BY ")
        .push(sort)
        .push(" LIMIT ")
        .push_bind(size)
        .push(" OFFSET ")
        .push_bind((current - 1) * size);
    let rows = match list.build().fetch_all(&pool).await {
        Ok(rows) => rows,
        Err(_) => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    };
    let data: Vec<Value> = rows
        .iter()
        .map(|row| with_user(row, order_resource_admin(row)))
        .collect();
    json_response(
        StatusCode::OK,
        json!({"data": data, "total": total, "current": current, "pageSize": size}),
    )
}

pub(crate) async fn xboard_admin_order_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    let map = query
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    fetch_handler(state, headers, map).await
}

pub(crate) async fn xboard_admin_order_fetch_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(map) = parse_order_body(&headers, &body) else {
        if let Err(e) = order_admin(&state, &headers).await {
            return e;
        }
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数格式不正确");
    };
    fetch_handler(state, headers, map).await
}

/// Admin-only C2 projection: exact major-unit strings, while legacy flat plan prices stay minor.
fn admin_detail_resource(row: &PgRow) -> Value {
    let mut order = with_user(row, order_resource_admin(row));
    if order["plan"].is_object() {
        let raw = row
            .try_get::<Value, _>("prices")
            .unwrap_or_else(|_| json!({}));
        let mut prices = serde_json::Map::new();
        for period in [
            "monthly",
            "quarterly",
            "half_yearly",
            "yearly",
            "two_yearly",
            "three_yearly",
            "onetime",
            "reset_traffic",
        ] {
            prices.insert(
                period.into(),
                raw.get(period)
                    .and_then(Value::as_i64)
                    .map_or(Value::Null, |minor| {
                        json!(format!("{}.{:02}", minor / 100, minor % 100))
                    }),
            );
        }
        order["plan"]["prices"] = Value::Object(prices);
    }
    order["payment"] = Value::Null;
    order["payment_method"] = Value::Null;
    // Only scalar snapshot fields are selected: never expose gateway config or payloads.
    if let (Ok(Some(id)), Ok(Some(provider))) = (
        row.try_get::<Option<i64>, _>("attempt_payment_id"),
        row.try_get::<Option<String>, _>("attempt_provider"),
    ) {
        order["payment_id"] = json!(id);
        order["payment_method"] = json!(provider);
        order["payment"] = json!({"id":id,"name":provider,"payment":provider});
        let base = row
            .try_get::<Option<Value>, _>("attempt_order_amount")
            .ok()
            .flatten()
            .and_then(|v| v.as_i64());
        let fee = row
            .try_get::<Option<Value>, _>("attempt_handling")
            .ok()
            .flatten()
            .and_then(|v| v.as_i64())
            .filter(|fee| *fee >= 0);
        let charged = row
            .try_get::<Option<i64>, _>("attempt_amount")
            .ok()
            .flatten();
        if base == order["total_amount"].as_i64()
            && base.zip(fee).and_then(|(a, b)| a.checked_add(b)) == charged
            && charged.is_some()
        {
            order["handling_amount"] = json!(fee);
        }
    }
    // total_amount remains the cash amount excluding fees; surplus references are unavailable.
    order
}

const ADMIN_DETAIL_PAYMENT_COLUMNS: &str = ", ap.compat_payment_id AS attempt_payment_id, \
    ap.provider AS attempt_provider, ap.amount_minor AS attempt_amount, \
    ap.order_amount AS attempt_order_amount, ap.handling AS attempt_handling";

/// Gateway settlement uses `manual` on the order. Only its atomic payment.settled audit proves
/// attribution; a mere checkout or payment.confirmed after manual settlement does not. No LIMIT 1
/// guess and no current fee rates. All successful attempts count toward ambiguity, including ones
/// without a payment id. Legacy/no-audit, pending, manually paid and ambiguous orders stay null.
const ADMIN_DETAIL_PAYMENT_JOIN: &str = " LEFT JOIN LATERAL ( \
    SELECT pay.compat_payment_id, a.provider, a.amount_minor, \
           a.request_payload->'order_amount_minor' AS order_amount, \
           a.request_payload->'handling_minor' AS handling \
    FROM payment_attempts AS a \
    JOIN payments AS pay ON pay.id = a.payment_id AND pay.tenant_id = sevenboard_tenant_or_null() \
    WHERE a.order_id = o.id AND a.tenant_id = sevenboard_tenant_or_null() \
      AND a.status = 'succeeded' AND o.status IN ('paid','refunded') \
      AND (SELECT count(*) FROM payment_attempts AS all_a WHERE all_a.order_id = o.id \
           AND all_a.tenant_id = sevenboard_tenant_or_null() AND all_a.status = 'succeeded') = 1 \
      AND EXISTS (SELECT 1 FROM audit_events AS ev \
          WHERE ev.tenant_id = sevenboard_tenant_or_null() AND ev.resource_type = 'order' \
          AND ev.resource_id = o.id::text AND ev.action = 'payment.settled' AND ev.outcome = 'success' \
          AND ev.details->>'attempt_id' = a.id::text AND ev.details->>'payment_id' = a.payment_id::text \
          AND ev.details->>'callback_no' = a.response_payload->>'callback_no' \
          AND length(ev.details->>'callback_no') > 0) \
    ) AS ap ON TRUE ";

async fn detail_handler(
    state: AppState,
    headers: HeaderMap,
    map: serde_json::Map<String, Value>,
) -> Response {
    let (pool, _) = match order_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let id = field(&map, "id").parse::<i64>().ok().filter(|id| *id > 0);
    let trade_no = field(&map, "trade_no");
    if id.is_none() && trade_no.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "订单参数有误");
    }
    let sql = format!(
        "{} {ADMIN_DETAIL_PAYMENT_COLUMNS}, u.compat_user_id AS user_compat_id, u.email AS user_email \
         FROM orders o \
         JOIN users u ON u.id = o.user_id AND u.tenant_id = sevenboard_tenant_or_null() \
         {} {ADMIN_DETAIL_PAYMENT_JOIN} WHERE o.tenant_id = sevenboard_tenant_or_null() \
           AND (($1::bigint IS NOT NULL AND o.compat_order_id = $1) OR ($1::bigint IS NULL AND o.trade_no = $2)) \
         LIMIT 1",
        admin_order_select_head(),
        admin_order_select_joins(),
    );
    match db_query(&sql)
        .bind(id)
        .bind(trade_no)
        .fetch_optional(&pool)
        .await
    {
        Ok(Some(row)) => passport_ok(admin_detail_resource(&row)),
        Ok(None) => passport_fail(StatusCode::BAD_REQUEST, "订单不存在"),
        Err(_) => passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    }
}

pub(crate) async fn xboard_admin_order_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    let map = query
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    detail_handler(state, headers, map).await
}

pub(crate) async fn xboard_admin_order_detail_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let map = parse_body(&headers, &body).unwrap_or_default();
    detail_handler(state, headers, map).await
}

async fn act(state: AppState, headers: HeaderMap, body: Bytes, action: &str) -> Response {
    let (pool, admin) = match order_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let trade_no = field(&map, "trade_no");
    // 上游 `paid`/`cancel` 都没有 FormRequest，因此请求从不校验：缺省、空串、仅空白与超长
    // `trade_no` 都只是查不到订单，返回 `fail([400202, '订单不存在'])`（HTTP 400），而不是
    // 422 校验错误。两者也都先读 `$order->status !== STATUS_PENDING` 就拒绝，所以重复调用
    // 是错误（400「只能对待支付的订单进行操作」），不是幂等成功。
    let status = db_query(
        "SELECT status FROM orders
         WHERE trade_no = $1 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(&trade_no)
    .fetch_optional(&pool)
    .await;
    match status {
        Ok(Some(row)) => {
            if row.try_get::<String, _>("status").unwrap_or_default() != "pending" {
                return passport_fail(StatusCode::BAD_REQUEST, "只能对待支付的订单进行操作");
            }
        }
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "订单不存在"),
        Err(_) => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    }
    // The commerce domain picks `manual`, or `free` for zero-amount orders.
    match act_order(
        &pool,
        &trade_no,
        None,
        action,
        Some(admin),
        None,
        None,
        None,
    )
    .await
    {
        Ok(_) => passport_ok(json!(true)),
        Err(error) => {
            let code = error.code();
            let message = match code {
                "order_not_found" => "订单不存在",
                "order_state_not_actionable" => "只能对待支付的订单进行操作",
                "order_expired" => "订单已过期",
                _ => order_error_message(code),
            };
            passport_fail(order_error_status(&error), message)
        }
    }
}

pub(crate) async fn xboard_admin_order_paid(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    act(state, headers, body, "paid").await
}

/// Upstream `required` runs after the global `TrimStrings` + `ConvertEmptyStringsToNull`
/// middleware, so a missing key, `null`, an empty/whitespace-only string and an empty array all
/// count as "not provided" (422 with the upstream message). `0`, `false` and any non-empty value
/// pass — Laravel's `validateRequired` only rejects null, blank strings and empty arrays — and are
/// then resolved by the lookups below (`0` -> 400「该订阅不存在」, `false` -> 400「该用户不存在」).
fn assign_field_present(map: &serde_json::Map<String, Value>, key: &str) -> bool {
    match map.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    }
}

/// Keep numeric lexemes before serde can round a fractional JSON token into an integer.
/// Duplicate object keys are rejected rather than silently replacing an earlier value.
pub(super) fn parse_order_body(
    headers: &HeaderMap,
    body: &Bytes,
) -> Option<serde_json::Map<String, Value>> {
    if body.len() > 64 * 1024 {
        return None;
    }
    let content_type = headers
        .get(CONTENT_TYPE)?
        .to_str()
        .ok()?
        .to_ascii_lowercase();
    if content_type.starts_with("application/json") {
        struct Fields(serde_json::Map<String, Value>);
        impl<'de> serde::Deserialize<'de> for Fields {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct Visitor;
                impl<'de> serde::de::Visitor<'de> for Visitor {
                    type Value = Fields;
                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str("order object")
                    }
                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        mut a: A,
                    ) -> Result<Fields, A::Error> {
                        let mut map = serde_json::Map::new();
                        while let Some((key, raw)) =
                            a.next_entry::<String, Box<serde_json::value::RawValue>>()?
                        {
                            if map.contains_key(&key) {
                                return Err(serde::de::Error::custom("duplicate field"));
                            }
                            let token = raw.get();
                            let value = if (key == "total_amount" || key == "plan_id")
                                && token
                                    .as_bytes()
                                    .first()
                                    .is_some_and(|b| b.is_ascii_digit() || *b == b'-')
                            {
                                Value::String(token.to_owned())
                            } else {
                                serde_json::from_str(token).map_err(serde::de::Error::custom)?
                            };
                            map.insert(key, value);
                        }
                        Ok(Fields(map))
                    }
                }
                d.deserialize_map(Visitor)
            }
        }
        serde_json::from_slice::<Fields>(body).ok().map(|f| f.0)
    } else if content_type.starts_with("application/x-www-form-urlencoded") {
        let mut map = serde_json::Map::new();
        for (key, value) in url::form_urlencoded::parse(body) {
            if map.insert(key.into_owned(), json!(value)).is_some() {
                return None;
            }
        }
        Some(map)
    } else {
        None
    }
}

/// `POST order/assign` — upstream `OrderController::assign`; returns the trade_no.
pub(crate) async fn xboard_admin_order_assign(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match order_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Some(map) = parse_order_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数格式不正确");
    };
    let present = |key: &str| assign_field_present(&map, key);
    for (key, message) in [
        ("plan_id", "订阅不能为空"),
        ("email", "邮箱不能为空"),
        ("total_amount", "支付金额不能为空"),
        ("period", "订阅周期不能为空"),
    ] {
        if !present(key) {
            return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, message);
        }
    }
    let period_raw = field(&map, "period");
    let Some(period) = super::xboard_orders::order_canonical_period(&period_raw)
        .filter(|_| period_raw.ends_with("_price"))
    else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "订阅周期格式有误");
    };
    let Some(amount) = map
        .get("total_amount")
        .and_then(integer_text)
        .filter(|n| *n <= 1_000_000_000_000)
    else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "支付金额格式有误");
    };
    // 上游先解析用户再解析订阅（`if (!$user)` 在 `if (!$plan)` 之前），所以用户不存在时
    // 无论 `plan_id` 是什么都只报「该用户不存在」；订阅解析（含无法解析的 plan_id）只对
    // 已存在的用户生效。
    let email = field(&map, "email").trim().to_lowercase();
    let user = db_query(
        "SELECT id FROM users WHERE tenant_id = sevenboard_tenant_or_null() \
         AND email_normalized = $1",
    )
    .bind(&email)
    .fetch_optional(&pool)
    .await;
    let user_id = match user {
        Ok(Some(row)) => row.get::<Uuid, _>("id"),
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "该用户不存在"),
        Err(_) => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    };
    let Some(plan_compat) = map.get("plan_id").and_then(integer_text).filter(|n| *n > 0) else {
        return passport_fail(StatusCode::BAD_REQUEST, "该订阅不存在");
    };
    let plan = db_query(
        "SELECT id FROM plans WHERE tenant_id = sevenboard_tenant_or_null() \
         AND compat_plan_id = $1",
    )
    .bind(plan_compat)
    .fetch_optional(&pool)
    .await;
    let plan_id = match plan {
        Ok(Some(row)) => row.get::<Uuid, _>("id"),
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "该订阅不存在"),
        Err(_) => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    };
    let request = super::commerce::AssignOrder {
        actor_admin_id: admin,
        user_id,
        plan_id,
        period: period.to_owned(),
        total_amount_minor: amount,
    };
    match super::commerce::assign_order(&pool, request).await {
        Ok(value) => passport_ok(value["trade_no"].clone()),
        Err(error) => {
            let message = match error.code() {
                "pending_order_exists" => "该用户还有待支付的订单，无法分配",
                "user_inactive" => "该用户已被禁用",
                "reset_plan_mismatch" => "流量重置只能分配给用户当前订阅",
                "amount_out_of_bounds" => "支付金额格式有误",
                code => order_error_message(code),
            };
            passport_fail(order_error_status(&error), message)
        }
    }
}

pub(crate) async fn xboard_admin_order_cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    act(state, headers, body, "cancel").await
}

/// Laravel `in:` 规则把值与参数列表都按 PHP `(string)` 转换后比较（`ValidateIn` ->
/// `in_array((string) $value, $parameters)`），所以 JSON `true` 与 `1.0` 都是 `"1"`、`3.0`
/// 是 `"3"`，而 `false`/`null` 是 `""`、数组是 `"Array"`，都不在列表里。字符串先经全局
/// `TrimStrings` 修剪，因此 `" 1 "` 也通过。返回 `Some(字符串形态)`；字段缺省返回 `None`。
fn laravel_in<'a>(
    map: &serde_json::Map<String, Value>,
    key: &str,
    parameters: &[&'a str],
) -> Option<&'a str> {
    let cast = match map.get(key)? {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => match number.as_i64() {
            Some(int) => int.to_string(),
            // PHP 8 的浮点转字符串是 `serialize_precision=-1` 的最短往返表示，`1.0` 即 `"1"`。
            None => match number.as_f64() {
                Some(float) if float.fract() == 0.0 && float.abs() < 9e15 => {
                    format!("{}", float as i64)
                }
                Some(float) => format!("{float}"),
                None => return None,
            },
        },
        Value::Bool(true) => "1".to_owned(),
        Value::Bool(false) => String::new(),
        Value::Null => String::new(),
        // PHP 对数组取字符串会得到 `"Array"`（并报转换通知），永远不在参数列表里。
        Value::Array(_) | Value::Object(_) => "Array".to_owned(),
    };
    parameters.iter().copied().find(|item| *item == cast)
}

/// `POST order/update` — upstream `V2/Admin/OrderController::update` + `Admin/OrderUpdate`.
///
/// 上游实现只有 `$order->update($request->only(['commission_status']))`，因此：
///   * `status` 被 FormRequest 校验（`in:0,1,2,3`）但**从不写入**，本项目同样只校验。
///   * 两个字段都不是 `required`：缺省 `commission_status` 时 `only()` 得到空数组，
///     `update([])` 仍返回 `success(true)`，即 200 且一行不动。显式 `null` 或空串在全局
///     `ConvertEmptyStringsToNull` 之后是 `null`，`(string) null` 为 `""`，被 `in` 拒绝。
///   * `in` 规则是 `in_array((string) $value, $parameters)`，所以 JSON `true` 与 `1.0` 就是
///     `"1"`、`3.0` 就是 `"3"`，`false`/`null` 是 `""`、数组是 `"Array"`；字符串先经
///     `TrimStrings` 修剪。`laravel_in` 复刻这套转换，早先按字面量比较会把 `true` 误拒。
///   * 校验先于查库：非法值叠加不存在的订单仍是 422，而非 400「订单不存在」。
///   * 成功返回 `success(true)`，只写 `commission_status`；`updated_at` 由触发器维护。
///
/// 有意差异（安全）：上游无财务守卫、无审计、无租户条件；本项目保留已发放(2) 与退款
/// 作废(3+refunded) 不可回退的 409、`order.commission.update` 审计与租户隔离。
pub(crate) async fn xboard_admin_order_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, actor) = match order_admin(&state, &headers).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数格式不正确");
    };
    // 上游 `Admin/OrderUpdate` 只声明 `status: in:0,1,2,3` 与 `commission_status: in:0,1,3`，
    // 两者都不是 `required`：缺省字段不触发规则（Laravel 只校验出现的属性），而显式 `null`
    // 或空串在全局 `ConvertEmptyStringsToNull` 之后是 `null`，`(string) null` 为 `""`，被拒。
    if map.contains_key("status") && laravel_in(&map, "status", &["0", "1", "2", "3"]).is_none() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "销售状态格式不正确");
    }
    let requested = if map.contains_key("commission_status") {
        match laravel_in(&map, "commission_status", &["0", "1", "3"]) {
            Some("0") => Some(0_i16),
            Some("1") => Some(1_i16),
            Some("3") => Some(3_i16),
            _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "佣金状态格式不正确"),
        }
    } else {
        None
    };
    let trade = field(&map, "trade_no");
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    };
    let row = db_query("SELECT id,status,commission_status FROM orders WHERE tenant_id=sevenboard_tenant_or_null() AND trade_no=$1 FOR UPDATE")
        .bind(&trade).fetch_optional(&mut *tx).await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => return passport_fail(StatusCode::BAD_REQUEST, "订单不存在"),
        Err(_) => return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    };
    let current: i16 = row.get("commission_status");
    if let Some(next) = requested.filter(|next| *next != current) {
        if current == 2 || (current == 3 && row.get::<String, _>("status") == "refunded") {
            return passport_fail(StatusCode::CONFLICT, "已发放或退款作废的佣金不可重新调整");
        }
        let id: Uuid = row.get("id");
        if db_query("UPDATE orders SET commission_status=$2 WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
            .bind(id).bind(next).execute(&mut *tx).await.is_err() {
            return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "更新失败");
        }
        if db_query("INSERT INTO audit_events(tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) VALUES(sevenboard_tenant_or_null(),$1,'order.commission.update','order',$2,'success',$3)")
            .bind(actor).bind(&trade).bind(json!({"from":current,"to":next,"fields":["commission_status"]}))
            .execute(&mut *tx).await.is_err() {
            return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "更新失败");
        }
    }
    if tx.commit().await.is_err() {
        return passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "更新失败");
    }
    passport_ok(json!(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(v: Value) -> serde_json::Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn filters_are_whitelisted_and_normalised() {
        let f = admin_order_filter(&map(json!({
            "filter": [{"id": "status", "value": "eq:3"}, {"id": "period", "value": "month_price"},
                       {"id": "email", "value": "Alice@Example.com"}],
            "trade_no": "7B-ABC"
        })))
        .unwrap();
        // Assert the actual query predicates after the representation refactor: legacy paid=3,
        // canonical period, and case-insensitive contains with bound (not interpolated) values.
        assert_eq!(
            f.predicates,
            vec![
                (
                    "(CASE o.status WHEN 'pending' THEN 0 WHEN 'paid' THEN 3 WHEN 'refunded' THEN 4 ELSE 2 END)",
                    "=",
                    vec!["3".to_owned()],
                    true,
                ),
                ("o.period", "=", vec!["monthly".to_owned()], false),
                (
                    "u.email_normalized",
                    "LIKE",
                    vec!["%alice@example.com%".to_owned()],
                    false,
                ),
                (
                    "lower(o.trade_no)",
                    "LIKE",
                    vec!["%7b-abc%".to_owned()],
                    false,
                ),
            ],
        );
        let mut query = sqlx_core::query_builder::QueryBuilder::<sqlx_postgres::Postgres>::new(
            "SELECT o.id FROM orders AS o",
        );
        push_order_filter(&mut query, &f);
        let sql = query.sql();
        assert!(sql.contains("o.tenant_id = sevenboard_tenant_or_null()"));
        assert!(sql.contains("WHEN 'paid' THEN 3"));
        assert!(sql.contains("= $1::bigint"));
        assert!(sql.contains("o.period = $2"));
        assert!(sql.contains("u.email_normalized LIKE $3"));
        assert!(sql.contains("lower(o.trade_no) LIKE $4"));
        assert!(!sql.contains("alice@example.com"));
        assert!(!sql.contains("7b-abc"));
        for bad in [
            json!({"filter": [{"id": "password_hash", "value": "x"}]}),
            json!({"filter": [{"id": "status", "value": "9"}]}),
            json!({"type": "7"}),
            json!({"plan_id": "-1"}),
            json!({"filter": "x"}),
        ] {
            assert!(admin_order_filter(&map(bad)).is_err());
        }
    }
}
