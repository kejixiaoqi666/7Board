//! XBoard-equivalent node editor endpoints (`/api/v2/{admin}/server/manage/*`):
//! `getNodes` (GET, envelope), `save`, `update`, `generateEchKey` (GET).
//!
//! Mirrors upstream `V2/Admin/Server/ManageController` + `Requests/Admin/ServerSave`.
//! Storage mapping (no new columns): `logical_nodes.node_kind` = `type`; `show`, `sort`,
//! `enabled`, `machine_id`, `parent_id` are columns (compat ids on the wire);
//! `group_ids` -> `node_group_memberships`; `route_ids` -> `node_route_bindings` (order kept);
//! everything else lives in `protocol_policy` as `protocol_settings` merged with the panel
//! keys in [`PANEL_KEYS`], which is the shape node_wire/subscription already read
//! (`host`, `server_port`, `rate`, `tags`, `custom_outbounds`, ...).
//!
//! Deliberate divergences from upstream:
//!   * Owner-only; save/update are audited (never with protocol secrets).
//!   * getNodes masks secret-bearing values (private keys, passwords, ECH keys) as
//!     `[REDACTED]`; on save any `[REDACTED]` leaf is replaced by the stored value at the same
//!     path, so editing a node never needs the secret to leave the server.
//!   * `parent_id` must be another node of this tenant and not create a cycle.
//!   * `generateEchKey` is GET (upstream) and audited without key material.
//!   * Online/load fields are derived from `node_members` heartbeats.
use super::*;
use axum::{body::Bytes, extract::RawQuery};

const VALID_TYPES: [&str; 11] = [
    "hysteria",
    "vless",
    "trojan",
    "vmess",
    "tuic",
    "shadowsocks",
    "anytls",
    "socks",
    "naive",
    "http",
    "mieru",
];
const PANEL_KEYS: [&str; 15] = [
    "host",
    "port",
    "server_port",
    "rate",
    "tags",
    "excludes",
    "ips",
    "custom_outbounds",
    "custom_routes",
    "cert_config",
    "rate_time_enable",
    "rate_time_ranges",
    "code",
    "spectific_key",
    "transfer_enable",
];
const REDACTED: &str = "[REDACTED]";

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

fn canonical_type(raw: &str) -> Option<&'static str> {
    let lowered = raw.trim().to_ascii_lowercase();
    let mapped = match lowered.as_str() {
        "v2ray" => "vmess",
        "hysteria2" => "hysteria",
        other => other,
    };
    VALID_TYPES.iter().copied().find(|t| *t == mapped)
}

fn as_int(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn as_num(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|f| f.is_finite())
}

fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        _ => match as_int(v) {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        },
    }
}

fn valid_hm(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && s[..2].parse::<u8>().is_ok_and(|h| h < 24)
        && s[3..].parse::<u8>().is_ok_and(|m| m < 60)
}

fn id_list(v: Option<&Value>, field: &'static str) -> Result<Vec<i64>, String> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for item in items {
                let id = as_int(item)
                    .filter(|n| *n > 0)
                    .ok_or_else(|| format!("{field}格式有误"))?;
                if !out.contains(&id) {
                    out.push(id);
                }
            }
            Ok(out)
        }
        _ => Err(format!("{field}格式有误")),
    }
}

/// Upstream `ServerSave` required protocol fields per type.
fn check_protocol(kind: &str, ps: &serde_json::Map<String, Value>) -> Result<(), &'static str> {
    let need_str = |k: &str| {
        ps.get(k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    };
    let need_int = |k: &str| ps.get(k).and_then(as_int).is_some();
    match kind {
        "shadowsocks" if !need_str("cipher") => Err("加密方式不能为空"),
        "vmess" | "vless" if !need_int("tls") => Err("TLS 设置不能为空"),
        "vmess" | "vless" | "trojan" if !need_str("network") => Err("传输协议不能为空"),
        "hysteria" if !need_int("version") => Err("协议版本不能为空"),
        "naive" | "http" if !need_int("tls") => Err("TLS 设置不能为空"),
        "mieru"
            if !matches!(
                ps.get("transport").and_then(Value::as_str),
                Some("TCP" | "UDP")
            ) =>
        {
            Err("传输方式需为 TCP 或 UDP")
        }
        _ => Ok(()),
    }
}

