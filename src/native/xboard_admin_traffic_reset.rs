//! XBoard admin traffic-reset endpoints (`/api/v2/{admin}/traffic-reset/*`).
//!
//! Mirrors upstream `V2/Admin/TrafficResetController` (`logs`, `stats`,
//! `user/{userId}/history`, `reset-user`) over the native `traffic_reset_logs`
//! table (extended by migration 0019).
//!
//! Deliberate divergences from upstream:
//!   * Permission: `users.manage` (or owner); every reset writes an audit row.
//!   * The native log `source` values are mapped to upstream `trigger_source`:
//!     `admin`→`manual`, `schedule`→`cron`, `order`→`order`, `gift_card`→`gift_card`.
//!     Filtering by `trigger_source` accepts the upstream names.
//!   * `user_id` in requests/responses is the tenant-scoped compat user id.
//!   * `reset-user` does not recompute `next_reset_at`: the schedule anchor is owned
//!     by the plan/expiry logic, and a manual reset does not move it.
//!   * Response bodies follow upstream (`{data, pagination}` / `{data}` / `{message, data}`)
//!     rather than the passport envelope; errors use the passport envelope.
use super::*;
use axum::{body::Bytes, extract::Path};

const PERMISSION: &str = "users.manage";

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

async fn reset_admin(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(PgPool, i64), Box<Response>> {
    let pool = state.pool.as_ref().ok_or_else(|| Box::new(unavailable()))?;
    let admin = xboard_admin_access(headers, pool, PERMISSION)
        .await
        .map_err(Box::new)?;
    Ok((pool.clone(), admin))
}

pub(crate) fn upstream_source(native: &str) -> &'static str {
    match native {
        "admin" => "manual",
        "schedule" => "cron",
        "order" => "order",
        "gift_card" => "gift_card",
        _ => "manual",
    }
}

fn native_sources(upstream: &str) -> Option<Vec<&'static str>> {
    Some(match upstream {
        "manual" => vec!["admin"],
        "cron" | "auto" => vec!["schedule"],
        "order" => vec!["order"],
        "gift_card" => vec!["gift_card"],
        "api" | "user_access" => vec![],
        _ => return None,
    })
}

fn source_name(source: &str) -> &'static str {
    match source {
        "manual" => "手动重置",
        "cron" => "定时任务",
        "auto" => "自动重置",
        "order" => "订单",
        "gift_card" => "礼品卡",
        "api" => "API",
        "user_access" => "用户访问",
        _ => "未知",
    }
}

fn type_name(kind: &str) -> &'static str {
    match kind {
        "monthly" => "按月重置",
        "first_day_month" => "每月1号重置",
        "yearly" => "按年重置",
        "first_day_year" => "每年1月1日重置",
        "manual" => "手动重置",
        "purchase" => "购买重置包",
        _ => "未知",
    }
}

const RESET_TYPES: [&str; 6] = [
    "monthly",
    "first_day_month",
    "yearly",
    "first_day_year",
    "manual",
    "purchase",
];

fn fmt_bytes(bytes: i64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes.max(0) as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.2} {}", units[unit])
}

fn log_json(row: &PgRow, with_user: bool) -> Value {
    let up = row
        .try_get::<i64, _>("previous_up_bytes")
        .unwrap_or_default();
    let down = row
        .try_get::<i64, _>("previous_down_bytes")
        .unwrap_or_default();
    let total = row
        .try_get::<i64, _>("previous_used_bytes")
        .unwrap_or_default();
    let kind = row.try_get::<String, _>("reset_type").unwrap_or_default();
    let source = upstream_source(&row.try_get::<String, _>("source").unwrap_or_default());
    let mut value = json!({
        "id": row.try_get::<i64, _>("id").unwrap_or_default(),
        "reset_type": kind,
        "reset_type_name": type_name(&kind),
        "reset_time": row.try_get::<i64, _>("reset_time").unwrap_or_default(),
        "old_traffic": {"upload": up, "download": down, "total": total, "formatted": fmt_bytes(total)},
        "trigger_source": source,
        "trigger_source_name": source_name(source),
        "metadata": row.try_get::<Value, _>("metadata").unwrap_or_else(|_| json!({})),
    });
    if with_user {
        value["user_id"] = json!(
            row.try_get::<Option<i64>, _>("user_compat_id")
                .ok()
                .flatten()
        );
        value["user_email"] = json!(
            row.try_get::<Option<String>, _>("user_email")
                .ok()
                .flatten()
                .unwrap_or_else(|| "N/A".to_owned())
        );
        value["new_traffic"] =
            json!({"upload": 0, "download": 0, "total": 0, "formatted": fmt_bytes(0)});
        value["created_at"] = value["reset_time"].clone();
    }
    value
}

