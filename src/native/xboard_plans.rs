//! XBoard-shaped subscription-plan endpoints backed by the 7Board commerce tables.
//!
//! All plan data comes from `plans` plus `plan_prices` (migration `0012_commerce_core.sql`), so a
//! plan can carry one price per billing period. The upstream client addresses plans by their
//! numeric `compat_plan_id`; the UUID `plans.id` never crosses this boundary.
//!
//! Known divergences from upstream, kept deliberate:
//!   * Public `group_id` stays null. Admin group references live in reserved metadata and are
//!     descriptive only: they do not grant node access or change subscription entitlements.
//!   * `capacity_limit` is emitted as the stored integer (or `null`); upstream swaps in a localized
//!     "sold out" string when the limit is exhausted.
//!   * `transfer_enable` is GiB and `speed_limit` is Mbps (upstream units). `plans.speed_limit_bps`
//!     is *bytes per second* despite its name (the 7Node convention: 1 Mbps = 125 000 B/s), so the
//!     output is `ceil(B/s * 8 / 1e6)` computed by the shared `mbps_from_bytes_per_second` helper,
//!     identical to the node wire. A zero value is the native "no limit" and is reported as `null`.
//!   * `users_count` is every row whose `current_plan_id` is the plan; `active_users_count` is the
//!     subset that is enabled and unexpired (`status > 0 AND (expires_at IS NULL OR expires_at >
//!     now())`). Historical/expired assignments still live in `subscriptions`/`orders`.
//!   * `is_active` is not part of the XBoard save contract; it keeps its default and every read
//!     (guest list, user list and user detail) requires it, so a disabled plan is never offered.
//!   * capacity counts unexpired assignments regardless of `status` — a disabled account still
//!     occupies paid capacity — plus unexpired pending orders not already covered by such an
//!     assignment.
//!
//! P2 2.5 复制扩展：固定上游 `V2/Admin/PlanController.php` 没有 copy 方法，因此本地
//! `/plan/copy` 并非上游已有契约。名称取原名最多 251 字符并追加 `（副本）`（总长 ≤255）；
//! 复制描述、配额、限速、启停、show/sell/renew、sort、容量上限、设备限制、重置方式、
//! tags、metadata 及全部 plan_prices（含终身、流量重置与零价）。UUID、slug、compat_plan_id
//! 重新生成，created_at/updated_at 使用新行默认时间；不复制用户、订单、订阅等容量占用。
//! 与 save_native_plan 共用 refresh_main_price，主价格按同一周期优先级重新推导；
//! 源行锁、价格复制与 plan.copy 审计在同一事务内。admin group metadata is copied without granting entitlements.
//!
//! Tenant scoping comes from RLS on `plans` / `plan_prices` `FORCE ROW LEVEL SECURITY`; no query
//! here disables it and no tenant id is ever supplied by a client.
use super::*;
use axum::body::Bytes;
use std::collections::HashMap;

const GIB: i64 = 1_073_741_824;
/// Admin reference only, never an authorization input. UUID is authoritative; the compatibility
/// id is stashed so a deleted group cannot be silently echoed as null and cleared on a rename.
const ADMIN_GROUP_KEY: &str = "sevenboard.admin_skin.plan_group.v1";
/// Bytes per second per decimal Mbps (7Node/XBoard convention: 1 Mbps = 1e6 bits/s / 8).
const BYTES_PER_SECOND_PER_MBPS: i64 = 125_000;
const NAME_MAX: usize = 255;
const CONTENT_MAX_BYTES: usize = 65_536;
const TAGS_MAX_BYTES: usize = 65_536;
const SORT_IDS_MAX: usize = 500;
const ADMIN_FETCH_LIMIT: i64 = 500;
/// Upper bound mirrored from `plan_prices.amount_minor`'s CHECK in `0012_commerce_core.sql`.
const MAX_AMOUNT_MINOR: i64 = 1_000_000_000_000;

/// Legacy field name -> canonical period, matching upstream `Plan::LEGACY_PERIOD_MAPPING`.
const LEGACY_PERIODS: [(&str, &str); 8] = [
    ("month_price", "monthly"),
    ("quarter_price", "quarterly"),
    ("half_year_price", "half_yearly"),
    ("year_price", "yearly"),
    ("two_year_price", "two_yearly"),
    ("three_year_price", "three_yearly"),
    ("onetime_price", "onetime"),
    ("reset_price", "reset_traffic"),
];

/// Which period supplies the legacy single `price_minor` / `interval_days` columns so native flows
/// keep working. `reset_traffic` is not a plan duration and is never primary.
const MAIN_PERIOD_PRIORITY: [&str; 7] = [
    "monthly",
    "quarterly",
    "half_yearly",
    "yearly",
    "two_yearly",
    "three_yearly",
    "onetime",
];

fn db_down() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

/// Missing or cross-tenant rows (RLS makes the two indistinguishable) answer the same 400.
fn missing() -> Response {
    passport_fail(StatusCode::BAD_REQUEST, "该订阅不存在")
}

fn bad(message: &str) -> Response {
    passport_fail(StatusCode::UNPROCESSABLE_ENTITY, message)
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

async fn plans_admin(headers: &HeaderMap, pool: &PgPool) -> Result<i64, Response> {
    xboard_admin_access(headers, pool, "plans.manage").await
}

/// Body accessor that preserves exact text (no trimming) for names and descriptions.
fn text(map: &serde_json::Map<String, Value>, key: &str) -> String {
    match map.get(key) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => String::new(),
    }
}

fn parse_id(map: &serde_json::Map<String, Value>) -> Option<i64> {
    let raw = text(map, "id");
    if raw.is_empty() {
        return None;
    }
    raw.parse::<i64>().ok().filter(|id| *id >= 1)
}

fn parse_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" => Some(true),
        "" | "0" | "false" => Some(false),
        _ => None,
    }
}

/// `tags` may arrive as a JSON array or as a JSON-encoded string (form bodies).
fn parse_tags(value: &Value) -> Option<Value> {
    match value {
        Value::Array(_) => Some(value.clone()),
        Value::Null => Some(json!([])),
        Value::String(encoded) => serde_json::from_str::<Value>(encoded)
            .ok()
            .filter(Value::is_array),
        _ => None,
    }
}

/// Strict non-negative integer in `[0, MAX_AMOUNT_MINOR]`. Used for the legacy integer-minor price
/// fields; rejects signs, decimals and out-of-range values instead of rounding.
fn parse_minor(raw: &str) -> Option<i64> {
    let value = raw.trim();
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let minor = value.parse::<i64>().ok()?;
    (minor <= MAX_AMOUNT_MINOR).then_some(minor)
}

/// Converts a main-currency decimal string (`"12"`, `"12.5"`, `"12.50"`) to integer minor units
/// without touching floating point, so no accounting value is ever rounded. At most two fractional
/// digits are accepted; anything else (exponents, signs, a third decimal) is rejected.
fn decimal_to_minor(raw: &str) -> Option<i64> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    let (whole_part, fraction_part) = match value.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (value, ""),
    };
    if fraction_part.contains('.') {
        return None;
    }
    if whole_part.is_empty() && fraction_part.is_empty() {
        return None;
    }
    if !whole_part.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction_part.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    if fraction_part.len() > 2 {
        return None;
    }
    let whole = if whole_part.is_empty() {
        0
    } else {
        whole_part.parse::<i64>().ok()?
    };
    let fraction = match fraction_part.len() {
        0 => 0,
        1 => fraction_part.parse::<i64>().ok()? * 10,
        _ => fraction_part.parse::<i64>().ok()?,
    };
    let minor = whole.checked_mul(100)?.checked_add(fraction)?;
    (0..=MAX_AMOUNT_MINOR).contains(&minor).then_some(minor)
}

/// Non-negative integer, digits only.
fn parse_uint(raw: &str) -> Option<i64> {
    let value = raw.trim();
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<i64>().ok()
}

/// Accept exact fractional GiB only when they resolve to whole bytes. Up to 30 decimal places
/// cover every bigint byte quota because GiB is 2^30. Never round a fractional byte.
fn parse_gib_to_bytes(raw: &str) -> Option<i64> {
    let value = raw.trim();
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    let whole = parse_uint(whole)?;
    if fraction.len() > 30 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = fraction.len() as u32;
    let numerator = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<i128>().ok()?
    };
    let fives = 5_i128.pow(n);
    if numerator % fives != 0 {
        return None;
    }
    let tail = i64::try_from((numerator / fives) * (1_i128 << (30 - n))).ok()?;
    let bytes = whole.checked_mul(GIB)?.checked_add(tail)?;
    (bytes > 0).then_some(bytes)
}
/// Converts an Mbps `speed_limit` request value into the canonical `plans.speed_limit_bps` column,
/// which stores **bytes per second** (1 Mbps = 125 000 B/s).
fn parse_mbps_to_bytes_per_second(raw: &str) -> Option<i64> {
    parse_uint(raw)?.checked_mul(BYTES_PER_SECOND_PER_MBPS)
}

fn normalize_period(key: &str) -> Option<&'static str> {
    for (legacy, period) in LEGACY_PERIODS {
        if legacy == key {
            return Some(period);
        }
    }
    for period in MAIN_PERIOD_PRIORITY {
        if period == key {
            return Some(period);
        }
    }
    (key == "reset_traffic").then_some("reset_traffic")
}

fn period_days(period: &str) -> Option<i32> {
    match period {
        "monthly" => Some(30),
        "quarterly" => Some(90),
        "half_yearly" => Some(180),
        "yearly" => Some(365),
        "two_yearly" => Some(730),
        "three_yearly" => Some(1095),
        // Legacy compatibility field only; commerce uses lifetime = true.
        "onetime" => Some(3650),
        _ => None,
    }
}

/// Maps an accepted native `interval_days` to its canonical `plan_prices.period`. Only the seven
/// upstream durations are stored; 3650 is the legacy `onetime` mapping, never a real ten-year term
/// (commerce permanence is `lifetime = true`).
fn interval_days_period(interval_days: i32) -> Option<&'static str> {
    match interval_days {
        30 => Some("monthly"),
        90 => Some("quarterly"),
        180 => Some("half_yearly"),
        365 => Some("yearly"),
        730 => Some("two_yearly"),
        1095 => Some("three_yearly"),
        3650 => Some("onetime"),
        _ => None,
    }
}