/// Replace `[REDACTED]` leaves with the stored value at the same path.
fn restore_redacted(incoming: &mut Value, stored: &Value) {
    match incoming {
        Value::String(s) if s == REDACTED => *incoming = stored.clone(),
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                restore_redacted(v, stored.get(k).unwrap_or(&Value::Null));
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter_mut().enumerate() {
                restore_redacted(v, stored.get(i).unwrap_or(&Value::Null));
            }
        }
        _ => {}
    }
}

struct NodeInput {
    id: Option<i64>,
    kind: &'static str,
    name: String,
    show: Option<bool>,
    enabled: Option<bool>,
    machine_id: Option<Option<i64>>,
    parent_id: Option<Option<i64>>,
    group_ids: Vec<i64>,
    route_ids: Vec<i64>,
    policy: serde_json::Map<String, Value>,
}

fn parse_save(map: &serde_json::Map<String, Value>) -> Result<NodeInput, String> {
    let kind = map
        .get("type")
        .and_then(Value::as_str)
        .and_then(canonical_type)
        .ok_or("节点类型有误")?;
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 160)
        .ok_or("节点名称不能为空")?
        .to_owned();
    let host = map
        .get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 253)
        .ok_or("节点地址不能为空")?
        .to_owned();
    let port = match map.get("port") {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
        _ => return Err("连接端口不能为空".into()),
    };
    let port_ok = port.split(['-', ',']).all(|p| {
        p.trim()
            .parse::<u32>()
            .is_ok_and(|n| (1..=65535).contains(&n))
    }) && port.len() <= 64;
    if !port_ok {
        return Err("连接端口格式有误".into());
    }
    let server_port = map
        .get("server_port")
        .and_then(as_int)
        .filter(|n| (1..=65535).contains(n))
        .ok_or("服务端口格式有误")?;
    let rate = map
        .get("rate")
        .and_then(as_num)
        .filter(|r| *r >= 0.0)
        .ok_or("倍率格式有误")?;
    let ps = match map.get("protocol_settings") {
        None | Some(Value::Null) => serde_json::Map::new(),
        Some(Value::Object(o)) => o.clone(),
        _ => return Err("协议配置格式有误".into()),
    };
    check_protocol(kind, &ps)?;
    let mut policy = ps;
    for k in PANEL_KEYS {
        policy.remove(k);
    }
    policy.insert("host".into(), json!(host));
    policy.insert("port".into(), json!(port));
    policy.insert("server_port".into(), json!(server_port));
    policy.insert("rate".into(), json!(rate));
    for key in [
        "tags",
        "excludes",
        "ips",
        "custom_outbounds",
        "custom_routes",
        "rate_time_ranges",
    ] {
        match map.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::Array(a)) => {
                if key == "rate_time_ranges" {
                    for r in a {
                        let ok = r.get("start").and_then(Value::as_str).is_some_and(valid_hm)
                            && r.get("end").and_then(Value::as_str).is_some_and(valid_hm)
                            && r.get("rate").and_then(as_num).is_some_and(|x| x >= 0.0);
                        if !ok {
                            return Err("倍率时段格式有误（HH:MM 与非负倍率）".into());
                        }
                    }
                }
                policy.insert(key.into(), Value::Array(a.clone()));
            }
            _ => return Err(format!("{key} 格式有误")),
        }
    }
    match map.get("cert_config") {
        None | Some(Value::Null) => {}
        Some(v @ Value::Object(_)) => {
            policy.insert("cert_config".into(), v.clone());
        }
        _ => return Err("证书配置格式有误".into()),
    }
    if let Some(v) = map.get("rate_time_enable").filter(|v| !v.is_null()) {
        policy.insert(
            "rate_time_enable".into(),
            json!(as_bool(v).ok_or("倍率时段开关格式有误")?),
        );
    }
    for key in ["code", "spectific_key"] {
        if let Some(v) = map.get(key).filter(|v| !v.is_null()) {
            let s = v
                .as_str()
                .filter(|s| s.len() <= 255)
                .ok_or("自定义字段格式有误")?;
            if !s.is_empty() {
                policy.insert(key.into(), json!(s));
            }
        }
    }
    if let Some(v) = map.get("transfer_enable").filter(|v| !v.is_null()) {
        policy.insert(
            "transfer_enable".into(),
            json!(as_int(v).filter(|n| *n >= 0).ok_or("流量上限格式有误")?),
        );
    }
    let opt_id = |key: &str| -> Result<Option<Option<i64>>, String> {
        match map.get(key) {
            None => Ok(None),
            Some(Value::Null) => Ok(Some(None)),
            Some(v) => match as_int(v) {
                Some(0) => Ok(Some(None)),
                Some(n) if n > 0 => Ok(Some(Some(n))),
                _ => Err(format!("{key} 格式有误")),
            },
        }
    };
    Ok(NodeInput {
        id: map.get("id").and_then(as_int).filter(|n| *n > 0),
        kind,
        name,
        show: map.get("show").filter(|v| !v.is_null()).and_then(as_bool),
        enabled: map
            .get("enabled")
            .filter(|v| !v.is_null())
            .and_then(as_bool),
        machine_id: opt_id("machine_id")?,
        parent_id: opt_id("parent_id")?,
        group_ids: id_list(map.get("group_ids"), "权限组")?,
        route_ids: id_list(map.get("route_ids"), "路由")?,
        policy,
    })
}