fn query_map(raw: Option<String>) -> std::collections::HashMap<String, String> {
    url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes())
        .into_owned()
        .collect()
}

fn opt<'a>(map: &'a std::collections::HashMap<String, String>, key: &str) -> Option<&'a str> {
    map.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

fn valid_date(raw: &str) -> bool {
    let b = raw.as_bytes();
    raw.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && raw
            .bytes()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

const LOG_COLUMNS: &str = "l.id, l.previous_used_bytes, l.previous_up_bytes, l.previous_down_bytes, \
     l.reset_type, l.source, l.metadata, FLOOR(EXTRACT(EPOCH FROM l.created_at))::bigint AS reset_time, \
     u.compat_user_id AS user_compat_id, u.email AS user_email";

/// `GET traffic-reset/logs`
pub(crate) async fn xboard_admin_traffic_reset_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> Response {
    let (pool, _) = match reset_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let q = query_map(raw);
    let int = |key: &str| -> Result<Option<i64>, ()> {
        match opt(&q, key) {
            None => Ok(None),
            Some(v) => v.parse::<i64>().map(Some).map_err(|_| ()),
        }
    };
    let (Ok(user_id), Ok(per_page), Ok(page)) = (int("user_id"), int("per_page"), int("page"))
    else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数有误");
    };
    let per_page = per_page.unwrap_or(20);
    let page = page.unwrap_or(1);
    if !(1..=10_000).contains(&per_page) || page < 1 {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "分页参数有误");
    }
    let reset_type = opt(&q, "reset_type");
    if reset_type.is_some_and(|t| !RESET_TYPES.contains(&t)) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "重置类型有误");
    }
    let sources = match opt(&q, "trigger_source") {
        None => None,
        Some(s) => match native_sources(s) {
            Some(v) => Some(v.into_iter().map(str::to_owned).collect::<Vec<_>>()),
            None => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "触发来源有误"),
        },
    };
    let start = opt(&q, "start_date");
    let end = opt(&q, "end_date");
    if start.is_some_and(|d| !valid_date(d)) || end.is_some_and(|d| !valid_date(d)) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "日期格式有误");
    }
    if let (Some(s), Some(e)) = (start, end)
        && e < s
    {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "结束日期不能早于开始日期");
    }
    let email = opt(&q, "user_email").map(|e| {
        e.to_lowercase()
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    });
    let filter = "FROM traffic_reset_logs l JOIN users u ON u.id = l.user_id \
         WHERE l.tenant_id = sevenboard_tenant_or_null() AND u.tenant_id = sevenboard_tenant_or_null() \
           AND ($1::bigint IS NULL OR u.compat_user_id = $1) \
           AND ($2::text IS NULL OR u.email_normalized LIKE '%' || $2 || '%') \
           AND ($3::text IS NULL OR l.reset_type = $3) \
           AND ($4::text[] IS NULL OR l.source = ANY($4)) \
           AND ($5::date IS NULL OR l.created_at >= $5::date) \
           AND ($6::date IS NULL OR l.created_at < $6::date + 1)";
    let total = db_query(&format!("SELECT count(*)::bigint AS n {filter}"))
        .bind(user_id)
        .bind(email.as_deref())
        .bind(reset_type)
        .bind(&sources)
        .bind(start)
        .bind(end)
        .fetch_one(&pool)
        .await;
    let Ok(total) = total.map(|r| r.get::<i64, _>("n")) else {
        return unavailable();
    };
    let rows = db_query(&format!(
        "SELECT {LOG_COLUMNS} {filter} ORDER BY l.created_at DESC, l.id DESC LIMIT $7 OFFSET $8"
    ))
    .bind(user_id)
    .bind(email.as_deref())
    .bind(reset_type)
    .bind(&sources)
    .bind(start)
    .bind(end)
    .bind(per_page)
    .bind((page - 1).saturating_mul(per_page))
    .fetch_all(&pool)
    .await;
    let Ok(rows) = rows else {
        return unavailable();
    };
    json_response(
        StatusCode::OK,
        json!({
            "data": rows.iter().map(|r| log_json(r, true)).collect::<Vec<_>>(),
            "pagination": {
                "current_page": page,
                "last_page": ((total + per_page - 1) / per_page).max(1),
                "per_page": per_page,
                "total": total,
            }
        }),
    )
}