/// Bytes/second -> Mbps, matching the node wire exactly (`ceil(B/s * 8 / 1e6)` == `ceil(B/s /
/// 125 000)`). The conversion is delegated to the shared helper so panel and node cannot drift;
/// `<= 0` stays the `null` unlimited sentinel.
fn speed_limit_mbps(speed_limit_bps: i64) -> Value {
    let mbps = mbps_from_bytes_per_second(speed_limit_bps);
    if mbps <= 0 { Value::Null } else { json!(mbps) }
}

/// Pure capacity predicate mirroring [`CAPACITY_SQL`]: `assigned` is unexpired assignments and
/// `held` the unexpired pending orders not already covered by them.
fn capacity_available(capacity_limit: Option<i32>, assigned: i64, held: i64) -> bool {
    match capacity_limit {
        None => true,
        Some(limit) => assigned.saturating_add(held) < i64::from(limit),
    }
}

/// Builds the upstream plan payload from a `plans` row plus its `plan_prices` map (period ->
/// `amount_minor`). Shared with the order endpoints: the row must expose the columns selected by
/// `PLAN_COLUMNS`.
pub(crate) fn xboard_plan_resource(row: &PgRow, prices: Value) -> Value {
    let traffic_limit_bytes = row
        .try_get::<i64, _>("traffic_limit_bytes")
        .unwrap_or_default();
    let speed_limit_bps = row.try_get::<i64, _>("speed_limit_bps").unwrap_or_default();
    let mut plan = json!({
        "id": row.try_get::<i64, _>("compat_plan_id").unwrap_or_default(),
        "group_id": Value::Null,
        "name": row.try_get::<String, _>("name").unwrap_or_default(),
        "tags": row.try_get::<Value, _>("tags").unwrap_or_else(|_| json!([])),
        "content": row.try_get::<String, _>("description").unwrap_or_default(),
        "capacity_limit": row.try_get::<Option<i32>, _>("capacity_limit").ok().flatten(),
        "transfer_enable": traffic_limit_bytes / GIB,
        "speed_limit": speed_limit_mbps(speed_limit_bps),
        "device_limit": row.try_get::<Option<i32>, _>("device_limit").ok().flatten(),
        "show": row.try_get::<bool, _>("is_visible").unwrap_or(false),
        "sell": row.try_get::<bool, _>("sell").unwrap_or(false),
        "renew": row.try_get::<bool, _>("renew").unwrap_or(false),
        "reset_traffic_method": row.try_get::<Option<i16>, _>("reset_traffic_method").ok().flatten(),
        "sort": row.try_get::<i32, _>("sort").unwrap_or_default(),
        "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
        "updated_at": row.try_get::<i64, _>("updated_at").unwrap_or_default(),
    });
    for (legacy, period) in LEGACY_PERIODS {
        let amount = prices.get(period).and_then(Value::as_i64);
        plan[legacy] = amount.map_or(Value::Null, |value| json!(value));
    }
    plan
}

/// Column list shared by every plan read. `users_count` is every current assignment and
/// `active_users_count` its enabled/unexpired subset (for display). Capacity uses its own pair:
/// `capacity_user_count` counts *unexpired* assignments regardless of `status` (a disabled user
/// still holds paid capacity), and `capacity_hold_count` counts unexpired pending orders that are
/// not already represented by such an assignment.
const PLAN_COLUMNS: &str = "SELECT p.id, p.compat_plan_id, p.name, p.description, p.tags, \
     p.capacity_limit, p.traffic_limit_bytes, p.speed_limit_bps, p.device_limit, p.is_active, \
     p.is_visible, p.sell, p.renew, p.reset_traffic_method, p.sort, \
     FLOOR(EXTRACT(EPOCH FROM p.created_at))::bigint AS created_at, \
     FLOOR(EXTRACT(EPOCH FROM p.updated_at))::bigint AS updated_at, \
     (SELECT count(*) FROM users u WHERE u.current_plan_id = p.id) AS users_count, \
     (SELECT count(*) FROM users ua WHERE ua.current_plan_id = p.id AND ua.status > 0 \
          AND (ua.expires_at IS NULL OR ua.expires_at > now())) AS active_users_count, \
     (SELECT count(*) FROM orders o WHERE o.plan_id = p.id AND o.status = 'pending' \
          AND o.expires_at > now()) AS pending_orders_count, \
     (SELECT count(*) FROM users uc WHERE uc.current_plan_id = p.id \
          AND (uc.expires_at IS NULL OR uc.expires_at > now())) AS capacity_user_count, \
     (SELECT count(*) FROM orders oh WHERE oh.plan_id = p.id AND oh.status = 'pending' \
          AND oh.expires_at > now() \
          AND NOT EXISTS (SELECT 1 FROM users uh WHERE uh.id = oh.user_id AND uh.current_plan_id = p.id \
               AND (uh.expires_at IS NULL OR uh.expires_at > now()))) AS capacity_hold_count, \
     COALESCE((SELECT jsonb_object_agg(pp.period, pp.amount_minor) FROM plan_prices pp WHERE pp.plan_id = p.id), '{}'::jsonb) AS prices \
     FROM plans p";

/// Capacity occupation, fixed in step with the order-create path: unexpired assignments on the
/// plan (a disabled account still occupies paid capacity, so `status` is not consulted here) plus
/// pending orders whose user is *not* already one of those assignments, and only while that order
/// is unexpired (`expires_at > now()`). A renewing holder's own
/// reservation is therefore not counted twice, while an expired holder's new order still is.
const CAPACITY_SQL: &str = "(p.capacity_limit IS NULL OR p.capacity_limit > \
     (SELECT count(*) FROM users cu WHERE cu.current_plan_id = p.id \
          AND (cu.expires_at IS NULL OR cu.expires_at > now())) \
   + (SELECT count(*) FROM orders co WHERE co.plan_id = p.id AND co.status = 'pending' \
          AND co.expires_at > now() \
          AND NOT EXISTS (SELECT 1 FROM users cu2 WHERE cu2.id = co.user_id AND cu2.current_plan_id = p.id \
               AND (cu2.expires_at IS NULL OR cu2.expires_at > now()))))";

fn row_prices(row: &PgRow) -> Value {
    row.try_get::<Value, _>("prices")
        .unwrap_or_else(|_| json!({}))
}

fn plan_items(rows: &[PgRow]) -> Vec<Value> {
    rows.iter()
        .map(|row| xboard_plan_resource(row, row_prices(row)))
        .collect()
}

/// Admin-only join: no metadata/group information is added to public or order resources. Compare
/// UUID text instead of casting untrusted legacy metadata. RLS plus the explicit tenant join
/// prevent cross-tenant references. JSON has no FK: later group deletion remains possible.
fn admin_plan_columns() -> String {
    PLAN_COLUMNS.replacen(
        "SELECT p.id,",
        "SELECT p.metadata AS admin_metadata, ag.compat_group_id AS admin_group_id, ag.name AS admin_group_name, p.id,",
        1,
    ) + " LEFT JOIN node_groups AS ag ON ag.tenant_id = p.tenant_id \
         AND ag.tenant_id = sevenboard_tenant_or_null() \
         AND ag.id::text = p.metadata->'sevenboard.admin_skin.plan_group.v1'->>'id'"
}

fn major_prices(prices: &Value) -> Value {
    let mut result = serde_json::Map::new();
    for (_, period) in LEGACY_PERIODS {
        let amount = prices.get(period).and_then(Value::as_i64);
        result.insert(
            period.to_owned(),
            amount.map_or(Value::Null, |minor| {
                json!(format!("{}.{:02}", minor / 100, minor % 100))
            }),
        );
    }
    Value::Object(result)
}

/// Exact terminating decimal of an integer quantity / a power-of-two denominator. Strings avoid
/// JS/JSON floating-point rounding (especially arbitrary byte quotas near bigint's upper bound).
#[cfg(test)]
fn gib_decimal(bytes: i64) -> String {
    let whole = bytes / GIB;
    let remainder = bytes % GIB;
    if remainder == 0 {
        return whole.to_string();
    }
    let fraction = format!("{:030}", i128::from(remainder) * 5_i128.pow(30));
    format!("{whole}.{}", fraction.trim_end_matches('0'))
}

fn admin_plan_resource(row: &PgRow) -> Value {
    let prices = row_prices(row);
    let mut item = xboard_plan_resource(row, prices.clone());
    item["prices"] = major_prices(&prices);
    let metadata = row
        .try_get::<Value, _>("admin_metadata")
        .unwrap_or(Value::Null);
    let group_id = row
        .try_get::<Option<i64>, _>("admin_group_id")
        .ok()
        .flatten()
        .or_else(|| {
            metadata
                .get(ADMIN_GROUP_KEY)?
                .get("compat_group_id")?
                .as_i64()
        })
        .map(|id| json!(id))
        // Malformed/imported reserved data is also never silently turned into an empty selector.
        // The editor accepts a string, but save rejects it until explicitly corrected/cleared.
        .unwrap_or_else(|| {
            metadata.get(ADMIN_GROUP_KEY).map_or(Value::Null, |group| {
                json!(
                    group
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("invalid-group-reference")
                )
            })
        });
    item["group_id"] = group_id.clone();
    item["group"] = if group_id.is_null() {
        Value::Null
    } else {
        json!({
            "id": group_id,
            "name": row.try_get::<Option<String>, _>("admin_group_name").ok().flatten(),
        })
    };
    item
}
fn admin_plan_items(rows: &[PgRow]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let mut item = admin_plan_resource(row);
            if let Value::Object(map) = &mut item {
                let users = row.try_get::<i64, _>("users_count").unwrap_or_default();
                let active = row
                    .try_get::<i64, _>("active_users_count")
                    .unwrap_or_default();
                let pending = row
                    .try_get::<i64, _>("pending_orders_count")
                    .unwrap_or_default();
                map.insert("users_count".to_owned(), json!(users));
                map.insert("active_users_count".to_owned(), json!(active));
                map.insert("pending_orders_count".to_owned(), json!(pending));
            }
            item
        })
        .collect()
}

#[derive(Debug, Deserialize)]
pub(crate) struct PlanQuery {
    pub(crate) id: Option<i64>,
}

