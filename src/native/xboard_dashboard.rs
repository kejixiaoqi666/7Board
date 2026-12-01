//! XBoard-shaped dashboard reads backed by the PostgreSQL-native commerce tables.
//!
//! These are the three real-data user endpoints the theme loads on the dashboard:
//! `user/getSubscribe`, `user/getStat` and `user/server/fetch`. Everything is read from the
//! canonical tables (`users`, `plans`, `plan_prices`, `orders`, `tickets`, `logical_nodes`,
//! `node_members`, `node_user_bindings`, `node_user_credentials`); nothing is fabricated and a
//! database failure is a `503`, never an empty success.
//!
//! Deliberate, documented divergences:
//!   * Server groups are not implemented: the schema has no group column, so no `group_id` is
//!     invented and every node is returned without a scope guess.
//!   * `user/server/fetch` exposes only the nine client-visible fields and never the raw
//!     `protocol_policy`, host or password.
//!   * `u`/`d` are the new directional counters (`traffic_up_bytes`/`traffic_down_bytes`).
use super::*;

// "Recently seen but not online" uses the same 90-second lease the node heartbeat writes in
// `node_wire.rs`: a member that stopped renewing its lease but reported within that window counts
// as `is_online = 1` rather than fully offline. The window is inlined in `SERVERS_SQL`.
const SECONDS_PER_DAY: i64 = 86_400;

fn db_down() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

/// Mirrors `xboard_user::current_user`: auth failures are `403`, an unavailable database is
/// `503`. Kept local because the sibling helper is private to its module.
async fn dashboard_user(headers: &HeaderMap, pool: &PgPool) -> Result<Uuid, Response> {
    require_user(headers, pool).await.map_err(|response| {
        if response.status() == StatusCode::SERVICE_UNAVAILABLE {
            db_down()
        } else {
            passport_fail(StatusCode::FORBIDDEN, "未登录或登陆已过期")
        }
    })
}

/// Bytes/second -> Mbps; `<= 0` means "no limit" and is reported as `null`, matching the plan
/// and node projections.
fn speed_limit_mbps_value(bytes_per_second: i64) -> Value {
    let mbps = mbps_from_bytes_per_second(bytes_per_second);
    if mbps <= 0 { Value::Null } else { json!(mbps) }
}

/// Whole days until the next traffic reset, rounded up. `None` stays `None` (no reset is
/// scheduled); a reset in the past or right now is `0`.
fn reset_day(next_reset_at: Option<i64>, now: i64) -> Option<i64> {
    let next = next_reset_at?;
    let remaining = next.saturating_sub(now);
    if remaining <= 0 {
        Some(0)
    } else {
        Some((remaining - 1) / SECONDS_PER_DAY + 1)
    }
}

/// Official node type alias: legacy `v2ray` reports as `vmess` and `hysteria2` reports as
/// `hysteria` (with version 2); anything else is the canonical kind, lowercased.
fn public_node_type(node_kind: &str) -> String {
    match node_kind.trim().to_ascii_lowercase().as_str() {
        "v2ray" => "vmess".to_owned(),
        "hysteria2" => "hysteria".to_owned(),
        other => other.to_owned(),
    }
}

/// `version` comes from `protocol_policy.version` (number or numeric string); a `hysteria2`
/// kind implies Hysteria 2, and anything else without a version reports `null`.
fn public_node_version(node_kind: &str, policy: &Value) -> Value {
    if node_kind.trim().eq_ignore_ascii_case("hysteria2") {
        return json!(2);
    }
    match policy.get("version") {
        Some(Value::Number(number)) => Value::Number(number.clone()),
        Some(Value::String(text)) => text
            .trim()
            .parse::<i64>()
            .map_or(Value::Null, |value| json!(value)),
        _ => Value::Null,
    }
}

/// `policy.rate` must be a positive, finite number; anything else (missing, zero, negative,
/// non-numeric) falls back to the upstream default of `1`.
fn public_node_rate(policy: &Value) -> Value {
    let rate = policy
        .get("rate")
        .and_then(|value| {
            value
                .as_i64()
                .map(|number| number as f64)
                .or_else(|| value.as_f64())
        })
        .filter(|value| value.is_finite() && *value > 0.0);
    match rate {
        Some(value) if value.fract() == 0.0 && value <= i64::MAX as f64 => json!(value as i64),
        Some(value) => json!(value),
        None => json!(1),
    }
}