type Tx<'a> = sqlx_core::transaction::Transaction<'a, sqlx_postgres::Postgres>;

async fn resolve(
    tx: &mut Tx<'_>,
    sql: &str,
    ids: &[i64],
) -> Result<Option<Vec<Uuid>>, sqlx_core::Error> {
    let rows = db_query(sql).bind(ids).fetch_all(&mut **tx).await?;
    if rows.len() != ids.len() {
        return Ok(None);
    }
    // Keep caller order.
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(row) = rows.iter().find(|r| r.get::<i64, _>("compat") == *id) else {
            return Ok(None);
        };
        out.push(row.get::<Uuid, _>("id"));
    }
    Ok(Some(out))
}

/// `POST server/manage/save`
pub(crate) async fn xboard_admin_node_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let Some(map) = parse_body(&headers, &body) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "请求格式不正确");
    };
    let mut input = match parse_save(&map) {
        Ok(v) => v,
        Err(m) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, &m),
    };
    let result: Result<Result<i64, &'static str>, sqlx_core::Error> = async {
        let mut tx = pool.begin().await?;
        let existing = match input.id {
            Some(id) => {
                let row = db_query(
                    "SELECT id, protocol_policy FROM logical_nodes \
                     WHERE tenant_id = sevenboard_tenant_or_null() AND compat_node_id = $1 FOR UPDATE",
                )
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
                match row {
                    Some(r) => Some((r.get::<Uuid, _>("id"), r.get::<Value, _>("protocol_policy"))),
                    None => return Ok(Err("服务器不存在")),
                }
            }
            None => None,
        };
        if let Some((_, stored)) = &existing {
            let mut value = Value::Object(std::mem::take(&mut input.policy));
            restore_redacted(&mut value, stored);
            input.policy = value.as_object().cloned().unwrap_or_default();
        } else if serde_json::to_string(&input.policy).is_ok_and(|s| s.contains(REDACTED)) {
            return Ok(Err("新节点不能包含已脱敏的值"));
        }
        let machine = match input.machine_id.flatten() {
            Some(m) => match db_query("SELECT id FROM machines WHERE tenant_id = sevenboard_tenant_or_null() AND compat_machine_id = $1")
                .bind(m).fetch_optional(&mut *tx).await? {
                Some(r) => Some(r.get::<Uuid, _>("id")),
                None => return Ok(Err("机器不存在")),
            },
            None => None,
        };
        let parent = match input.parent_id.flatten() {
            Some(p) if Some(p) == input.id => return Ok(Err("父节点不能是自身")),
            Some(p) => match db_query("SELECT id FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND compat_node_id = $1")
                .bind(p).fetch_optional(&mut *tx).await? {
                Some(r) => Some(r.get::<Uuid, _>("id")),
                None => return Ok(Err("父节点不存在")),
            },
            None => None,
        };
        let Some(groups) = resolve(&mut tx, "SELECT id, compat_group_id AS compat FROM node_groups WHERE tenant_id = sevenboard_tenant_or_null() AND compat_group_id = ANY($1)", &input.group_ids).await? else {
            return Ok(Err("权限组不存在"));
        };
        let Some(routes) = resolve(&mut tx, "SELECT id, compat_route_id AS compat FROM node_route_rules WHERE tenant_id = sevenboard_tenant_or_null() AND compat_route_id = ANY($1)", &input.route_ids).await? else {
            return Ok(Err("路由不存在"));
        };
        let policy = Value::Object(input.policy.clone());
        let node_id = if let Some((node_id, _)) = &existing {
            if let Some(parent) = parent {
                // Reject cycles: walking up from the new parent must not reach this node.
                let cycle: bool = db_query(
                    "WITH RECURSIVE up(id, parent_id, depth) AS ( \
                       SELECT id, parent_id, 0 FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1 \
                       UNION ALL SELECT n.id, n.parent_id, up.depth + 1 FROM logical_nodes n JOIN up ON n.id = up.parent_id \
                       WHERE n.tenant_id = sevenboard_tenant_or_null() AND up.depth < 64) \
                     SELECT EXISTS(SELECT 1 FROM up WHERE id = $2) AS cycle",
                )
                .bind(parent).bind(node_id).fetch_one(&mut *tx).await?.get("cycle");
                if cycle {
                    return Ok(Err("父节点不能形成循环"));
                }
            }
            db_query(
                "UPDATE logical_nodes SET name = $2, node_kind = $3, protocol_policy = $4, \
                        show = COALESCE($5, show), enabled = COALESCE($6, enabled), \
                        machine_id = CASE WHEN $7 THEN $8 ELSE machine_id END, \
                        parent_id = CASE WHEN $9 THEN $10 ELSE parent_id END, \
                        desired_revision = desired_revision + 1, updated_at = now() \
                 WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1",
            )
            .bind(node_id).bind(&input.name).bind(input.kind).bind(&policy)
            .bind(input.show).bind(input.enabled)
            .bind(input.machine_id.is_some()).bind(machine)
            .bind(input.parent_id.is_some()).bind(parent)
            .execute(&mut *tx).await?;
            *node_id
        } else {
            let node_id = Uuid::new_v4();
            db_query(
                "INSERT INTO logical_nodes (tenant_id, id, name, node_kind, enabled, show, protocol_policy, route_policy, machine_id, parent_id, sort) \
                 SELECT sevenboard_tenant_or_null(), $1, $2, $3, COALESCE($4, true), COALESCE($5, true), $6, '{}'::jsonb, $7, $8, \
                        COALESCE((SELECT max(sort) + 1 FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null()), 0) \
                 WHERE sevenboard_tenant_or_null() IS NOT NULL",
            )
            .bind(node_id).bind(&input.name).bind(input.kind).bind(input.enabled).bind(input.show)
            .bind(&policy).bind(machine).bind(parent)
            .execute(&mut *tx).await?;
            node_id
        };
        db_query("DELETE FROM node_group_memberships WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = $1")
            .bind(node_id).execute(&mut *tx).await?;
        for g in &groups {
            db_query("INSERT INTO node_group_memberships (tenant_id, group_id, logical_node_id) VALUES (sevenboard_tenant_or_null(), $1, $2)")
                .bind(g).bind(node_id).execute(&mut *tx).await?;
        }
        db_query("DELETE FROM node_route_bindings WHERE tenant_id = sevenboard_tenant_or_null() AND logical_node_id = $1")
            .bind(node_id).execute(&mut *tx).await?;
        for (i, r) in routes.iter().enumerate() {
            db_query("INSERT INTO node_route_bindings (tenant_id, logical_node_id, route_id, sort) VALUES (sevenboard_tenant_or_null(), $1, $2, $3)")
                .bind(node_id).bind(r).bind(i as i32).execute(&mut *tx).await?;
        }
        let compat: i64 = db_query("SELECT compat_node_id FROM logical_nodes WHERE tenant_id = sevenboard_tenant_or_null() AND id = $1")
            .bind(node_id).fetch_one(&mut *tx).await?.get(0);
        server_audit(
            &mut tx,
            admin,
            if existing.is_some() { "node.update" } else { "node.create" },
            "logical_node",
            node_id.to_string(),
            json!({"compat_node_id": compat, "type": input.kind, "groups": input.group_ids, "routes": input.route_ids}),
        )
        .await?;
        tx.commit().await?;
        Ok(Ok(compat))
    }
    .await;
    match result {
        Ok(Ok(_)) => passport_ok(json!(true)),
        Ok(Err(m)) => passport_fail(StatusCode::BAD_REQUEST, m),
        Err(_) => passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "保存失败"),
    }
}

