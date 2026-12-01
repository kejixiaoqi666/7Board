use super::*;

pub(crate) async fn require_admin(headers: &HeaderMap, pool: &PgPool) -> Result<i64, Response> {
    let Some(digest) = bearer_digest(headers) else {
        return Err(error_response(
            StatusCode::UNAUTHORIZED,
            "admin_auth_required",
        ));
    };
    match db_query(
        "SELECT s.admin_user_id FROM admin_sessions s \
         JOIN admin_users a ON a.id = s.admin_user_id \
         WHERE s.token_hash = $1 AND s.revoked_at IS NULL AND s.expires_at > now() \
           AND a.is_active AND a.roles @> '[\"owner\"]'::jsonb LIMIT 1",
    )
    .bind(digest)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row
            .try_get::<i64, _>("admin_user_id")
            .map_err(|_| error_response(StatusCode::UNAUTHORIZED, "admin_session_invalid")),
        Ok(None) => Err(error_response(
            StatusCode::UNAUTHORIZED,
            "admin_session_invalid",
        )),
        Err(error) => {
            let _ = error;
            Err(error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "database_unavailable",
            ))
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct LoginRequest {
    pub(crate) email: String,
    pub(crate) password: String,
}

pub(crate) async fn admin_login(
    State(state): State<AppState>,
    Json(payload): Json<LoginRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let email = payload.email.trim().to_lowercase();
    if email.is_empty() || email.len() > 320 || payload.password.is_empty() {
        return error_response(StatusCode::UNAUTHORIZED, "invalid_credentials");
    }
    let limit_key = format!("admin-login:{email}");
    if attempts_locked(pool, &limit_key).await {
        return too_many_attempts();
    }
    let row = match db_query(
        "SELECT id, password_hash, is_active FROM admin_users \
         WHERE email_normalized = $1 LIMIT 1",
    )
    .bind(&email)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(error) => {
            let _ = error;
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
        }
    };
    let Some(row) = row else {
        return error_response(StatusCode::UNAUTHORIZED, "invalid_credentials");
    };
    let active = row.try_get::<bool, _>("is_active").unwrap_or(false);
    let password_hash = row
        .try_get::<String, _>("password_hash")
        .unwrap_or_default();
    if !active || !verify_password(&payload.password, &password_hash) {
        return error_response(StatusCode::UNAUTHORIZED, "invalid_credentials");
    }
    attempts_clear(pool, &limit_key).await;
    let admin_id = match row.try_get::<i64, _>("id") {
        Ok(id) => id,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let mut raw_token = [0_u8; 32];
    if random_fill(&mut raw_token).is_err() {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session_generation_failed",
        );
    }
    let token = hex_encode(&raw_token);
    let token_hash = Sha256::digest(token.as_bytes()).to_vec();
    let session_id = Uuid::new_v4();
    if db_query(
        "INSERT INTO admin_sessions (id, admin_user_id, token_hash, expires_at) \
         VALUES ($1, $2, $3, now() + interval '8 hours')",
    )
    .bind(session_id)
    .bind(admin_id)
    .bind(token_hash)
    .execute(pool)
    .await
    .is_err()
    {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    let _ = db_query("UPDATE admin_users SET last_login_at = now() WHERE id = $1")
        .bind(admin_id)
        .execute(pool)
        .await;
    json_response(
        StatusCode::OK,
        json!({
            "token": token,
            "token_type": "Bearer",
            "expires_in": 8 * 60 * 60,
            "admin_id": admin_id,
        }),
    )
}

// Self-service only: do not reuse this for owner/permission-gated admin APIs.
async fn require_admin_self(
    headers: &HeaderMap,
    pool: &PgPool,
) -> Result<i64, (StatusCode, &'static str)> {
    let digest = bearer_digest(headers).ok_or((StatusCode::UNAUTHORIZED, "admin_auth_required"))?;
    let row = db_query(
        "SELECT s.admin_user_id FROM admin_sessions s \
         JOIN admin_users a ON a.id = s.admin_user_id \
         WHERE s.tenant_id = sevenboard_tenant_or_null() \
           AND a.tenant_id = sevenboard_tenant_or_null() \
           AND s.token_hash = $1 AND s.revoked_at IS NULL AND s.expires_at > now() \
           AND a.is_active LIMIT 1",
    )
    .bind(digest)
    .fetch_optional(pool)
    .await
    .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"))?
    .ok_or((StatusCode::UNAUTHORIZED, "admin_session_invalid"))?;
    row.try_get("admin_user_id")
        .map_err(|_| (StatusCode::UNAUTHORIZED, "admin_session_invalid"))
}

pub(crate) async fn admin_logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let admin_id = match require_admin_self(&headers, pool).await {
        Ok(id) => id,
        Err((status, code)) => return error_response(status, code),
    };
    let Some(digest) = bearer_digest(&headers) else {
        return error_response(StatusCode::UNAUTHORIZED, "admin_auth_required");
    };
    match db_query(
        "UPDATE admin_sessions SET revoked_at = now() \
         WHERE tenant_id = sevenboard_tenant_or_null() \
           AND token_hash = $1 AND admin_user_id = $2 \
           AND revoked_at IS NULL AND expires_at > now() \
           AND EXISTS (SELECT 1 FROM admin_users a WHERE a.id = $2 \
             AND a.tenant_id = sevenboard_tenant_or_null() AND a.is_active)",
    )
    .bind(digest)
    .bind(admin_id)
    .execute(pool)
    .await
    {
        Ok(result) if result.rows_affected() > 0 => {
            json_response(StatusCode::OK, json!({ "revoked": true }))
        }
        Ok(_) => error_response(StatusCode::UNAUTHORIZED, "admin_session_invalid"),
        Err(_) => error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
}

pub(crate) async fn admin_me(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let admin_id = match require_admin_self(&headers, pool).await {
        Ok(id) => id,
        Err((status, code)) => return error_response(status, code),
    };
    match db_query(
        "SELECT id, email, display_name, roles FROM admin_users \
         WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1 AND is_active = true LIMIT 1",
    )
    .bind(admin_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => {
            let id = row.try_get::<i64, _>("id").unwrap_or(admin_id);
            let email = row.try_get::<String, _>("email").unwrap_or_default();
            let display_name = row.try_get::<String, _>("display_name").unwrap_or_default();
            let roles = row
                .try_get::<Value, _>("roles")
                .unwrap_or_else(|_| json!([]));
            json_response(
                StatusCode::OK,
                json!({ "id": id, "email": email, "display_name": display_name, "roles": roles }),
            )
        }
        Ok(None) => error_response(StatusCode::UNAUTHORIZED, "admin_session_invalid"),
        Err(_) => error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
}

pub(crate) async fn admin_token_id(pool: &PgPool, token: &str) -> Option<i64> {
    let digest = Sha256::digest(token.as_bytes()).to_vec();
    db_query(
        "SELECT s.admin_user_id FROM admin_sessions s \
         JOIN admin_users a ON a.id = s.admin_user_id \
         WHERE s.token_hash = $1 AND s.revoked_at IS NULL AND s.expires_at > now() \
           AND a.is_active AND a.roles @> '[\"owner\"]'::jsonb LIMIT 1",
    )
    .bind(digest)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .and_then(|row| row.try_get::<i64, _>("admin_user_id").ok())
}

pub(crate) async fn ws_runtime_snapshot(pool: &PgPool) -> Option<(i64, i64, i64, i64)> {
    let row = db_query(
        "SELECT \
            (SELECT COUNT(*)::bigint FROM logical_nodes) AS logical_nodes, \
            (SELECT COUNT(*)::bigint FROM node_members WHERE status = 'online') AS online_members, \
            (SELECT COUNT(*)::bigint FROM online_sessions WHERE expires_at > now()) AS online_sessions, \
            (SELECT COUNT(DISTINCT user_id)::bigint FROM online_sessions WHERE expires_at > now()) AS online_users",
    )
    .fetch_one(pool)
    .await
    .ok()?;
    Some((
        row.try_get("logical_nodes").ok()?,
        row.try_get("online_members").ok()?,
        row.try_get("online_sessions").ok()?,
        row.try_get("online_users").ok()?,
    ))
}

pub(crate) async fn ws_admin(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let initial_token = bearer_token(&headers).map(str::to_owned);
    ws.on_upgrade(move |socket| ws_admin_session(socket, state, initial_token))
        .into_response()
}

pub(crate) async fn ws_admin_session(
    mut socket: WebSocket,
    state: AppState,
    initial_token: Option<String>,
) {
    let Some(pool) = state.pool else {
        let _ = socket
            .send(Message::Text(
                json!({ "type": "error", "error": "database_unavailable" })
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    };
    let token = if let Some(token) = initial_token {
        Some(token)
    } else {
        match tokio::time::timeout(Duration::from_secs(10), socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| {
                    (value["type"] == "auth").then(|| value["token"].as_str().map(str::to_owned))
                })
                .flatten(),
            _ => None,
        }
    };
    let Some(token) = token.filter(|token| !token.is_empty()) else {
        let _ = socket
            .send(Message::Text(
                json!({ "type": "error", "error": "admin_auth_required" })
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    };
    if admin_token_id(&pool, &token).await.is_none() {
        let _ = socket
            .send(Message::Text(
                json!({ "type": "error", "error": "admin_session_invalid" })
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    }
    if socket
        .send(Message::Text(
            json!({
                "type": "hello",
                "service": "7board",
                "read_only": true,
                "heartbeat_seconds": 15,
                "snapshot": "bounded-node-runtime-summary"
            })
            .to_string()
            .into(),
        ))
        .await
        .is_err()
    {
        return;
    }
    let mut interval = tokio::time::interval(Duration::from_secs(15));
    let mut previous = None;
    if let Some(snapshot) = ws_runtime_snapshot(&pool).await {
        previous = Some(snapshot);
        if socket
            .send(Message::Text(
                json!({
                    "type": "node_snapshot",
                    "count": snapshot.0,
                    "online_members": snapshot.1,
                    "online_sessions": snapshot.2,
                    "online_users": snapshot.3,
                    "ts": unix_now(),
                })
                .to_string()
                .into(),
            ))
            .await
            .is_err()
        {
            return;
        }
    }
    loop {
        tokio::select! {
            _ = interval.tick() => {
                if admin_token_id(&pool, &token).await.is_none() {
                    let _ = socket.send(Message::Text(json!({"type":"error","error":"admin_session_invalid"}).to_string().into())).await;
                    break;
                }
                let snapshot = ws_runtime_snapshot(&pool).await;
                let Some(snapshot) = snapshot else { break; };
                let changed = previous != Some(snapshot);
                previous = Some(snapshot);
                let message = if changed {
                    json!({
                        "type": "node_snapshot",
                        "count": snapshot.0,
                        "online_members": snapshot.1,
                        "online_sessions": snapshot.2,
                        "online_users": snapshot.3,
                        "ts": unix_now(),
                    })
                } else {
                    json!({ "type": "heartbeat", "ts": unix_now() })
                };
                if socket.send(Message::Text(message.to_string().into())).await.is_err() { break; }
            }
            incoming = socket.next() => {
                match incoming {
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() { break; }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if text.as_str() == "ping" && socket.send(Message::Text(json!({"type":"heartbeat","ts":unix_now()}).to_string().into())).await.is_err() { break; }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(Message::Binary(_))) | Some(Ok(Message::Pong(_))) => {}
                }
            }
        }
    }
}

pub(crate) async fn fetch_operational_summary(pool: &PgPool) -> Result<PgRow, ()> {
    db_query(
        "SELECT \
            (SELECT COUNT(*)::bigint FROM users) AS user_count, \
            (SELECT COUNT(*)::bigint FROM admin_users WHERE is_active = true) AS admin_count, \
            (SELECT COUNT(*)::bigint FROM plans WHERE is_active = true) AS active_plan_count, \
            (SELECT COUNT(*)::bigint FROM subscriptions WHERE status IN ('active', 'pending')) AS active_subscription_count, \
            (SELECT COUNT(*)::bigint FROM orders) AS order_count, \
            (SELECT COUNT(*)::bigint FROM logical_nodes) AS logical_node_count, \
            (SELECT COUNT(*)::bigint FROM node_members) AS member_count, \
            (SELECT COUNT(*)::bigint FROM node_members WHERE status = 'online') AS online_member_count, \
            (SELECT COUNT(*)::bigint FROM online_sessions WHERE expires_at > now()) AS online_session_count, \
            (SELECT COUNT(DISTINCT user_id)::bigint FROM online_sessions WHERE expires_at > now()) AS online_user_count, \
            (SELECT COUNT(*)::bigint FROM traffic_batches) AS traffic_batch_count, \
            (SELECT COUNT(*)::bigint FROM traffic_ledger_entries) AS traffic_ledger_count, \
            (SELECT COALESCE(SUM(total_up), 0)::bigint FROM traffic_batches) AS traffic_up_bytes, \
            (SELECT COALESCE(SUM(total_down), 0)::bigint FROM traffic_batches) AS traffic_down_bytes, \
            (SELECT COUNT(*)::bigint FROM legacy_traffic_samples) AS legacy_traffic_sample_count, \
            (SELECT COUNT(*)::bigint FROM legacy_machine_load_samples) AS legacy_load_sample_count, \
            (SELECT MAX(accepted_at)::text FROM traffic_batches) AS last_traffic_batch_at, \
            now()::text AS generated_at",
    )
    .fetch_one(pool)
    .await
    .map_err(|_| ())
}

pub(crate) fn operational_summary_value(row: &PgRow) -> Value {
    json!({
        "generated_at": optional_text_field(row, "generated_at"),
        "users": {
            "total": i64_field(row, "user_count"),
            "admins": i64_field(row, "admin_count"),
        },
        "subscriptions": {
            "active_or_pending": i64_field(row, "active_subscription_count"),
        },
        "plans": {
            "active": i64_field(row, "active_plan_count"),
        },
        "orders": {
            "total": i64_field(row, "order_count"),
        },
        "fabric": {
            "logical_nodes": i64_field(row, "logical_node_count"),
            "members": i64_field(row, "member_count"),
            "online_members": i64_field(row, "online_member_count"),
            "online_sessions": i64_field(row, "online_session_count"),
            "online_users": i64_field(row, "online_user_count"),
        },
        "traffic": {
            "batches": i64_field(row, "traffic_batch_count"),
            "ledger_entries": i64_field(row, "traffic_ledger_count"),
            "up_bytes": i64_field(row, "traffic_up_bytes"),
            "down_bytes": i64_field(row, "traffic_down_bytes"),
            "last_batch_at": optional_text_field(row, "last_traffic_batch_at"),
        },
        "legacy_samples": {
            "traffic": i64_field(row, "legacy_traffic_sample_count"),
            "machine_load": i64_field(row, "legacy_load_sample_count"),
        },
    })
}

pub(crate) async fn admin_summary(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    match fetch_operational_summary(pool).await {
        Ok(row) => json_response(StatusCode::OK, operational_summary_value(&row)),
        Err(_) => error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
}

pub(crate) async fn admin_traffic_summary(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    match fetch_operational_summary(pool).await {
        Ok(row) => {
            let value = operational_summary_value(&row);
            json_response(
                StatusCode::OK,
                json!({
                    "current": value["traffic"],
                    "online": value["fabric"],
                    "legacy": value["legacy_samples"],
                    "generated_at": value["generated_at"],
                }),
            )
        }
        Err(_) => error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct AdminPageQuery {
    pub(crate) limit: Option<u32>,
    pub(crate) cursor: Option<Uuid>,
    pub(crate) search: Option<String>,
}

pub(crate) fn page_limit(value: Option<u32>) -> i64 {
    value.unwrap_or(50).clamp(1, 200) as i64
}

pub(crate) fn page_search(value: Option<String>) -> Option<String> {
    let value = value?.trim().to_lowercase();
    (!value.is_empty() && value.len() <= 160).then_some(value)
}

#[derive(Debug, Serialize)]
pub(crate) struct AdminUserItem {
    pub(crate) id: Uuid,
    pub(crate) email: String,
    pub(crate) status: i16,
    pub(crate) is_admin: bool,
    pub(crate) balance_minor: i64,
    pub(crate) traffic_limit_bytes: i64,
    pub(crate) traffic_used_bytes: i64,
    pub(crate) expires_at: Option<String>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
}

pub(crate) fn admin_user_item(row: &PgRow) -> Option<AdminUserItem> {
    Some(AdminUserItem {
        id: row.try_get("id").ok()?,
        email: row.try_get("email").ok()?,
        status: row.try_get("status").ok()?,
        is_admin: row.try_get("is_admin").ok()?,
        balance_minor: row.try_get("balance_minor").ok()?,
        traffic_limit_bytes: row.try_get("traffic_limit_bytes").ok()?,
        traffic_used_bytes: row.try_get("traffic_used_bytes").ok()?,
        expires_at: row.try_get("expires_at").ok()?,
        created_at: row.try_get("created_at").ok()?,
        updated_at: row.try_get("updated_at").ok()?,
    })
}

pub(crate) async fn list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminPageQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin_permission(&headers, pool, "users.manage").await {
        return response;
    }
    let limit = page_limit(query.limit);
    let search = page_search(query.search).unwrap_or_default();
    let cursor = query.cursor.unwrap_or_else(Uuid::nil);
    let rows = match db_query(
        "SELECT id, email, status, is_admin, balance_minor, traffic_limit_bytes, traffic_used_bytes, \
                expires_at::text, created_at::text, updated_at::text \
         FROM users \
         WHERE tenant_id = sevenboard_tenant_or_null() AND id > $1 AND ($2 = '' OR email_normalized LIKE '%' || $2 || '%') \
         ORDER BY id ASC LIMIT $3",
    )
    .bind(cursor)
    .bind(search.clone())
    .bind(limit + 1)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let has_more = rows.len() > limit as usize;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize));
    for row in rows.iter().take(limit as usize) {
        let Some(item) = admin_user_item(row) else {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
        };
        items.push(item);
    }
    let next_cursor = has_more
        .then(|| items.last().map(|item| item.id.to_string()))
        .flatten();
    json_response(
        StatusCode::OK,
        json!({ "items": items, "next_cursor": next_cursor, "limit": limit, "search": search }),
    )
}

#[derive(Debug, Serialize)]
pub(crate) struct AdminPlanItem {
    pub(crate) id: Uuid,
    pub(crate) slug: String,
    pub(crate) name: String,
    pub(crate) price_minor: i64,
    pub(crate) interval_days: i32,
    pub(crate) traffic_limit_bytes: i64,
    pub(crate) speed_limit_bps: i64,
    pub(crate) is_active: bool,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
}

pub(crate) fn admin_plan_item(row: &PgRow) -> Option<AdminPlanItem> {
    Some(AdminPlanItem {
        id: row.try_get("id").ok()?,
        slug: row.try_get("slug").ok()?,
        name: row.try_get("name").ok()?,
        price_minor: row.try_get("price_minor").ok()?,
        interval_days: row.try_get("interval_days").ok()?,
        traffic_limit_bytes: row.try_get("traffic_limit_bytes").ok()?,
        speed_limit_bps: row.try_get("speed_limit_bps").ok()?,
        is_active: row.try_get("is_active").ok()?,
        created_at: row.try_get("created_at").ok()?,
        updated_at: row.try_get("updated_at").ok()?,
    })
}

pub(crate) async fn list_plans(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminPageQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    let limit = page_limit(query.limit);
    let search = page_search(query.search).unwrap_or_default();
    let cursor = query.cursor.unwrap_or_else(Uuid::nil);
    let rows = match db_query(
        "SELECT id, slug, name, price_minor, interval_days, traffic_limit_bytes, speed_limit_bps, \
                is_active, created_at::text, updated_at::text \
         FROM plans \
         WHERE id > $1 AND ($2 = '' OR slug LIKE '%' || $2 || '%' OR lower(name) LIKE '%' || $2 || '%') \
         ORDER BY id ASC LIMIT $3",
    )
    .bind(cursor)
    .bind(search.clone())
    .bind(limit + 1)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let has_more = rows.len() > limit as usize;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize));
    for row in rows.iter().take(limit as usize) {
        let Some(item) = admin_plan_item(row) else {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
        };
        items.push(item);
    }
    let next_cursor = has_more
        .then(|| items.last().map(|item| item.id.to_string()))
        .flatten();
    json_response(
        StatusCode::OK,
        json!({ "items": items, "next_cursor": next_cursor, "limit": limit, "search": search }),
    )
}

#[derive(Debug, Serialize)]
pub(crate) struct AdminOrderItem {
    pub(crate) id: Uuid,
    pub(crate) user_id: Uuid,
    pub(crate) plan_id: Option<Uuid>,
    pub(crate) trade_no: String,
    pub(crate) amount_minor: i64,
    pub(crate) status: String,
    pub(crate) payment_method: Option<String>,
    pub(crate) paid_at: Option<String>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
}

pub(crate) fn admin_order_item(row: &PgRow) -> Option<AdminOrderItem> {
    Some(AdminOrderItem {
        id: row.try_get("id").ok()?,
        user_id: row.try_get("user_id").ok()?,
        plan_id: row.try_get("plan_id").ok()?,
        trade_no: row.try_get("trade_no").ok()?,
        amount_minor: row.try_get("amount_minor").ok()?,
        status: row.try_get("status").ok()?,
        payment_method: row.try_get("payment_method").ok()?,
        paid_at: row.try_get("paid_at").ok()?,
        created_at: row.try_get("created_at").ok()?,
        updated_at: row.try_get("updated_at").ok()?,
    })
}

pub(crate) async fn list_orders(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminPageQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    let limit = page_limit(query.limit);
    let search = page_search(query.search).unwrap_or_default();
    let cursor = query.cursor.unwrap_or_else(Uuid::nil);
    let rows = match db_query(
        "SELECT id, user_id, plan_id, trade_no, amount_minor, status, payment_method, paid_at::text, \
                created_at::text, updated_at::text \
         FROM orders \
         WHERE id > $1 AND ($2 = '' OR lower(trade_no) LIKE '%' || $2 || '%') \
         ORDER BY id ASC LIMIT $3",
    )
    .bind(cursor)
    .bind(search.clone())
    .bind(limit + 1)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let has_more = rows.len() > limit as usize;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize));
    for row in rows.iter().take(limit as usize) {
        let Some(item) = admin_order_item(row) else {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
        };
        items.push(item);
    }
    let next_cursor = has_more
        .then(|| items.last().map(|item| item.id.to_string()))
        .flatten();
    json_response(
        StatusCode::OK,
        json!({ "items": items, "next_cursor": next_cursor, "limit": limit, "search": search }),
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct UserStatusMutation {
    pub(crate) status: Option<i16>,
    pub(crate) banned: Option<bool>,
}

pub(crate) async fn update_user_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<Uuid>,
    Json(payload): Json<UserStatusMutation>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let admin_id = match require_admin_permission(&headers, pool, "users.manage").await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let next_status = match (payload.status, payload.banned) {
        (Some(_), Some(_)) => {
            return error_response(StatusCode::UNPROCESSABLE_ENTITY, "status_banned_conflict");
        }
        (Some(status), None) => status,
        (None, Some(banned)) => i16::from(!banned),
        (None, None) => return error_response(StatusCode::BAD_REQUEST, "status_required"),
    };
    if !(0..=3).contains(&next_status) {
        return error_response(StatusCode::BAD_REQUEST, "invalid_user_status");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let map = serde_json::Map::from_iter([("status".to_owned(), json!(next_status))]);
    let patch = match AdminUserPatch::parse(&map) {
        Ok(value) => value,
        Err(error) => return error_response(StatusCode::UNPROCESSABLE_ENTITY, error),
    };
    if let Err(error) = patch.apply(&mut tx, user_id).await {
        return error_response(
            if error == "user_not_found" {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            },
            error,
        );
    }
    if audit_user_action(
        &mut tx,
        admin_id,
        "user.status.update",
        Some(&user_id.to_string()),
        json!({"status":next_status}),
    )
    .await
    .is_err()
    {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "audit_write_failed");
    }
    if tx.commit().await.is_err() {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    }
    json_response(
        StatusCode::OK,
        json!({
            "id": user_id,
            "status": next_status,
            "banned": next_status <= 0,
        }),
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct SubscriptionPageQuery {
    pub(crate) limit: Option<u32>,
    pub(crate) cursor: Option<Uuid>,
    pub(crate) user_id: Option<Uuid>,
    pub(crate) status: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct AdminSubscriptionItem {
    pub(crate) id: Uuid,
    pub(crate) user_id: Uuid,
    pub(crate) plan_id: Uuid,
    pub(crate) status: String,
    pub(crate) starts_at: String,
    pub(crate) ends_at: Option<String>,
    pub(crate) traffic_limit_bytes: i64,
    pub(crate) traffic_used_bytes: i64,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
}

pub(crate) fn admin_subscription_item(row: &PgRow) -> Option<AdminSubscriptionItem> {
    Some(AdminSubscriptionItem {
        id: row.try_get("id").ok()?,
        user_id: row.try_get("user_id").ok()?,
        plan_id: row.try_get("plan_id").ok()?,
        status: row.try_get("status").ok()?,
        starts_at: row.try_get("starts_at").ok()?,
        ends_at: row.try_get("ends_at").ok()?,
        traffic_limit_bytes: row.try_get("traffic_limit_bytes").ok()?,
        traffic_used_bytes: row.try_get("traffic_used_bytes").ok()?,
        created_at: row.try_get("created_at").ok()?,
        updated_at: row.try_get("updated_at").ok()?,
    })
}

pub(crate) async fn list_subscriptions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SubscriptionPageQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    let limit = page_limit(query.limit);
    let cursor = query.cursor.unwrap_or_else(Uuid::nil);
    let status = query.status.unwrap_or_default().trim().to_lowercase();
    if status.len() > 32
        || (!status.is_empty()
            && !["pending", "active", "paused", "expired", "cancelled"].contains(&status.as_str()))
    {
        return error_response(StatusCode::BAD_REQUEST, "invalid_subscription_status");
    }
    let rows = match db_query(
        "SELECT id, user_id, plan_id, status, starts_at::text, ends_at::text, \
                traffic_limit_bytes, traffic_used_bytes, created_at::text, updated_at::text \
         FROM subscriptions \
         WHERE id > $1 AND ($2::uuid IS NULL OR user_id = $2) \
           AND ($3 = '' OR status = $3) \
         ORDER BY id ASC LIMIT $4",
    )
    .bind(cursor)
    .bind(query.user_id)
    .bind(status.clone())
    .bind(limit + 1)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let has_more = rows.len() > limit as usize;
    let mut items = Vec::with_capacity(rows.len().min(limit as usize));
    for row in rows.iter().take(limit as usize) {
        let Some(item) = admin_subscription_item(row) else {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
        };
        items.push(item);
    }
    let next_cursor = has_more
        .then(|| items.last().map(|item| item.id.to_string()))
        .flatten();
    json_response(
        StatusCode::OK,
        json!({ "items": items, "next_cursor": next_cursor, "limit": limit, "status": status }),
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct AuditPageQuery {
    pub(crate) limit: Option<u32>,
    pub(crate) cursor: Option<i64>,
}

pub(crate) async fn list_audit_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuditPageQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    let limit = page_limit(query.limit);
    let cursor = query.cursor.unwrap_or(i64::MAX);
    let rows = match db_query(
        "SELECT id, request_id, actor_admin_id, action, resource_type, resource_id, outcome, details, created_at::text \
         FROM audit_events WHERE tenant_id = sevenboard_tenant_or_null() AND id < $1 ORDER BY id DESC LIMIT $2",
    )
    .bind(cursor)
    .bind(limit + 1)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let has_more = rows.len() > limit as usize;
    let items: Vec<Value> = rows
        .iter()
        .take(limit as usize)
        .map(|row| {
            json!({
                "id": row.try_get::<i64, _>("id").unwrap_or_default(),
                "request_id": row.try_get::<Option<Uuid>, _>("request_id").ok().flatten(),
                "actor_admin_id": row.try_get::<Option<i64>, _>("actor_admin_id").ok().flatten(),
                "action": row.try_get::<String, _>("action").unwrap_or_default(),
                "resource_type": row.try_get::<String, _>("resource_type").unwrap_or_default(),
                "resource_id": row.try_get::<Option<String>, _>("resource_id").ok().flatten(),
                "outcome": row.try_get::<String, _>("outcome").unwrap_or_default(),
                "details": redact_config_value(&row.try_get::<Value, _>("details").unwrap_or_else(|_| json!({}))),
                "created_at": row.try_get::<String, _>("created_at").unwrap_or_default(),
            })
        })
        .collect();
    let next_cursor = has_more.then(|| items.last().and_then(|item| item["id"].as_i64()));
    json_response(
        StatusCode::OK,
        json!({ "items": items, "next_cursor": next_cursor.flatten(), "limit": limit }),
    )
}

pub(crate) async fn list_protocols(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    json_response(StatusCode::OK, protocols::catalog())
}

pub(crate) async fn admin_capabilities(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    json_response(
        StatusCode::OK,
        json!({
            "runtime": "rust",
            "database": "postgresql",
            "api_namespace": "/api/v1",
            "legacy_xboard_compatibility": true,
            "features": {
                "users": { "read": true, "write": true },
                "plans": { "read": true, "write": true },
                "subscriptions": { "read": true, "write": true },
                "orders": { "read": true, "write": true },
                "nodes": { "read": true, "write": true },
                "traffic": { "read": true, "write": false },
                "certificates": { "read": true, "write": false },
                "audit": { "read": true, "write": false }
            },
            "bounded_page_limit": 200,
            "node_report_key_required": true,
        }),
    )
}

pub(crate) async fn admin_schema(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    if let Err(response) = require_admin(&headers, pool).await {
        return response;
    }
    let rows = match db_query(
        "SELECT table_name, column_name, data_type, udt_name, is_nullable, ordinal_position \
         FROM information_schema.columns \
         WHERE table_schema = 'public' \
         ORDER BY table_name ASC, ordinal_position ASC \
         LIMIT 5000",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let columns: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "table": row.try_get::<String, _>("table_name").unwrap_or_default(),
                "column": row.try_get::<String, _>("column_name").unwrap_or_default(),
                "data_type": row.try_get::<String, _>("data_type").unwrap_or_default(),
                "udt": row.try_get::<String, _>("udt_name").unwrap_or_default(),
                "nullable": row.try_get::<String, _>("is_nullable").unwrap_or_default() == "YES",
                "position": row.try_get::<i32, _>("ordinal_position").unwrap_or_default(),
            })
        })
        .collect();
    let table_count = columns
        .iter()
        .filter_map(|column| column.get("table").and_then(Value::as_str))
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    json_response(
        StatusCode::OK,
        json!({
            "schema": "public",
            "table_count": table_count,
            "column_count": columns.len(),
            "truncated": columns.len() >= 5000,
            "columns": columns,
        }),
    )
}

/// 用户管理补丁。缺席字段保持原值，显式 null 清空可空列；所有金额均为整数最小货币单位。
/// 与上游 UserUpdate 的主货币单位不同，不接受浮点余额；speed_limit 使用上游 Mbps 并转换为模型已有的 bytes/s。
#[derive(Default)]
pub(crate) struct AdminUserPatch {
    pub(crate) fields: serde_json::Map<String, Value>,
    password_hash: Option<String>,
}

impl AdminUserPatch {
    pub(crate) fn parse(map: &serde_json::Map<String, Value>) -> Result<Self, &'static str> {
        let mut fields = serde_json::Map::new();
        for (key, value) in map {
            if matches!(
                key.as_str(),
                "id" | "user_ids" | "scope" | "filter" | "sort"
            ) {
                continue;
            }
            match key.as_str() {
                "email" | "invite_user_email" => {
                    if key == "invite_user_email" && value.is_null() {
                        fields.insert(key.clone(), value.clone());
                        continue;
                    }
                    let text = value
                        .as_str()
                        .ok_or("邮箱格式不正确")?
                        .trim()
                        .to_lowercase();
                    if text.len() > 320 || !text.contains('@') || text.contains(char::is_whitespace)
                    {
                        return Err("邮箱格式不正确");
                    }
                    fields.insert(key.clone(), json!(text));
                }
                "password" => {
                    if value.is_null() {
                        continue;
                    }
                    let text = value.as_str().ok_or("password_invalid")?;
                    if !(8..=72).contains(&text.len()) {
                        return Err("密码长度必须为8至72字节");
                    }
                    fields.insert(key.clone(), value.clone());
                }
                "plan_id" | "invite_user_id" => {
                    if !value.is_null()
                        && value
                            .as_str()
                            .and_then(|v| Uuid::parse_str(v).ok())
                            .is_none()
                        && admin_user_number(value).filter(|v| *v > 0).is_none()
                    {
                        return Err("reference_id_invalid");
                    }
                    fields.insert(key.clone(), value.clone());
                }
                "remarks" => {
                    if !value.is_null() && value.as_str().filter(|v| v.len() <= 10000).is_none() {
                        return Err("remarks_invalid");
                    }
                    fields.insert(key.clone(), value.clone());
                }
                "banned" | "is_admin" | "is_staff" => {
                    let boolean = value
                        .as_bool()
                        .or_else(|| {
                            admin_user_number(value).and_then(|v| match v {
                                0 => Some(false),
                                1 => Some(true),
                                _ => None,
                            })
                        })
                        .ok_or("boolean_invalid")?;
                    fields.insert(key.clone(), json!(boolean));
                }
                "discount" | "commission_rate" | "device_limit" | "speed_limit" | "expired_at" => {
                    if value.is_null() {
                        fields.insert(key.clone(), Value::Null);
                        continue;
                    }
                    let number = admin_user_number(value).ok_or("integer_required")?;
                    if number < 0
                        || (matches!(key.as_str(), "discount" | "commission_rate") && number > 100)
                        || (key == "device_limit" && (number == 0 || number > i32::MAX as i64))
                        || (key == "speed_limit" && number.checked_mul(125_000).is_none())
                        || (key == "expired_at" && number > 253402300799)
                    {
                        return Err("integer_out_of_range");
                    }
                    fields.insert(key.clone(), json!(number));
                }
                "u"
                | "d"
                | "balance"
                | "commission_balance"
                | "transfer_enable"
                | "traffic_limit_bytes"
                | "status"
                | "commission_type" => {
                    let number = admin_user_number(value).ok_or("integer_required")?;
                    if number < 0
                        || (key == "status" && number > 3)
                        || (key == "commission_type" && number > 2)
                    {
                        return Err("integer_out_of_range");
                    }
                    fields.insert(key.clone(), json!(number));
                }
                _ => return Err("unsupported_user_field"),
            }
        }
        if fields.contains_key("status") && fields.contains_key("banned") {
            return Err("status_banned_conflict");
        }
        if fields.contains_key("transfer_enable") && fields.contains_key("traffic_limit_bytes") {
            return Err("traffic_alias_conflict");
        }
        if fields.contains_key("invite_user_id") && fields.contains_key("invite_user_email") {
            return Err("invite_alias_conflict");
        }
        let password_hash = fields
            .remove("password")
            .map(|v| {
                hash(v.as_str().unwrap_or_default(), DEFAULT_COST)
                    .map_err(|_| "password_hash_failed")
            })
            .transpose()?;
        if fields.is_empty() && password_hash.is_none() {
            return Err("user_patch_required");
        }
        Ok(Self {
            fields,
            password_hash,
        })
    }

    /// 唯一写入口：先锁用户，钱包最终值对应的有符号差额、授权和审计均由调用者同事务提交。
    pub(crate) async fn apply(
        &self,
        tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
        id: Uuid,
    ) -> Result<(), &'static str> {
        let row = db_query(
            "SELECT * FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| "database_unavailable")?
        .ok_or("user_not_found")?;
        let mut next = self.fields.clone();
        for (field, column, wallet) in [
            ("balance", "balance_minor", "balance"),
            (
                "commission_balance",
                "commission_balance_minor",
                "commission",
            ),
        ] {
            if let Some(value) = next.get(field).and_then(Value::as_i64) {
                let previous: i64 = row.try_get(column).map_err(|_| "database_row_invalid")?;
                let delta = value.checked_sub(previous).ok_or("balance_overflow")?;
                if delta != 0 {
                    let done = db_query("INSERT INTO wallet_entries(tenant_id,user_id,wallet,delta_minor,balance_after_minor,reason,idempotency_key) SELECT sevenboard_tenant_or_null(),$1,$2,$3,$4,'admin_adjustment',$5 WHERE sevenboard_tenant_or_null() IS NOT NULL")
                        .bind(id).bind(wallet).bind(delta).bind(value).bind(format!("admin:{}", Uuid::new_v4())).execute(&mut **tx).await.map_err(|_| "database_unavailable")?;
                    if done.rows_affected() != 1 {
                        return Err("wallet_write_failed");
                    }
                }
            }
        }
        let old_plan: Option<Uuid> = row
            .try_get("current_plan_id")
            .map_err(|_| "database_row_invalid")?;
        let plan = match next.get("plan_id") {
            Some(Value::Null) => None,
            Some(v) => Some(admin_user_reference(tx, "plans", v).await?),
            None => old_plan,
        };
        let invite = match next.get("invite_user_id") {
            Some(Value::Null) => None,
            Some(v) => Some(admin_user_reference(tx, "users", v).await?),
            None => row
                .try_get::<Option<Uuid>, _>("invite_user_id")
                .map_err(|_| "database_row_invalid")?,
        };
        let invite = if let Some(value) = next.get("invite_user_email") {
            if value.is_null() {
                None
            } else {
                Some(db_query("SELECT id FROM users WHERE email_normalized=$1 AND tenant_id=sevenboard_tenant_or_null()")
                    .bind(value.as_str().unwrap_or_default()).fetch_optional(&mut **tx).await.map_err(|_| "database_unavailable")?.ok_or("invite_user_not_found")?.try_get::<Uuid,_>("id").map_err(|_| "database_row_invalid")?)
            }
        } else {
            invite
        };
        if invite == Some(id) {
            return Err("invite_user_self");
        }
        next.insert("invite_user_id".into(), json!(invite));
        if next.contains_key("plan_id") {
            next.insert("plan_id".into(), json!(plan));
        }
        if let Some(value) = next.remove("banned") {
            next.insert(
                "status".into(),
                json!(if value.as_bool() == Some(true) { 0 } else { 1 }),
            );
        }
        if let Some(value) = next.remove("traffic_limit_bytes") {
            next.insert("transfer_enable".into(), value);
        }
        let old_up: i64 = row
            .try_get("traffic_up_bytes")
            .map_err(|_| "database_row_invalid")?;
        let old_down: i64 = row
            .try_get("traffic_down_bytes")
            .map_err(|_| "database_row_invalid")?;
        if next.contains_key("u") || next.contains_key("d") {
            let used = next
                .get("u")
                .and_then(Value::as_i64)
                .unwrap_or(old_up)
                .checked_add(next.get("d").and_then(Value::as_i64).unwrap_or(old_down))
                .ok_or("traffic_overflow")?;
            next.insert("total_used".into(), json!(used));
        }
        let mut query = sqlx_core::query_builder::QueryBuilder::<sqlx_postgres::Postgres>::new(
            "UPDATE users SET updated_at=now()",
        );
        for (key, value) in &next {
            let column = match key.as_str() {
                "email" => "email",
                "status" => "status",
                "transfer_enable" => "traffic_limit_bytes",
                "u" => "traffic_up_bytes",
                "d" => "traffic_down_bytes",
                "total_used" => "traffic_used_bytes",
                "balance" => "balance_minor",
                "commission_balance" => "commission_balance_minor",
                "discount" => "discount_percent",
                "commission_rate" => "commission_rate",
                "commission_type" => "commission_type",
                "is_admin" => "is_admin",
                "is_staff" => "is_staff",
                "device_limit" => "device_limit",
                "speed_limit" => "speed_limit_bps",
                "remarks" => "remarks",
                "plan_id" => "current_plan_id",
                "invite_user_id" => "invite_user_id",
                "expired_at" => "expires_at",
                "invite_user_email" => continue,
                _ => return Err("unsupported_user_field"),
            };
            query.push(", ").push(column).push("=");
            match key.as_str() {
                "is_admin" | "is_staff" => {
                    query.push_bind(value.as_bool().ok_or("boolean_invalid")?);
                }
                "plan_id" | "invite_user_id" => {
                    query.push_bind(value.as_str().and_then(|v| Uuid::parse_str(v).ok()));
                }
                "email" | "remarks" => {
                    query.push_bind(value.as_str().map(str::to_owned));
                }
                "expired_at" => {
                    query
                        .push("to_timestamp(")
                        .push_bind(value.as_i64().map(|v| v as f64))
                        .push(")");
                }
                "speed_limit" => {
                    query.push_bind(
                        value
                            .as_i64()
                            .unwrap_or(0)
                            .checked_mul(125_000)
                            .ok_or("integer_out_of_range")?,
                    );
                }
                _ => {
                    query.push_bind(value.as_i64());
                }
            }
            if key == "email" {
                query
                    .push(", email_normalized=")
                    .push_bind(value.as_str().map(str::to_owned));
            }
        }
        // 现有节点设备限制消费 metadata；同时更新真实列与兼容覆盖，null 删除覆盖。
        let mut metadata: Value = row
            .try_get("metadata")
            .map_err(|_| "database_row_invalid")?;
        if next.contains_key("device_limit") || next.contains_key("speed_limit") {
            let object = metadata.as_object_mut().ok_or("database_row_invalid")?;
            if let Some(value) = next.get("device_limit") {
                if value.is_null() {
                    object.remove("device_limit");
                } else {
                    object.insert("device_limit".into(), value.clone());
                }
            }
            if let Some(value) = next.get("speed_limit") {
                if value.is_null() {
                    object.remove("speed_limit_bps");
                } else {
                    object.insert(
                        "speed_limit_bps".into(),
                        json!(value.as_i64().unwrap_or(0) * 125_000),
                    );
                }
            }
            query.push(", metadata=").push_bind(metadata);
        }
        if let Some(password) = &self.password_hash {
            query.push(", password_hash=").push_bind(password);
        }
        query
            .push(" WHERE id=")
            .push_bind(id)
            .push(" AND tenant_id=sevenboard_tenant_or_null()");
        let done = query.build().execute(&mut **tx).await.map_err(|e| {
            if e.as_database_error()
                .is_some_and(|e| e.is_unique_violation())
            {
                "邮箱已被使用"
            } else {
                "database_unavailable"
            }
        })?;
        if done.rows_affected() != 1 {
            return Err("user_not_found");
        }
        if self.password_hash.is_some() || next.get("status").and_then(Value::as_i64) == Some(0) {
            db_query("UPDATE user_sessions SET revoked_at=now() WHERE user_id=$1 AND tenant_id=sevenboard_tenant_or_null() AND revoked_at IS NULL").bind(id).execute(&mut **tx).await.map_err(|_| "database_unavailable")?;
        }
        if next.contains_key("plan_id")
            || next.contains_key("expired_at")
            || next.contains_key("transfer_enable")
            || next.contains_key("total_used")
        {
            db_query("UPDATE subscriptions SET status='cancelled',updated_at=now() WHERE user_id=$1 AND tenant_id=sevenboard_tenant_or_null() AND status IN ('active','paused','pending')").bind(id).execute(&mut **tx).await.map_err(|_| "database_unavailable")?;
            if let Some(plan) = plan {
                // 已到期授权保留真实过期状态；starts_at 取结束前一秒以满足原生有效区间约束。
                let done = db_query("INSERT INTO subscriptions(tenant_id,id,user_id,plan_id,status,starts_at,ends_at,lifetime,traffic_limit_bytes,traffic_used_bytes,metadata) SELECT sevenboard_tenant_or_null(),$2,u.id,$3,CASE WHEN u.expires_at IS NULL OR u.expires_at>now() THEN 'active' ELSE 'expired' END,CASE WHEN u.expires_at<=now() THEN u.expires_at-interval '1 second' ELSE now() END,u.expires_at,u.expires_at IS NULL,u.traffic_limit_bytes,u.traffic_used_bytes,'{\"source\":\"admin\"}'::jsonb FROM users u WHERE u.id=$1 AND u.tenant_id=sevenboard_tenant_or_null()")
                    .bind(id).bind(Uuid::new_v4()).bind(plan).execute(&mut **tx).await.map_err(|_| "database_unavailable")?;
                if done.rows_affected() != 1 {
                    return Err("entitlement_write_failed");
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn admin_user_number(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|v| v.parse().ok()))
}

pub(crate) async fn admin_user_reference(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    table: &str,
    value: &Value,
) -> Result<Uuid, &'static str> {
    let (sql, uuid, number) = match table {
        "users" => (
            "SELECT id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND (id=$1 OR compat_user_id=$2)",
            value.as_str().and_then(|v| Uuid::parse_str(v).ok()),
            admin_user_number(value),
        ),
        "plans" => (
            "SELECT id FROM plans WHERE tenant_id=sevenboard_tenant_or_null() AND (id=$1 OR compat_plan_id=$2)",
            value.as_str().and_then(|v| Uuid::parse_str(v).ok()),
            admin_user_number(value),
        ),
        _ => return Err("reference_invalid"),
    };
    db_query(sql)
        .bind(uuid)
        .bind(number)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|_| "database_unavailable")?
        .ok_or("reference_not_found")?
        .try_get("id")
        .map_err(|_| "database_row_invalid")
}

/// Normalizes a bounded list of user ids for selected batch operations.
pub(crate) fn normalize_user_ids(values: Option<&Value>) -> Vec<Uuid> {
    values
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().and_then(|text| Uuid::parse_str(text).ok()))
        .take(10_000)
        .collect()
}

/// Resolves selected/all scope without ever allowing a caller to inject SQL.
pub(crate) fn user_scope(
    map: &serde_json::Map<String, Value>,
) -> Result<(String, Vec<Uuid>), &'static str> {
    let ids = match map.get("user_ids") {
        Some(value) => xboard_admin_parse_ids(value).map_err(|_| "user_ids_invalid")?,
        None => Vec::new(),
    };
    let requested = field(map, "scope");
    let scope = if requested.is_empty() && !ids.is_empty() {
        "selected".to_owned()
    } else if requested.is_empty() && map.get("filter").is_some() {
        "filtered".to_owned()
    } else if requested.is_empty() {
        "all".to_owned()
    } else if matches!(requested.as_str(), "selected" | "filtered" | "all") {
        requested
    } else {
        return Err("scope_invalid");
    };
    if scope == "selected" && ids.is_empty() {
        return Err("user_ids_required");
    }
    Ok((scope, ids))
}

/// CSV cells beginning with spreadsheet formula characters are prefixed so exports cannot execute formulas.
pub(crate) fn sanitize_csv_field(value: &str) -> String {
    let trimmed = value.trim_start_matches(char::is_whitespace);
    if trimmed.starts_with(['=', '+', '-', '@']) {
        format!("'{}", value)
    } else {
        value.to_owned()
    }
}

pub(crate) fn csv_safe(value: &str) -> String {
    let safe = xboard_admin_csv_cell(value);
    let escaped = safe.replace('"', "\"\"");
    format!("\"{escaped}\"")
}

pub(crate) async fn audit_user_action(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    actor: i64,
    action: &str,
    resource_id: Option<&str>,
    details: Value,
) -> Result<(), ()> {
    db_query(
        "INSERT INTO audit_events (tenant_id, actor_admin_id, action, resource_type, resource_id, outcome, details) \
         SELECT sevenboard_tenant_or_null(), $1, $2, 'user', $3, 'success', $4 \
         WHERE sevenboard_tenant_or_null() IS NOT NULL",
    )
    .bind(actor)
    .bind(action)
    .bind(resource_id)
    .bind(details)
    .execute(&mut **tx)
    .await
    .map_err(|_| ())
    .and_then(|result| if result.rows_affected() == 1 { Ok(()) } else { Err(()) })
}

#[derive(Debug, Deserialize)]
pub(crate) struct PlanSaveRequest {
    pub(crate) id: Option<Uuid>,
    pub(crate) slug: String,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) description: String,
    pub(crate) price_minor: i64,
    pub(crate) interval_days: i32,
    pub(crate) traffic_limit_bytes: i64,
    pub(crate) speed_limit_bps: i64,
    pub(crate) is_active: Option<bool>,
    pub(crate) metadata: Option<Value>,
}

