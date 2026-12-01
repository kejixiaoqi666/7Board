//! XBoard-shaped user and guest endpoints backed by data 7Board already stores.
//!
//! Only routes whose data exists are served here. Anything needing tables that are not built yet
//! (tickets, invites, order checkout, ...) stays unregistered instead of returning empty success.
use super::*;
use axum::body::Bytes;

fn auth_required() -> Response {
    passport_fail(StatusCode::FORBIDDEN, "未登录或登陆已过期")
}

async fn current_user(headers: &HeaderMap, pool: &PgPool) -> Result<Uuid, Response> {
    require_user(headers, pool).await.map_err(|response| {
        if response.status() == StatusCode::SERVICE_UNAVAILABLE {
            passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
        } else {
            auth_required()
        }
    })
}

pub(crate) async fn xboard_user_info(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let row = db_query(
        "SELECT u.email, u.status, u.balance_minor, u.traffic_limit_bytes, u.metadata, \
                u.commission_balance_minor, u.discount_percent, u.commission_rate, u.telegram_id, p.compat_plan_id, \
                COALESCE(EXTRACT(EPOCH FROM u.expires_at)::bigint, 0) AS expired_at, \
                EXTRACT(EPOCH FROM u.created_at)::bigint AS created_at, \
                (SELECT EXTRACT(EPOCH FROM max(created_at))::bigint FROM user_sessions WHERE user_id = u.id) AS last_login_at, \
                c.credential_uuid::text AS uuid \
         FROM users u LEFT JOIN node_user_credentials c ON c.user_id = u.id \
         LEFT JOIN plans p ON p.id=u.current_plan_id WHERE u.id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await;
    let Ok(Some(row)) = row else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let metadata = row
        .try_get::<Value, _>("metadata")
        .unwrap_or_else(|_| json!({}));
    let remind = |key: &str| i64::from(metadata.get(key).and_then(Value::as_bool).unwrap_or(true));
    let expired_at = row.try_get::<i64, _>("expired_at").unwrap_or_default();
    passport_ok(json!({
        "email": row.try_get::<String, _>("email").unwrap_or_default(),
        "transfer_enable": row.try_get::<i64, _>("traffic_limit_bytes").unwrap_or_default(),
        "last_login_at": row.try_get::<Option<i64>, _>("last_login_at").ok().flatten(),
        "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
        "banned": i64::from(row.try_get::<i16, _>("status").unwrap_or(1) <= 0),
        "remind_expire": remind("remind_expire"),
        "remind_traffic": remind("remind_traffic"),
        "expired_at": if expired_at == 0 { Value::Null } else { json!(expired_at) },
        "balance": row.try_get::<i64, _>("balance_minor").unwrap_or_default(),
        "commission_balance": row.try_get::<i64, _>("commission_balance_minor").unwrap_or_default(),
        "plan_id": row.try_get::<Option<i64>, _>("compat_plan_id").ok().flatten(),
        "discount": row.try_get::<Option<i16>, _>("discount_percent").ok().flatten(),
        "commission_rate": row.try_get::<Option<i16>, _>("commission_rate").ok().flatten(),
        "telegram_id": row.try_get::<Option<i64>, _>("telegram_id").ok().flatten(),
        "uuid": row.try_get::<Option<String>, _>("uuid").ok().flatten(),
        "avatar_url": null,
    }))
}

pub(crate) async fn xboard_reset_security(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    match reset_user_security(pool, user_id).await {
        Ok(token) => passport_ok(json!(subscription_url(&token))),
        Err(_) => passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    }
}

pub(crate) async fn xboard_active_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let current = bearer_digest(&headers).unwrap_or_default();
    let rows = db_query(
        "SELECT id::text AS id, host(ip) AS ip, user_agent, token_hash = $2 AS is_current, \
                EXTRACT(EPOCH FROM created_at)::bigint AS created_at, \
                EXTRACT(EPOCH FROM expires_at)::bigint AS expires_at \
         FROM user_sessions WHERE user_id = $1 AND revoked_at IS NULL AND expires_at > now() \
         ORDER BY created_at DESC LIMIT 100",
    )
    .bind(user_id)
    .bind(current)
    .fetch_all(pool)
    .await;
    let Ok(rows) = rows else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let sessions: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "ip": row.try_get::<Option<String>, _>("ip").ok().flatten(),
                "user_agent": row.try_get::<String, _>("user_agent").unwrap_or_default(),
                "current": row.try_get::<bool, _>("is_current").unwrap_or(false),
                "created_at": row.try_get::<i64, _>("created_at").unwrap_or_default(),
                "expires_at": row.try_get::<i64, _>("expires_at").unwrap_or_default(),
            })
        })
        .collect();
    passport_ok(json!(sessions))
}

