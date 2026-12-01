use super::*;

pub(crate) async fn ws_node(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(auth): Query<LegacyNodeAuth>,
) -> Response {
    ws.on_upgrade(move |socket| ws_node_session(socket, state, auth))
        .into_response()
}

pub(crate) async fn ws_node_session(mut socket: WebSocket, state: AppState, auth: LegacyNodeAuth) {
    let Some(pool) = state.pool else {
        let _ = socket
            .send(Message::Text(
                json!({"event":"error", "data":{"error":"database_unavailable"}})
                    .to_string()
                    .into(),
            ))
            .await;
        return;
    };
    let row = match legacy_member(&pool, &auth).await {
        Ok(row) => row,
        Err(_) => {
            let _ = socket
                .send(Message::Text(
                    json!({"event":"error", "data":{"error":"auth.rejected"}})
                        .to_string()
                        .into(),
                ))
                .await;
            return;
        }
    };
    let logical_id = row.try_get::<Uuid, _>("logical_node_id").ok();
    let node_id = row.try_get::<i64, _>("compat_node_id").unwrap_or_default();
    if socket
        .send(Message::Text(
            json!({"event":"auth.success", "data":{"node_id":node_id}})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return;
    }
    let mut config_hash = String::new();
    let mut users_hash = String::new();
    let mut ticker = tokio::time::interval(Duration::from_secs(15));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let Ok(row) = legacy_member(&pool, &auth).await else { return; };
                let config = legacy_config_value(&row);
                let next_config_hash = legacy_etag(&config);
                if next_config_hash != config_hash {
                    config_hash = next_config_hash;
                    if socket.send(Message::Text(json!({"event":"sync.config","data":{"node_id":node_id,"config":config}}).to_string().into())).await.is_err() { return; }
                }
                if let Some(logical_id) = logical_id {
                    let Ok(users) = legacy_users(&pool, logical_id).await else { return; };
                    let next_users_hash = legacy_etag(&users);
                    if next_users_hash != users_hash {
                        users_hash = next_users_hash;
                        if socket.send(Message::Text(json!({"event":"sync.users","data":{"node_id":node_id,"users":users["users"]}}).to_string().into())).await.is_err() { return; }
                    }
                }
            }
            message = socket.next() => {
                match message {
                    Some(Ok(Message::Ping(bytes))) => { if socket.send(Message::Pong(bytes)).await.is_err() { return; } }
                    Some(Ok(Message::Close(_))) | None => return,
                    Some(Err(_)) => return,
                    _ => {}
                }
            }
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
pub(crate) struct LegacyNodeAuth {
    pub(crate) token: Option<String>,
    pub(crate) node_id: Option<i64>,
    pub(crate) machine_id: Option<i64>,
    pub(crate) node_type: Option<String>,
}

impl LegacyNodeAuth {
    pub(crate) fn token(&self) -> Option<&str> {
        self.token
            .as_deref()
            .filter(|value| bounded_text(value, 512))
    }
    pub(crate) fn node_id(&self) -> Option<i64> {
        self.node_id.filter(|value| *value > 0)
    }
    pub(crate) fn normalized_node_type(&self) -> Option<String> {
        normalize_node_type(self.node_type.as_deref()?)
    }
}

pub(crate) fn normalize_node_type(value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    let value = if value == "v2ray" {
        "vmess"
    } else {
        value.as_str()
    };
    matches!(
        value,
        "vmess"
            | "vless"
            | "trojan"
            | "shadowsocks"
            | "hysteria"
            | "hysteria2"
            | "tuic"
            | "anytls"
            | "socks"
            | "http"
            | "naive"
            | "mieru"
    )
    .then(|| value.to_owned())
}

pub(crate) fn legacy_digest(auth: &LegacyNodeAuth) -> Option<Vec<u8>> {
    Some(Sha256::digest(auth.token()?.as_bytes()).to_vec())
}

/// Creates the `node_members` rows a machine token entitles it to (all enabled nodes
/// bound to that machine, or just `node_compat` when given) and re-syncs rows whose
/// stored hash went stale after a token rotation.  Does nothing unless the presented
/// token is the active machine's current token.
pub(crate) async fn provision_machine_members(
    pool: &PgPool,
    machine_compat: i64,
    node_compat: Option<i64>,
    digest: &[u8],
) -> Result<u64, &'static str> {
    let machine = db_query(
        "SELECT id, token_hash, host FROM machines \
         WHERE tenant_id = sevenboard_tenant_or_null() AND compat_machine_id = $1 AND is_active",
    )
    .bind(machine_compat)
    .fetch_optional(pool)
    .await
    .map_err(|_| "database_unavailable")?
    .ok_or("legacy_node_auth_rejected")?;
    let stored = machine
        .try_get::<Option<Vec<u8>>, _>("token_hash")
        .ok()
        .flatten()
        .ok_or("legacy_node_auth_rejected")?;
    if !super::payments::ct_eq(&stored, digest) {
        return Err("legacy_node_auth_rejected");
    }
    let machine_uuid = machine
        .try_get::<Uuid, _>("id")
        .map_err(|_| "database_unavailable")?;
    let host = machine.try_get::<Option<String>, _>("host").ok().flatten();
    let member_key = format!("machine:{machine_uuid}");
    let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
    let created = db_query(
        "INSERT INTO node_members (tenant_id, id, logical_node_id, member_key, display_name, \
                endpoint_host, endpoint_port, report_token_hash, status, config_revision, \
                compat_machine_id, machine_id) \
         SELECT sevenboard_tenant_or_null(), gen_random_uuid(), n.id, $1, n.name, \
                COALESCE(NULLIF(btrim($2), ''), NULLIF(n.protocol_policy->>'host', ''), 'pending.invalid'), \
                CASE WHEN COALESCE(n.protocol_policy->>'server_port', n.protocol_policy->>'port') ~ '^[0-9]{1,5}$' \
                      AND COALESCE(n.protocol_policy->>'server_port', n.protocol_policy->>'port')::int BETWEEN 1 AND 65535 \
                     THEN COALESCE(n.protocol_policy->>'server_port', n.protocol_policy->>'port')::int ELSE 1 END, \
                $3, 'pending', n.desired_revision, $4, $5 \
         FROM logical_nodes n \
         WHERE n.tenant_id = sevenboard_tenant_or_null() AND n.machine_id = $5 AND n.enabled \
           AND ($6::bigint IS NULL OR n.compat_node_id = $6) \
           AND sevenboard_tenant_or_null() IS NOT NULL \
         ON CONFLICT DO NOTHING",
    )
    .bind(&member_key)
    .bind(host)
    .bind(digest)
    .bind(machine_compat)
    .bind(machine_uuid)
    .bind(node_compat)
    .execute(&mut *tx)
    .await
    .map_err(|_| "database_unavailable")?
    .rows_affected();
    db_query(
        "UPDATE node_members SET report_token_hash = $1, compat_machine_id = $2, updated_at = now() \
         WHERE tenant_id = sevenboard_tenant_or_null() AND machine_id = $3 AND member_key = $4 \
           AND report_token_hash <> $1",
    )
    .bind(digest)
    .bind(machine_compat)
    .bind(machine_uuid)
    .bind(&member_key)
    .execute(&mut *tx)
    .await
    .map_err(|_| "database_unavailable")?;
    tx.commit().await.map_err(|_| "database_unavailable")?;
    Ok(created)
}