/// Guest and user listings share one filter: an enabled, visible, sellable plan that still has
/// capacity. Upstream's guest and user `getAvailablePlans` are the same query.
const LIST_FILTER: &str = "p.is_active AND p.is_visible AND p.sell";

async fn plan_list(pool: &PgPool) -> Result<Vec<Value>, Response> {
    let sql = format!(
        "{} WHERE {} AND {} \
         ORDER BY p.sort ASC, p.compat_plan_id ASC LIMIT $1",
        PLAN_COLUMNS, LIST_FILTER, CAPACITY_SQL
    );
    let rows = db_query(&sql)
        .bind(ADMIN_FETCH_LIMIT)
        .fetch_all(pool)
        .await
        .map_err(|_| db_down())?;
    Ok(plan_items(&rows))
}

pub(crate) async fn xboard_plan_guest_fetch(
    State(state): State<AppState>,
    Query(_query): Query<PlanQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    // Guests never address a single plan by id upstream; only the sellable list is served.
    match plan_list(pool).await {
        Ok(plans) => passport_ok(json!(plans)),
        Err(response) => response,
    }
}

pub(crate) async fn xboard_plan_user_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PlanQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(id) = query.id else {
        return match plan_list(pool).await {
            Ok(plans) => passport_ok(json!(plans)),
            Err(response) => response,
        };
    };
    if id < 1 {
        return missing();
    }
    let sql = format!("{} WHERE p.compat_plan_id = $1 LIMIT 1", PLAN_COLUMNS);
    let row = match db_query(&sql).bind(id).fetch_optional(pool).await {
        Ok(Some(row)) => row,
        Ok(None) => return missing(),
        Err(_) => return db_down(),
    };
    let plan_uuid = row.try_get::<Uuid, _>("id").unwrap_or_default();
    let current_plan = match db_query("SELECT current_plan_id FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row
            .try_get::<Option<Uuid>, _>("current_plan_id")
            .ok()
            .flatten(),
        Ok(None) => return passport_fail(StatusCode::FORBIDDEN, "未登录或登陆已过期"),
        Err(_) => return db_down(),
    };
    let renew = row.try_get::<bool, _>("renew").unwrap_or(false);
    let active = row.try_get::<bool, _>("is_active").unwrap_or(false);
    let show = row.try_get::<bool, _>("is_visible").unwrap_or(false);
    let sell = row.try_get::<bool, _>("sell").unwrap_or(false);
    let capacity = row
        .try_get::<Option<i32>, _>("capacity_limit")
        .ok()
        .flatten();
    let capacity_users = row
        .try_get::<i64, _>("capacity_user_count")
        .unwrap_or_default();
    let holds = row
        .try_get::<i64, _>("capacity_hold_count")
        .unwrap_or_default();
    // A disabled plan is never offered, even to a caller who already holds it (upstream gates
    // `show`/`sell`; the native `is_active` flag must not be bypassed). Renewing the caller's own
    // plan is allowed by `renew` alone; anything else must be on sale with capacity left.
    let available = if current_plan == Some(plan_uuid) {
        active && renew
    } else {
        active && show && sell && capacity_available(capacity, capacity_users, holds)
    };
    if !available {
        return missing();
    }
    passport_ok(xboard_plan_resource(&row, row_prices(&row)))
}

#[derive(Debug, Deserialize)]
pub(crate) struct AdminPlanFetchQuery {
    pub(crate) id: Option<i64>,
}

pub(crate) async fn xboard_admin_plan_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminPlanFetchQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    if let Err(response) = plans_admin(&headers, pool).await {
        return response;
    }
    if let Some(id) = query.id {
        if id < 1 {
            return missing();
        }
        let sql = format!(
            "{} WHERE p.compat_plan_id = $1 AND p.tenant_id=sevenboard_tenant_or_null() LIMIT 1",
            admin_plan_columns()
        );
        let row = match db_query(&sql).bind(id).fetch_optional(pool).await {
            Ok(Some(row)) => row,
            Ok(None) => return missing(),
            Err(_) => return db_down(),
        };
        return passport_ok(admin_plan_resource(&row));
    }
    let sql = format!(
        "{} WHERE p.tenant_id=sevenboard_tenant_or_null() ORDER BY p.sort ASC, p.compat_plan_id ASC LIMIT $1",
        admin_plan_columns()
    );
    let rows = match db_query(&sql).bind(ADMIN_FETCH_LIMIT).fetch_all(pool).await {
        Ok(rows) => rows,
        Err(_) => return db_down(),
    };
    passport_ok(json!(admin_plan_items(&rows)))
}

/// One explicit price mutation; absent fields are never touched.
enum PriceChange {
    Set(&'static str, i64),
    Clear(&'static str),
}

struct PlanInput {
    group: Option<Option<i64>>,
    prices_present: bool,
    name_present: bool,
    transfer_present: bool,
    name: String,
    content_present: bool,
    content: Option<String>,
    transfer_bytes: i64,
    speed_present: bool,
    speed_bps: i64,
    device_present: bool,
    device_limit: Option<i32>,
    capacity_present: bool,
    capacity_limit: Option<i32>,
    reset_present: bool,
    reset_method: Option<i16>,
    tags_present: bool,
    tags: Value,
    show_present: bool,
    show: bool,
    sell_present: bool,
    sell: bool,
    renew_present: bool,
    renew: bool,
    force_update: bool,
    price_changes: Vec<PriceChange>,
}

fn validate_plan(map: &serde_json::Map<String, Value>) -> Result<PlanInput, &'static str> {
    for key in [
        "speed_limit",
        "device_limit",
        "capacity_limit",
        "reset_traffic_method",
    ] {
        if map.get(key).is_some_and(|value| {
            !matches!(value, Value::Null | Value::String(_) | Value::Number(_))
        }) {
            return Err("限制字段格式不正确");
        }
    }
    let editing = parse_id(map).is_some();
    let name_present = map.contains_key("name");
    let transfer_present = map.contains_key("transfer_enable");
    let name = text(map, "name").trim().to_owned();
    if (name_present || !editing) && (name.is_empty() || name.chars().count() > NAME_MAX) {
        return Err("套餐名称不能为空或过长");
    }
    let transfer_bytes = if !transfer_present && editing {
        0 // restored from the locked row before UPDATE/force_update
    } else {
        let raw = text(map, "transfer_enable");
        if editing && parse_uint(&raw) == Some(0) {
            0 // permit the existing floor-to-zero projection; never clear a positive quota
        } else {
            parse_gib_to_bytes(&raw).ok_or("流量配额必须为大于 0 的整数")?
        }
    };
    let group = match map.get("group_id") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(value)) if value.trim().is_empty() => Some(None),
        Some(Value::String(_) | Value::Number(_)) => Some(Some(
            parse_uint(&text(map, "group_id"))
                .filter(|id| *id > 0)
                .ok_or("权限组ID格式不正确")?,
        )),
        _ => return Err("权限组ID格式不正确"),
    };

    let (content_present, content) = if map.contains_key("content") {
        let value = text(map, "content");
        if value.len() > CONTENT_MAX_BYTES {
            return Err("套餐描述过长");
        }
        (true, Some(value))
    } else {
        (false, None)
    };

    let (speed_present, speed_bps) = if map.contains_key("speed_limit") {
        let raw = text(map, "speed_limit");
        if raw.trim().is_empty() {
            (true, 0)
        } else {
            (
                true,
                parse_mbps_to_bytes_per_second(&raw).ok_or("速度限制必须为非负整数(Mbps)")?,
            )
        }
    } else {
        (false, 0)
    };

    let (device_present, device_limit) = if map.contains_key("device_limit") {
        let raw = text(map, "device_limit");
        if raw.trim().is_empty() {
            (true, None)
        } else {
            let value = parse_uint(&raw).ok_or("设备数量限制必须为非负整数")?;
            let limit = if value == 0 {
                None
            } else {
                Some(i32::try_from(value).map_err(|_| "设备数量限制超出范围")?)
            };
            (true, limit)
        }
    } else {
        (false, None)
    };

    let (capacity_present, capacity_limit) = if map.contains_key("capacity_limit") {
        let raw = text(map, "capacity_limit");
        if raw.trim().is_empty() {
            (true, None)
        } else {
            let value = parse_uint(&raw).ok_or("容量限制必须为非负整数")?;
            (
                true,
                Some(i32::try_from(value).map_err(|_| "容量限制超出范围")?),
            )
        }
    } else {
        (false, None)
    };

    let (reset_present, reset_method) = if map.contains_key("reset_traffic_method") {
        let raw = text(map, "reset_traffic_method");
        if raw.trim().is_empty() {
            (true, None)
        } else {
            let value = parse_uint(&raw).ok_or("流量重置方式格式不正确")?;
            if value > 4 {
                return Err("流量重置方式格式不正确");
            }
            (true, Some(value as i16))
        }
    } else {
        (false, None)
    };

    let (tags_present, tags) = if map.contains_key("tags") {
        let tags = parse_tags(map.get("tags").unwrap()).ok_or("标签格式不正确")?;
        if !bounded_json(&tags, TAGS_MAX_BYTES) {
            return Err("标签格式不正确");
        }
        (true, tags)
    } else {
        (false, json!([]))
    };

    let (show_present, show) = read_flag(map, "show")?;
    let (sell_present, sell) = read_flag(map, "sell")?;
    let (renew_present, renew) = read_flag(map, "renew")?;
    let (_, force_update) = read_flag(map, "force_update")?;

    let mut changes: Vec<PriceChange> = Vec::new();
    let mut seen: HashSet<&'static str> = HashSet::new();
    for (legacy, period) in LEGACY_PERIODS {
        if !map.contains_key(legacy) {
            continue;
        }
        let raw = text(map, legacy);
        let change = if raw.trim().is_empty() {
            PriceChange::Clear(period)
        } else {
            PriceChange::Set(period, parse_minor(&raw).ok_or("价格必须为非负整数(分)")?)
        };
        if !seen.insert(period) {
            return Err("价格参数冲突");
        }
        changes.push(change);
    }

    if map.contains_key("prices") {
        let value = map.get("prices").unwrap();
        let object = match value {
            Value::Object(_) => value.clone(),
            Value::Null => json!({}),
            Value::String(encoded) => serde_json::from_str::<Value>(encoded)
                .ok()
                .filter(Value::is_object)
                .ok_or("价格配置格式错误")?,
            _ => return Err("价格配置格式错误"),
        };
        if let Some(object) = object.as_object() {
            for (key, raw) in object {
                let period = normalize_period(key).ok_or("不支持的订阅周期")?;
                // Null is an unset UI initial value, not the explicit empty-string clear.
                if !seen.insert(period) {
                    return Err("价格参数冲突");
                }
                let amount = match raw {
                    Value::Null => continue,
                    Value::String(encoded) if encoded.trim().is_empty() => None,
                    Value::String(encoded) => {
                        Some(decimal_to_minor(encoded).ok_or("价格必须为非负数字")?)
                    }
                    Value::Number(number) => {
                        Some(decimal_to_minor(&number.to_string()).ok_or("价格必须为非负数字")?)
                    }
                    _ => return Err("价格必须为非负数字"),
                };
                let change = match amount {
                    Some(amount) => PriceChange::Set(period, amount),
                    None => PriceChange::Clear(period),
                };
                changes.push(change);
            }
        }
    }

    Ok(PlanInput {
        group,
        prices_present: map.contains_key("prices"),
        name_present,
        transfer_present,
        name,
        content_present,
        content,
        transfer_bytes,
        speed_present,
        speed_bps,
        device_present,
        device_limit,
        capacity_present,
        capacity_limit,
        reset_present,
        reset_method,
        tags_present,
        tags,
        show_present,
        show,
        sell_present,
        sell,
        renew_present,
        renew,
        force_update,
        price_changes: changes,
    })
}