pub(crate) fn valid_plan_slug(slug: &str) -> bool {
    bounded_text(slug, 96)
        && slug.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || ".-_".contains(character)
        })
}

pub(crate) async fn save_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<PlanSaveRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let admin_id = match require_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    match xboard_plans::save_native_plan(pool, &payload, admin_id).await {
        Ok(value) => json_response(
            if payload.id.is_some() {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            },
            value,
        ),
        Err(code) => error_response(
            match code {
                "database_unavailable" | "audit_write_failed" => StatusCode::SERVICE_UNAVAILABLE,
                "plan_not_found" => StatusCode::NOT_FOUND,
                "invalid_plan_fields" => StatusCode::BAD_REQUEST,
                _ => StatusCode::CONFLICT,
            },
            code,
        ),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct PlanCopyRequest {
    pub(crate) id: Uuid,
}

/// 原生 UUID 适配器与兼容数字 ID 路由复用同一复制事务。
pub(crate) async fn copy_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<PlanCopyRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let admin_id = match xboard_admin_access(&headers, pool, "plans.manage").await {
        Ok(id) => id,
        Err(response) => return response,
    };
    match xboard_plans::copy_plan_row(pool, admin_id, Some(payload.id), None).await {
        Ok(value) => json_response(StatusCode::CREATED, value),
        Err(code) => error_response(
            match code {
                "plan_not_found" => StatusCode::NOT_FOUND,
                "plan_copy_rejected" => StatusCode::CONFLICT,
                _ => StatusCode::SERVICE_UNAVAILABLE,
            },
            code,
        ),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct OrderActionRequest {
    pub(crate) action: String,
    pub(crate) payment_method: Option<String>,
}

pub(crate) async fn order_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(trade_no): Path<String>,
    Json(payload): Json<OrderActionRequest>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let admin_id = match require_admin(&headers, pool).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    if !bounded_text(&trade_no, 160)
        || !["paid", "cancel"].contains(&payload.action.as_str())
        || payload
            .payment_method
            .as_ref()
            .is_some_and(|method| method.len() > 64)
    {
        return error_response(StatusCode::BAD_REQUEST, "invalid_order_action");
    }
    match super::commerce::act_order(
        pool,
        &trade_no,
        None,
        &payload.action,
        Some(admin_id),
        payload.payment_method.as_deref(),
        None,
        None,
    )
    .await
    {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(error) => error_response(admin_order_error_status(&error), error.code()),
    }
}

// 优惠券管理对照上游V2/Admin/CouponController.php与CouponGenerate。
// 有意差异：按租户限定ID/套餐；共享commerce::lock_coupon锁与validate_coupon消费规则。
// limit_use表示剩余次数，保存为redeemed_count+剩余次数，绝不重置已预留计数。
// 已有订单/记录的券不硬删除；旧action领域错误400，generate参数错误422。
// 已有非释放预留/使用记录时禁止改优惠金额或比例，避免影响既有订单快照。
// 上游update无响应，这里返回success(true)；批量CSV带转义/防公式注入，不记录券码。
// 负数、超100比例、不正次数、倒置时间与未知筛选排序字段拒绝，避免原生约束错误。
// CSV金额仍为整数最小货币单位、时间Unix秒，不沿用上游除100/本地日期格式。
// 缺失券映射HTTP400而非不可用的400202状态，管理权限coupons.manage或owner。
// GET嵌套filter/sort遵循现有Query反序列化边界，复杂筛选使用POST JSON。
// limit_use=0兼容上游不可用券；per_user_limit因原生约束必须正数。
// 编辑缺字段保留；限制null/空数组显式解除；券码null因歧义拒绝。
// skin_limit_period仅作adapter投影，limit_period保持旧字段语义。
#[derive(Debug)]
pub(crate) struct AdminCouponInput {
    name: String,
    code: Option<String>,
    kind: String,
    value: i64,
    start: Option<i64>,
    end: Option<i64>,
    remaining: Option<i32>,
    per_user: Option<i32>,
    plans: Vec<i64>,
    periods: Vec<String>,
    count: i64,
}
// Coupon-only raw JSON parsing: never round accounting tokens through f64.
// Reject duplicate keys before they can silently overwrite submitted restrictions.
fn coupon_body(h: &HeaderMap, b: &axum::body::Bytes) -> Option<serde_json::Map<String, Value>> {
    if b.len() > 64 * 1024 {
        return None;
    }
    if h.get("content-type")?
        .to_str()
        .ok()?
        .starts_with("application/json")
    {
        struct Fields(serde_json::Map<String, Value>);
        impl<'de> serde::Deserialize<'de> for Fields {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct Visitor;
                impl<'de> serde::de::Visitor<'de> for Visitor {
                    type Value = Fields;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str("unique coupon fields")
                    }
                    fn visit_map<M: serde::de::MapAccess<'de>>(
                        self,
                        mut m: M,
                    ) -> Result<Fields, M::Error> {
                        let mut fields = serde_json::Map::new();
                        while let Some((key, raw)) =
                            m.next_entry::<String, Box<serde_json::value::RawValue>>()?
                        {
                            if fields.contains_key(&key) {
                                return Err(serde::de::Error::custom("duplicate coupon field"));
                            }
                            let token = raw.get();
                            let value = if matches!(
                                key.as_str(),
                                "value"
                                    | "type"
                                    | "id"
                                    | "started_at"
                                    | "ended_at"
                                    | "limit_use"
                                    | "limit_use_with_user"
                                    | "generate_count"
                            ) && !token.starts_with('"')
                                && token != "null"
                            {
                                // Do not accept a token after float normalization. Negative
                                // integers continue to domain validation (legacy action 400).
                                if token.parse::<i64>().is_err() {
                                    return Err(serde::de::Error::custom(
                                        "coupon integer token required",
                                    ));
                                }
                                Value::String(token.to_owned())
                            } else {
                                serde_json::from_str(token).map_err(serde::de::Error::custom)?
                            };
                            fields.insert(key, value);
                        }
                        Ok(Fields(fields))
                    }
                }
                d.deserialize_map(Visitor)
            }
        }
        serde_json::from_slice::<Fields>(b).ok().map(|f| f.0)
    } else {
        // Legacy form callers remain supported; duplicate keys are ambiguous.
        let mut seen = std::collections::HashSet::new();
        if !url::form_urlencoded::parse(b).all(|(k, _)| seen.insert(k.into_owned())) {
            return None;
        }
        parse_body(h, b)
    }
}
fn coupon_number(map: &serde_json::Map<String, Value>, key: &str) -> Option<i64> {
    map.get(key).and_then(|v| {
        v.as_i64().or_else(|| {
            v.as_str().and_then(|s| {
                (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| s.parse().ok())
                    .flatten()
            })
        })
    })
}
fn coupon_input(map: &serde_json::Map<String, Value>) -> Result<AdminCouponInput, &'static str> {
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.chars().count() <= 255)
        .ok_or("名称不能为空")?
        .to_owned();
    let kind = match coupon_number(map, "type") {
        Some(1) => "fixed",
        Some(2) => "percent",
        _ => return Err("类型格式有误"),
    }
    .to_owned();
    let value = coupon_number(map, "value")
        .filter(|n| *n >= 0 && *n <= 1_000_000_000_000 && (kind != "percent" || *n <= 100))
        .ok_or("金额或比例格式有误")?;
    let date = |key: &str| -> Result<Option<i64>, &'static str> {
        if map.get(key).is_some_and(Value::is_null) && coupon_number(map, "id").is_some() {
            return Ok(None);
        }
        coupon_number(map, key)
            .filter(|n| (0..=253402300799).contains(n))
            .map(Some)
            .ok_or("时间格式有误")
    };
    let start = date("started_at")?;
    let end = date("ended_at")?;
    if start.zip(end).is_some_and(|(a, b)| b <= a) {
        return Err("结束时间格式有误");
    }
    let limit = |key: &str| -> Result<Option<i32>, &'static str> {
        if map.get(key).is_none_or(Value::is_null) {
            Ok(None)
        } else {
            coupon_number(map, key)
                .filter(|n| *n > 0)
                .and_then(|n| i32::try_from(n).ok())
                .map(Some)
                .ok_or("使用次数格式有误")
        }
    };
    let mut plans = Vec::new();
    if let Some(v) = map.get("limit_plan_ids")
        && !v.is_null()
    {
        for id in v.as_array().ok_or("指定订阅格式有误")? {
            plans.push(
                id.as_i64()
                    .or_else(|| id.as_str().and_then(|s| s.parse().ok()))
                    .filter(|n| *n > 0)
                    .ok_or("指定订阅格式有误")?,
            );
        }
    }
    let mut periods = Vec::new();
    if let Some(v) = map.get("limit_period")
        && !v.is_null()
    {
        for p in v.as_array().ok_or("指定周期格式有误")? {
            periods.push(
                super::xboard_orders::order_canonical_period(p.as_str().ok_or("指定周期格式有误")?)
                    .ok_or("指定周期格式有误")?
                    .to_owned(),
            );
        }
    }
    let count = if map.get("generate_count").is_none_or(Value::is_null) {
        1
    } else {
        coupon_number(map, "generate_count")
            .filter(|n| (1..=500).contains(n))
            .ok_or("生成数量最大为500个")?
    };
    let code = if map.get("code").is_none_or(Value::is_null) {
        None
    } else {
        Some(
            map["code"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .ok_or("券码格式有误")?
                .to_owned(),
        )
    };
    let remaining = if map.get("limit_use").is_none_or(Value::is_null) {
        None
    } else {
        Some(
            coupon_number(map, "limit_use")
                .filter(|n| *n >= 0)
                .and_then(|n| i32::try_from(n).ok())
                .ok_or("最大使用次数格式有误")?,
        )
    };
    Ok(AdminCouponInput {
        name,
        code,
        kind,
        value,
        start,
        end,
        remaining,
        per_user: limit("limit_use_with_user")?,
        plans,
        periods,
        count,
    })
}
async fn coupon_admin(state: &AppState, headers: &HeaderMap) -> Result<PgPool, Box<Response>> {
    coupon_admin_actor(state, headers)
        .await
        .map(|(pool, _)| pool)
}
async fn coupon_admin_actor(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(PgPool, i64), Box<Response>> {
    let pool = state.pool.as_ref().ok_or_else(|| {
        Box::new(passport_fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "服务暂不可用",
        ))
    })?;
    let admin = xboard_admin_access(headers, pool, "coupons.manage")
        .await
        .map_err(Box::new)?;
    Ok((pool.clone(), admin))
}
/// Best-effort audit row for a committed coupon mutation (codes/ids only).
async fn coupon_audit(pool: &PgPool, admin: i64, action: &str, resource: String, details: Value) {
    let _ = db_query(
        "INSERT INTO audit_events (actor_admin_id, action, resource_type, resource_id, outcome, details) \
         VALUES ($1, $2, 'coupon', $3, 'success', $4)",
    )
    .bind(admin)
    .bind(action)
    .bind(resource)
    .bind(details)
    .execute(pool)
    .await;
}
fn coupon_admin_failure(e: super::commerce::CommerceError) -> Response {
    use super::commerce::CommerceError;
    match e {
        CommerceError::NotFound(_) => passport_fail(StatusCode::BAD_REQUEST, "优惠券不存在"),
        CommerceError::Invalid(m) | CommerceError::Conflict(m) => {
            passport_fail(StatusCode::BAD_REQUEST, m)
        }
        _ => passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "保存失败"),
    }
}
// Generate historically reports form validation as 422; action endpoints retain
// their legacy 400 domain-error contract. A business conflict is not form validation.
fn coupon_save_failure(e: super::commerce::CommerceError) -> Response {
    match e {
        super::commerce::CommerceError::Invalid(message) => {
            passport_fail(StatusCode::UNPROCESSABLE_ENTITY, message)
        }
        other => coupon_admin_failure(other),
    }
}
pub(crate) async fn admin_save_coupon(
    pool: &PgPool,
    map: &serde_json::Map<String, Value>,
) -> Result<Vec<Value>, super::commerce::CommerceError> {
    use super::commerce::{CommerceError, lock_coupon};
    if map.contains_key("id") && coupon_number(map, "id").filter(|id| *id > 0).is_none() {
        return Err(CommerceError::Invalid("优惠券ID必须为正整数"));
    }
    let id = coupon_number(map, "id");
    let mut tx = pool.begin().await?;
    let existing = if let Some(id) = id {
        let row=db_query("SELECT code FROM coupons WHERE compat_coupon_id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(id).fetch_optional(&mut *tx).await?.ok_or(CommerceError::NotFound("coupon_not_found"))?;
        Some(lock_coupon(&mut tx, &row.try_get::<String, _>("code")?).await?)
    } else {
        None
    };
    let mut merged = if let Some(row) = &existing {
        if map.get("code").is_some_and(Value::is_null) {
            return Err(CommerceError::Invalid("编辑券码不能清空，请省略以保留"));
        }
        let resource = coupon_resource(&mut tx, row).await?;
        if resource["skin_editable"] == false {
            return Err(CommerceError::Invalid("优惠券限制无法无损映射，拒绝编辑"));
        }
        resource
            .as_object()
            .cloned()
            .ok_or(CommerceError::Invalid("优惠券格式无效"))?
    } else {
        serde_json::Map::new()
    };
    merged.extend(map.clone());
    let retain_start = existing.as_ref().is_some_and(|r| {
        !map.contains_key("started_at")
            || coupon_number(map, "started_at")
                == r.try_get::<Option<i64>, _>("started_at").ok().flatten()
    });
    let retain_end = existing.as_ref().is_some_and(|r| {
        !map.contains_key("ended_at")
            || coupon_number(map, "ended_at")
                == r.try_get::<Option<i64>, _>("ended_at").ok().flatten()
    });
    let input = coupon_input(&merged).map_err(CommerceError::Invalid)?;
    if id.is_some() && input.count != 1 {
        return Err(CommerceError::Invalid("更新不可批量生成"));
    }
    let active = match map.get("show") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => match coupon_number(map, "show") {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => return Err(CommerceError::Invalid("状态无效")),
        },
    };
    let mut plans = Vec::new();
    for compat in &input.plans {
        let row=db_query("SELECT id FROM plans WHERE compat_plan_id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(compat).fetch_optional(&mut *tx).await?.ok_or(CommerceError::Invalid("指定订阅不存在"))?;
        plans.push(row.try_get::<Uuid, _>("id")?);
    }
    if let Some(row) = &existing {
        let used:i64=db_query("SELECT count(*)::bigint AS n FROM coupon_redemptions WHERE coupon_id=$1 AND state<>'released' AND tenant_id=sevenboard_tenant_or_null()").bind(row.try_get::<Uuid,_>("id")?).fetch_one(&mut *tx).await?.try_get("n")?;
        if used > 0
            && (row.try_get::<String, _>("kind")? != input.kind
                || row.try_get::<i64, _>("value")? != input.value)
        {
            return Err(CommerceError::Conflict(
                "已有预留或使用记录，不能修改优惠金额或比例",
            ));
        }
    }
    let redeemed = existing
        .as_ref()
        .map(|r| r.try_get::<i32, _>("redeemed_count"))
        .transpose()?
        .unwrap_or(0);
    let max = input
        .remaining
        .map(|n| {
            n.checked_add(redeemed)
                .ok_or(CommerceError::Invalid("使用次数溢出"))
        })
        .transpose()?;
    if let Some(row) = &existing
        && !map.contains_key("limit_plan_ids")
    {
        plans = row.try_get("allowed_plan_ids")?;
    }
    let periods = if let Some(row) = &existing {
        if !map.contains_key("limit_period") {
            row.try_get::<Vec<String>, _>("allowed_periods")?
        } else {
            input.periods.clone()
        }
    } else {
        input.periods.clone()
    };
    let mut output = Vec::new();
    for _ in 0..input.count {
        let code = if input.count > 1 {
            Uuid::new_v4().simple().to_string()[..8].to_uppercase()
        } else {
            input
                .code
                .clone()
                .or_else(|| {
                    existing
                        .as_ref()
                        .and_then(|r| r.try_get::<String, _>("code").ok())
                })
                .unwrap_or_else(|| Uuid::new_v4().simple().to_string()[..8].to_uppercase())
        };
        if let Some(row) = &existing {
            db_query("UPDATE coupons SET code=$2,name=$3,metadata=jsonb_set(metadata,'{name}',to_jsonb($3::text)),kind=$4,value=$5,starts_at=CASE WHEN $12 THEN starts_at ELSE to_timestamp($6::double precision) END,ends_at=CASE WHEN $13 THEN ends_at ELSE to_timestamp($7::double precision) END,max_redemptions=$8,per_user_limit=$9,allowed_plan_ids=$10,allowed_periods=$11,updated_at=now() WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(row.try_get::<Uuid,_>("id")?).bind(&code).bind(&input.name).bind(&input.kind).bind(input.value).bind(input.start.map(|n| n as f64)).bind(input.end.map(|n| n as f64)).bind(max).bind(input.per_user).bind(&plans).bind(&periods).bind(retain_start).bind(retain_end).execute(&mut *tx).await?;
        } else {
            db_query("INSERT INTO coupons(tenant_id,id,code,name,metadata,kind,value,starts_at,ends_at,max_redemptions,per_user_limit,allowed_plan_ids,allowed_periods) SELECT sevenboard_tenant_or_null(),$1,$2,$3,jsonb_build_object('name',$3::text),$4,$5,to_timestamp($6::double precision),to_timestamp($7::double precision),$8,$9,$10,$11 WHERE sevenboard_tenant_or_null() IS NOT NULL")
                .bind(Uuid::new_v4()).bind(&code).bind(&input.name).bind(&input.kind).bind(input.value).bind(input.start.map(|n| n as f64)).bind(input.end.map(|n| n as f64)).bind(max).bind(input.per_user).bind(&plans).bind(&periods).execute(&mut *tx).await?;
        }
        if let Some(active) = active {
            db_query("UPDATE coupons SET is_active=$2 WHERE code=$1 AND tenant_id=sevenboard_tenant_or_null()")
                .bind(&code).bind(active).execute(&mut *tx).await?;
        }
        // Restrictions and status are committed atomically in the same transaction.
        let row = lock_coupon(&mut tx, &code).await?;
        output.push(coupon_resource(&mut tx, &row).await?);
    }
    tx.commit().await?;
    Ok(output)
}
async fn coupon_resource(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    row: &sqlx_postgres::PgRow,
) -> Result<Value, super::commerce::CommerceError> {
    let ids = row.try_get::<Vec<Uuid>, _>("allowed_plan_ids")?;
    let plans=db_query("SELECT compat_plan_id FROM plans WHERE id=ANY($1) AND tenant_id=sevenboard_tenant_or_null() ORDER BY compat_plan_id").bind(&ids).fetch_all(&mut **tx).await?;
    let editable = plans.len() == ids.iter().collect::<std::collections::HashSet<_>>().len()
        && row
            .try_get::<Vec<String>, _>("allowed_periods")?
            .iter()
            .all(|p| {
                super::xboard_orders::order_canonical_period(p)
                    .is_some_and(|canonical| canonical == p)
            });
    let max = row.try_get::<Option<i32>, _>("max_redemptions")?;
    let redeemed = row.try_get::<i32, _>("redeemed_count")?;
    Ok(
        json!({"skin_editable":editable,"skin_edit_block_reason":if editable {Value::Null} else {json!("unrepresentable_restrictions")},"id":row.try_get::<i64,_>("compat_coupon_id")?,"name":row.try_get::<String,_>("name")?,"code":row.try_get::<String,_>("code")?,"type":if row.try_get::<String,_>("kind")?=="percent" {2} else {1},"value":row.try_get::<i64,_>("value")?,"show":row.try_get::<bool,_>("is_active")?,"limit_use":max.map(|n|n-redeemed),"limit_use_maximum":max,"redeemed_count":redeemed,"skin_limit_period":row.try_get::<Vec<String>,_>("allowed_periods")?,"limit_use_with_user":row.try_get::<Option<i32>,_>("per_user_limit")?,"limit_plan_ids":if plans.is_empty() {Value::Null} else {json!(plans.iter().map(|r|r.get::<i64,_>("compat_plan_id").to_string()).collect::<Vec<_>>())},"limit_period":if row.try_get::<Vec<String>,_>("allowed_periods")?.is_empty() {Value::Null} else {json!(row.try_get::<Vec<String>,_>("allowed_periods")?.iter().map(|p|super::xboard_orders::order_legacy_period(p)).collect::<Vec<_>>())},"started_at":row.try_get::<Option<i64>,_>("started_at")?,"ended_at":row.try_get::<Option<i64>,_>("ended_at")?}),
    )
}
pub(crate) async fn admin_coupon_action(
    pool: &PgPool,
    id: i64,
    action: &str,
    show: Option<bool>,
) -> Result<(), super::commerce::CommerceError> {
    use super::commerce::{CommerceError, lock_coupon};
    let mut tx = pool.begin().await?;
    let row=db_query("SELECT code FROM coupons WHERE compat_coupon_id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(id).fetch_optional(&mut *tx).await?.ok_or(CommerceError::NotFound("coupon_not_found"))?;
    let coupon = lock_coupon(&mut tx, &row.try_get::<String, _>("code")?).await?;
    let native = coupon.try_get::<Uuid, _>("id")?;
    if action == "drop" {
        if db_query("SELECT id FROM coupon_redemptions WHERE coupon_id=$1 AND tenant_id=sevenboard_tenant_or_null() UNION ALL SELECT id FROM orders WHERE coupon_id=$1 AND tenant_id=sevenboard_tenant_or_null() LIMIT 1").bind(native).fetch_optional(&mut *tx).await?.is_some() {return Err(CommerceError::Conflict("优惠券存在订单或使用记录，无法删除"));}
        db_query("DELETE FROM coupons WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
            .bind(native)
            .execute(&mut *tx)
            .await?;
    } else {
        let active = if action == "show" {
            !coupon.try_get::<bool, _>("is_active")?
        } else {
            show.unwrap_or(coupon.try_get::<bool, _>("is_active")?)
        };
        db_query("UPDATE coupons SET is_active=$2,updated_at=now() WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(native).bind(active).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}
pub(crate) async fn xboard_admin_coupon_generate(
    State(s): State<AppState>,
    h: HeaderMap,
    b: axum::body::Bytes,
) -> Response {
    let (p, admin) = match coupon_admin_actor(&s, &h).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let Some(map) = coupon_body(&h, &b) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "优惠券参数格式无效");
    };
    let bulk = map.get("generate_count").is_some_and(|v| !v.is_null());
    match admin_save_coupon(&p, &map).await {
        Ok(rows) => {
            let ids: Vec<Value> = rows.iter().map(|r| r["id"].clone()).collect();
            let action = if map.get("id").is_some_and(|v| !v.is_null()) {
                "coupon.update"
            } else {
                "coupon.generate"
            };
            let resource = ids.first().map(Value::to_string).unwrap_or_default();
            coupon_audit(&p, admin, action, resource, json!({"ids": ids})).await;
            if bulk {
                let mut csv =
                    "\u{feff}名称,类型,金额或比例,开始时间,结束时间,可用次数,可用于订阅,券码,生成时间\r\n"
                        .to_owned();
                for r in rows {
                    let cells = [
                        r["name"].as_str().unwrap_or_default().to_owned(),
                        r["type"].to_string(),
                        r["value"].to_string(),
                        r["started_at"].to_string(),
                        r["ended_at"].to_string(),
                        r["limit_use"].to_string(),
                        r["limit_plan_ids"].to_string(),
                        r["code"].as_str().unwrap_or_default().to_owned(),
                        String::new(),
                    ];
                    csv.push_str(
                        &cells
                            .iter()
                            .map(|s| csv_safe(s))
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                    csv.push_str("\r\n");
                }
                let mut response = Response::new(axum::body::Body::from(csv));
                response.headers_mut().insert(
                    "content-type",
                    HeaderValue::from_static("text/csv; charset=utf-8"),
                );
                response
                    .headers_mut()
                    .insert("cache-control", HeaderValue::from_static("no-store"));
                response
            } else {
                passport_ok(json!(true))
            }
        }
        Err(e) => coupon_save_failure(e),
    }
}
pub(crate) async fn xboard_admin_coupon_show(
    State(s): State<AppState>,
    h: HeaderMap,
    b: axum::body::Bytes,
) -> Response {
    coupon_action_handler(s, h, b, "show").await
}
pub(crate) async fn xboard_admin_coupon_update(
    State(s): State<AppState>,
    h: HeaderMap,
    b: axum::body::Bytes,
) -> Response {
    coupon_action_handler(s, h, b, "update").await
}
pub(crate) async fn xboard_admin_coupon_drop(
    State(s): State<AppState>,
    h: HeaderMap,
    b: axum::body::Bytes,
) -> Response {
    coupon_action_handler(s, h, b, "drop").await
}
async fn coupon_action_handler(
    s: AppState,
    h: HeaderMap,
    b: axum::body::Bytes,
    action: &str,
) -> Response {
    let (p, admin) = match coupon_admin_actor(&s, &h).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let Some(map) = coupon_body(&h, &b) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "优惠券参数格式无效");
    };
    let Some(id) = coupon_number(&map, "id") else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "优惠券ID不能为空");
    };
    let show = match map.get("show") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => match coupon_number(&map, "show") {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "状态无效"),
        },
    };
    let has_fields = [
        "name",
        "code",
        "type",
        "value",
        "started_at",
        "ended_at",
        "limit_use",
        "limit_use_with_user",
        "limit_plan_ids",
        "limit_period",
        "generate_count",
    ]
    .iter()
    .any(|key| map.contains_key(*key));
    if action == "update" && has_fields {
        match admin_save_coupon(&p, &map).await {
            Ok(_) => {
                coupon_audit(
                    &p,
                    admin,
                    "coupon.update",
                    id.to_string(),
                    json!({"show": show}),
                )
                .await;
                return passport_ok(json!(true));
            }
            Err(error) => return coupon_admin_failure(error),
        }
    }
    match admin_coupon_action(&p, id, action, show).await {
        Ok(()) => {
            let details = json!({"show": show});
            coupon_audit(
                &p,
                admin,
                &format!("coupon.{action}"),
                id.to_string(),
                details,
            )
            .await;
            passport_ok(json!(true))
        }
        Err(e) => coupon_admin_failure(e),
    }
}
#[derive(Deserialize, Default)]
pub(crate) struct AdminCouponQuery {
    current: Option<i64>,
    #[serde(rename = "pageSize")]
    page_size: Option<i64>,
    filter: Option<Value>,
    sort: Option<Value>,
}
pub(crate) async fn xboard_admin_coupon_fetch(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(q): Query<AdminCouponQuery>,
) -> Response {
    coupon_fetch_handler(s, h, q).await
}
pub(crate) async fn xboard_admin_coupon_fetch_post(
    State(s): State<AppState>,
    h: HeaderMap,
    b: axum::body::Bytes,
) -> Response {
    let Some(map) = coupon_body(&h, &b) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "优惠券参数格式无效");
    };
    let q = AdminCouponQuery {
        current: coupon_number(&map, "current"),
        page_size: coupon_number(&map, "pageSize"),
        filter: map.get("filter").cloned(),
        sort: map.get("sort").cloned(),
    };
    coupon_fetch_handler(s, h, q).await
}
fn coupon_column(key: &str) -> Option<&'static str> {
    match key {
        "id" => Some("compat_coupon_id"),
        "name" => Some("name"),
        "code" => Some("code"),
        "type" => Some("CASE WHEN kind='percent' THEN 2 ELSE 1 END"),
        "value" => Some("value"),
        "show" => Some("CASE WHEN is_active THEN 1 ELSE 0 END"),
        "limit_use" => Some("max_redemptions-redeemed_count"),
        "limit_use_with_user" => Some("per_user_limit"),
        "started_at" => Some("FLOOR(EXTRACT(EPOCH FROM starts_at))::bigint"),
        "ended_at" => Some("FLOOR(EXTRACT(EPOCH FROM ends_at))::bigint"),
        "created_at" => Some("created_at"),
        "updated_at" => Some("updated_at"),
        _ => None,
    }
}
fn coupon_filters(q: &AdminCouponQuery) -> Result<(String, Vec<String>, String), &'static str> {
    let mut sql = String::new();
    let mut values = Vec::new();
    if let Some(filters) = &q.filter {
        for f in filters.as_array().ok_or("筛选格式无效")? {
            let column =
                coupon_column(f["id"].as_str().ok_or("筛选字段无效")?).ok_or("筛选字段无效")?;
            if let Some(array) = f["value"].as_array() {
                if array.is_empty() {
                    sql.push_str(" AND false");
                } else {
                    let mut clauses = Vec::new();
                    for v in array {
                        values.push(v.as_str().map_or_else(|| v.to_string(), str::to_owned));
                        clauses.push(format!("({column})::text=${}", values.len()));
                    }
                    sql.push_str(&format!(" AND ({})", clauses.join(" OR ")));
                }
            } else {
                values.push(format!(
                    "%{}%",
                    f["value"]
                        .as_str()
                        .map_or_else(|| f["value"].to_string(), str::to_owned)
                ));
                sql.push_str(&format!(" AND ({column})::text LIKE ${}", values.len()));
            }
        }
    }
    let mut sorts = Vec::new();
    if let Some(sort) = &q.sort {
        for s in sort.as_array().ok_or("排序格式无效")? {
            let column =
                coupon_column(s["id"].as_str().ok_or("排序字段无效")?).ok_or("排序字段无效")?;
            sorts.push(format!(
                "({column}) {}",
                if s["desc"].as_bool().unwrap_or(false) {
                    "DESC"
                } else {
                    "ASC"
                }
            ));
        }
    }
    Ok((
        sql,
        values,
        if sorts.is_empty() {
            "created_at DESC".to_owned()
        } else {
            sorts.join(",")
        },
    ))
}
async fn coupon_fetch_handler(s: AppState, h: HeaderMap, q: AdminCouponQuery) -> Response {
    let p = match coupon_admin(&s, &h).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let page = q.current.unwrap_or(1);
    let size = q.page_size.unwrap_or(10);
    if page < 1 || !(1..=500).contains(&size) {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "分页参数无效");
    }
    let (where_sql, values, sort_sql) = match coupon_filters(&q) {
        Ok(v) => v,
        Err(m) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, m),
    };
    let result=async {let mut tx=p.begin().await?;let sql=format!("SELECT count(*)::bigint AS n FROM coupons WHERE tenant_id=sevenboard_tenant_or_null(){where_sql}");let mut query=db_query(&sql);for v in &values {query=query.bind(v);}let total:i64=query.fetch_one(&mut *tx).await?.try_get("n")?;let sql=format!("SELECT code FROM coupons WHERE tenant_id=sevenboard_tenant_or_null(){where_sql} ORDER BY {sort_sql},created_at DESC,id DESC LIMIT ${} OFFSET ${}",values.len()+1,values.len()+2);let mut query=db_query(&sql);for v in &values {query=query.bind(v);}let codes=query.bind(size).bind((page-1).saturating_mul(size)).fetch_all(&mut *tx).await?;let mut data=Vec::new();for r in codes {let coupon=super::commerce::lock_coupon(&mut tx,&r.try_get::<String,_>("code")?).await?;data.push(coupon_resource(&mut tx,&coupon).await?);}Ok::<_,super::commerce::CommerceError>(json!({"data":data,"total":total,"pagination":{"current_page":page,"last_page":((total+size-1)/size).max(1),"per_page":size,"total":total}}))}.await;
    match result {
        Ok(v) => json_response(StatusCode::OK, v),
        Err(e) => coupon_admin_failure(e),
    }
}
/// Maps a commerce domain error to the admin API status code.
pub(crate) fn admin_order_error_status(error: &super::commerce::CommerceError) -> StatusCode {
    use super::commerce::CommerceError;
    match error {
        CommerceError::Invalid(_) => StatusCode::BAD_REQUEST,
        CommerceError::NotFound(_) => StatusCode::NOT_FOUND,
        CommerceError::Conflict(_) | CommerceError::LegacyMappingRequired => StatusCode::CONFLICT,
        CommerceError::Database(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[cfg(test)]
use self::csv_safe as coupon_csv_cell;

#[cfg(test)]
mod coupon_admin_tests {
    use super::*;
    #[test]
    fn coupon_parameters_enforce_amount_percentage_period_and_count() {
        let valid = json!({"name":"Coupon","type":2,"value":10,"started_at":1,"ended_at":2,"limit_period":["month_price"]});
        assert!(coupon_input(valid.as_object().unwrap()).is_ok());
        for field in [
            json!({"type":3}),
            json!({"value":101}),
            json!({"generate_count":501}),
            json!({"limit_use":-1}),
            json!({"limit_period":["bad"]}),
        ] {
            let mut map = valid.as_object().unwrap().clone();
            map.extend(field.as_object().unwrap().clone());
            assert!(coupon_input(&map).is_err());
        }
    }
    #[test]
    fn coupon_filters_are_parameterized_and_whitelisted() {
        let q = AdminCouponQuery {
            filter: Some(json!([{"id":"name","value":"x' OR 1=1"}])),
            sort: Some(json!([{"id":"value","desc":true}])),
            ..Default::default()
        };
        let (sql, values, sort) = coupon_filters(&q).unwrap();
        assert!(sql.contains("$1"));
        assert!(!sql.contains("OR 1=1"));
        assert!(values[0].contains("OR 1=1"));
        assert!(sort.contains("DESC"));
        let bad = AdminCouponQuery {
            sort: Some(json!([{"id":"name;DROP TABLE coupons","desc":true}])),
            ..Default::default()
        };
        assert!(coupon_filters(&bad).is_err());
    }
    #[test]
    fn coupon_csv_quotes_and_blocks_formulas() {
        assert_eq!(coupon_csv_cell("=1"), "\"'=1\"");
        assert_eq!(coupon_csv_cell("a,\"b"), "\"a,\"\"b\"");
    }
}

#[cfg(test)]
mod coupon_skin_contract_tests {
    use super::*;

    #[test]
    fn coupon_raw_amount_rejects_noninteger_tokens_without_rounding() {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        for token in [
            "1201.00000000000000001",
            "1e3",
            "9223372036854775808",
            "true",
        ] {
            let bytes = axum::body::Bytes::from(format!(r#"{{"value":{token}}}"#));
            assert!(coupon_body(&headers, &bytes).is_none());
        }
        for token in ["1201", "0", "1000000000000", "\"1201\""] {
            let bytes = axum::body::Bytes::from(format!(r#"{{"value":{token}}}"#));
            assert!(coupon_number(&coupon_body(&headers, &bytes).unwrap(), "value").is_some());
        }
        assert!(
            coupon_body(
                &headers,
                &axum::body::Bytes::from_static(br#"{"value":1,"value":2}"#)
            )
            .is_none()
        );
    }

    #[test]
    fn coupon_formula_prefixes_reuse_shared_csv_escape() {
        for text in ["=1", "+1", "-1", "@note", "  =1", "\t+1"] {
            assert_eq!(csv_safe(text), format!("\"'{text}\""));
        }
    }

    #[test]
    fn coupon_legacy_actions_and_generate_keep_distinct_error_contracts() {
        use super::super::commerce::CommerceError;
        assert_eq!(
            coupon_admin_failure(CommerceError::Invalid("invalid dates")).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            coupon_admin_failure(CommerceError::Conflict("used coupon")).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            coupon_save_failure(CommerceError::Invalid("invalid form")).status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            coupon_save_failure(CommerceError::Conflict("used coupon")).status(),
            StatusCode::BAD_REQUEST
        );
    }
}