pub(crate) async fn legacy_member(
    pool: &PgPool,
    auth: &LegacyNodeAuth,
) -> Result<PgRow, &'static str> {
    match legacy_member_lookup(pool, auth).await {
        Err("legacy_node_auth_rejected") => {}
        other => return other,
    }
    let (Some(machine_id), Some(digest)) = (
        auth.machine_id.filter(|value| *value > 0),
        legacy_digest(auth),
    ) else {
        return Err("legacy_node_auth_rejected");
    };
    provision_machine_members(pool, machine_id, auth.node_id(), &digest).await?;
    legacy_member_lookup(pool, auth).await
}

async fn legacy_member_lookup(pool: &PgPool, auth: &LegacyNodeAuth) -> Result<PgRow, &'static str> {
    let digest = legacy_digest(auth).ok_or("legacy_auth_required")?;
    let row = if let Some(node_id) = auth.node_id() {
        if let Some(machine_id) = auth.machine_id.filter(|value| *value > 0) {
            db_query(concat!(
                "SELECT m.id, m.logical_node_id, m.member_key, m.compat_machine_id, \
                        n.compat_node_id, n.name, n.node_kind, n.enabled, n.protocol_policy, n.route_policy \
                 FROM node_members m JOIN logical_nodes n ON n.id = m.logical_node_id \
                 WHERE n.compat_node_id = $1 AND m.compat_machine_id = $2 \
                   AND m.report_token_hash = $3 AND m.status <> 'disabled' AND n.enabled ",
                machine_member_guard!(),
                "LIMIT 1"
            ))
            .bind(node_id)
            .bind(machine_id)
            .bind(digest)
            .fetch_optional(pool)
            .await
        } else {
            db_query(concat!(
                "SELECT m.id, m.logical_node_id, m.member_key, m.compat_machine_id, \
                        n.compat_node_id, n.name, n.node_kind, n.enabled, n.protocol_policy, n.route_policy \
                 FROM node_members m JOIN logical_nodes n ON n.id = m.logical_node_id \
                 WHERE n.compat_node_id = $1 AND m.report_token_hash = $2 \
                   AND m.status <> 'disabled' AND n.enabled ",
                machine_member_guard!(),
                "LIMIT 1"
            ))
            .bind(node_id)
            .bind(digest)
            .fetch_optional(pool)
            .await
        }
    } else if let Some(machine_id) = auth.machine_id.filter(|value| *value > 0) {
        // Older machine clients omit node_id on status/alive/report calls.
        // Resolve the most recently seen enabled member deterministically;
        // newer clients always take the stricter node_id branch above.
        db_query(concat!(
            "SELECT m.id, m.logical_node_id, m.member_key, m.compat_machine_id, \
                    n.compat_node_id, n.name, n.node_kind, n.enabled, n.protocol_policy, n.route_policy \
             FROM node_members m JOIN logical_nodes n ON n.id = m.logical_node_id \
             WHERE m.compat_machine_id = $1 AND m.report_token_hash = $2 \
               AND m.status <> 'disabled' AND n.enabled ",
            machine_member_guard!(),
            "ORDER BY m.last_seen_at DESC NULLS LAST, n.compat_node_id ASC LIMIT 1"
        ))
        .bind(machine_id)
        .bind(digest)
        .fetch_optional(pool)
        .await
    } else {
        let node_type = auth
            .normalized_node_type()
            .ok_or("legacy_node_type_invalid")?;
        db_query(concat!(
            "SELECT m.id, m.logical_node_id, m.member_key, m.compat_machine_id, \
                    n.compat_node_id, n.name, n.node_kind, n.enabled, n.protocol_policy, n.route_policy \
             FROM node_members m JOIN logical_nodes n ON n.id = m.logical_node_id \
             WHERE n.node_kind = $1 \
               AND m.report_token_hash = $2 AND m.status <> 'disabled' AND n.enabled ",
            machine_member_guard!(),
            "ORDER BY m.last_seen_at DESC NULLS LAST LIMIT 1"
        ))
        .bind(node_type)
        .bind(digest)
        .fetch_optional(pool)
        .await
    };
    match row {
        Ok(Some(row)) => Ok(row),
        Ok(None) => Err("legacy_node_auth_rejected"),
        Err(_) => Err("database_unavailable"),
    }
}