/// Scoped raw-number handling: enabling raw_value does not alter Value/SQL JSON semantics.
/// Duplicate keys are rejected before a map can silently overwrite an accounting input.
struct RawFields(Vec<(String, Box<serde_json::value::RawValue>)>);

impl<'de> serde::Deserialize<'de> for RawFields {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FieldsVisitor;
        impl<'de> serde::de::Visitor<'de> for FieldsVisitor {
            type Value = RawFields;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an object with unique keys")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<RawFields, M::Error> {
                let mut fields = Vec::new();
                let mut keys = HashSet::new();
                while let Some((key, value)) =
                    map.next_entry::<String, Box<serde_json::value::RawValue>>()?
                {
                    if !keys.insert(key.clone()) {
                        return Err(serde::de::Error::custom("duplicate key"));
                    }
                    fields.push((key, value));
                }
                Ok(RawFields(fields))
            }
        }
        deserializer.deserialize_map(FieldsVisitor)
    }
}

/// Preserve the numeric token as text and use the same strict decimal/integer validators as
/// quoted prices. In particular, JSON exponent notation must not be normalized into valid money.
fn raw_price_value(raw: &serde_json::value::RawValue, major: bool) -> Option<Value> {
    let token = raw.get();
    if token.starts_with('"') || token == "null" {
        return serde_json::from_str(token).ok();
    }
    if major {
        decimal_to_minor(token)?;
    } else {
        parse_minor(token)?;
    }
    Some(json!(token))
}
fn raw_prices(raw: &str) -> Option<Value> {
    if raw == "null" {
        return Some(Value::Null);
    }
    let encoded: String;
    let raw = if raw.starts_with('"') {
        encoded = serde_json::from_str(raw).ok()?;
        encoded.as_str()
    } else {
        raw
    };
    let RawFields(fields) = serde_json::from_str(raw).ok()?;
    let mut result = serde_json::Map::new();
    for (key, value) in fields {
        result.insert(key, raw_price_value(&value, true)?);
    }
    Some(Value::Object(result))
}

fn parse_plan_body(headers: &HeaderMap, body: &Bytes) -> Option<serde_json::Map<String, Value>> {
    if body.len() > 64 * 1024 {
        return None;
    }
    let content_type = headers
        .get(CONTENT_TYPE)?
        .to_str()
        .ok()?
        .to_ascii_lowercase();
    if content_type.starts_with("application/json") {
        let RawFields(fields) = serde_json::from_slice(body).ok()?;
        let mut result = serde_json::Map::new();
        for (key, value) in fields {
            let parsed = if key == "prices" {
                raw_prices(value.get())?
            } else if key == "transfer_enable"
                && !value.get().starts_with('"')
                && value.get() != "null"
            {
                json!(value.get())
            } else if LEGACY_PERIODS.iter().any(|(legacy, _)| *legacy == key) {
                raw_price_value(&value, false)?
            } else {
                serde_json::from_str(value.get()).ok()?
            };
            result.insert(key, parsed);
        }
        Some(result)
    } else if content_type.starts_with("application/x-www-form-urlencoded") {
        let mut result = serde_json::Map::new();
        for (key, value) in url::form_urlencoded::parse(body) {
            if result.contains_key(key.as_ref()) {
                return None;
            }
            let value = if key == "prices" {
                raw_prices(value.trim())?
            } else {
                json!(value.as_ref())
            };
            result.insert(key.into_owned(), value);
        }
        Some(result)
    } else {
        None
    }
}
fn read_flag(
    map: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<(bool, bool), &'static str> {
    if map.contains_key(key) {
        Ok((true, parse_flag(&text(map, key)).ok_or("状态必须为布尔值")?))
    } else {
        Ok((false, false))
    }
}

/// Reject clearing the complete stored price table. Missing prices keeps
/// every row. Null is an unset UI value; only an empty string is a per-period clear.
fn reconcile_prices(
    input: &mut PlanInput,
    prices: &HashMap<String, i64>,
) -> Result<(), &'static str> {
    // Null/absent is not a clear. Any nested blank-only payload is ambiguous, even if sparse:
    // real single-field UI clears include the remaining filled values. Legacy-only clears retain
    // their original semantics and are not subject to this nested-table insurance.
    let has_clear = input
        .price_changes
        .iter()
        .any(|change| matches!(change, PriceChange::Clear(_)));
    let has_set = input
        .price_changes
        .iter()
        .any(|change| matches!(change, PriceChange::Set(_, _)));
    if input.prices_present && !prices.is_empty() && has_clear && !has_set {
        return Err("不能通过空价格表清除已有价格，请逐项编辑");
    }
    input.price_changes.retain(|change| match change {
        PriceChange::Set(period, amount) => prices.get(*period) != Some(amount),
        PriceChange::Clear(period) => prices.contains_key(*period),
    });
    Ok(())
}
/// Applies the explicit price mutations. Only the named period rows change; an untouched period
/// keeps its stored row, and a cleared period is deleted deliberately.
async fn apply_price_changes(
    conn: &mut sqlx_postgres::PgConnection,
    plan_id: Uuid,
    changes: &[PriceChange],
) -> Result<bool, ()> {
    let mut changed = false;
    for change in changes {
        let result = match change {
            PriceChange::Set(period, amount) => db_query(
                "INSERT INTO plan_prices (plan_id, period, amount_minor) VALUES ($1, $2, $3) \
                 ON CONFLICT (tenant_id, plan_id, period) DO UPDATE SET amount_minor = EXCLUDED.amount_minor \
                 WHERE plan_prices.amount_minor IS DISTINCT FROM EXCLUDED.amount_minor",
            )
            .bind(plan_id)
            .bind(*period)
            .bind(*amount)
            .execute(&mut *conn)
            .await
            .map(|result| result.rows_affected() > 0),
            PriceChange::Clear(period) => {
                db_query("DELETE FROM plan_prices WHERE plan_id = $1 AND period = $2")
                    .bind(plan_id)
                    .bind(*period)
                    .execute(&mut *conn)
                    .await
                    .map(|result| result.rows_affected() > 0)
            }
        };
        changed |= result.map_err(|_| ())?;
    }
    Ok(changed)
}