/// `POST server/manage/update {id, show?, machine_id?, enabled?}`
pub(crate) async fn xboard_admin_node_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let Some(id) = map.get("id").and_then(as_int) else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "节点ID不能为空");
    };
    let show = match map.get("show") {
        None | Some(Value::Null) => None,
        Some(v) => match as_int(v) {
            Some(n) => Some(n != 0),
            None => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "show 格式有误"),
        },
    };
    let enabled = match map.get("enabled") {
        None | Some(Value::Null) => None,
        Some(v) => match as_bool(v) {
            Some(b) => Some(b),
            None => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "enabled 格式有误"),
        },
    };
    let machine_present = map.contains_key("machine_id");
    let machine_compat = map.get("machine_id").and_then(as_int).filter(|n| *n > 0);
    let result: Result<Result<(), &'static str>, sqlx_core::Error> = async {
        let mut tx = pool.begin().await?;
        let machine = match machine_compat {
            Some(m) => match db_query("SELECT id FROM machines WHERE tenant_id = sevenboard_tenant_or_null() AND compat_machine_id = $1")
                .bind(m).fetch_optional(&mut *tx).await? {
                Some(r) => Some(r.get::<Uuid, _>("id")),
                None => return Ok(Err("机器不存在")),
            },
            None => None,
        };
        let row = db_query(
            "UPDATE logical_nodes SET show = COALESCE($2, show), enabled = COALESCE($3, enabled), \
                    machine_id = CASE WHEN $4 THEN $5 ELSE machine_id END, \
                    desired_revision = desired_revision + 1, updated_at = now() \
             WHERE tenant_id = sevenboard_tenant_or_null() AND compat_node_id = $1 RETURNING id",
        )
        .bind(id).bind(show).bind(enabled).bind(machine_present).bind(machine)
        .fetch_optional(&mut *tx).await?;
        let Some(row) = row else {
            return Ok(Err("服务器不存在"));
        };
        server_audit(&mut tx, admin, "node.update", "logical_node", row.get::<Uuid, _>("id").to_string(),
            json!({"compat_node_id": id, "show": show, "enabled": enabled, "machine_id": machine_compat})).await?;
        tx.commit().await?;
        Ok(Ok(()))
    }
    .await;
    match result {
        Ok(Ok(())) => passport_ok(json!(true)),
        Ok(Err(m)) => passport_fail(StatusCode::BAD_REQUEST, m),
        Err(_) => passport_fail(StatusCode::INTERNAL_SERVER_ERROR, "保存失败"),
    }
}

