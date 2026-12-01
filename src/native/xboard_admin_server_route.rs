//! XBoard admin server routes (`/api/v2/{admin}/server/route/*`).
//!
//! Mirrors upstream `V2/Admin/Server/RouteController` (`fetch`, `save`, `drop`) over
//! `node_route_rules` (0017, `sort` added in 0019). `id` is the tenant-scoped
//! `compat_route_id`; `match` maps to `match_rules`.
//!
//! Deliberate divergences from upstream:
//!   * Permission: owner only; every write is audited.
//!   * `sort` is a 7Board addition (upstream r35 has no route sort endpoint): body
//!     `{ids:[...]}` sets list order; ids must be a permutation-free subset of this tenant's routes.
//!   * `match` entries must be non-empty strings (<=512 chars, <=1000 entries); empty entries are
//!     dropped like upstream `array_filter`. `action_value` is required for `dns`/`proxy`.
//!   * Saving an unknown `id` returns 400 `路由不存在` instead of a 500. A present but non-numeric
//!     `id` is treated the same way rather than silently creating a new route (upstream `find('abc')`
//!     errors).
//!   * `remarks` is capped at 100 characters (0017 CHECK) where upstream's varchar allows 255.
//!   * after `array_filter` an all-empty `match` is rejected with 422 `匹配值不能为空`; upstream would
//!     persist an empty list.
//!   * only JSON bodies are accepted for `match` (the admin client posts JSON); `match[]` form arrays
//!     are not expanded, unlike Laravel.
use super::*;
use axum::body::Bytes;

fn unavailable() -> Response {
    passport_fail(StatusCode::SERVICE_UNAVAILABLE, "服务暂不可用")
}

fn route_json(r: &PgRow) -> Value {
    json!({
        "id": r.get::<i64, _>("id"),
        "remarks": r.get::<String, _>("remarks"),
        "match": r.get::<Value, _>("match_rules"),
        "action": r.get::<String, _>("action"),
        "action_value": r.get::<Option<String>, _>("action_value"),
        "sort": r.get::<i32, _>("sort"),
        "created_at": r.get::<i64, _>("created_at"),
        "updated_at": r.get::<i64, _>("updated_at"),
    })
}

/// `GET server/route/fetch` — upstream returns `{data: [...]}` without the status envelope.
pub(crate) async fn xboard_admin_route_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let (pool, _) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let rows = db_query(
        "SELECT compat_route_id AS id, remarks, match_rules, action, action_value, sort, \
                FLOOR(EXTRACT(EPOCH FROM created_at))::bigint AS created_at, \
                FLOOR(EXTRACT(EPOCH FROM updated_at))::bigint AS updated_at \
         FROM node_route_rules WHERE tenant_id = sevenboard_tenant_or_null() \
         ORDER BY sort, compat_route_id",
    )
    .fetch_all(&pool)
    .await;
    match rows {
        Ok(rows) => json_response(
            StatusCode::OK,
            json!({"data": rows.iter().map(route_json).collect::<Vec<_>>()}),
        ),
        Err(_) => unavailable(),
    }
}

fn parse_match(value: Option<&Value>) -> Result<Vec<String>, &'static str> {
    let Some(Value::Array(items)) = value else {
        return Err("匹配值不能为空");
    };
    if items.len() > 1000 {
        return Err("匹配值最多1000条");
    }
    let mut out = Vec::new();
    for item in items {
        match item {
            Value::Null => {}
            Value::String(s) if s.trim().is_empty() => {}
            Value::String(s) if s.chars().count() <= 512 && !s.chars().any(char::is_control) => {
                out.push(s.trim().to_owned())
            }
            _ => return Err("匹配值格式有误"),
        }
    }
    if out.is_empty() {
        return Err("匹配值不能为空");
    }
    Ok(out)
}