pub(crate) fn legacy_config_value(row: &PgRow) -> Value {
    let policy = row
        .try_get::<Value, _>("protocol_policy")
        .unwrap_or_else(|_| json!({}));
    let protocol_settings = policy.clone();
    let server_port = policy
        .get("server_port")
        .and_then(|value| value.as_i64())
        .filter(|value| (1..=65535).contains(value))
        .unwrap_or(443);
    let node_id = row.try_get::<i64, _>("compat_node_id").unwrap_or_default();
    let kind = row
        .try_get::<String, _>("node_kind")
        .unwrap_or_else(|_| "vless".to_owned());
    crate::flash::node_config(
        &crate::flash::NodeFields {
            id: node_id,
            machine_id: row.try_get("compat_machine_id").ok(),
            node_type: kind,
            server_port,
            protocol_settings,
            custom_outbounds: policy
                .get("custom_outbounds")
                .cloned()
                .unwrap_or_else(|| json!([])),
            custom_routes: policy
                .get("custom_routes")
                .cloned()
                .unwrap_or_else(|| json!([])),
            cert_config: policy.get("cert_config").cloned().unwrap_or(Value::Null),
            group_ids: json!([]),
            logical_id: node_id,
            enabled: row.try_get("enabled").unwrap_or(false),
        },
        60,
        30,
    )
}

/// Bytes per second represented by one decimal Mbps, the unit 7Node/XBoard expect
/// for `speed_limit` (7Node computes `speed_mbps * 125_000`).
const BYTES_PER_SECOND_PER_MBPS: i64 = 125_000;

/// Converts the panel's `plans.speed_limit_bps` (bytes per second) into the Mbps
/// value nodes expect in `speed_limit`.
///
/// - `<= 0` maps to `0`, which nodes treat as "unlimited".
/// - Any positive value rounds up, so it is never converted to `0` (unlimited).
/// - The result is capped at `i64::MAX / 125_000` so `mbps * 125_000` cannot
///   overflow `i64` in any consumer.
pub(crate) fn mbps_from_bytes_per_second(bytes_per_second: i64) -> i64 {
    if bytes_per_second <= 0 {
        return 0;
    }
    // Overflow-free ceiling division: ceil(n / d) == (n - 1) / d + 1 for n >= 1.
    let mbps = (bytes_per_second - 1) / BYTES_PER_SECOND_PER_MBPS + 1;
    mbps.min(i64::MAX / BYTES_PER_SECOND_PER_MBPS)
}

pub(crate) async fn legacy_users(pool: &PgPool, logical_id: Uuid) -> Result<Value, &'static str> {
    let rows = db_query(
        "SELECT u.compat_user_id, c.credential_uuid, u.metadata, \
                COALESCE(NULLIF(u.speed_limit_bps, 0), MAX(p.speed_limit_bps), 0)::bigint AS speed_limit, \
                COALESCE(u.device_limit::bigint, \
                    CASE WHEN COALESCE(u.metadata->>'device_limit', '') ~ '^[0-9]+$' \
                         THEN (u.metadata->>'device_limit')::bigint ELSE 0 END) AS device_limit \
         FROM users u JOIN node_user_credentials c ON c.user_id = u.id \
         LEFT JOIN node_user_bindings b ON b.logical_node_id = $1 AND b.user_id = u.id AND b.enabled \
         LEFT JOIN subscriptions s ON s.user_id = u.id AND s.status = 'active' \
             AND s.starts_at <= now() AND (s.lifetime OR s.ends_at > now()) \
         LEFT JOIN plans p ON p.id = s.plan_id \
         WHERE u.status > 0 AND (u.expires_at IS NULL OR u.expires_at > now()) \
           AND u.traffic_used_bytes < u.traffic_limit_bytes \
           AND (NOT EXISTS (SELECT 1 FROM node_user_bindings WHERE logical_node_id = $1) \
                OR b.user_id IS NOT NULL) \
         GROUP BY u.id, u.compat_user_id, c.credential_uuid, u.metadata, u.speed_limit_bps, u.device_limit \
         ORDER BY u.compat_user_id ASC LIMIT 100000",
    )
    .bind(logical_id)
    .fetch_all(pool)
    .await
    .map_err(|_| "database_unavailable")?;
    let users = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.try_get::<i64, _>("compat_user_id").unwrap_or_default(),
                "uuid": row.try_get::<Uuid, _>("credential_uuid").unwrap_or_default(),
                "speed_limit": mbps_from_bytes_per_second(
                    row.try_get::<i64, _>("speed_limit").unwrap_or_default(),
                ),
                "device_limit": row.try_get::<i64, _>("device_limit").unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({"users": users}))
}