fn node_item(
    r: &PgRow,
    groups: &[(i64, i64, String)],
    routes: &[(i64, i64)],
    parents: &std::collections::HashMap<i64, Value>,
) -> Value {
    let compat = r.get::<i64, _>("compat_node_id");
    let policy = r.get::<Value, _>("protocol_policy");
    let mut ps = policy.as_object().cloned().unwrap_or_default();
    let mut item = serde_json::Map::new();
    for k in PANEL_KEYS {
        if let Some(v) = ps.remove(k) {
            item.insert(k.into(), v);
        }
    }
    let protocol_settings = redact_config_value(&Value::Object(ps));
    for k in ["custom_outbounds", "custom_routes", "cert_config"] {
        if let Some(v) = item.get(k).cloned() {
            item.insert(k.into(), redact_config_value(&v));
        }
    }
    let node_groups: Vec<Value> = groups
        .iter()
        .filter(|(n, _, _)| *n == compat)
        .map(|(_, id, name)| json!({"id": id, "name": name}))
        .collect();
    let group_ids: Vec<String> = groups
        .iter()
        .filter(|(n, _, _)| *n == compat)
        .map(|(_, id, _)| id.to_string())
        .collect();
    let route_ids: Vec<String> = routes
        .iter()
        .filter(|(n, _)| *n == compat)
        .map(|(_, id)| id.to_string())
        .collect();
    let parent_id = r.get::<Option<i64>, _>("parent_compat");
    let last_check = r.get::<Option<i64>, _>("last_check_at");
    let now = unix_now();
    let online = last_check.is_some_and(|t| now - t <= 300);
    let defaults = [
        ("tags", json!([])),
        ("excludes", json!([])),
        ("ips", json!([])),
        ("rate", json!(1)),
        ("host", json!("")),
        ("port", json!("")),
        ("server_port", json!(443)),
        ("rate_time_enable", json!(false)),
        ("rate_time_ranges", json!([])),
        ("custom_outbounds", json!([])),
        ("custom_routes", json!([])),
        ("cert_config", Value::Null),
    ];
    for (k, v) in defaults {
        item.entry(k).or_insert(v);
    }
    item.insert("id".into(), json!(compat));
    item.insert("type".into(), json!(r.get::<String, _>("node_kind")));
    item.insert("name".into(), json!(r.get::<String, _>("name")));
    item.insert("show".into(), json!(r.get::<bool, _>("show")));
    item.insert("enabled".into(), json!(r.get::<bool, _>("enabled")));
    item.insert("traffic_mode".into(), json!(r.get::<String, _>("traffic_mode")));
    item.insert("sort".into(), json!(r.get::<i32, _>("sort")));
    item.insert(
        "machine_id".into(),
        json!(r.get::<Option<i64>, _>("machine_compat")),
    );
    item.insert("parent_id".into(), json!(parent_id));
    item.insert(
        "parent".into(),
        parent_id
            .and_then(|p| parents.get(&p).cloned())
            .unwrap_or(Value::Null),
    );
    item.insert("group_ids".into(), json!(group_ids));
    item.insert("groups".into(), json!(node_groups));
    item.insert("route_ids".into(), json!(route_ids));
    item.insert("protocol_settings".into(), protocol_settings);
    item.insert("last_check_at".into(), json!(last_check));
    item.insert(
        "last_push_at".into(),
        json!(r.get::<Option<i64>, _>("last_push_at")),
    );
    item.insert("online".into(), json!(r.get::<i64, _>("online_users")));
    item.insert("online_conn".into(), json!(r.get::<i64, _>("online_users")));
    item.insert("is_online".into(), json!(online));
    item.insert(
        "available_status".into(),
        json!(if !online {
            0
        } else if r
            .get::<Option<i64>, _>("last_push_at")
            .is_some_and(|t| now - t <= 300)
        {
            2
        } else {
            1
        }),
    );
    item.insert("load_status".into(), r.get::<Value, _>("load_status"));
    item.insert("created_at".into(), json!(r.get::<i64, _>("created_at")));
    item.insert("updated_at".into(), json!(r.get::<i64, _>("updated_at")));
    Value::Object(item)
}