/// `GET traffic-reset/stats?days=`
pub(crate) async fn xboard_admin_traffic_reset_stats(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> Response {
    let (pool, _) = match reset_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let q = query_map(raw);
    let days = match opt(&q, "days").map(str::parse::<i32>) {
        None => 30,
        Some(Ok(d)) if (1..=365).contains(&d) => d,
        _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "天数需为 1-365"),
    };
    let row = db_query(
        "SELECT count(*)::bigint AS total_resets, \
                count(*) FILTER (WHERE source = 'admin')::bigint AS manual_resets, \
                count(*) FILTER (WHERE source = 'schedule')::bigint AS cron_resets, \
                count(*) FILTER (WHERE source IN ('order','gift_card'))::bigint AS purchase_resets \
         FROM traffic_reset_logs WHERE tenant_id = sevenboard_tenant_or_null() \
           AND created_at >= date_trunc('day', now()) - make_interval(days => $1)",
    )
    .bind(days)
    .fetch_one(&pool)
    .await;
    let Ok(row) = row else {
        return unavailable();
    };
    json_response(
        StatusCode::OK,
        json!({"data": {
            "total_resets": row.get::<i64, _>("total_resets"),
            // Upstream `auto` comes from user-access triggers, which this runtime never issues.
            "auto_resets": 0,
            "manual_resets": row.get::<i64, _>("manual_resets"),
            "cron_resets": row.get::<i64, _>("cron_resets"),
            "purchase_resets": row.get::<i64, _>("purchase_resets"),
            "days": days,
        }}),
    )
}

/// `GET traffic-reset/user/{userId}/history?limit=`
pub(crate) async fn xboard_admin_traffic_reset_user_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> Response {
    let (pool, _) = match reset_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let Ok(compat) = user_id.parse::<i64>() else {
        return passport_fail(StatusCode::NOT_FOUND, "用户不存在");
    };
    let q = query_map(raw);
    let limit = match opt(&q, "limit").map(str::parse::<i64>) {
        None => 10,
        Some(Ok(l)) if (1..=50).contains(&l) => l,
        _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "limit 需为 1-50"),
    };
    let user = db_query(
        "SELECT id, compat_user_id, email, reset_count, \
                FLOOR(EXTRACT(EPOCH FROM last_reset_at))::bigint AS last_reset_at, \
                FLOOR(EXTRACT(EPOCH FROM next_reset_at))::bigint AS next_reset_at \
         FROM users WHERE tenant_id = sevenboard_tenant_or_null() AND compat_user_id = $1",
    )
    .bind(compat)
    .fetch_optional(&pool)
    .await;
    let user = match user {
        Ok(Some(row)) => row,
        Ok(None) => return passport_fail(StatusCode::NOT_FOUND, "用户不存在"),
        Err(_) => return unavailable(),
    };
    let rows = db_query(&format!(
        "SELECT {LOG_COLUMNS} FROM traffic_reset_logs l JOIN users u ON u.id = l.user_id \
         WHERE l.tenant_id = sevenboard_tenant_or_null() AND l.user_id = $1 \
         ORDER BY l.created_at DESC, l.id DESC LIMIT $2"
    ))
    .bind(user.get::<Uuid, _>("id"))
    .bind(limit)
    .fetch_all(&pool)
    .await;
    let Ok(rows) = rows else {
        return unavailable();
    };
    json_response(
        StatusCode::OK,
        json!({"data": {
            "user": {
                "id": user.get::<Option<i64>, _>("compat_user_id"),
                "email": user.get::<String, _>("email"),
                "reset_count": user.get::<i32, _>("reset_count"),
                "last_reset_at": user.get::<Option<i64>, _>("last_reset_at"),
                "next_reset_at": user.get::<Option<i64>, _>("next_reset_at"),
            },
            "history": rows.iter().map(|r| log_json(r, false)).collect::<Vec<_>>(),
        }}),
    )
}