/// `POST server/route/save {id?, remarks, match[], action, action_value?}`
pub(crate) async fn xboard_admin_route_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let remarks = map
        .get("remarks")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if remarks.is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "备注不能为空");
    }
    if remarks.chars().count() > 100 {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "备注最多100个字符");
    }
    let matches = match parse_match(map.get("match")) {
        Ok(v) => v,
        Err(m) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, m),
    };
    let action = match map.get("action").and_then(Value::as_str) {
        None | Some("") => {
            return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "动作类型不能为空");
        }
        Some(a @ ("block" | "direct" | "dns" | "proxy")) => a.to_owned(),
        Some(_) => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "动作类型参数有误"),
    };
    let action_value = match map.get("action_value") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) if s.len() <= 2048 && !s.chars().any(char::is_control) => {
            Some(s.trim().to_owned())
        }
        _ => return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "动作值格式有误"),
    };
    if matches!(action.as_str(), "dns" | "proxy") && action_value.is_none() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "该动作需要填写动作值");
    }
    // `id` present but not a positive integer must not silently fall through to a create:
    // upstream `ServerRoute::find('abc')` fails with 500, 7Board answers 400 路由不存在.
    let id = match map.get("id") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) if raw.trim().is_empty() => None,
        Some(value) => {
            let parsed = value
                .as_i64()
                .or_else(|| value.as_str().and_then(|raw| raw.trim().parse().ok()));
            match parsed {
                Some(n) if n > 0 => Some(n),
                Some(_) => None,
                None => return passport_fail(StatusCode::BAD_REQUEST, "路由不存在"),
            }
        }
    };
    let result = async {
        let mut tx = pool.begin().await?;
        let saved = if let Some(id) = id {
            db_query(
                "UPDATE node_route_rules SET remarks=$2, match_rules=$3, action=$4, action_value=$5, updated_at=now() \
                 WHERE tenant_id = sevenboard_tenant_or_null() AND compat_route_id = $1 RETURNING compat_route_id",
            )
            .bind(id).bind(&remarks).bind(json!(matches)).bind(&action).bind(&action_value)
            .fetch_optional(&mut *tx).await?
        } else {
            db_query(
                "INSERT INTO node_route_rules (tenant_id, remarks, match_rules, action, action_value, sort) \
                 SELECT sevenboard_tenant_or_null(), $1, $2, $3, $4, \
                        COALESCE((SELECT max(sort) + 1 FROM node_route_rules WHERE tenant_id = sevenboard_tenant_or_null()), 0) \
                 WHERE sevenboard_tenant_or_null() IS NOT NULL RETURNING compat_route_id",
            )
            .bind(&remarks).bind(json!(matches)).bind(&action).bind(&action_value)
            .fetch_optional(&mut *tx).await?
        };
        let Some(saved) = saved else {
            return Ok::<_, sqlx_core::Error>(false);
        };
        let compat = saved.get::<i64, _>("compat_route_id");
        server_audit(
            &mut tx,
            admin,
            if id.is_some() { "server.route.update" } else { "server.route.create" },
            "node_route_rule",
            compat.to_string(),
            json!({"action": action, "match_count": matches.len()}),
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }
    .await;
    match result {
        Ok(true) => passport_ok(json!(true)),
        Ok(false) => passport_fail(StatusCode::BAD_REQUEST, "路由不存在"),
        Err(_) => unavailable(),
    }
}

/// `POST server/route/drop {id}`
pub(crate) async fn xboard_admin_route_drop(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let Some(id) = body_i64(&map, "id") else {
        return passport_fail(StatusCode::BAD_REQUEST, "路由不存在");
    };
    let result = async {
        let mut tx = pool.begin().await?;
        let deleted = db_query(
            "DELETE FROM node_route_rules WHERE tenant_id = sevenboard_tenant_or_null() \
             AND compat_route_id = $1 RETURNING id",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        if deleted.is_none() {
            return Ok::<_, sqlx_core::Error>(false);
        }
        server_audit(
            &mut tx,
            admin,
            "server.route.drop",
            "node_route_rule",
            id.to_string(),
            json!({}),
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }
    .await;
    match result {
        Ok(true) => json_response(StatusCode::OK, json!({"data": true})),
        Ok(false) => passport_fail(StatusCode::BAD_REQUEST, "路由不存在"),
        Err(_) => unavailable(),
    }
}

/// `POST server/route/sort {ids:[...]}` (7Board addition).
pub(crate) async fn xboard_admin_route_sort(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (pool, admin) = match server_admin(&state, &headers).await {
        Ok(v) => v,
        Err(e) => return *e,
    };
    let map = parse_body(&headers, &body).unwrap_or_default();
    let Some(Value::Array(items)) = map.get("ids") else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "排序参数有误");
    };
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item
            .as_i64()
            .or_else(|| item.as_str().and_then(|s| s.parse().ok()))
            .filter(|n| *n > 0)
        else {
            return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "排序参数有误");
        };
        if ids.contains(&id) {
            return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "排序参数重复");
        }
        ids.push(id);
    }
    if ids.is_empty() || ids.len() > 1000 {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "排序参数有误");
    }
    let result = async {
        let mut tx = pool.begin().await?;
        let updated = db_query(
            "UPDATE node_route_rules r SET sort = v.ord - 1, updated_at = now() \
             FROM unnest($1::bigint[]) WITH ORDINALITY AS v(id, ord) \
             WHERE r.tenant_id = sevenboard_tenant_or_null() AND r.compat_route_id = v.id",
        )
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != ids.len() as u64 {
            return Ok::<_, sqlx_core::Error>(false);
        }
        server_audit(
            &mut tx,
            admin,
            "server.route.sort",
            "node_route_rule",
            String::new(),
            json!({"ids": ids}),
        )
        .await?;
        tx.commit().await?;
        Ok(true)
    }
    .await;
    match result {
        Ok(true) => passport_ok(json!(true)),
        Ok(false) => passport_fail(StatusCode::BAD_REQUEST, "路由不存在"),
        Err(_) => unavailable(),
    }
}