/// Only a `policy.tags` array is exposed; a scalar or absent value reports `[]`.
fn public_node_tags(policy: &Value) -> Value {
    policy
        .get("tags")
        .filter(|value| value.is_array())
        .cloned()
        .unwrap_or_else(|| json!([]))
}

/// Safe, non-reversible cache key over the public item plus the node's `desired_revision`, so a
/// client can key its cached projection without ever seeing the raw policy.
fn node_cache_key(item: &Value, desired_revision: i64) -> String {
    let seed = json!({"item": item, "desired_revision": desired_revision});
    hex_encode(&Sha256::digest(seed.to_string().as_bytes()))
}

/// Builds the nine-field client projection of one logical node. `is_online` is `2` (online),
/// `1` (seen recently) or `0`; no host, password or `protocol_policy` value crosses this.
fn node_item(
    id: i64,
    node_kind: &str,
    name: &str,
    policy: &Value,
    desired_revision: i64,
    is_online: i64,
    last_check_at: Option<i64>,
) -> Value {
    let mut item = json!({
        "id": id,
        "type": public_node_type(node_kind),
        "version": public_node_version(node_kind, policy),
        "name": name,
        "rate": public_node_rate(policy),
        "tags": public_node_tags(policy),
        "is_online": is_online,
        "last_check_at": last_check_at,
    });
    item["cache_key"] = json!(node_cache_key(&item, desired_revision));
    item
}

fn node_from_row(row: &PgRow) -> Value {
    let policy = row
        .try_get::<Value, _>("protocol_policy")
        .unwrap_or_else(|_| json!({}));
    let online = row.try_get::<bool, _>("has_online").unwrap_or(false);
    let seen_recently = row.try_get::<bool, _>("seen_recently").unwrap_or(false);
    let is_online = if online {
        2
    } else if seen_recently {
        1
    } else {
        0
    };
    node_item(
        row.try_get::<i64, _>("compat_node_id").unwrap_or_default(),
        &row.try_get::<String, _>("node_kind").unwrap_or_default(),
        &row.try_get::<String, _>("name").unwrap_or_default(),
        &policy,
        row.try_get::<i64, _>("desired_revision")
            .unwrap_or_default(),
        is_online,
        row.try_get::<Option<i64>, _>("last_check_at")
            .ok()
            .flatten(),
    )
}

const SUBSCRIBE_USER_SQL: &str = "SELECT u.email, \
        EXTRACT(EPOCH FROM u.expires_at)::bigint AS expired_at, \
        u.traffic_up_bytes, u.traffic_down_bytes, u.traffic_limit_bytes, u.speed_limit_bps, \
        u.device_limit, EXTRACT(EPOCH FROM u.next_reset_at)::bigint AS next_reset_at, \
        c.credential_uuid::text AS uuid \
     FROM users u LEFT JOIN node_user_credentials c ON c.user_id = u.id \
     WHERE u.id = $1";

/// Columns required by `xboard_plan_resource` plus the `plan_prices` map, joined on the user's
/// current assignment. Prices are read, never fabricated.
const SUBSCRIBE_PLAN_SQL: &str = "SELECT p.compat_plan_id, p.name, p.description, p.tags, \
        p.capacity_limit, p.traffic_limit_bytes, p.speed_limit_bps, p.device_limit, \
        p.is_visible, p.sell, p.renew, p.reset_traffic_method, p.sort, \
        EXTRACT(EPOCH FROM p.created_at)::bigint AS created_at, \
        EXTRACT(EPOCH FROM p.updated_at)::bigint AS updated_at, \
        COALESCE((SELECT jsonb_object_agg(pp.period, pp.amount_minor) \
                  FROM plan_prices pp WHERE pp.plan_id = p.id), '{}'::jsonb) AS prices \
     FROM plans p JOIN users u ON u.current_plan_id = p.id \
     WHERE u.id = $1";

const STAT_SQL: &str = "SELECT \
        (SELECT count(*) FROM orders WHERE user_id = $1 AND status = 'pending')::bigint AS pending_orders, \
        (SELECT count(*) FROM tickets WHERE user_id = $1 AND status = 0)::bigint AS open_tickets, \
        (SELECT count(*) FROM users WHERE invite_user_id = $1)::bigint AS invitees";

const SERVERS_AVAILABLE_SQL: &str = "SELECT (u.status > 0 AND u.traffic_limit_bytes > 0 \
        AND (u.expires_at IS NULL OR u.expires_at > now())) AS available \
     FROM users u WHERE u.id = $1";