pub(crate) fn legacy_etag(value: &Value) -> String {
    format!(
        "\"{}\"",
        hex_encode(&Sha256::digest(value.to_string().as_bytes()))
    )
}

pub(crate) fn legacy_json(status: StatusCode, value: Value, etag: Option<&str>) -> Response {
    let mut response = json_response(status, value);
    if let Some(etag) = etag.and_then(|value| value.parse().ok()) {
        response.headers_mut().insert(ETAG, etag);
    }
    response
}

pub(crate) async fn legacy_handshake(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let auth = match legacy_report_auth(&payload) {
        Ok(auth) => auth,
        Err(code) => return error_response(StatusCode::BAD_REQUEST, code),
    };
    let member = match legacy_member(pool, &auth).await {
        Ok(member) => member,
        Err(_) => return error_response(StatusCode::UNAUTHORIZED, "legacy_node_auth_rejected"),
    };
    let batch_capable = if auth.machine_id.is_some_and(|id| id > 0) && auth.node_id().is_some() {
        let member_id = member.try_get::<Uuid, _>("id").ok();
        match member_id {
            Some(id) => db_query("SELECT 1 FROM node_members WHERE id = $1 AND traffic_mode = 'batch_v1' AND status <> 'disabled'")
                .bind(id)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten()
                .is_some(),
            None => false,
        }
    } else {
        false
    };
    let host = headers
        .get("host")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("localhost");
    json_response(
        StatusCode::OK,
        json!({
            "websocket": {
                "enabled": true,
                "ws_url": format!("wss://{host}/ws/node")
            },
            "settings": {"push_interval": 60, "pull_interval": 30},
            "capabilities": {"traffic_batches_v1": batch_capable},
        }),
    )
}

pub(crate) async fn legacy_machine_nodes(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let auth = match legacy_report_auth(&payload) {
        Ok(auth) => auth,
        Err(code) => return error_response(StatusCode::BAD_REQUEST, code),
    };
    let Some(machine_id) = auth.machine_id.filter(|value| *value > 0) else {
        return error_response(StatusCode::BAD_REQUEST, "machine_id_required");
    };
    let Some(digest) = legacy_digest(&auth) else {
        return error_response(StatusCode::UNAUTHORIZED, "legacy_auth_required");
    };
    match provision_machine_members(pool, machine_id, None, &digest).await {
        Ok(_) | Err("legacy_node_auth_rejected") => {}
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    }
    let rows = match db_query(concat!(
        "SELECT n.compat_node_id, n.node_kind, n.name \
         FROM node_members m JOIN logical_nodes n ON n.id = m.logical_node_id \
         WHERE m.compat_machine_id = $1 AND m.report_token_hash = $2 \
           AND m.status <> 'disabled' AND n.enabled ",
        machine_member_guard!(),
        "ORDER BY n.compat_node_id ASC"
    ))
    .bind(machine_id)
    .bind(digest)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let nodes = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.try_get::<i64, _>("compat_node_id").unwrap_or_default(),
                "type": row.try_get::<String, _>("node_kind").unwrap_or_default(),
                "name": row.try_get::<String, _>("name").unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    json_response(StatusCode::OK, json!({"nodes": nodes}))
}

pub(crate) async fn legacy_config(
    State(state): State<AppState>,
    Query(auth): Query<LegacyNodeAuth>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let row = match legacy_member(pool, &auth).await {
        Ok(row) => row,
        Err("database_unavailable") => {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
        }
        Err(_) => return error_response(StatusCode::UNAUTHORIZED, "legacy_node_auth_rejected"),
    };
    let value = legacy_config_value(&row);
    let etag = legacy_etag(&value);
    if headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == etag)
    {
        return legacy_json(StatusCode::NOT_MODIFIED, Value::Null, Some(&etag));
    }
    legacy_json(StatusCode::OK, value, Some(&etag))
}

pub(crate) async fn legacy_users_endpoint(
    State(state): State<AppState>,
    Query(auth): Query<LegacyNodeAuth>,
    headers: HeaderMap,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let row = match legacy_member(pool, &auth).await {
        Ok(row) => row,
        Err("database_unavailable") => {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
        }
        Err(_) => return error_response(StatusCode::UNAUTHORIZED, "legacy_node_auth_rejected"),
    };
    let logical_id = match row.try_get::<Uuid, _>("logical_node_id") {
        Ok(id) => id,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid"),
    };
    let value = match legacy_users(pool, logical_id).await {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let etag = legacy_etag(&value);
    if headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == etag)
    {
        return legacy_json(StatusCode::NOT_MODIFIED, Value::Null, Some(&etag));
    }
    legacy_json(StatusCode::OK, value, Some(&etag))
}

pub(crate) fn legacy_report_auth(value: &Value) -> Result<LegacyNodeAuth, &'static str> {
    serde_json::from_value(value.clone()).map_err(|_| "legacy_payload_invalid")
}