/// `POST traffic-reset/reset-user {user_id, reason?}`
pub(crate) async fn xboard_admin_traffic_reset_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match reset_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let Some(compat) = map.get("user_id").and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    }) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "用户ID不能为空");
    };
    let reason = match map.get("reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.chars().count() <= 255 => {
            Some(s.trim().to_owned()).filter(|s| !s.is_empty())
        }
        _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "原因最多255个字符"),
    };
    let result = async {
        let mut tx = pool.begin().await?;
        let user = db_query(
            "SELECT u.id, u.email, u.status, u.current_plan_id, u.traffic_used_bytes, \
                    u.traffic_up_bytes, u.traffic_down_bytes, \
                    COALESCE(u.expires_at IS NULL OR u.expires_at > now(), false) AS unexpired, \
                    p.reset_traffic_method \
             FROM users u LEFT JOIN plans p ON p.id = u.current_plan_id AND p.tenant_id = u.tenant_id \
             WHERE u.tenant_id = sevenboard_tenant_or_null() AND u.compat_user_id = $1 FOR UPDATE OF u",
        )
        .bind(compat)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(user) = user else {
            return Ok::<_, sqlx_core::Error>(Err((StatusCode::UNPROCESSABLE_ENTITY, "用户不存在")));
        };
        // Upstream canReset: active (not banned, unexpired) with a plan.
        if user.get::<i16, _>("status") <= 0
            || !user.get::<bool, _>("unexpired")
            || user.get::<Option<Uuid>, _>("current_plan_id").is_none()
        {
            return Ok(Err((StatusCode::BAD_REQUEST, "该用户当前不可重置流量")));
        }
        let method = match user.get::<Option<i16>, _>("reset_traffic_method") {
            Some(m) => i64::from(m),
            None => {
                let row = db_query(
                    "SELECT value FROM tenant_settings WHERE tenant_id = sevenboard_tenant_or_null() \
                     AND key = 'subscribe.reset_traffic_method'",
                )
                .fetch_optional(&mut *tx)
                .await?;
                row.and_then(|r| r.try_get::<Value, _>("value").ok())
                    .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                    .unwrap_or(1)
            }
        };
        let reset_type = match method {
            0 => "first_day_month",
            1 => "monthly",
            3 => "first_day_year",
            4 => "yearly",
            _ => "manual",
        };
        let user_id = user.get::<Uuid, _>("id");
        let mut metadata = serde_json::Map::new();
        if let Some(reason) = &reason {
            metadata.insert("reason".into(), json!(reason));
            metadata.insert("admin_id".into(), json!(admin));
        }
        db_query(
            "INSERT INTO traffic_reset_logs (user_id, previous_used_bytes, previous_up_bytes, \
                 previous_down_bytes, source, reset_type, metadata, actor_admin_id) \
             VALUES ($1, $2, $3, $4, 'admin', $5, $6, $7)",
        )
        .bind(user_id)
        .bind(user.get::<i64, _>("traffic_used_bytes"))
        .bind(user.get::<i64, _>("traffic_up_bytes"))
        .bind(user.get::<i64, _>("traffic_down_bytes"))
        .bind(reset_type)
        .bind(Value::Object(metadata))
        .bind(admin)
        .execute(&mut *tx)
        .await?;
        let updated = db_query(
            "UPDATE users SET traffic_used_bytes = 0, traffic_up_bytes = 0, traffic_down_bytes = 0, \
                    reset_count = reset_count + 1, last_reset_at = now(), updated_at = now() \
             WHERE id = $1 AND tenant_id = sevenboard_tenant_or_null() \
             RETURNING FLOOR(EXTRACT(EPOCH FROM last_reset_at))::bigint AS reset_time, \
                       FLOOR(EXTRACT(EPOCH FROM next_reset_at))::bigint AS next_reset_at",
        )
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        db_query(
            "INSERT INTO audit_events (actor_admin_id, action, resource_type, resource_id, outcome, details) \
             VALUES ($1, 'traffic_reset.user', 'user', $2, 'success', $3)",
        )
        .bind(admin)
        .bind(user_id.to_string())
        .bind(json!({"previous_used_bytes": user.get::<i64, _>("traffic_used_bytes"), "reset_type": reset_type}))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Ok(json!({
            "user_id": compat,
            "email": user.get::<String, _>("email"),
            "reset_time": updated.get::<i64, _>("reset_time"),
            "next_reset_at": updated.get::<Option<i64>, _>("next_reset_at"),
        })))
    }
    .await;
    match result {
        Ok(Ok(data)) => json_response(
            StatusCode::OK,
            json!({"message": "流量重置成功", "data": data}),
        ),
        Ok(Err((status, message))) => passport_fail(status, message),
        Err(_) => unavailable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_and_dates() {
        assert_eq!(upstream_source("admin"), "manual");
        assert_eq!(upstream_source("schedule"), "cron");
        assert_eq!(native_sources("manual"), Some(vec!["admin"]));
        assert_eq!(native_sources("bogus"), None);
        assert!(valid_date("2026-10-01"));
        assert!(!valid_date("2026-1-01"));
        assert!(!valid_date("2026-10-01'"));
        assert_eq!(fmt_bytes(1536), "1.50 KB");
    }
}