/// Enabled logical nodes the user may see. Permission follows the shared node wire rule: a node
/// with no explicit bindings is open, one with bindings is limited to this user's enabled rows.
/// `has_online`/`seen_recently`/`last_check_at` collapse the member set into the projections.
const SERVERS_SQL: &str = "SELECT n.compat_node_id, n.node_kind, n.name, n.protocol_policy, \
        n.desired_revision, \
        COALESCE(bool_or(m.status = 'online' AND m.lease_expires_at > now()), false) AS has_online, \
        COALESCE(bool_or(m.last_seen_at > now() - interval '90 seconds'), false) AS seen_recently, \
        EXTRACT(EPOCH FROM max(m.last_seen_at))::bigint AS last_check_at \
     FROM logical_nodes n LEFT JOIN node_members m ON m.logical_node_id = n.id \
     WHERE n.enabled \
       AND (NOT EXISTS (SELECT 1 FROM node_user_bindings x WHERE x.logical_node_id = n.id) \
            OR EXISTS (SELECT 1 FROM node_user_bindings b \
                       WHERE b.logical_node_id = n.id AND b.user_id = $1 AND b.enabled)) \
     GROUP BY n.id, n.compat_node_id, n.node_kind, n.name, n.protocol_policy, n.desired_revision \
     ORDER BY n.compat_node_id ASC LIMIT 1000";

/// `GET /api/v1/user/getSubscribe` (and the v2 alias).
pub(crate) async fn xboard_dashboard_subscribe(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match dashboard_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    // Viewing never rotates the link; the token is the stable active generation.
    let token = match subscription_token(pool, user_id, false).await {
        Ok(token) => token,
        Err(_) => return db_down(),
    };
    let row = match db_query(SUBSCRIBE_USER_SQL)
        .bind(user_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) | Err(_) => return db_down(),
    };
    let plan_row = match db_query(SUBSCRIBE_PLAN_SQL)
        .bind(user_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => Some(row),
        Ok(None) => None,
        Err(_) => return db_down(),
    };
    let (plan, plan_id) = match &plan_row {
        Some(row) => {
            let prices = row
                .try_get::<Value, _>("prices")
                .unwrap_or_else(|_| json!({}));
            let resource = xboard_plan_resource(row, prices);
            let id = resource.get("id").and_then(Value::as_i64);
            (resource, id)
        }
        None => (Value::Null, None),
    };
    let next_reset_at = row
        .try_get::<Option<i64>, _>("next_reset_at")
        .ok()
        .flatten();
    passport_ok(json!({
        "plan_id": plan_id,
        "token": token,
        "expired_at": row.try_get::<Option<i64>, _>("expired_at").ok().flatten(),
        "u": row.try_get::<i64, _>("traffic_up_bytes").unwrap_or_default(),
        "d": row.try_get::<i64, _>("traffic_down_bytes").unwrap_or_default(),
        "transfer_enable": row.try_get::<i64, _>("traffic_limit_bytes").unwrap_or_default(),
        "email": row.try_get::<String, _>("email").unwrap_or_default(),
        "uuid": row.try_get::<Option<String>, _>("uuid").ok().flatten(),
        "device_limit": row.try_get::<Option<i32>, _>("device_limit").ok().flatten(),
        "speed_limit": speed_limit_mbps_value(
            row.try_get::<i64, _>("speed_limit_bps").unwrap_or_default(),
        ),
        "next_reset_at": next_reset_at,
        "plan": plan,
        "subscribe_url": subscription_url(&token),
        "reset_day": reset_day(next_reset_at, unix_now()),
    }))
}

/// `GET /api/v1/user/getStat` (and the v2 alias): `[pending orders, open tickets, invitees]`.
pub(crate) async fn xboard_dashboard_stat(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match dashboard_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let row = match db_query(STAT_SQL).bind(user_id).fetch_one(pool).await {
        Ok(row) => row,
        Err(_) => return db_down(),
    };
    passport_ok(json!([
        row.try_get::<i64, _>("pending_orders").unwrap_or_default(),
        row.try_get::<i64, _>("open_tickets").unwrap_or_default(),
        row.try_get::<i64, _>("invitees").unwrap_or_default(),
    ]))
}