pub(crate) fn legacy_auth_from_body_or_query(
    payload: &Value,
    query: LegacyNodeAuth,
) -> Result<LegacyNodeAuth, &'static str> {
    let mut body = legacy_report_auth(payload)?;
    body.node_type = body
        .node_type
        .as_deref()
        .map(|value| normalize_node_type(value).ok_or("legacy_node_type_invalid"))
        .transpose()?;
    let mut query = query;
    query.node_type = query
        .node_type
        .as_deref()
        .map(|value| normalize_node_type(value).ok_or("legacy_node_type_invalid"))
        .transpose()?;
    if body
        .token
        .as_ref()
        .zip(query.token.as_ref())
        .is_some_and(|(a, b)| a != b)
        || body.node_id.zip(query.node_id).is_some_and(|(a, b)| a != b)
        || body
            .machine_id
            .zip(query.machine_id)
            .is_some_and(|(a, b)| a != b)
        || body
            .node_type
            .as_ref()
            .zip(query.node_type.as_ref())
            .is_some_and(|(a, b)| a != b)
    {
        return Err("legacy_auth_conflict");
    }
    Ok(LegacyNodeAuth {
        token: body.token.or(query.token),
        node_id: body.node_id.or(query.node_id),
        machine_id: body.machine_id.or(query.machine_id),
        node_type: body.node_type.or(query.node_type),
    })
}

pub(crate) fn legacy_activity_present(payload: &Value) -> bool {
    payload.get("alive").is_some() || payload.get("online").is_some()
}

pub(crate) fn legacy_online_user_ids<'a>(
    alive: &'a std::collections::BTreeMap<String, Vec<String>>,
    online: &'a std::collections::BTreeMap<String, i64>,
) -> std::collections::BTreeSet<&'a String> {
    if online.is_empty() {
        alive
            .iter()
            .filter_map(|(id, devices)| (!devices.is_empty()).then_some(id))
            .collect()
    } else {
        online
            .iter()
            .filter_map(|(id, count)| (*count > 0).then_some(id))
            .collect()
    }
}

pub(crate) fn legacy_device_ip(value: &str) -> Option<String> {
    value
        .parse::<std::net::IpAddr>()
        .ok()
        .or_else(|| {
            value
                .parse::<std::net::SocketAddr>()
                .ok()
                .map(|address| address.ip())
        })
        .map(|address| address.to_string())
}

pub(crate) fn legacy_session_devices(devices: &[String], online_count: i64) -> Vec<String> {
    if devices.is_empty() {
        (0..online_count.clamp(1, 256))
            .map(|index| format!("legacy:{index}"))
            .collect()
    } else {
        devices.iter().take(256).cloned().collect()
    }
}

pub(crate) fn legacy_load_status(
    previous: &Value,
    status: Option<&Value>,
    activity: Option<(i64, usize)>,
) -> (Value, f64) {
    let connections = activity.map_or_else(
        || {
            previous
                .get("connections")
                .and_then(Value::as_i64)
                .unwrap_or_default()
        },
        |(connections, _)| connections,
    );
    let online_users = activity.map_or_else(
        || {
            previous
                .get("online_user_count")
                .and_then(Value::as_u64)
                .unwrap_or_default()
        },
        |(_, users)| users as u64,
    );
    let cpu = status
        .and_then(|value| value.get("cpu"))
        .and_then(Value::as_f64)
        .map(|value| (value.clamp(0.0, 1.0) * 1000.0) as u64)
        .unwrap_or_else(|| {
            previous
                .get("cpu_millis")
                .and_then(Value::as_u64)
                .unwrap_or_default()
        });
    let memory = status
        .and_then(|value| value.get("mem"))
        .and_then(|value| value.get("total").zip(value.get("used")))
        .and_then(|(total, used)| {
            let total = total.as_u64()?;
            (total > 0).then_some((used.as_u64()? as f64 / total as f64) * 1000.0)
        })
        .map(|value| value.clamp(0.0, 1000.0) as u64)
        .unwrap_or_else(|| {
            previous
                .get("memory_millis")
                .and_then(Value::as_u64)
                .unwrap_or_default()
        });
    let load = json!({
        "connections": connections.max(0),
        "online_user_count": online_users,
        "cpu_millis": cpu,
        "memory_millis": memory,
    });
    let score = ((connections.max(0) as f64 / 1000.0) * 0.45
        + (cpu as f64 / 1000.0) * 0.35
        + (memory as f64 / 1000.0) * 0.20)
        .clamp(0.0, 1.0);
    (load, score)
}

#[cfg(test)]
pub(crate) fn legacy_traffic_source_id(
    auth: &LegacyNodeAuth,
    traffic: &std::collections::BTreeMap<String, [i64; 2]>,
    alive: &std::collections::BTreeMap<String, Vec<String>>,
    online: &std::collections::BTreeMap<String, i64>,
    compat_id: i64,
) -> Result<String, &'static str> {
    Ok(format!(
        "{}:{compat_id}",
        legacy_report_digest(auth, traffic, alive, online)?
    ))
}

fn legacy_report_digest(
    auth: &LegacyNodeAuth,
    traffic: &std::collections::BTreeMap<String, [i64; 2]>,
    alive: &std::collections::BTreeMap<String, Vec<String>>,
    online: &std::collections::BTreeMap<String, i64>,
) -> Result<String, &'static str> {
    let digest = Sha256::digest(
        serde_json::to_vec(&(auth.node_id, auth.machine_id, traffic, alive, online))
            .map_err(|_| "legacy_payload_invalid")?,
    );
    Ok(hex_encode(&digest))
}