/// Re-derives the legacy single price from the current price rows so native subscription/order
/// flows keep a coherent `price_minor` / `interval_days`. Leaves them untouched when no usable
/// (non-reset) period remains.
async fn refresh_main_price(
    conn: &mut sqlx_postgres::PgConnection,
    plan_id: Uuid,
) -> Result<(), ()> {
    let rows = db_query("SELECT period, amount_minor FROM plan_prices WHERE plan_id = $1 AND tenant_id = sevenboard_tenant_or_null()")
        .bind(plan_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(|_| ())?;
    let prices: Vec<(String, i64)> = rows
        .iter()
        .map(|row| {
            (
                row.try_get::<String, _>("period").unwrap_or_default(),
                row.try_get::<i64, _>("amount_minor").unwrap_or_default(),
            )
        })
        .collect();
    for period in MAIN_PERIOD_PRIORITY {
        if let Some((_, amount)) = prices.iter().find(|(name, _)| name.as_str() == period) {
            let days = period_days(period).unwrap_or(30);
            db_query("UPDATE plans SET price_minor = $2, interval_days = $3 WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null()")
                .bind(plan_id)
                .bind(*amount)
                .bind(days)
                .execute(&mut *conn)
                .await
                .map_err(|_| ())?;
            return Ok(());
        }
    }
    Ok(())
}

async fn audit_write(
    conn: &mut sqlx_postgres::PgConnection,
    admin_id: i64,
    action: &str,
    resource_id: &str,
    details: Value,
) -> Result<(), ()> {
    db_query(
        "INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) \
         SELECT sevenboard_tenant_or_null(), $1, $2, 'plan', $3, 'success', $4 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .bind(admin_id)
    .bind(action)
    .bind(resource_id)
    .bind(details)
    .execute(&mut *conn)
    .await
    .map_err(|_| ())
    .and_then(|result| if result.rows_affected() == 1 { Ok(()) } else { Err(()) })
}

fn native_metadata(mut incoming: Value, old: &Value) -> Result<Value, &'static str> {
    if incoming
        .get(ADMIN_GROUP_KEY)
        .is_some_and(|value| Some(value) != old.get(ADMIN_GROUP_KEY))
    {
        return Err("invalid_plan_fields");
    }
    if let Some(group) = old.get(ADMIN_GROUP_KEY) {
        incoming
            .as_object_mut()
            .ok_or("invalid_plan_fields")?
            .insert(ADMIN_GROUP_KEY.to_owned(), group.clone());
    }
    Ok(incoming)
}
/// Shared native plan create/update: the same validation and base-field write the admin console
/// used, plus the legacy-period price row. Only the payload's own period is written (no other
/// `plan_prices` row is deleted and no second price model is introduced); `refresh_main_price`
/// then re-derives the legacy `price_minor` / `interval_days`. Errors are the stable native codes
/// surfaced verbatim by the thin admin adapter.
pub(crate) async fn save_native_plan(
    pool: &PgPool,
    payload: &PlanSaveRequest,
    admin_id: i64,
) -> Result<Value, &'static str> {
    if !valid_plan_slug(payload.slug.trim())
        || !bounded_text(payload.name.trim(), 160)
        || payload.description.len() > 4_000
        || !(0..=MAX_AMOUNT_MINOR).contains(&payload.price_minor)
        || payload.traffic_limit_bytes < 0
        || payload.speed_limit_bps < 0
        || payload
            .metadata
            .as_ref()
            .is_some_and(|metadata| !bounded_json(metadata, 64 * 1024))
    {
        return Err("invalid_plan_fields");
    }
    let Some(period) = interval_days_period(payload.interval_days) else {
        return Err("invalid_plan_fields");
    };
    let slug = payload.slug.trim().to_owned();
    let name = payload.name.trim().to_owned();
    let description = payload.description.trim().to_owned();
    let metadata = payload.metadata.clone().unwrap_or_else(|| json!({}));
    let is_active = payload.is_active.unwrap_or(true);
    let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
    let plan_id = payload.id.unwrap_or_else(Uuid::new_v4);
    let action = if payload.id.is_some() {
        "plan.update"
    } else {
        "plan.create"
    };
    // Native metadata replacement must not delete or forge the admin-only reserved reference.
    let metadata = if payload.id.is_some() {
        let row = db_query("SELECT metadata FROM plans WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE")
            .bind(plan_id).fetch_optional(&mut *tx).await
            .map_err(|_| "database_unavailable")?.ok_or("plan_not_found")?;
        let old: Value = row
            .try_get("metadata")
            .map_err(|_| "database_unavailable")?;
        native_metadata(metadata, &old)?
    } else {
        native_metadata(metadata, &json!({}))?
    };
    let row = if payload.id.is_some() {
        db_query(
            "UPDATE plans SET slug = $1, name = $2, description = $3, price_minor = $4, \
                    interval_days = $5, traffic_limit_bytes = $6, speed_limit_bps = $7, \
                    is_active = $8, metadata = $9, updated_at = now() \
             WHERE id = $10 RETURNING id, updated_at::text",
        )
        .bind(&slug)
        .bind(&name)
        .bind(&description)
        .bind(payload.price_minor)
        .bind(payload.interval_days)
        .bind(payload.traffic_limit_bytes)
        .bind(payload.speed_limit_bps)
        .bind(is_active)
        .bind(metadata)
        .bind(plan_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| "plan_save_rejected")?
        .ok_or("plan_not_found")?
    } else {
        db_query(
            "INSERT INTO plans (id, slug, name, description, price_minor, interval_days, traffic_limit_bytes, speed_limit_bps, is_active, metadata) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
             RETURNING id, updated_at::text",
        )
        .bind(plan_id)
        .bind(&slug)
        .bind(&name)
        .bind(&description)
        .bind(payload.price_minor)
        .bind(payload.interval_days)
        .bind(payload.traffic_limit_bytes)
        .bind(payload.speed_limit_bps)
        .bind(is_active)
        .bind(metadata)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| "plan_save_rejected")?
    };
    apply_price_changes(
        &mut tx,
        plan_id,
        &[PriceChange::Set(period, payload.price_minor)],
    )
    .await
    .map_err(|_| "plan_save_rejected")?;
    refresh_main_price(&mut tx, plan_id)
        .await
        .map_err(|_| "plan_save_rejected")?;
    let details = json!({
        "slug": slug,
        "price_minor": payload.price_minor,
        "interval_days": payload.interval_days,
        "traffic_limit_bytes": payload.traffic_limit_bytes,
        "speed_limit_bps": payload.speed_limit_bps,
        "is_active": is_active,
    });
    audit_write(&mut tx, admin_id, action, &plan_id.to_string(), details)
        .await
        .map_err(|_| "audit_write_failed")?;
    tx.commit().await.map_err(|_| "database_unavailable")?;
    Ok(json!({
        "id": row.try_get::<Uuid, _>("id").unwrap_or(plan_id),
        "slug": slug,
        "name": name,
        "is_active": is_active,
        "updated_at": row.try_get::<String, _>("updated_at").unwrap_or_default(),
    }))
}

pub(crate) async fn xboard_admin_plan_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match plans_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_plan_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    let input = match validate_plan(&map) {
        Ok(input) => input,
        Err(message) => return bad(message),
    };
    let id = parse_id(&map);
    if map.get("id").is_some_and(|value| !value.is_null()) && id.is_none() {
        return bad("订阅ID格式不正确");
    }
    save_plan_row(pool, admin_id, id, input).await
}

async fn save_plan_row(
    pool: &PgPool,
    admin_id: i64,
    id: Option<i64>,
    mut input: PlanInput,
) -> Response {
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    // Lock the plan before reading metadata/prices so validation and mutation see one version.
    let old = if let Some(id) = id {
        match db_query("SELECT id, name, metadata, traffic_limit_bytes, speed_limit_bps, device_limit FROM plans WHERE compat_plan_id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE")
            .bind(id).fetch_optional(&mut *tx).await {
                Ok(Some(row)) => Some(row), Ok(None) => return missing(), Err(_) => return db_down(),
            }
    } else {
        None
    };
    let mut metadata = old
        .as_ref()
        .and_then(|row| row.try_get::<Value, _>("metadata").ok())
        .unwrap_or_else(|| json!({}));
    if input.group.flatten().is_some() && !metadata.is_object() {
        return bad("套餐元数据不是对象，不能添加权限组");
    }
    let metadata_changed = input.group.is_some();
    if let Some(group) = input.group {
        if let Some(compat) = group {
            let group_row = match db_query("SELECT id, compat_group_id FROM node_groups WHERE compat_group_id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR KEY SHARE")
                .bind(compat).fetch_optional(&mut *tx).await {
                    Ok(Some(row)) => row, Ok(None) => return bad("权限组不存在"), Err(_) => return db_down(),
                };
            let uuid: Uuid = match group_row.try_get("id") {
                Ok(uuid) => uuid,
                Err(_) => return db_down(),
            };
            // Same compat id with a different UUID is not a valid stale-reference roundtrip.
            if let Some(stored) = metadata.get(ADMIN_GROUP_KEY)
                && stored.get("compat_group_id").and_then(Value::as_i64) == Some(compat)
                && stored.get("id").and_then(Value::as_str) != Some(uuid.to_string().as_str())
            {
                return bad("权限组引用已失效，请重新选择");
            }
            metadata[ADMIN_GROUP_KEY] = json!({"id": uuid, "compat_group_id": compat});
        } else if let Some(object) = metadata.as_object_mut() {
            object.remove(ADMIN_GROUP_KEY);
        }
    }
    if let Some(row) = &old {
        if !input.name_present {
            input.name = row.get("name");
        }
        let old_traffic: i64 = row.get("traffic_limit_bytes");
        if !input.transfer_present || input.transfer_bytes == (old_traffic / GIB) * GIB {
            input.transfer_bytes = old_traffic;
        } else if input.transfer_bytes == 0 {
            return bad("流量配额必须为大于 0 的整数");
        }
        let plan_id: Uuid = match row.try_get("id") {
            Ok(id) => id,
            Err(_) => return db_down(),
        };
        let rows = match db_query("SELECT period, amount_minor FROM plan_prices WHERE plan_id=$1 AND tenant_id=sevenboard_tenant_or_null()")
            .bind(plan_id).fetch_all(&mut *tx).await { Ok(rows) => rows, Err(_) => return db_down() };
        let prices: HashMap<String, i64> = rows
            .iter()
            .map(|row| (row.get("period"), row.get("amount_minor")))
            .collect();
        if let Err(message) = reconcile_prices(&mut input, &prices) {
            return bad(message);
        }
        // Older public speed projection rounds up. An unchanged projected value must not rewrite
        // an exact native B/s limit on a name-only save. force_update uses the preserved value too.
        let old_speed: i64 = row.get("speed_limit_bps");
        if !input.speed_present
            || Some(input.speed_bps)
                == mbps_from_bytes_per_second(old_speed).checked_mul(BYTES_PER_SECOND_PER_MBPS)
        {
            input.speed_bps = old_speed;
        }
        if !input.device_present {
            input.device_limit = row.get("device_limit");
        }
    }
    let (plan_id, compat_id, action) = if let Some(compat_id) = id {
        let updated = db_query(
            "UPDATE plans SET name = $2, \
                 description = CASE WHEN $3 THEN $4 ELSE description END, \
                 traffic_limit_bytes = $5, \
                 speed_limit_bps = CASE WHEN $6 THEN $7 ELSE speed_limit_bps END, \
                 device_limit = CASE WHEN $8 THEN $9 ELSE device_limit END, \
                 capacity_limit = CASE WHEN $10 THEN $11 ELSE capacity_limit END, \
                 reset_traffic_method = CASE WHEN $12 THEN $13 ELSE reset_traffic_method END, \
                 tags = CASE WHEN $14 THEN $15 ELSE tags END, \
                 is_visible = CASE WHEN $16 THEN $17 ELSE is_visible END, \
                 sell = CASE WHEN $18 THEN $19 ELSE sell END, \
                 renew = CASE WHEN $20 THEN $21 ELSE renew END, \
                 metadata = CASE WHEN $22 THEN $23 ELSE metadata END, \
                 updated_at = now() \
             WHERE compat_plan_id = $1 AND tenant_id=sevenboard_tenant_or_null() \
               AND ($24 OR \
                   ROW(name, description, traffic_limit_bytes, speed_limit_bps, device_limit, \
                       capacity_limit, reset_traffic_method, tags, is_visible, sell, renew, metadata) \
                   IS DISTINCT FROM \
                   ROW($2, CASE WHEN $3 THEN $4 ELSE description END, $5, \
                       CASE WHEN $6 THEN $7 ELSE speed_limit_bps END, \
                       CASE WHEN $8 THEN $9 ELSE device_limit END, \
                       CASE WHEN $10 THEN $11 ELSE capacity_limit END, \
                       CASE WHEN $12 THEN $13 ELSE reset_traffic_method END, \
                       CASE WHEN $14 THEN $15 ELSE tags END, \
                       CASE WHEN $16 THEN $17 ELSE is_visible END, \
                       CASE WHEN $18 THEN $19 ELSE sell END, \
                       CASE WHEN $20 THEN $21 ELSE renew END, \
                       CASE WHEN $22 THEN $23 ELSE metadata END) \
               ) RETURNING id",
        )
        .bind(compat_id)
        .bind(&input.name)
        .bind(input.content_present)
        .bind(input.content.clone())
        .bind(input.transfer_bytes)
        .bind(input.speed_present)
        .bind(input.speed_bps)
        .bind(input.device_present)
        .bind(input.device_limit)
        .bind(input.capacity_present)
        .bind(input.capacity_limit)
        .bind(input.reset_present)
        .bind(input.reset_method)
        .bind(input.tags_present)
        .bind(input.tags.clone())
        .bind(input.show_present)
        .bind(input.show)
        .bind(input.sell_present)
        .bind(input.sell)
        .bind(input.renew_present)
        .bind(input.renew)
        .bind(metadata_changed)
        .bind(metadata.clone())
        .bind(!input.price_changes.is_empty())
        .fetch_optional(&mut *tx)
        .await;
        match updated {
            Ok(Some(row)) => (
                row.try_get::<Uuid, _>("id").unwrap_or_default(),
                compat_id,
                "plan.update",
            ),
            // The row was already locked/existence-checked above. No RETURNING row means the
            // business fields and prices are identical: do not fire the updated_at row trigger.
            Ok(None) => (
                old.as_ref().unwrap().get::<Uuid, _>("id"),
                compat_id,
                "plan.update",
            ),
            Err(_) => return db_down(),
        }
    } else {
        let plan_id = Uuid::new_v4();
        let description = input.content.clone().unwrap_or_default();
        let show = if input.show_present { input.show } else { true };
        let sell = if input.sell_present { input.sell } else { true };
        let renew = if input.renew_present {
            input.renew
        } else {
            true
        };
        let created = db_query(
            "INSERT INTO plans (id, slug, name, description, price_minor, interval_days, \
                 traffic_limit_bytes, speed_limit_bps, is_active, is_visible, sell, renew, \
                 capacity_limit, device_limit, reset_traffic_method, tags, metadata) \
             VALUES ($1, $2, $3, $4, 0, 30, $5, $6, true, $7, $8, $9, $10, $11, $12, $13, $14) \
             RETURNING compat_plan_id",
        )
        .bind(plan_id)
        .bind(Uuid::new_v4().to_string())
        .bind(&input.name)
        .bind(&description)
        .bind(input.transfer_bytes)
        .bind(input.speed_bps)
        .bind(show)
        .bind(sell)
        .bind(renew)
        .bind(input.capacity_limit)
        .bind(input.device_limit)
        .bind(input.reset_method)
        .bind(input.tags.clone())
        .bind(metadata)
        .fetch_one(&mut *tx)
        .await;
        match created {
            Ok(row) => (
                plan_id,
                row.try_get::<i64, _>("compat_plan_id").unwrap_or_default(),
                "plan.create",
            ),
            Err(_) => return db_down(),
        }
    };
    if id.is_some()
        && input.force_update
        && db_query("UPDATE users SET traffic_limit_bytes=$2,speed_limit_bps=$3,device_limit=$4,updated_at=now() WHERE tenant_id=sevenboard_tenant_or_null() AND current_plan_id=$1")
            .bind(plan_id)
            .bind(input.transfer_bytes)
            .bind(input.speed_bps)
            .bind(input.device_limit)
            .execute(&mut *tx)
            .await
            .is_err()
    {
        return db_down();
    }
    if apply_price_changes(&mut tx, plan_id, &input.price_changes)
        .await
        .is_err()
    {
        return db_down();
    }
    if (id.is_none() || !input.price_changes.is_empty())
        && refresh_main_price(&mut tx, plan_id).await.is_err()
    {
        return db_down();
    }
    let resource_id = compat_id.to_string();
    let details = json!({
        "prices_changed": input.price_changes.len(),
        "has_capacity_limit": input.capacity_limit.is_some(),
    });
    if audit_write(&mut tx, admin_id, action, &resource_id, details)
        .await
        .is_err()
    {
        return db_down();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => db_down(),
    }
}