/// `GET /api/v1/user/server/fetch` (and the v2 alias). An unusable account gets a real empty
/// `data` list; an `ETag` over that payload lets an unchanged list answer `304`.
pub(crate) async fn xboard_dashboard_servers(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return db_down();
    };
    let user_id = match dashboard_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    // Upstream `UserService::isAvailable`: enabled, a non-zero allowance and not expired.
    let available = match db_query(SERVERS_AVAILABLE_SQL)
        .bind(user_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row.try_get::<bool, _>("available").unwrap_or(false),
        Ok(None) | Err(_) => return db_down(),
    };
    let rows = if available {
        match db_query(SERVERS_SQL).bind(user_id).fetch_all(pool).await {
            Ok(rows) => rows,
            Err(_) => return db_down(),
        }
    } else {
        Vec::new()
    };
    let value = json!(rows.iter().map(node_from_row).collect::<Vec<Value>>());
    let etag = legacy_etag(&value);
    if headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == etag)
    {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(value) = etag.parse() {
            response.headers_mut().insert(ETAG, value);
        }
        return response;
    }
    let mut response = passport_ok(value);
    if let Ok(value) = etag.parse() {
        response.headers_mut().insert(ETAG, value);
    }
    response
}

#[cfg(test)]
mod dashboard_tests {
    use super::*;

    fn sample_policy() -> Value {
        json!({
            "password": "do-not-leak-this",
            "host": "10.0.0.1",
            "server_port": 443,
            "version": 2,
            "rate": 1.5,
            "tags": ["edge", "eu"]
        })
    }

    #[test]
    fn reset_day_rounds_up_whole_days_and_units() {
        let now = 1_000_000_i64;
        assert_eq!(reset_day(None, now), None);
        assert_eq!(reset_day(Some(now), now), Some(0));
        assert_eq!(reset_day(Some(now - 1), now), Some(0));
        assert_eq!(reset_day(Some(now + 1), now), Some(1));
        assert_eq!(reset_day(Some(now + SECONDS_PER_DAY), now), Some(1));
        assert_eq!(reset_day(Some(now + SECONDS_PER_DAY + 1), now), Some(2));
        assert_eq!(reset_day(Some(now + 2 * SECONDS_PER_DAY), now), Some(2));
    }

    #[test]
    fn node_item_only_exposes_the_nine_public_fields() {
        let item = node_item(7, "vless", "Edge", &sample_policy(), 3, 2, Some(123));
        let object = item.as_object().expect("node item is an object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "cache_key",
                "id",
                "is_online",
                "last_check_at",
                "name",
                "rate",
                "tags",
                "type",
                "version"
            ]
        );
        let encoded = item.to_string();
        assert!(!encoded.contains("do-not-leak-this"));
        assert!(!encoded.contains("10.0.0.1"));
        assert!(!encoded.contains("protocol_policy"));
    }

    #[test]
    fn type_aliases_match_the_official_names() {
        assert_eq!(public_node_type("v2ray"), "vmess");
        assert_eq!(public_node_type("Hysteria2"), "hysteria");
        assert_eq!(public_node_type("vless"), "vless");
        assert_eq!(public_node_version("hysteria2", &json!({})), json!(2));
        assert_eq!(
            public_node_version("hysteria", &json!({"version": 2})),
            json!(2)
        );
        assert_eq!(public_node_version("vless", &json!({})), Value::Null);
    }

    #[test]
    fn rate_defaults_to_one_and_rejects_non_positive_or_non_finite() {
        assert_eq!(public_node_rate(&json!({})), json!(1));
        assert_eq!(public_node_rate(&json!({"rate": 0})), json!(1));
        assert_eq!(public_node_rate(&json!({"rate": -2})), json!(1));
        assert_eq!(public_node_rate(&json!({"rate": "abc"})), json!(1));
        assert_eq!(public_node_rate(&json!({"rate": 1.5})), json!(1.5));
        assert_eq!(public_node_rate(&json!({"rate": 3})), json!(3));
    }

    #[test]
    fn tags_are_arrays_and_cache_key_tracks_revision() {
        assert_eq!(public_node_tags(&json!({"tags": ["a"]})), json!(["a"]));
        assert_eq!(public_node_tags(&json!({"tags": "a"})), json!([]));
        assert_eq!(public_node_tags(&json!({})), json!([]));
        let item = node_item(1, "vless", "n", &json!({}), 4, 0, None);
        let other = node_item(1, "vless", "n", &json!({}), 5, 0, None);
        assert_ne!(item["cache_key"], other["cache_key"]);
    }
}