pub(crate) async fn persist_legacy_report(
    pool: &PgPool,
    auth: LegacyNodeAuth,
    traffic: &std::collections::BTreeMap<String, [i64; 2]>,
    alive: &std::collections::BTreeMap<String, Vec<String>>,
    online: &std::collections::BTreeMap<String, i64>,
    refresh_sessions: bool,
    status: Option<Value>,
) -> Result<(), &'static str> {
    let member = legacy_member(pool, &auth).await?;
    let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
    let member_id = member
        .try_get::<Uuid, _>("id")
        .map_err(|_| "database_row_invalid")?;
    let logical_id = member
        .try_get::<Uuid, _>("logical_node_id")
        .map_err(|_| "database_row_invalid")?;
    let locked_member = db_query(
        "SELECT m.load_status, m.traffic_mode FROM node_members m JOIN logical_nodes n ON n.id = m.logical_node_id \
         WHERE m.id = $1 AND m.status <> 'disabled' AND n.enabled FOR UPDATE OF m FOR SHARE OF n",
    )
    .bind(member_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| "database_unavailable")?
    .ok_or("legacy_node_auth_rejected")?;
    if !traffic.is_empty()
        && locked_member
            .try_get::<String, _>("traffic_mode")
            .ok()
            .as_deref()
            != Some("legacy")
    {
        return Err("traffic_mode_conflict");
    }
    let traffic_ids = traffic
        .keys()
        .map(|id| id.parse::<i64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "report_user_id_invalid")?;
    db_query("SELECT id FROM users WHERE compat_user_id = ANY($1) ORDER BY id FOR NO KEY UPDATE")
        .bind(&traffic_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(|_| "database_unavailable")?;
    let has_status = status.is_some();
    let online_users = legacy_online_user_ids(alive, online);
    let connections = if online.is_empty() {
        online_users.len() as i64
    } else {
        online
            .values()
            .filter(|count| **count > 0)
            .try_fold(0_i64, |total, count| total.checked_add(*count))
            .ok_or("report_counter_overflow")?
    };
    if refresh_sessions || has_status {
        let previous = locked_member
            .try_get::<Value, _>("load_status")
            .unwrap_or_else(|_| json!({}));
        let activity = refresh_sessions.then_some((connections, online_users.len()));
        let (load_status, load_score) = legacy_load_status(&previous, status.as_ref(), activity);
        db_query(
            "UPDATE node_members SET status = 'online', last_seen_at = now(), \
             lease_expires_at = now() + interval '90 seconds', load_score = $2, load_status = $3, updated_at = now() \
             WHERE id = $1",
        )
        .bind(member_id)
        .bind(load_score)
        .bind(load_status)
        .execute(&mut *tx)
        .await
        .map_err(|_| "database_unavailable")?;
    } else {
        db_query(
            "UPDATE node_members SET status = 'online', last_seen_at = now(), \
             lease_expires_at = now() + interval '90 seconds', updated_at = now() WHERE id = $1",
        )
        .bind(member_id)
        .execute(&mut *tx)
        .await
        .map_err(|_| "database_unavailable")?;
    }
    if refresh_sessions {
        db_query("DELETE FROM online_sessions WHERE node_member_id = $1")
            .bind(member_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| "database_unavailable")?;
    }
    if refresh_sessions {
        for user_id in online_users {
            let Ok(compat_id) = user_id.parse::<i64>() else {
                continue;
            };
            let Some(user) =
                db_query("SELECT id FROM users WHERE compat_user_id = $1 AND status > 0 LIMIT 1")
                    .bind(compat_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(|_| "database_unavailable")?
            else {
                continue;
            };
            let uid = user
                .try_get::<Uuid, _>("id")
                .map_err(|_| "database_row_invalid")?;
            let devices = alive.get(user_id).map(Vec::as_slice).unwrap_or_default();
            let count = online.get(user_id).copied().unwrap_or(1);
            for (index, device) in legacy_session_devices(devices, count)
                .into_iter()
                .enumerate()
            {
                let connection_id = format!(
                    "legacy:{compat_id}:{index}:{}",
                    device.chars().take(180).collect::<String>()
                );
                db_query(
                "INSERT INTO online_sessions (node_member_id, connection_id, user_id, expires_at, metadata) \
                 VALUES ($1, $2, $3, now() + interval '90 seconds', $4) \
                 ON CONFLICT (node_member_id, connection_id) DO UPDATE SET last_seen_at = now(), expires_at = EXCLUDED.expires_at",
            )
            .bind(member_id)
            .bind(connection_id)
            .bind(uid)
            .bind(json!({"logical_id": logical_id, "source": "xboard_compat", "device_ip": legacy_device_ip(&device)}))
            .execute(&mut *tx)
            .await
            .map_err(|_| "database_unavailable")?;
            }
        }
    }
    if !traffic.is_empty() {
        let mut ups = Vec::new();
        let mut downs = Vec::new();
        let mut sources = Vec::with_capacity(traffic.len());
        let digest = legacy_report_digest(&auth, traffic, alive, online)?;
        for (&id, values) in traffic_ids.iter().zip(traffic.values()) {
            if values[0] < 0 || values[1] < 0 {
                return Err("report_counter_must_be_non_negative");
            }
            values[0]
                .checked_add(values[1])
                .ok_or("report_counter_overflow")?;
            ups.push(values[0]);
            downs.push(values[1]);
            sources.push(format!("{digest}:{id}:{}", Uuid::new_v4()));
        }
        // 只累计实际插入的明细；不同字符串映射到同一用户时合并累计，但保留各条明细。
        let row = db_query("WITH matched AS (SELECT u.id,x.up,x.down,x.src FROM unnest($1::bigint[],$2::bigint[],$3::bigint[],$4::text[]) AS x(cid,up,down,src) JOIN users AS u ON u.compat_user_id=x.cid AND u.tenant_id=sevenboard_tenant_or_null()), ins AS (INSERT INTO legacy_traffic_samples(id,source_name,source_table,source_id,user_id,logical_node_id,bytes_up,bytes_down,record_type,recorded_at,metadata) SELECT gen_random_uuid(),'xboard_compat','report',src,id,$5,up,down,'delta',now(),'{}'::jsonb FROM matched ON CONFLICT(source_name,source_table,source_id) DO NOTHING RETURNING user_id,bytes_up,bytes_down), sums AS (SELECT user_id,sum(bytes_up)::bigint AS up,sum(bytes_down)::bigint AS down FROM ins GROUP BY user_id), upd AS (UPDATE users AS u SET traffic_up_bytes=u.traffic_up_bytes+s.up,traffic_down_bytes=u.traffic_down_bytes+s.down,traffic_used_bytes=u.traffic_used_bytes+s.up+s.down,updated_at=now() FROM sums AS s WHERE u.id=s.user_id AND u.tenant_id=sevenboard_tenant_or_null() RETURNING u.id) SELECT (SELECT count(*) FROM matched) AS matched,(SELECT count(*) FROM sums)=(SELECT count(*) FROM upd) AS updated")
            .bind(&traffic_ids).bind(&ups).bind(&downs).bind(&sources).bind(logical_id).fetch_one(&mut *tx).await.map_err(|_| "database_unavailable")?;
        if row
            .try_get::<i64, _>("matched")
            .map_err(|_| "database_row_invalid")?
            != traffic_ids.len() as i64
            || !row
                .try_get::<bool, _>("updated")
                .map_err(|_| "database_row_invalid")?
        {
            return Err("report_user_unknown");
        }
    }
    tx.commit().await.map_err(|_| "database_unavailable")?;
    Ok(())
}

pub(crate) async fn legacy_report(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let auth = match legacy_report_auth(&payload) {
        Ok(auth) => auth,
        Err(code) => return error_response(StatusCode::BAD_REQUEST, code),
    };
    let refresh_sessions = legacy_activity_present(&payload);
    let report: crate::flash::Report = match serde_json::from_value(payload) {
        Ok(report) => report,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "legacy_payload_invalid"),
    };
    match persist_legacy_report(
        pool,
        auth,
        &report.traffic,
        &report.alive,
        &report.online,
        refresh_sessions,
        report
            .status
            .map(|status| serde_json::to_value(status).unwrap_or_else(|_| json!({}))),
    )
    .await
    {
        Ok(()) => json_response(StatusCode::OK, json!({"data": true})),
        Err("database_unavailable") => {
            error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable")
        }
        Err(code) => error_response(StatusCode::UNPROCESSABLE_ENTITY, code),
    }
}