/// 复制只写套餐配置和价格，不写 users/orders/subscriptions，因此不继承容量占用。
/// 先锁源套餐，和 save_native_plan、兼容 save 的写锁串行化，避免复制混合版本价格。
pub(crate) async fn copy_plan_row(
    pool: &PgPool,
    admin_id: i64,
    native_id: Option<Uuid>,
    compat_id: Option<i64>,
) -> Result<Value, &'static str> {
    let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
    let source = db_query(
        "SELECT id, compat_plan_id FROM plans \
         WHERE tenant_id = sevenboard_tenant_or_null() \
           AND (id = $1 OR compat_plan_id = $2) FOR UPDATE",
    )
    .bind(native_id)
    .bind(compat_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| "database_unavailable")?
    .ok_or("plan_not_found")?;
    let source_id: Uuid = source.try_get("id").map_err(|_| "database_unavailable")?;
    let source_compat_id: i64 = source
        .try_get("compat_plan_id")
        .map_err(|_| "database_unavailable")?;
    let plan_id = Uuid::new_v4();
    let slug = plan_id.to_string();
    let created = db_query(
        "INSERT INTO plans (tenant_id, id, slug, name, description, price_minor, interval_days, \
             traffic_limit_bytes, speed_limit_bps, is_active, metadata, is_visible, sell, renew, \
             sort, capacity_limit, device_limit, reset_traffic_method, tags) \
         SELECT tenant_id, $2, $3, left(name, 251) || '（副本）', description, price_minor, interval_days, \
             traffic_limit_bytes, speed_limit_bps, is_active, metadata, is_visible, sell, renew, \
             sort, capacity_limit, device_limit, reset_traffic_method, tags \
         FROM plans WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() \
         RETURNING compat_plan_id, name",
    )
    .bind(source_id)
    .bind(plan_id)
    .bind(&slug)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| "plan_copy_rejected")?;
    let new_compat_id: i64 = created
        .try_get("compat_plan_id")
        .map_err(|_| "database_unavailable")?;
    let name: String = created
        .try_get("name")
        .map_err(|_| "database_unavailable")?;
    let prices = db_query(
        "INSERT INTO plan_prices (tenant_id, plan_id, period, amount_minor) \
         SELECT tenant_id, $2, period, amount_minor FROM plan_prices \
         WHERE plan_id = $1 AND tenant_id = sevenboard_tenant_or_null()",
    )
    .bind(source_id)
    .bind(plan_id)
    .execute(&mut *tx)
    .await
    .map_err(|_| "plan_copy_rejected")?;
    refresh_main_price(&mut tx, plan_id)
        .await
        .map_err(|_| "plan_copy_rejected")?;
    audit_write(
        &mut tx,
        admin_id,
        "plan.copy",
        &new_compat_id.to_string(),
        json!({
            "source_id": source_id,
            "source_compat_plan_id": source_compat_id,
            "id": plan_id,
            "compat_plan_id": new_compat_id,
            "prices_copied": prices.rows_affected(),
        }),
    )
    .await
    .map_err(|_| "audit_write_failed")?;
    tx.commit().await.map_err(|_| "database_unavailable")?;
    Ok(json!({"id": plan_id, "compat_plan_id": new_compat_id, "slug": slug, "name": name}))
}

pub(crate) async fn xboard_admin_plan_copy(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match plans_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    let Some(id) = parse_id(&map) else {
        return bad("订阅ID不能为空");
    };
    match copy_plan_row(pool, admin_id, None, Some(id)).await {
        Ok(_) => passport_ok(json!(true)),
        Err("plan_not_found") => missing(),
        Err(_) => db_down(),
    }
}

pub(crate) async fn xboard_admin_plan_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match plans_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    let Some(id) = parse_id(&map) else {
        return bad("订阅ID不能为空");
    };
    let (show_present, show) = match read_flag(&map, "show") {
        Ok(value) => value,
        Err(message) => return bad(message),
    };
    let (sell_present, sell) = match read_flag(&map, "sell") {
        Ok(value) => value,
        Err(message) => return bad(message),
    };
    let (renew_present, renew) = match read_flag(&map, "renew") {
        Ok(value) => value,
        Err(message) => return bad(message),
    };
    // Upstream `PlanController::update` applies `$request->only(['show','renew','sell'])` through
    // `Model::update()`, so a body carrying only `id` is a successful no-op (`success(true)`), not a
    // validation failure. Kept identical here: the flag triple is always written through
    // `CASE WHEN <present>` so an omitted field is left untouched instead of being defaulted.
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    let updated = db_query(
        "UPDATE plans SET is_visible = CASE WHEN $2 THEN $3 ELSE is_visible END, \
             sell = CASE WHEN $4 THEN $5 ELSE sell END, \
             renew = CASE WHEN $6 THEN $7 ELSE renew END, \
             updated_at = now() \
         WHERE compat_plan_id = $1 RETURNING id",
    )
    .bind(id)
    .bind(show_present)
    .bind(show)
    .bind(sell_present)
    .bind(sell)
    .bind(renew_present)
    .bind(renew)
    .fetch_optional(&mut *tx)
    .await;
    let resource_id = match updated {
        Ok(Some(_)) => id.to_string(),
        Ok(None) => return missing(),
        Err(_) => return db_down(),
    };
    if audit_write(&mut tx, admin_id, "plan.status", &resource_id, json!({}))
        .await
        .is_err()
    {
        return db_down();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => db_down(),
    }
}