pub(crate) async fn xboard_remove_active_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let Ok(session_id) = Uuid::parse_str(&field(&map, "session_id")) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "会话参数有误");
    };
    match db_query(
        "UPDATE user_sessions SET revoked_at = now() \
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
    )
    .bind(session_id)
    .bind(user_id)
    .execute(pool)
    .await
    {
        Ok(done) if done.rows_affected() > 0 => passport_ok(json!(true)),
        Ok(_) => passport_fail(StatusCode::BAD_REQUEST, "会话不存在"),
        Err(_) => passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用"),
    }
}

pub(crate) async fn xboard_traffic_log(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let rows = db_query(
        "SELECT date_trunc('day', recorded_at) AS day, \
                EXTRACT(EPOCH FROM date_trunc('day', recorded_at))::bigint AS record_at, \
                SUM(bytes_up)::bigint AS u, SUM(bytes_down)::bigint AS d \
         FROM traffic_ledger_entries WHERE user_id = $1 AND recorded_at > now() - interval '30 days' \
         GROUP BY 1 ORDER BY 1 DESC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await;
    let Ok(rows) = rows else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let log: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "u": row.try_get::<i64, _>("u").unwrap_or_default(),
                "d": row.try_get::<i64, _>("d").unwrap_or_default(),
                "record_at": row.try_get::<i64, _>("record_at").unwrap_or_default(),
                "server_rate": "1.00",
            })
        })
        .collect();
    passport_ok(json!(log))
}

async fn site_text(pool: &PgPool, key: &str) -> Value {
    db_query("SELECT value FROM tenant_settings WHERE key = $1")
        .bind(format!("site.{key}"))
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|row| row.try_get::<Value, _>("value").ok())
        .filter(Value::is_string)
        .unwrap_or(Value::Null)
}

/// Shared by the guest and user config routes; features 7Board does not provide report as off.
pub(crate) async fn xboard_comm_config(State(state): State<AppState>) -> Response {
    let Some(pool) = &state.pool else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let email_verify = match setting_flag(pool, "email_verify").await {
        Ok(flag) => flag,
        Err(response) => return response,
    };
    passport_ok(json!({
        "tos_url": site_text(pool, "tos_url").await,
        "is_email_verify": i64::from(email_verify),
        "is_invite_force": 0,
        "email_whitelist_suffix": 0,
        "is_recaptcha": 0,
        "recaptcha_site_key": null,
        "app_description": site_text(pool, "app_description").await,
        "app_url": site_text(pool, "app_url").await,
        "logo": site_text(pool, "logo").await,
    }))
}

pub(crate) async fn xboard_user_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用");
    };
    let user_id = match current_user(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let mut patch = serde_json::Map::new();
    for key in ["remind_expire", "remind_traffic"] {
        if map.contains_key(key) {
            let raw = field(&map, key);
            if !matches!(raw.as_str(), "0" | "1" | "true" | "false") {
                return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "参数有误");
            }
            patch.insert(key.to_owned(), json!(raw == "1" || raw == "true"));
        }
    }
    if patch.is_empty() {
        return passport_fail(StatusCode::BAD_REQUEST, "没有可更新的字段");
    }
    match db_query("UPDATE users SET metadata = metadata || $2, updated_at = now() WHERE id = $1")
        .bind(user_id)
        .bind(Value::Object(patch))
        .execute(pool)
        .await
    {
        Ok(_) => passport_ok(json!(true)),
        Err(_) => passport_fail(StatusCode::SERVICE_UNAVAILABLE, "保存失败"),
    }
}