/// `GET server/manage/getNodes` (also served at `server/manage/fetch`).
pub(crate) async fn xboard_admin_node_get_nodes(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let (pool, _) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let result = async {
        let rows = db_query(
            "SELECT n.compat_node_id, n.name, n.node_kind, n.show, n.enabled, n.sort, n.protocol_policy, \
                    tm.traffic_mode, m.compat_machine_id AS machine_compat, p.compat_node_id AS parent_compat, \
                    FLOOR(EXTRACT(EPOCH FROM n.created_at))::bigint AS created_at, \
                    FLOOR(EXTRACT(EPOCH FROM n.updated_at))::bigint AS updated_at, \
                    FLOOR(EXTRACT(EPOCH FROM hb.last_seen))::bigint AS last_check_at, \
                    FLOOR(EXTRACT(EPOCH FROM tb.last_push))::bigint AS last_push_at, \
                    COALESCE(hb.online_users, 0)::bigint AS online_users, COALESCE(hb.load_status, '{}'::jsonb) AS load_status \
             FROM logical_nodes n \
             LEFT JOIN machines m ON m.tenant_id = n.tenant_id AND m.id = n.machine_id \
             LEFT JOIN logical_nodes p ON p.tenant_id = n.tenant_id AND p.id = n.parent_id \
             LEFT JOIN LATERAL (SELECT CASE WHEN count(*) = 0 THEN 'legacy' WHEN min(nm.traffic_mode) = max(nm.traffic_mode) THEN min(nm.traffic_mode) ELSE 'mixed' END AS traffic_mode FROM node_members nm WHERE nm.tenant_id = n.tenant_id AND nm.logical_node_id = n.id) tm ON true \
             LEFT JOIN LATERAL (SELECT max(nm.last_seen_at) AS last_seen, \
                     sum(COALESCE((nm.load_status->>'online_user_count')::bigint, 0)) AS online_users, \
                     (array_agg(nm.load_status ORDER BY nm.last_seen_at DESC NULLS LAST))[1] AS load_status \
                   FROM node_members nm WHERE nm.tenant_id = n.tenant_id AND nm.logical_node_id = n.id) hb ON true \
             LEFT JOIN LATERAL (SELECT max(b.accepted_at) AS last_push FROM traffic_batches b \
                   JOIN node_members nm ON nm.id = b.node_member_id \
                   WHERE nm.tenant_id = n.tenant_id AND nm.logical_node_id = n.id) tb ON true \
             WHERE n.tenant_id = sevenboard_tenant_or_null() ORDER BY n.sort, n.compat_node_id",
        )
        .fetch_all(&pool)
        .await?;
        let groups = db_query(
            "SELECT n.compat_node_id, g.compat_group_id, g.name FROM node_group_memberships gm \
             JOIN node_groups g ON g.tenant_id = gm.tenant_id AND g.id = gm.group_id \
             JOIN logical_nodes n ON n.tenant_id = gm.tenant_id AND n.id = gm.logical_node_id \
             WHERE gm.tenant_id = sevenboard_tenant_or_null() ORDER BY g.compat_group_id",
        )
        .fetch_all(&pool)
        .await?
        .iter()
        .map(|r| (r.get::<i64, _>(0), r.get::<i64, _>(1), r.get::<String, _>(2)))
        .collect::<Vec<_>>();
        let routes = db_query(
            "SELECT n.compat_node_id, r.compat_route_id FROM node_route_bindings rb \
             JOIN node_route_rules r ON r.tenant_id = rb.tenant_id AND r.id = rb.route_id \
             JOIN logical_nodes n ON n.tenant_id = rb.tenant_id AND n.id = rb.logical_node_id \
             WHERE rb.tenant_id = sevenboard_tenant_or_null() ORDER BY rb.sort, r.compat_route_id",
        )
        .fetch_all(&pool)
        .await?
        .iter()
        .map(|r| (r.get::<i64, _>(0), r.get::<i64, _>(1)))
        .collect::<Vec<_>>();
        let parents: std::collections::HashMap<i64, Value> = rows
            .iter()
            .map(|r| {
                let id = r.get::<i64, _>("compat_node_id");
                (id, json!({"id": id, "name": r.get::<String, _>("name"), "type": r.get::<String, _>("node_kind")}))
            })
            .collect();
        Ok::<_, sqlx_core::Error>(
            rows.iter()
                .map(|r| node_item(r, &groups, &routes, &parents))
                .collect::<Vec<_>>(),
        )
    }
    .await;
    match result {
        Ok(items) => passport_ok(json!(items)),
        Err(_) => unavailable(),
    }
}