pub(crate) async fn xboard_admin_plan_drop(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match plans_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    let Some(id) = parse_id(&map) else {
        return bad("订阅ID不能为空");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    let plan_id = match db_query("SELECT id FROM plans WHERE compat_plan_id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
    {
        Ok(Some(row)) => row.try_get::<Uuid, _>("id").unwrap_or_default(),
        Ok(None) => return missing(),
        Err(_) => return db_down(),
    };
    // Business history is never cascade-deleted with the plan; the caller must handle it first.
    for (sql, message) in [
        (
            "SELECT 1 FROM orders WHERE plan_id = $1 LIMIT 1",
            "该订阅下存在订单无法删除",
        ),
        (
            "SELECT 1 FROM subscriptions WHERE plan_id = $1 LIMIT 1",
            "该订阅下存在用户无法删除",
        ),
        (
            "SELECT 1 FROM users WHERE current_plan_id = $1 LIMIT 1",
            "该订阅下存在用户无法删除",
        ),
    ] {
        match db_query(sql).bind(plan_id).fetch_optional(&mut *tx).await {
            Ok(Some(_)) => return passport_fail(StatusCode::BAD_REQUEST, message),
            Ok(None) => {}
            Err(_) => return db_down(),
        }
    }
    let deleted = db_query("DELETE FROM plans WHERE id = $1 RETURNING id")
        .bind(plan_id)
        .fetch_optional(&mut *tx)
        .await;
    match deleted {
        Ok(Some(_)) => {}
        Ok(None) => return missing(),
        Err(_) => return db_down(),
    }
    if audit_write(&mut tx, admin_id, "plan.drop", &id.to_string(), json!({}))
        .await
        .is_err()
    {
        return db_down();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => db_down(),
    }
}

/// Reads the sort batch. Upstream's V2 controller validates `ids` while its form request names the
/// field `plan_ids`; both spellings are accepted.
fn parse_sort_ids(map: &serde_json::Map<String, Value>) -> Option<Vec<i64>> {
    let raw = map.get("ids").or_else(|| map.get("plan_ids"))?;
    let array = match raw {
        Value::Array(items) => items.clone(),
        Value::String(encoded) => match serde_json::from_str::<Value>(encoded).ok()? {
            Value::Array(items) => items,
            _ => return None,
        },
        _ => return None,
    };
    if array.is_empty() || array.len() > SORT_IDS_MAX {
        return None;
    }
    let mut ids = Vec::with_capacity(array.len());
    let mut seen = HashSet::with_capacity(array.len());
    for item in &array {
        let id = match item {
            Value::Number(number) => number.as_i64()?,
            Value::String(value) => value.parse::<i64>().ok()?,
            _ => return None,
        };
        if id < 1 || !seen.insert(id) {
            return None;
        }
        ids.push(id);
    }
    Some(ids)
}

pub(crate) async fn xboard_admin_plan_sort(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let admin_id = match plans_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return bad("请求格式不正确");
    };
    let Some(ids) = parse_sort_ids(&map) else {
        return bad("参数有误");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return db_down(),
    };
    for (index, id) in ids.iter().enumerate() {
        let sort = i32::try_from(index + 1).unwrap_or(i32::MAX);
        match db_query("UPDATE plans SET sort = $2 WHERE compat_plan_id = $1")
            .bind(*id)
            .bind(sort)
            .execute(&mut *tx)
            .await
        {
            Ok(done) if done.rows_affected() > 0 => {}
            // A stale id aborts the whole batch with no partial writes.
            Ok(_) => return bad("排序保存失败"),
            Err(_) => return db_down(),
        }
    }
    if audit_write(
        &mut tx,
        admin_id,
        "plan.sort",
        "",
        json!({ "count": ids.len() }),
    )
    .await
    .is_err()
    {
        return db_down();
    }
    match tx.commit().await {
        Ok(()) => passport_ok(json!(true)),
        Err(_) => db_down(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skin_input(prices: Value) -> PlanInput {
        validate_plan(
            json!({"name":"pro", "transfer_enable":"0.5", "prices":prices})
                .as_object()
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn c2_major_price_projection_is_exact_and_unset_is_null() {
        let prices = major_prices(
            &json!({"monthly":1,"quarterly":9999,"yearly":MAX_AMOUNT_MINOR,"onetime":0}),
        );
        assert_eq!(prices.as_object().unwrap().len(), 8);
        assert_eq!(prices["monthly"], "0.01");
        assert_eq!(prices["quarterly"], "99.99");
        assert_eq!(prices["yearly"], "10000000000.00");
        assert_eq!(prices["onetime"], "0.00");
        assert!(prices["reset_traffic"].is_null());
        let input = skin_input(prices);
        assert_eq!(input.price_changes.len(), 4);
    }

    #[test]
    fn c2_fractional_gib_roundtrips_whole_bytes_without_rounding() {
        for bytes in [1, 17, GIB / 2, GIB - 1, GIB, GIB + 1, i64::MAX] {
            assert_eq!(parse_gib_to_bytes(&gib_decimal(bytes)), Some(bytes));
        }
        assert_eq!(parse_gib_to_bytes("0.5"), Some(GIB / 2));
        assert_eq!(parse_gib_to_bytes("0.1"), None); // fractional byte, never rounded
        assert_eq!(parse_gib_to_bytes("8589934592"), None);
        assert_eq!(parse_gib_to_bytes("0.50000000000000001"), None);
    }

    #[test]
    fn c2_raw_money_numbers_never_visit_floating_point() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, "application/json".parse().unwrap());
        let body = Bytes::from_static(
            br#"{"name":"pro","transfer_enable":0.5,"prices":{"monthly":99.99,"quarterly":0.01}}"#,
        );
        let input = validate_plan(&parse_plan_body(&headers, &body).unwrap()).unwrap();
        assert_eq!(input.transfer_bytes, GIB / 2);
        assert!(matches!(
            input.price_changes[0],
            PriceChange::Set("monthly", 9999)
        ));
        assert!(matches!(
            input.price_changes[1],
            PriceChange::Set("quarterly", 1)
        ));
        for token in [
            "1e2",
            "1E2",
            "1e-2",
            "1.000",
            "99.990000000000000001",
            "-1",
            "10000000001",
        ] {
            let raw =
                format!(r#"{{"name":"pro","transfer_enable":1,"prices":{{"monthly":{token}}}}}"#);
            assert!(
                parse_plan_body(&headers, &Bytes::from(raw)).is_none(),
                "{token}"
            );
        }
        for token in ["1e2", "1E2", "1e-2"] {
            let body =
                json!({"name":"pro","transfer_enable":1,"prices":{"monthly":token}}).to_string();
            let map = parse_plan_body(&headers, &Bytes::from(body)).unwrap();
            assert!(validate_plan(&map).is_err());
        }
        for body in [
            br#"{"prices":{"monthly":1,"monthly":2}}"#.as_slice(),
            br#"{"month_price":1,"month_price":2}"#.as_slice(),
            br#"{"month_price":1e2}"#.as_slice(),
            br#"{"prices":{"monthly":true}}"#.as_slice(),
        ] {
            assert!(parse_plan_body(&headers, &Bytes::copy_from_slice(body)).is_none());
        }
        let map = parse_plan_body(
            &headers,
            &Bytes::from_static(br#"{"name":"pro","transfer_enable":0.50000000000000001}"#),
        )
        .unwrap();
        assert!(validate_plan(&map).is_err());
    }

    #[test]
    fn c2_edit_missing_name_or_transfer_keeps_but_create_requires_them() {
        for value in [
            json!({"id":1}),
            json!({"id":1,"name":"renamed"}),
            json!({"id":1,"transfer_enable":1}),
        ] {
            let input = validate_plan(value.as_object().unwrap()).unwrap();
            assert_eq!(input.name_present, value.get("name").is_some());
            assert_eq!(
                input.transfer_present,
                value.get("transfer_enable").is_some()
            );
        }
        for value in [
            json!({}),
            json!({"name":"new"}),
            json!({"transfer_enable":1}),
            json!({"id":null}),
        ] {
            assert!(validate_plan(value.as_object().unwrap()).is_err());
        }
        assert!(validate_plan(json!({"id":1,"name":""}).as_object().unwrap()).is_err());
    }
    #[test]
    fn c2_noop_prices_never_mutate_and_all_empty_is_rejected() {
        let prior = HashMap::from([("monthly".to_owned(), 1), ("yearly".to_owned(), 9999)]);
        let mut input = skin_input(json!({"monthly":"0.01","yearly":"99.99","quarterly":null}));
        reconcile_prices(&mut input, &prior).unwrap();
        assert!(input.price_changes.is_empty());
        let mut input = skin_input(json!({"monthly":"","yearly":"99.99"}));
        reconcile_prices(&mut input, &prior).unwrap();
        assert_eq!(input.price_changes.len(), 1);
        assert!(matches!(
            input.price_changes[0],
            PriceChange::Clear("monthly")
        ));
        for prices in [
            json!({}),
            json!(null),
            json!({"monthly":null,"yearly":null}),
        ] {
            let mut input = skin_input(prices);
            reconcile_prices(&mut input, &prior).unwrap();
            assert!(input.price_changes.is_empty());
        }
        assert!(
            reconcile_prices(&mut skin_input(json!({"monthly":"","yearly":""})), &prior).is_err()
        );
        let mut sparse_clear = skin_input(json!({"monthly":""}));
        assert!(reconcile_prices(&mut sparse_clear, &prior).is_err());
        let mut absent = validate_plan(
            json!({"name":"rename","transfer_enable":1})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        reconcile_prices(&mut absent, &prior).unwrap();
        assert!(absent.price_changes.is_empty());
        let mut zero = skin_input(json!({"monthly":"0"}));
        reconcile_prices(&mut zero, &prior).unwrap();
        assert!(matches!(
            zero.price_changes[0],
            PriceChange::Set("monthly", 0)
        ));
    }

    #[test]
    fn c2_alias_conflicts_and_invalid_limits_are_not_clears() {
        for prices in [
            json!({"monthly":"1","month_price":"1"}),
            json!({"monthly":null,"month_price":"1"}),
        ] {
            assert!(
                validate_plan(
                    json!({"name":"pro","transfer_enable":1,"prices":prices})
                        .as_object()
                        .unwrap()
                )
                .is_err()
            );
        }
        for key in [
            "speed_limit",
            "capacity_limit",
            "device_limit",
            "reset_traffic_method",
        ] {
            let mut value = json!({"name":"pro","transfer_enable":1});
            value[key] = json!(false);
            assert!(validate_plan(value.as_object().unwrap()).is_err());
            value[key] = Value::Null;
            assert!(validate_plan(value.as_object().unwrap()).is_ok());
        }
    }

    #[test]
    fn c2_native_metadata_cannot_overwrite_reserved_reference() {
        let group = json!({"id":"00000000-0000-0000-0000-000000000001","compat_group_id":7});
        let old = json!({ADMIN_GROUP_KEY:group.clone(),"other":"kept"});
        let result = native_metadata(json!({"other":"updated"}), &old).unwrap();
        assert_eq!(result[ADMIN_GROUP_KEY], group);
        assert_eq!(result["other"], "updated");
        assert!(native_metadata(json!({ADMIN_GROUP_KEY:null}), &old).is_err());
        assert!(native_metadata(json!({ADMIN_GROUP_KEY:group}), &json!({})).is_err());
        let sql = admin_plan_columns();
        assert!(sql.contains("ag.tenant_id = p.tenant_id"));
        assert!(
            sql.contains("ag.id::text = p.metadata->'sevenboard.admin_skin.plan_group.v1'->>'id'")
        );
        assert!(!PLAN_COLUMNS.contains("node_groups"));
    }
    #[test]
    fn legacy_period_mapping_is_complete_and_reversible() {
        assert_eq!(LEGACY_PERIODS.len(), 8);
        for (legacy, period) in LEGACY_PERIODS {
            assert_eq!(normalize_period(legacy), Some(period));
            assert_eq!(normalize_period(period), Some(period));
        }
        assert_eq!(normalize_period("weekly"), None);
        assert_eq!(normalize_period(""), None);
    }

    #[test]
    fn decimal_to_minor_never_rounds() {
        assert_eq!(decimal_to_minor("12"), Some(1200));
        assert_eq!(decimal_to_minor("12.00"), Some(1200));
        assert_eq!(decimal_to_minor("12.5"), Some(1250));
        assert_eq!(decimal_to_minor("12.50"), Some(1250));
        assert_eq!(decimal_to_minor("0"), Some(0));
        assert_eq!(decimal_to_minor("0.01"), Some(1));
        assert_eq!(decimal_to_minor(".5"), Some(50));
        assert_eq!(decimal_to_minor("12."), Some(1200));
        assert_eq!(decimal_to_minor(" 3.14 "), Some(314));
        for bad in ["", "1.999", "-1", "+1", "1e3", "abc", "1.2.3", "1,000"] {
            assert_eq!(decimal_to_minor(bad), None, "accepted {bad}");
        }
    }

    #[test]
    fn minor_amounts_are_bounded_integers() {
        assert_eq!(parse_minor("0"), Some(0));
        assert_eq!(parse_minor("1250"), Some(1250));
        assert_eq!(parse_minor(" 1250 "), Some(1250));
        assert_eq!(
            parse_minor(&MAX_AMOUNT_MINOR.to_string()),
            Some(MAX_AMOUNT_MINOR)
        );
        assert_eq!(parse_minor(&(MAX_AMOUNT_MINOR + 1).to_string()), None);
        for bad in ["", "-5", "1.5", "+5", "abc"] {
            assert_eq!(parse_minor(bad), None, "accepted {bad}");
        }
    }

    #[test]
    fn unit_conversions_use_checked_math() {
        assert_eq!(parse_gib_to_bytes("1"), Some(GIB));
        assert_eq!(parse_gib_to_bytes("2"), Some(2 * GIB));
        assert_eq!(parse_gib_to_bytes("0"), None);
        assert_eq!(parse_gib_to_bytes(""), None);
        assert_eq!(parse_gib_to_bytes("-1"), None);
        assert_eq!(parse_mbps_to_bytes_per_second("1"), Some(125_000));
        assert_eq!(parse_mbps_to_bytes_per_second("100"), Some(12_500_000));
        assert_eq!(parse_mbps_to_bytes_per_second("0"), Some(0));
    }

    #[test]
    fn speed_limit_matches_the_node_wire() {
        // Canonical column is bytes/second; Mbps is `ceil(B/s * 8 / 1e6)`.
        assert_eq!(speed_limit_mbps(0), Value::Null);
        assert_eq!(speed_limit_mbps(-1), Value::Null);
        assert_eq!(speed_limit_mbps(10_000_000), json!(80));
        assert_eq!(speed_limit_mbps(1_000_000), json!(8));
        assert_eq!(speed_limit_mbps(125_000), json!(1));
        assert_eq!(speed_limit_mbps(125_001), json!(2));
        assert_eq!(speed_limit_mbps(1), json!(1));
        // Same helper the node wire uses, so panel and nodes cannot drift.
        assert_eq!(
            mbps_from_bytes_per_second(10_000_000),
            speed_limit_mbps(10_000_000).as_i64().unwrap()
        );
    }

    #[test]
    fn capacity_requires_room_for_live_and_reserved() {
        assert!(capacity_available(None, 1_000, 1_000));
        assert!(capacity_available(Some(3), 1, 1));
        assert!(!capacity_available(Some(2), 1, 1));
        assert!(!capacity_available(Some(0), 0, 0));
    }

    /// Every `{alias}.status = 'pending'` filter must be immediately gated by an unexpired order,
    /// so an expired-but-uncleaned order never holds a purchase slot. Pure string check over the
    /// SQL constants: no database is involved.
    fn pending_filters_are_unexpired(sql: &str, alias: &str) -> bool {
        let needle = format!("{alias}.status = 'pending'");
        let guard = format!("{alias}.status = 'pending' AND {alias}.expires_at > now()");
        let mut found = 0;
        let mut rest = sql;
        while let Some(index) = rest.find(&needle) {
            found += 1;
            if !rest[index..].starts_with(&guard) {
                return false;
            }
            rest = &rest[index + needle.len()..];
        }
        found > 0
    }

    #[test]
    fn pending_order_queries_require_an_unexpired_order() {
        assert!(pending_filters_are_unexpired(PLAN_COLUMNS, "o"));
        assert!(pending_filters_are_unexpired(PLAN_COLUMNS, "oh"));
        assert!(pending_filters_are_unexpired(CAPACITY_SQL, "co"));
        // These are the only `orders` pending filters either constant may carry.
        assert_eq!(PLAN_COLUMNS.matches("status = 'pending'").count(), 2);
        assert_eq!(CAPACITY_SQL.matches("status = 'pending'").count(), 1);
    }

    #[test]
    fn period_days_cover_durations_and_exclude_reset() {
        assert_eq!(period_days("monthly"), Some(30));
        assert_eq!(period_days("three_yearly"), Some(1095));
        assert_eq!(period_days("onetime"), Some(3650));
        assert_eq!(period_days("reset_traffic"), None);
    }

    #[test]
    fn interval_days_map_only_the_legacy_durations() {
        assert_eq!(interval_days_period(30), Some("monthly"));
        assert_eq!(interval_days_period(90), Some("quarterly"));
        assert_eq!(interval_days_period(180), Some("half_yearly"));
        assert_eq!(interval_days_period(365), Some("yearly"));
        assert_eq!(interval_days_period(730), Some("two_yearly"));
        assert_eq!(interval_days_period(1095), Some("three_yearly"));
        assert_eq!(interval_days_period(3650), Some("onetime"));
        for bad in [0, 1, 29, 31, 360, 366, 729, 1096, 3651, -30, i32::MAX] {
            assert_eq!(interval_days_period(bad), None, "accepted {bad}");
        }
    }

    #[test]
    fn sort_ids_reject_bad_batches() {
        let ids = |value: Value| parse_sort_ids(value.as_object().unwrap());
        assert_eq!(ids(json!({ "ids": [3, 1, 2] })), Some(vec![3, 1, 2]));
        assert_eq!(ids(json!({ "plan_ids": ["4", 5] })), Some(vec![4, 5]));
        assert_eq!(ids(json!({ "ids": "[7,8]" })), Some(vec![7, 8]));
        assert_eq!(ids(json!({ "ids": [] })), None);
        assert_eq!(ids(json!({ "ids": [1, 1] })), None);
        assert_eq!(ids(json!({ "ids": [0] })), None);
        assert_eq!(ids(json!({ "ids": [1.5] })), None);
        assert_eq!(ids(json!({})), None);
        let too_many: Vec<i64> = (1..=(SORT_IDS_MAX as i64 + 1)).collect();
        assert_eq!(ids(json!({ "ids": too_many })), None);
    }

    #[test]
    fn plan_validation_reads_legacy_and_decimal_prices() {
        let map = |value: Value| value.as_object().unwrap().clone();
        let input = validate_plan(&map(json!({
            "name": "pro",
            "transfer_enable": 100,
            "month_price": 1200,
            "reset_price": "0",
            "prices": { "yearly": "99.90" },
            "tags": ["fast"],
            "show": "1"
        })))
        .unwrap();
        assert_eq!(input.transfer_bytes, 100 * GIB);
        assert!(input.show_present && input.show);
        assert_eq!(input.price_changes.len(), 3);
        // Conflicting period definitions are refused instead of silently ordered.
        assert!(
            validate_plan(&map(json!({
                "name": "pro",
                "transfer_enable": 1,
                "month_price": 1200,
                "prices": { "monthly": "12" }
            })))
            .is_err()
        );
        assert!(
            validate_plan(&map(json!({
                "name": "pro",
                "transfer_enable": 1,
                "prices": { "weekly": "1" }
            })))
            .is_err()
        );
        assert!(validate_plan(&map(json!({ "name": "pro", "transfer_enable": 0 }))).is_err());
        assert!(validate_plan(&map(json!({ "name": "", "transfer_enable": 1 }))).is_err());
    }

    #[test]
    fn plan_validation_tracks_optional_fields() {
        let map = |value: Value| value.as_object().unwrap().clone();
        let input = validate_plan(&map(json!({ "name": "pro", "transfer_enable": 1 }))).unwrap();
        assert!(!input.content_present && !input.speed_present && !input.tags_present);
        assert!(!input.show_present && !input.sell_present && !input.renew_present);
        assert!(input.price_changes.is_empty());
        let input = validate_plan(&map(json!({
            "name": "pro",
            "transfer_enable": 1,
            "content": "",
            "speed_limit": 0,
            "device_limit": 0,
            "capacity_limit": 0,
            "reset_traffic_method": "",
            "sell": "false"
        })))
        .unwrap();
        assert!(input.content_present && input.content.as_deref() == Some(""));
        assert!(input.speed_present && input.speed_bps == 0);
        assert!(input.device_present && input.device_limit.is_none());
        assert!(input.capacity_present && input.capacity_limit == Some(0));
        assert!(input.reset_present && input.reset_method.is_none());
        assert!(input.sell_present && !input.sell);
        assert!(
            validate_plan(&map(json!({
                "name": "pro",
                "transfer_enable": 1,
                "reset_traffic_method": 9
            })))
            .is_err()
        );
    }
}