pub(crate) async fn legacy_status(
    State(state): State<AppState>,
    Query(query): Query<LegacyNodeAuth>,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let auth = match legacy_auth_from_body_or_query(&payload, query) {
        Ok(auth) => auth,
        Err(code) => return error_response(StatusCode::BAD_REQUEST, code),
    };
    let status = payload
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter(|(key, _)| {
                    !matches!(
                        key.as_str(),
                        "token" | "node_id" | "machine_id" | "node_type"
                    )
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<serde_json::Map<_, _>>()
        })
        .map(Value::Object);
    match persist_legacy_report(
        pool,
        auth,
        &Default::default(),
        &Default::default(),
        &Default::default(),
        false,
        status,
    )
    .await
    {
        Ok(()) => json_response(StatusCode::OK, json!({"data": true})),
        Err("database_unavailable") => {
            error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable")
        }
        Err(code) => error_response(StatusCode::UNPROCESSABLE_ENTITY, code),
    }
}

pub(crate) async fn legacy_alive(
    State(state): State<AppState>,
    Query(query): Query<LegacyNodeAuth>,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let auth = match legacy_auth_from_body_or_query(&payload, query) {
        Ok(auth) => auth,
        Err(code) => return error_response(StatusCode::BAD_REQUEST, code),
    };
    let alive = payload.get("alive").cloned().unwrap_or_else(|| {
        payload
            .as_object()
            .map(|object| {
                Value::Object(
                    object
                        .iter()
                        .filter(|(key, _)| {
                            !matches!(
                                key.as_str(),
                                "token" | "node_id" | "machine_id" | "node_type"
                            )
                        })
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect(),
                )
            })
            .unwrap_or_else(|| json!({}))
    });
    let alive = match serde_json::from_value(alive) {
        Ok(alive) => alive,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "legacy_payload_invalid"),
    };
    match persist_legacy_report(
        pool,
        auth,
        &Default::default(),
        &alive,
        &Default::default(),
        true,
        None,
    )
    .await
    {
        Ok(()) => json_response(StatusCode::OK, json!({"data": true})),
        Err("database_unavailable") => {
            error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable")
        }
        Err(code) => error_response(StatusCode::UNPROCESSABLE_ENTITY, code),
    }
}