/// `GET server/manage/generateEchKey?public_name=`
pub(crate) async fn xboard_admin_node_generate_ech_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let public_name = url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes())
        .find(|(k, _)| k == "public_name")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| "ech.example.com".to_owned());
    if public_name.is_empty() || public_name.len() > 253 {
        return passport_fail(
            StatusCode::BAD_REQUEST,
            "public_name must be a valid domain (1-253 bytes)",
        );
    }
    let Some((config, key)) = ech_key_pair(&public_name) else {
        return unavailable();
    };
    let audited = db_query(
        "INSERT INTO audit_events (actor_admin_id, action, resource_type, resource_id, outcome, details) \
         VALUES ($1, 'server.generate_ech_key', 'ech', 'generated', 'success', $2)",
    )
    .bind(admin)
    .bind(json!({"public_name": public_name}))
    .execute(&pool)
    .await;
    if audited.is_err() {
        return unavailable();
    }
    passport_ok(json!({"key": key, "config": config}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_validation_and_redaction_restore() {
        let ok = json!({"type": "v2ray", "name": "n", "host": "h.example", "port": "443", "server_port": 443, "rate": "1.5",
            "protocol_settings": {"tls": 1, "network": "ws", "host": "ignored"}, "group_ids": ["2", 2, 3], "tags": ["a"]});
        let input = parse_save(ok.as_object().unwrap()).unwrap();
        assert_eq!(input.kind, "vmess");
        assert_eq!(input.group_ids, vec![2, 3]);
        assert_eq!(input.policy["host"], "h.example");
        assert_eq!(input.policy["rate"], 1.5);
        for (patch, msg) in [
            (json!({"type": "bogus"}), "节点类型有误"),
            (json!({"host": ""}), "节点地址不能为空"),
            (json!({"port": "70000"}), "连接端口格式有误"),
            (json!({"protocol_settings": {"tls": 1}}), "传输协议不能为空"),
            (
                json!({"rate_time_ranges": [{"start": "25:00", "end": "01:00", "rate": 1}]}),
                "倍率时段格式有误（HH:MM 与非负倍率）",
            ),
        ] {
            let mut m = ok.as_object().unwrap().clone();
            for (k, v) in patch.as_object().unwrap() {
                m.insert(k.clone(), v.clone());
            }
            assert_eq!(parse_save(&m).err().as_deref(), Some(msg));
        }
        let mut incoming = json!({"reality_settings": {"private_key": REDACTED, "short_id": "ab"}});
        restore_redacted(
            &mut incoming,
            &json!({"reality_settings": {"private_key": "secret"}}),
        );
        assert_eq!(incoming["reality_settings"]["private_key"], "secret");
        assert!(valid_hm("23:59") && !valid_hm("24:00"));
    }
}