pub(crate) async fn legacy_alivelist(
    State(state): State<AppState>,
    Query(auth): Query<LegacyNodeAuth>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let member = match legacy_member(pool, &auth).await {
        Ok(member) => member,
        Err("database_unavailable") => {
            return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
        }
        Err(_) => return error_response(StatusCode::UNAUTHORIZED, "legacy_node_auth_rejected"),
    };
    let Ok(logical_id) = member.try_get::<Uuid, _>("logical_node_id") else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid");
    };
    let rows = match db_query(
        "SELECT u.compat_user_id, COUNT(DISTINCT s.metadata->>'device_ip')::bigint AS device_count \
         FROM users u JOIN node_user_credentials c ON c.user_id = u.id \
         JOIN online_sessions s ON s.user_id = u.id \
         JOIN node_members m ON m.id = s.node_member_id \
         JOIN logical_nodes n ON n.id = m.logical_node_id \
         WHERE u.status > 0 AND (u.expires_at IS NULL OR u.expires_at > now()) \
           AND (NOT EXISTS (SELECT 1 FROM node_user_bindings WHERE logical_node_id = $1) \
                OR EXISTS (SELECT 1 FROM node_user_bindings b WHERE b.logical_node_id = $1 \
                           AND b.user_id = u.id AND b.enabled)) \
           AND CASE WHEN COALESCE(u.metadata->>'device_limit', '') ~ '^[0-9]+$' \
                    THEN (u.metadata->>'device_limit')::numeric > 0 ELSE false END \
           AND m.status <> 'disabled' AND n.enabled AND s.expires_at > now() \
           AND s.metadata->>'device_ip' IS NOT NULL \
         GROUP BY u.compat_user_id ORDER BY u.compat_user_id ASC LIMIT 100000",
    )
    .bind(logical_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable"),
    };
    let mut alive = serde_json::Map::new();
    for row in rows {
        let Ok(user_id) = row.try_get::<i64, _>("compat_user_id") else {
            continue;
        };
        let count = row.try_get::<i64, _>("device_count").unwrap_or(0).max(0);
        alive.insert(user_id.to_string(), json!(count));
    }
    json_response(StatusCode::OK, json!({"alive": alive}))
}

pub(crate) async fn legacy_push(
    State(state): State<AppState>,
    Query(query): Query<LegacyNodeAuth>,
    Json(payload): Json<Value>,
) -> Response {
    let Some(pool) = &state.pool else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable");
    };
    let auth = match legacy_auth_from_body_or_query(&payload, query) {
        Ok(auth) => auth,
        Err(code) => return error_response(StatusCode::BAD_REQUEST, code),
    };
    let traffic = payload
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter(|(key, _)| {
                    !matches!(
                        key.as_str(),
                        "token" | "node_id" | "machine_id" | "node_type"
                    )
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<serde_json::Map<_, _>>()
        })
        .map(Value::Object)
        .ok_or("legacy_payload_invalid")
        .and_then(|value| serde_json::from_value(value).map_err(|_| "legacy_payload_invalid"));
    let traffic = match traffic {
        Ok(traffic) => traffic,
        Err(code) => return error_response(StatusCode::BAD_REQUEST, code),
    };
    match persist_legacy_report(
        pool,
        auth,
        &traffic,
        &Default::default(),
        &Default::default(),
        false,
        None,
    )
    .await
    {
        Ok(()) => json_response(StatusCode::OK, json!({"data": true})),
        Err("database_unavailable") => {
            error_response(StatusCode::SERVICE_UNAVAILABLE, "database_unavailable")
        }
        Err(code) => error_response(StatusCode::UNPROCESSABLE_ENTITY, code),
    }
}

#[cfg(test)]
mod speed_limit_tests {
    use super::{mbps_from_bytes_per_second, normalize_node_type};

    #[test]
    fn node_type_is_case_insensitive_and_maps_v2ray_to_vmess() {
        assert_eq!(normalize_node_type(" V2RAY ").as_deref(), Some("vmess"));
        assert_eq!(normalize_node_type("VLESS").as_deref(), Some("vless"));
        assert_eq!(normalize_node_type("unknown"), None);
    }

    #[test]
    fn zero_stays_unlimited() {
        assert_eq!(mbps_from_bytes_per_second(0), 0);
    }

    #[test]
    fn any_positive_value_is_at_least_one_mbps() {
        assert_eq!(mbps_from_bytes_per_second(1), 1);
        assert_eq!(mbps_from_bytes_per_second(124_999), 1);
    }

    #[test]
    fn conversion_rounds_up_at_the_boundary() {
        assert_eq!(mbps_from_bytes_per_second(125_000), 1);
        assert_eq!(mbps_from_bytes_per_second(125_001), 2);
        assert_eq!(mbps_from_bytes_per_second(250_000), 2);
        assert_eq!(mbps_from_bytes_per_second(250_001), 3);
    }

    #[test]
    fn matches_documented_node_examples() {
        assert_eq!(mbps_from_bytes_per_second(1_000_000), 8);
        assert_eq!(mbps_from_bytes_per_second(10_000_000), 80);
    }

    #[test]
    fn i64_max_does_not_panic_and_stays_positive_and_safe() {
        let mbps = mbps_from_bytes_per_second(i64::MAX);
        assert!(mbps > 0);
        assert!(mbps.checked_mul(125_000).is_some());
    }

    #[test]
    fn negative_values_are_unlimited() {
        assert_eq!(mbps_from_bytes_per_second(-1), 0);
        assert_eq!(mbps_from_bytes_per_second(i64::MIN), 0);
    }
}
