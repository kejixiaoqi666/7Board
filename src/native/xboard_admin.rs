//! 用户管理遵循固定上游 V2/Admin/UserController 和 Admin/UserUpdate。
//! 有意差异：金额输入/输出是整数最小货币单位而非上游主单位；兼容数字 ID 经数据库解析，亦接受原生 UUID。
//! save/resetTraffic/batchUpdate/batchDelete/setInviteUser/history 是计划 2.4 扩展；不导出订阅秘密。
//! filter/sort 仅接受白名单，未知字段/操作返回422；管理员标记需owner且不授予独立 admin_users 控制台权限。
//! speed_limit 的Mbps按现有模型转换为125000 bytes/s；null存0（不限速）。节点当前只消费套餐速率，用户速率覆盖尚受独占范围阻断。
//! 设备覆盖同步metadata且真实节点消费；授权/流量调整重建无订单授权，不修改已结算订单。fetch 的native_id是用户主键而非节点凭据。
use super::*;
use axum::body::Bytes;

fn has_admin_permission(roles: &Value, permission: &str) -> bool {
    roles.as_array().is_some_and(|roles| {
        roles
            .iter()
            .filter_map(Value::as_str)
            .any(|role| role == "owner" || role == permission)
    })
}
pub(crate) async fn require_admin_permission(
    headers: &HeaderMap,
    pool: &PgPool,
    permission: &str,
) -> Result<i64, Response> {
    let digest = bearer_digest(headers)
        .ok_or_else(|| error_response(StatusCode::UNAUTHORIZED, "admin_auth_required"))?;
    let row = db_query("SELECT a.id,a.roles FROM admin_sessions s JOIN admin_users a ON a.id=s.admin_user_id AND a.tenant_id=sevenboard_tenant_or_null() WHERE s.tenant_id=sevenboard_tenant_or_null() AND s.token_hash=$1 AND s.revoked_at IS NULL AND s.expires_at>now() AND a.is_active")
        .bind(digest).fetch_optional(pool).await.map_err(|_|error_response(StatusCode::SERVICE_UNAVAILABLE,"database_unavailable"))?.ok_or_else(||error_response(StatusCode::UNAUTHORIZED,"admin_session_invalid"))?;
    let roles: Value = row
        .try_get("roles")
        .map_err(|_| error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid"))?;
    if !has_admin_permission(&roles, permission) {
        return Err(error_response(
            StatusCode::FORBIDDEN,
            "admin_permission_required",
        ));
    }
    row.try_get("id")
        .map_err(|_| error_response(StatusCode::SERVICE_UNAVAILABLE, "database_row_invalid"))
}
pub(crate) async fn xboard_admin_access(
    headers: &HeaderMap,
    pool: &PgPool,
    permission: &str,
) -> Result<i64, Response> {
    require_admin_permission(headers, pool, permission)
        .await
        .map_err(|r| {
            passport_fail(
                if r.status() == StatusCode::SERVICE_UNAVAILABLE {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::FORBIDDEN
                },
                if r.status() == StatusCode::SERVICE_UNAVAILABLE {
                    "服务暂不可用"
                } else {
                    "无权访问"
                },
            )
        })
}
fn valid_admin_path(path: &str) -> bool {
    (1..=64).contains(&path.len())
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !matches!(
            path,
            "api" | "theme" | "user" | "healthz" | "readyz" | "ws" | "s"
        )
}
pub(crate) async fn configured_admin_path(pool: Option<&PgPool>) -> Result<String, &'static str> {
    let path=match env::var("SEVENBOARD_ADMIN_PATH"){
        Ok(v)=>v,Err(env::VarError::NotPresent)=>match pool{
            Some(pool)=>db_query("SELECT value FROM tenant_settings WHERE tenant_id=sevenboard_tenant_or_null() AND key IN ('site.secure_path','site.frontend_admin_path') ORDER BY CASE key WHEN 'site.secure_path' THEN 0 ELSE 1 END LIMIT 1").fetch_optional(pool).await.map_err(|_|"admin_path_unavailable")?.and_then(|r|r.try_get::<Value,_>("value").ok()).and_then(|v|v.as_str().map(str::to_owned)).unwrap_or_else(||"admin".into()),None=>"admin".into()},Err(_)=>return Err("admin_path_invalid")};
    if !valid_admin_path(&path) {
        return Err("admin_path_invalid");
    }
    Ok(path)
}
pub(crate) fn xboard_admin_csv_cell(value: &str) -> String {
    sanitize_csv_field(value)
}
pub(crate) fn xboard_admin_parse_ids(value: &Value) -> Result<Vec<Uuid>, &'static str> {
    let ids = normalize_user_ids(Some(value));
    let values = value.as_array().ok_or("user_ids_invalid")?;
    if values.is_empty() || values.len() > 500 || ids.len() != values.len() {
        return Err("user_ids_invalid");
    }
    let mut unique = std::collections::HashSet::new();
    if !ids.iter().all(|id| unique.insert(*id)) {
        return Err("user_ids_invalid");
    }
    Ok(ids)
}
pub(crate) fn xboard_admin_resolve_scope(
    scope: &str,
    ids: &[Uuid],
) -> Result<&'static str, &'static str> {
    match scope {
        "selected" if ids.is_empty() => Err("user_ids_required"),
        "selected" => Ok("selected"),
        "filtered" => Ok("filtered"),
        "all" => Ok("all"),
        _ => Err("scope_invalid"),
    }
}
async fn user_admin(pool: &PgPool, headers: &HeaderMap) -> Result<i64, Response> {
    xboard_admin_access(headers, pool, "users.manage").await
}
fn user_failure(error: &'static str) -> Response {
    passport_fail(
        match error {
            "user_not_found" | "reference_not_found" | "invite_user_not_found" => {
                StatusCode::NOT_FOUND
            }
            "database_unavailable"
            | "database_row_invalid"
            | "audit_write_failed"
            | "wallet_write_failed"
            | "entitlement_write_failed" => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::UNPROCESSABLE_ENTITY,
        },
        error,
    )
}
fn user_body(
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<serde_json::Map<String, Value>, &'static str> {
    parse_body(headers, body).ok_or("request_invalid")
}

// 字段表达式为静态白名单，所有来自请求的值始终绑定参数。括号包住OR，不能绕过租户条件。
fn user_filter_column(key: &str) -> Option<&'static str> {
    Some(match key {
        "id" => "u.compat_user_id",
        "email" => "u.email_normalized",
        "status" => "u.status",
        "banned" => "CASE WHEN u.status=0 THEN 1 ELSE 0 END",
        "is_admin" => "CASE WHEN u.is_admin THEN 1 ELSE 0 END",
        "is_staff" => "CASE WHEN u.is_staff THEN 1 ELSE 0 END",
        "balance" => "u.balance_minor",
        "commission_balance" => "u.commission_balance_minor",
        "transfer_enable" => "u.traffic_limit_bytes",
        "u" => "u.traffic_up_bytes",
        "d" => "u.traffic_down_bytes",
        "total_used" => "u.traffic_used_bytes",
        "plan_id" => "p.compat_plan_id",
        "plan.name" => "p.name",
        "invite_user.email" => "i.email_normalized",
        "discount" => "u.discount_percent",
        "commission_rate" => "u.commission_rate",
        "commission_type" => "u.commission_type",
        "speed_limit" => "u.speed_limit_bps / 125000",
        "device_limit" => "u.device_limit",
        "remarks" => "u.remarks",
        "expired_at" => "FLOOR(EXTRACT(EPOCH FROM u.expires_at))::bigint",
        "created_at" => "FLOOR(EXTRACT(EPOCH FROM u.created_at))::bigint",
        "updated_at" => "FLOOR(EXTRACT(EPOCH FROM u.updated_at))::bigint",
        _ => return None,
    })
}
fn push_user_filters<'a>(
    query: &mut sqlx_core::query_builder::QueryBuilder<'a, sqlx_postgres::Postgres>,
    map: &serde_json::Map<String, Value>,
) -> Result<(), &'static str> {
    if let Some(email) = map.get("email") {
        let email = email.as_str().ok_or("email_filter_invalid")?;
        query
            .push(" AND u.email_normalized LIKE ")
            .push_bind(format!("%{}%", email.to_lowercase()));
    }
    if let Some(filters) = map.get("filter") {
        let filters = filters.as_array().ok_or("filter_invalid")?;
        if filters.len() > 50 {
            return Err("filter_limit");
        }
        if !filters.is_empty() {
            query.push(" AND (");
        }
        for (index, filter) in filters.iter().enumerate() {
            let key = filter
                .get("id")
                .and_then(Value::as_str)
                .ok_or("filter_invalid")?;
            let column = user_filter_column(key).ok_or("filter_field_unsupported")?;
            let logic = filter
                .get("logic")
                .and_then(Value::as_str)
                .unwrap_or("and")
                .to_lowercase();
            if !matches!(logic.as_str(), "and" | "or") {
                return Err("filter_logic_invalid");
            }
            if index > 0 {
                query.push(if logic == "or" { " OR " } else { " AND " });
            }
            let value = filter.get("value").ok_or("filter_invalid")?;
            let text_column =
                matches!(key, "email" | "plan.name" | "invite_user.email" | "remarks");
            query.push("((").push(column).push(")");
            if value.is_null() {
                query.push(" IS NULL");
            } else if let Some(values) = value.as_array() {
                if values.is_empty() || values.len() > 500 {
                    return Err("filter_array_invalid");
                }
                query.push(" IN (");
                for (n, v) in values.iter().enumerate() {
                    if n > 0 {
                        query.push(",");
                    }
                    if text_column {
                        query.push_bind(v.as_str().ok_or("filter_value_invalid")?.to_owned());
                    } else {
                        query.push_bind(admin_user_number(v).ok_or("filter_value_invalid")?);
                    }
                }
                query.push(")");
            } else {
                let raw = match value {
                    Value::String(v) => v.clone(),
                    Value::Bool(v) => {
                        if *v {
                            "1".into()
                        } else {
                            "0".into()
                        }
                    }
                    _ => value.to_string(),
                };
                let (operator, operand) = raw.split_once(':').unwrap_or(("like", &raw));
                let sql = match operator.to_lowercase().as_str() {
                    "eq" | "=" => " = ",
                    "neq" | "ne" | "!=" | "<>" => " <> ",
                    "gt" | ">" => " > ",
                    "gte" | ">=" => " >= ",
                    "lt" | "<" => " < ",
                    "lte" | "<=" => " <= ",
                    "like" => " LIKE ",
                    "notlike" | "not_like" => " NOT LIKE ",
                    "null" => " IS NULL",
                    "notnull" => " IS NOT NULL",
                    _ => return Err("filter_operator_unsupported"),
                };
                if matches!(sql, " IS NULL" | " IS NOT NULL") {
                    query.push(sql);
                } else if sql.contains("LIKE") {
                    query
                        .push("::text")
                        .push(sql)
                        .push_bind(format!("%{operand}%"));
                } else if text_column {
                    query.push(sql).push_bind(operand.to_owned());
                } else {
                    query
                        .push(sql)
                        .push_bind(operand.parse::<i64>().map_err(|_| "filter_value_invalid")?);
                }
            }
            query.push(")");
        }
        if !filters.is_empty() {
            query.push(")");
        }
    }
    Ok(())
}
fn push_user_sort<'a>(
    q: &mut sqlx_core::query_builder::QueryBuilder<'a, sqlx_postgres::Postgres>,
    map: &serde_json::Map<String, Value>,
) -> Result<(), &'static str> {
    q.push(" ORDER BY ");
    if let Some(sort) = map.get("sort") {
        let sort = sort.as_array().ok_or("sort_invalid")?;
        if sort.len() > 10 {
            return Err("sort_invalid");
        }
        for s in sort {
            let column =
                user_filter_column(s.get("id").and_then(Value::as_str).ok_or("sort_invalid")?)
                    .ok_or("sort_field_unsupported")?;
            let desc = s
                .get("desc")
                .and_then(Value::as_bool)
                .ok_or("sort_invalid")?;
            q.push(column).push(if desc { " DESC," } else { " ASC," });
        }
    }
    q.push("u.compat_user_id DESC,u.id DESC");
    Ok(())
}
const USER_FROM: &str = " FROM users u LEFT JOIN plans p ON p.id=u.current_plan_id AND p.tenant_id=sevenboard_tenant_or_null() LEFT JOIN users i ON i.id=u.invite_user_id AND i.tenant_id=sevenboard_tenant_or_null() WHERE u.tenant_id=sevenboard_tenant_or_null()";
const USER_SELECT: &str = "SELECT u.*,p.compat_plan_id,p.name AS plan_name,i.compat_user_id AS invite_compat_id,i.email AS invite_email,FLOOR(EXTRACT(EPOCH FROM u.expires_at))::bigint AS expired_at,FLOOR(EXTRACT(EPOCH FROM u.created_at))::bigint AS created,FLOOR(EXTRACT(EPOCH FROM u.updated_at))::bigint AS updated";
fn user_json(r: &PgRow) -> Result<Value, &'static str> {
    let get_i = |k: &str| r.try_get::<i64, _>(k).map_err(|_| "database_row_invalid");
    Ok(
        json!({"id":r.try_get::<Option<i64>,_>("compat_user_id").map_err(|_|"database_row_invalid")?,"native_id":r.try_get::<Uuid,_>("id").map_err(|_|"database_row_invalid")?,"email":r.try_get::<String,_>("email").map_err(|_|"database_row_invalid")?,"status":r.try_get::<i16,_>("status").map_err(|_|"database_row_invalid")?,"banned":r.try_get::<i16,_>("status").map_err(|_|"database_row_invalid")?==0,"is_admin":r.try_get::<bool,_>("is_admin").map_err(|_|"database_row_invalid")?,"is_staff":r.try_get::<bool,_>("is_staff").map_err(|_|"database_row_invalid")?,"balance":get_i("balance_minor")?,"commission_balance":get_i("commission_balance_minor")?,"transfer_enable":get_i("traffic_limit_bytes")?,"total_used":get_i("traffic_used_bytes")?,"u":get_i("traffic_up_bytes")?,"d":get_i("traffic_down_bytes")?,"expired_at":r.try_get::<Option<i64>,_>("expired_at").map_err(|_|"database_row_invalid")?,"plan_id":r.try_get::<Option<i64>,_>("compat_plan_id").map_err(|_|"database_row_invalid")?,"plan":{"id":r.try_get::<Option<i64>,_>("compat_plan_id").ok().flatten(),"name":r.try_get::<Option<String>,_>("plan_name").ok().flatten()},"invite_user":{"id":r.try_get::<Option<i64>,_>("invite_compat_id").ok().flatten(),"email":r.try_get::<Option<String>,_>("invite_email").ok().flatten()},"discount":r.try_get::<Option<i16>,_>("discount_percent").map_err(|_|"database_row_invalid")?,"commission_rate":r.try_get::<Option<i16>,_>("commission_rate").map_err(|_|"database_row_invalid")?,"commission_type":r.try_get::<i16,_>("commission_type").map_err(|_|"database_row_invalid")?,"device_limit":r.try_get::<Option<i32>,_>("device_limit").map_err(|_|"database_row_invalid")?,"speed_limit":get_i("speed_limit_bps")?/125_000,"remarks":r.try_get::<Option<String>,_>("remarks").map_err(|_|"database_row_invalid")?,"created_at":get_i("created")?,"updated_at":get_i("updated")?}),
    )
}
#[derive(Deserialize)]
pub(crate) struct AdminUserDetailQuery {
    pub id: Option<String>,
}

/// Native detail reuses the authoritative user projection, never serializes password_hash.
/// Deliberate divergence: missing users return404 (not an upstream null dereference500);
/// inviter exposes only compat id/email, not its complete account/financial row or PHP hooks.
pub(crate) async fn xboard_admin_user_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminUserDetailQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return user_failure("database_unavailable");
    };
    if let Err(response) = user_admin(pool, &headers).await {
        return response;
    }
    let Some(id) = query
        .id
        .as_deref()
        .filter(|raw| !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|raw| raw.parse::<i64>().ok())
        .filter(|id| *id > 0)
    else {
        return user_failure("user_id_invalid");
    };
    let sql = format!("{USER_SELECT}{USER_FROM} AND u.compat_user_id=$1");
    match db_query(&sql).bind(id).fetch_optional(pool).await {
        Ok(Some(row)) => match user_json(&row) {
            Ok(mut value) => {
                if value["invite_user"]["id"].is_null() {
                    value["invite_user"] = Value::Null;
                }
                passport_ok(value)
            }
            Err(error) => user_failure(error),
        },
        Ok(None) => user_failure("user_not_found"),
        Err(_) => user_failure("database_unavailable"),
    }
}

async fn user_fetch_service(
    pool: &PgPool,
    map: &serde_json::Map<String, Value>,
) -> Result<Value, &'static str> {
    let page = map
        .get("current")
        .map(admin_user_number)
        .unwrap_or(Some(1))
        .filter(|v| (1..=1_000_000).contains(v))
        .ok_or("current_invalid")?;
    let size = map
        .get("pageSize")
        .or_else(|| map.get("limit"))
        .map(admin_user_number)
        .unwrap_or(Some(10))
        .filter(|v| (1..=200).contains(v))
        .ok_or("pageSize_invalid")?;
    let mut count = sqlx_core::query_builder::QueryBuilder::<sqlx_postgres::Postgres>::new(
        "SELECT COUNT(*)::bigint AS total",
    );
    count.push(USER_FROM);
    push_user_filters(&mut count, map)?;
    let total: i64 = count
        .build()
        .fetch_one(pool)
        .await
        .map_err(|_| "database_unavailable")?
        .try_get("total")
        .map_err(|_| "database_row_invalid")?;
    let mut q = sqlx_core::query_builder::QueryBuilder::<sqlx_postgres::Postgres>::new(USER_SELECT);
    q.push(USER_FROM);
    push_user_filters(&mut q, map)?;
    push_user_sort(&mut q, map)?;
    q.push(" LIMIT ")
        .push_bind(size)
        .push(" OFFSET ")
        .push_bind((page - 1) * size);
    let rows = q
        .build()
        .fetch_all(pool)
        .await
        .map_err(|_| "database_unavailable")?;
    let items = rows.iter().map(user_json).collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"data":items,"total":total,"current":page,"pageSize":size}))
}
pub(crate) async fn xboard_admin_user_fetch(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return user_failure("database_unavailable");
    };
    if let Err(r) = user_admin(pool, &headers).await {
        return r;
    }
    match user_body(&headers, &body) {
        Ok(map) => match user_fetch_service(pool, &map).await {
            Ok(v) => passport_ok(v),
            Err(e) => user_failure(e),
        },
        Err(e) => user_failure(e),
    }
}
pub(crate) async fn xboard_admin_user_fetch_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(pool) = &state.pool else {
        return user_failure("database_unavailable");
    };
    if let Err(r) = user_admin(pool, &headers).await {
        return r;
    }
    let mut map = serde_json::Map::new();
    for (key, value) in query {
        if matches!(key.as_str(), "filter" | "sort") {
            match serde_json::from_str::<Value>(&value) {
                Ok(v) => {
                    map.insert(key, v);
                }
                Err(_) => return user_failure("query_invalid"),
            }
        } else {
            map.insert(
                if key == "search" { "email".into() } else { key },
                json!(value),
            );
        }
    }
    match user_fetch_service(pool, &map).await {
        Ok(v) => passport_ok(v),
        Err(e) => user_failure(e),
    }
}
async fn selected_users(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    map: &serde_json::Map<String, Value>,
) -> Result<(String, Vec<Uuid>), &'static str> {
    let requested = field(map, "scope");
    // 只带单用户 id 而没有任何选择参数的批量请求不能降级为全租户操作。
    if map.contains_key("id")
        && requested.is_empty()
        && !map.contains_key("user_ids")
        && !map.contains_key("filter")
    {
        return Err("user_ids_required");
    }
    // 出现选择参数就严格验证，不能把非法或空选择降级为全租户操作。
    let values = match map.get("user_ids") {
        Some(value) => {
            let values = value.as_array().ok_or("user_ids_invalid")?;
            if values.is_empty() || values.len() > 500 {
                return Err("user_ids_invalid");
            }
            if values.iter().any(|v| {
                v.as_str().and_then(|s| Uuid::parse_str(s).ok()).is_none()
                    && admin_user_number(v).filter(|n| *n > 0).is_none()
            }) {
                return Err("user_ids_invalid");
            }
            Some(values)
        }
        None => None,
    };
    let scope = if requested.is_empty() {
        if values.is_some_and(|v| !v.is_empty()) {
            "selected"
        } else if map.contains_key("filter") {
            "filtered"
        } else {
            "all"
        }
    } else {
        &requested
    };
    if !matches!(scope, "selected" | "filtered" | "all") {
        return Err("scope_invalid");
    }
    if scope == "selected" && !values.is_some_and(|v| !v.is_empty()) {
        return Err("user_ids_required");
    }
    let scope = scope.to_owned();
    let mut ids = Vec::new();
    if scope == "selected" {
        let values = values.ok_or("user_ids_invalid")?;
        if values.len() > 500 {
            return Err("user_ids_invalid");
        }
        if values
            .iter()
            .all(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()).is_some())
        {
            ids = xboard_admin_parse_ids(map.get("user_ids").ok_or("user_ids_invalid")?)?;
        } else {
            for value in values {
                ids.push(admin_user_reference(tx, "users", value).await?);
            }
        }
        ids.sort_unstable();
        if ids.windows(2).any(|v| v[0] == v[1]) {
            return Err("user_ids_invalid");
        }
        let (resolved_scope, checked_ids) = user_scope(&serde_json::Map::from_iter([
            ("scope".into(), json!(scope)),
            ("user_ids".into(), json!(ids)),
        ]))?;
        xboard_admin_resolve_scope(&resolved_scope, &checked_ids)?;
        for id in &ids {
            if db_query("SELECT id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE").bind(id).fetch_optional(&mut **tx).await.map_err(|_|"database_unavailable")?.is_none(){return Err("user_not_found");}
        }
    } else {
        let mut q =
            sqlx_core::query_builder::QueryBuilder::<sqlx_postgres::Postgres>::new("SELECT u.id");
        q.push(USER_FROM);
        if scope == "filtered" {
            push_user_filters(&mut q, map)?;
            // 批量写锁固定按UUID排序防死锁，但仍完整验证请求排序而非静默接受未知字段。
            let mut validation =
                sqlx_core::query_builder::QueryBuilder::<sqlx_postgres::Postgres>::new("");
            push_user_sort(&mut validation, map)?;
        }
        q.push(" ORDER BY u.id FOR UPDATE OF u");
        ids = q
            .build()
            .fetch_all(&mut **tx)
            .await
            .map_err(|_| "database_unavailable")?
            .iter()
            .map(|r| r.try_get("id").map_err(|_| "database_row_invalid"))
            .collect::<Result<Vec<_>, _>>()?;
    }
    Ok((scope, ids))
}
async fn create_admin_user_in_tx(
    tx: &mut sqlx_core::transaction::Transaction<'_, sqlx_postgres::Postgres>,
    map: &serde_json::Map<String, Value>,
) -> Result<Uuid, &'static str> {
    let patch = AdminUserPatch::parse(map)?;
    let email = patch
        .fields
        .get("email")
        .and_then(Value::as_str)
        .ok_or("email_password_required")?;
    let password = field(map, "password");
    if !(8..=72).contains(&password.len()) {
        return Err("密码长度必须为8至72字节");
    }
    let password_hash = hash(password, DEFAULT_COST).map_err(|_| "password_hash_failed")?;
    let id = Uuid::new_v4();
    let done=db_query("INSERT INTO users(tenant_id,id,email,email_normalized,password_hash) SELECT sevenboard_tenant_or_null(),$1,$2,$2,$3 WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(id).bind(email).bind(password_hash).execute(&mut **tx).await.map_err(|e|if e.as_database_error().is_some_and(|e|e.is_unique_violation()){"邮箱已被使用"}else{"database_unavailable"})?;
    if done.rows_affected() != 1 {
        return Err("user_not_found");
    }
    let done=db_query("INSERT INTO node_user_credentials(tenant_id,user_id,credential_uuid) SELECT sevenboard_tenant_or_null(),$1,$2 WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(id).bind(Uuid::new_v4()).execute(&mut **tx).await.map_err(|_|"database_unavailable")?;
    if done.rows_affected() != 1 {
        return Err("credential_write_failed");
    }
    Ok(id)
}

async fn generate_users_service(
    pool: &PgPool,
    actor: i64,
    map: &serde_json::Map<String, Value>,
) -> Result<(bool, Vec<Value>), &'static str> {
    let suffix = field(map, "email_suffix");
    if suffix.is_empty() || suffix.contains('@') || suffix.chars().any(char::is_whitespace) {
        return Err("email_suffix_invalid");
    }
    let prefix = field(map, "email_prefix");
    let explicit_count = map
        .get("generate_count")
        .is_some_and(|value| !value.is_null());
    let count = if explicit_count {
        field(map, "generate_count")
            .parse::<usize>()
            .ok()
            .filter(|count| (1..=500).contains(count))
            .ok_or("生成数量必须为1至500")?
    } else if !prefix.is_empty() {
        1
    } else {
        return Err("生成数量或邮箱前缀不能为空");
    };
    let single = !explicit_count && !prefix.is_empty();
    let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
    let mut result = Vec::with_capacity(count);
    for index in 1..=count {
        let local = if prefix.is_empty() {
            Uuid::new_v4().simple().to_string()[..6].to_owned()
        } else if single {
            prefix.clone()
        } else {
            format!("{prefix}_{index}")
        };
        let email = format!("{local}@{suffix}");
        let password = map
            .get("password")
            .filter(|value| !value.is_null())
            .and_then(Value::as_str)
            .unwrap_or(&email)
            .to_owned();
        let mut input = serde_json::Map::new();
        input.insert("email".into(), json!(email));
        input.insert("password".into(), json!(password));
        for key in ["plan_id", "expired_at"] {
            if let Some(value) = map.get(key).filter(|value| !value.is_null()) {
                input.insert(key.into(), value.clone());
            }
        }
        let id = create_admin_user_in_tx(&mut tx, &input).await?;
        // Reuse the same plan/limits/expiry patch as single-user administration.
        AdminUserPatch::parse(&input)?.apply(&mut tx, id).await?;
        let token = super::subscription::subscription_token_in_tx(&mut tx, id, false).await?;
        let row=db_query("SELECT u.email,c.credential_uuid,to_char(u.expires_at AT TIME ZONE 'UTC','YYYY-MM-DD HH24:MI:SS') AS expiry,to_char(u.created_at AT TIME ZONE 'UTC','YYYY-MM-DD HH24:MI:SS') AS created FROM users u JOIN node_user_credentials c ON c.user_id=u.id AND c.tenant_id=sevenboard_tenant_or_null() WHERE u.tenant_id=sevenboard_tenant_or_null() AND u.id=$1")
            .bind(id).fetch_one(&mut *tx).await.map_err(|_|"database_unavailable")?;
        audit_user_action(
            &mut tx,
            actor,
            "user.generate",
            Some(&id.to_string()),
            json!({"count":1,"fields":["email","plan_id","expired_at"]}),
        )
        .await
        .map_err(|_| "audit_write_failed")?;
        result.push(
            json!({"email":row.get::<String,_>("email"),"password":password,
            "expired_at":row.get::<Option<String>,_>("expiry").unwrap_or_else(||"长期有效".into()),
            "uuid":row.get::<Uuid,_>("credential_uuid"),"created_at":row.get::<String,_>("created"),
            "subscribe_url":super::subscription::subscription_url(&token)}),
        );
    }
    tx.commit().await.map_err(|_| "database_unavailable")?;
    Ok((single, result))
}

/// Batch generation uses the single-user writer and subscription custody in one transaction.
/// Native bounds: positive count1..500, password8..72 bytes; UTC dates and CSV formula escaping.
/// Automatic upstream trial-plan plugins are not executed; explicit plan/expiry use native rules.
pub(crate) async fn xboard_admin_user_generate(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return user_failure("database_unavailable");
    };
    let actor = match user_admin(pool, &headers).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let map = match user_body(&headers, &body) {
        Ok(map) => map,
        Err(error) => return user_failure(error),
    };
    let csv = matches!(map.get("download_csv"), Some(Value::Bool(true)))
        || field(&map, "download_csv") == "1";
    match generate_users_service(pool, actor, &map).await {
        Ok((true, _)) => passport_ok(json!(true)),
        Ok((false, rows)) if csv => {
            let mut out = String::from("账号,密码,过期时间,UUID,创建时间,订阅地址\r\n");
            for row in rows {
                out.push_str(
                    &[
                        "email",
                        "password",
                        "expired_at",
                        "uuid",
                        "created_at",
                        "subscribe_url",
                    ]
                    .iter()
                    .map(|key| csv_safe(row[*key].as_str().unwrap_or_default()))
                    .collect::<Vec<_>>()
                    .join(","),
                );
                out.push_str("\r\n");
            }
            (
                [
                    ("content-type", "text/csv; charset=utf-8"),
                    ("content-disposition", "attachment; filename=users.csv"),
                    ("cache-control", "no-store"),
                ],
                out,
            )
                .into_response()
        }
        Ok((false, rows)) => {
            let mut response = passport_ok(json!(rows));
            response.headers_mut().insert(
                "cache-control",
                axum::http::HeaderValue::from_static("no-store"),
            );
            response
        }
        Err("邮箱已被使用") => passport_fail(StatusCode::BAD_REQUEST, "邮箱已存在于系统中"),
        Err(error) => user_failure(error),
    }
}

pub(crate) async fn xboard_admin_user_send_mail(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return user_failure("database_unavailable");
    };
    let actor = match user_admin(pool, &headers).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let map = match user_body(&headers, &body) {
        Ok(map) => map,
        Err(error) => return user_failure(error),
    };
    let subject = field(&map, "subject");
    let content = field(&map, "content");
    if subject.trim().is_empty() || content.trim().is_empty() {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "邮件主题和内容不能为空");
    }
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return user_failure("database_unavailable"),
    };
    // 复用与 ban/batchDelete 相同的白名单范围解析：filtered 必须真正按 filter 选人，
    // 不能退化为向整个租户群发。
    let mut scope_map = map.clone();
    // 上游邮件接口使用 sort 字符串 + sort_type；共享原生范围解析器使用排序数组。
    // 只转换形状，字段仍由同一白名单校验，未知字段不能退化为全量群发。
    if let Some(Value::String(sort)) = map.get("sort") {
        scope_map.insert(
            "sort".into(),
            json!([{"id":sort,"desc":field(&map,"sort_type") != "ASC"}]),
        );
    }
    let (scope, ids) = match selected_users(&mut tx, &scope_map).await {
        Ok(value) => value,
        Err("user_ids_required") => {
            return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "user_ids不能为空");
        }
        Err(error) => return user_failure(error),
    };
    let rows = db_query(
        "SELECT compat_user_id,email FROM users \
         WHERE tenant_id=sevenboard_tenant_or_null() AND id = ANY($1) ORDER BY id",
    )
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return user_failure("database_unavailable"),
    };
    for row in rows {
        let vars = json!({"subject":subject,"content":content,"user.id":row.get::<i64,_>("compat_user_id"),"user.email":row.get::<String,_>("email"),"queued_by":actor});
        if db_query("INSERT INTO mail_outbox (id,tenant_id,recipient,subject,template,variables,status,attempts) SELECT $1,sevenboard_tenant_or_null(),$2,$3,'notify',$4,'queued',0 WHERE sevenboard_tenant_or_null() IS NOT NULL")
            .bind(Uuid::new_v4()).bind(row.get::<String,_>("email")).bind(&subject).bind(vars).execute(&mut *tx).await.is_err() {
            return user_failure("database_unavailable");
        }
    }
    if db_query("INSERT INTO audit_events (tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) SELECT sevenboard_tenant_or_null(),$1,'user.sendMail','user_mail','bulk','success',$2 WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(actor).bind(json!({"scope":scope,"recipients":ids.len()})).execute(&mut *tx).await.is_err() { return user_failure("database_unavailable"); }
    if tx.commit().await.is_err() {
        return user_failure("database_unavailable");
    }
    passport_ok(json!(true))
}

pub(crate) async fn xboard_admin_user_destroy(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return user_failure("database_unavailable");
    };
    let actor = match user_admin(pool, &headers).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let map = match user_body(&headers, &body) {
        Ok(map) => map,
        Err(error) => return user_failure(error),
    };
    let compat = field(&map, "id").parse::<i64>().ok().filter(|id| *id > 0);
    let Some(compat) = compat else {
        return passport_fail(StatusCode::UNPROCESSABLE_ENTITY, "用户ID不能为空");
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return user_failure("database_unavailable"),
    };
    let user=db_query("SELECT id FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND compat_user_id=$1 FOR UPDATE")
        .bind(compat).fetch_optional(&mut *tx).await;
    let user = match user {
        Ok(Some(row)) => row.get::<Uuid, _>("id"),
        Ok(None) => return user_failure("user_not_found"),
        Err(_) => return user_failure("database_unavailable"),
    };
    // Financial/entitlement rows are deliberately protected. PostgreSQL RESTRICT is the final
    // guard: this endpoint never cascades orders, payments, traffic receipts or tickets.
    if db_query("INSERT INTO audit_events (tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) SELECT sevenboard_tenant_or_null(),$1,'user.destroy.before','user',$2,'success','{}'::jsonb WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(actor).bind(user).execute(&mut *tx).await.is_err() {return user_failure("database_unavailable")};
    let deleted =
        db_query("DELETE FROM users WHERE tenant_id=sevenboard_tenant_or_null() AND id=$1")
            .bind(user)
            .execute(&mut *tx)
            .await;
    match deleted {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => return user_failure("user_not_found"),
        Err(error)
            if error
                .as_database_error()
                .is_some_and(|e| matches!(e.code().as_deref(), Some("23503" | "23001"))) =>
        {
            return passport_fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "user_has_financial_or_related_records",
            );
        }
        Err(_) => return user_failure("database_unavailable"),
    }
    if db_query("INSERT INTO audit_events (tenant_id,actor_admin_id,action,resource_type,resource_id,outcome,details) SELECT sevenboard_tenant_or_null(),$1,'user.destroy.after','user',$2,'success','{}'::jsonb WHERE sevenboard_tenant_or_null() IS NOT NULL")
        .bind(actor).bind(user).execute(&mut *tx).await.is_err() {return user_failure("database_unavailable")};
    if tx.commit().await.is_err() {
        return user_failure("database_unavailable");
    };
    passport_ok(json!(true))
}

async fn user_write_service(
    pool: &PgPool,
    actor: i64,
    map: &serde_json::Map<String, Value>,
    mode: &str,
) -> Result<Value, &'static str> {
    let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
    let (scope, ids) = if matches!(mode, "save" | "update" | "setInviteUser") {
        if let Some(value) = map.get("id") {
            (
                "selected".into(),
                vec![admin_user_reference(&mut tx, "users", value).await?],
            )
        } else if mode == "save" {
            let id = create_admin_user_in_tx(&mut tx, map).await?;
            ("selected".into(), vec![id])
        } else {
            return Err("id_required");
        }
    } else {
        selected_users(&mut tx, map).await?
    };
    let mut patch_map = map.clone();
    if mode == "ban" {
        patch_map.retain(|k, _| matches!(k.as_str(), "scope" | "filter" | "sort" | "user_ids"));
        patch_map.insert("banned".into(), json!(true));
    }
    let patch = if !matches!(mode, "batchDelete" | "resetTraffic") {
        Some(AdminUserPatch::parse(&patch_map)?)
    } else {
        None
    };
    if mode == "setInviteUser"
        && !map.contains_key("invite_user_id")
        && !map.contains_key("invite_user_email")
    {
        return Err("invite_user_required");
    }
    for id in &ids {
        if mode == "batchDelete" {
            let done =
                db_query("DELETE FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
                    .bind(id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| {
                        // PostgreSQL 18 reports ON DELETE RESTRICT as 23001, earlier versions as 23503.
                        if e.as_database_error()
                            .is_some_and(|e| matches!(e.code().as_deref(), Some("23503" | "23001")))
                        {
                            "user_has_financial_or_related_records"
                        } else {
                            "database_unavailable"
                        }
                    })?;
            if done.rows_affected() != 1 {
                return Err("user_not_found");
            }
        } else if mode == "resetTraffic" {
            let done=db_query("INSERT INTO traffic_reset_logs(tenant_id,user_id,previous_used_bytes,previous_up_bytes,previous_down_bytes,source,actor_admin_id) SELECT sevenboard_tenant_or_null(),id,traffic_used_bytes,traffic_up_bytes,traffic_down_bytes,'admin',$2 FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()").bind(id).bind(actor).execute(&mut *tx).await.map_err(|_|"database_unavailable")?;
            if done.rows_affected() != 1 {
                return Err("user_not_found");
            }
            AdminUserPatch::parse(
                &serde_json::from_value(json!({"u":0,"d":0})).map_err(|_| "request_invalid")?,
            )?
            .apply(&mut tx, *id)
            .await?;
        } else if let Some(patch) = &patch {
            patch.apply(&mut tx, *id).await?;
        }
        audit_user_action(
            &mut tx,
            actor,
            &format!("user.{mode}"),
            Some(&id.to_string()),
            json!({"count":1,"scope":scope}),
        )
        .await
        .map_err(|_| "audit_write_failed")?;
    }
    let saved = if mode == "save" {
        Some(db_query("SELECT compat_user_id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null()")
            .bind(ids.first()).fetch_one(&mut *tx).await.map_err(|_| "database_unavailable")?
            .try_get::<i64,_>("compat_user_id").map_err(|_| "database_row_invalid")?)
    } else {
        None
    };
    tx.commit().await.map_err(|_| "database_unavailable")?;
    Ok(if mode == "save" {
        json!({"id":saved,"native_id":ids.first(),"updated":ids.len()})
    } else if matches!(mode, "update" | "setInviteUser") {
        json!(true)
    } else {
        json!({"updated":ids.len(),"scope":scope})
    })
}
async fn user_write(state: AppState, headers: HeaderMap, body: Bytes, mode: &str) -> Response {
    let Some(pool) = &state.pool else {
        return user_failure("database_unavailable");
    };
    let actor = match user_admin(pool, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    match user_body(&headers, &body) {
        Ok(map) => {
            if (map.contains_key("is_admin") || map.contains_key("is_staff"))
                && let Err(response) = xboard_admin_access(&headers, pool, "owner").await
            {
                return response;
            }
            match user_write_service(pool, actor, &map, mode).await {
                Ok(v) => passport_ok(v),
                Err(e) => user_failure(e),
            }
        }
        Err(e) => user_failure(e),
    }
}
pub(crate) async fn xboard_admin_user_save(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    user_write(s, h, b, "save").await
}
pub(crate) async fn xboard_admin_user_update(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    user_write(s, h, b, "update").await
}
pub(crate) async fn xboard_admin_user_batch_update(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    user_write(s, h, b, "batchUpdate").await
}
pub(crate) async fn xboard_admin_user_batch_delete(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    user_write(s, h, b, "batchDelete").await
}
pub(crate) async fn xboard_admin_user_set_invite(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    user_write(s, h, b, "setInviteUser").await
}
pub(crate) async fn xboard_admin_user_ban(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    user_write(s, h, b, "ban").await
}
pub(crate) async fn xboard_admin_user_reset_traffic(
    State(s): State<AppState>,
    h: HeaderMap,
    b: Bytes,
) -> Response {
    user_write(s, h, b, "resetTraffic").await
}

pub(crate) async fn admin_user_reset_secret(
    pool: &PgPool,
    user_id: Uuid,
    admin_id: i64,
) -> Result<Value, &'static str> {
    let mut tx = pool.begin().await.map_err(|_| "database_unavailable")?;
    if db_query(
        "SELECT id FROM users WHERE id=$1 AND tenant_id=sevenboard_tenant_or_null() FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| "database_unavailable")?
    .is_none()
    {
        return Err("user_not_found");
    }
    let sessions=db_query("UPDATE user_sessions SET revoked_at=now() WHERE user_id=$1 AND tenant_id=sevenboard_tenant_or_null() AND revoked_at IS NULL").bind(user_id).execute(&mut *tx).await.map_err(|_|"database_unavailable")?.rows_affected();
    let tokens=db_query("UPDATE subscription_tokens SET revoked_at=now() WHERE user_id=$1 AND tenant_id=sevenboard_tenant_or_null() AND revoked_at IS NULL").bind(user_id).execute(&mut *tx).await.map_err(|_|"database_unavailable")?.rows_affected();
    let credential = Uuid::new_v4();
    let done=db_query("INSERT INTO node_user_credentials(tenant_id,user_id,credential_uuid) SELECT sevenboard_tenant_or_null(),$1,$2 WHERE sevenboard_tenant_or_null() IS NOT NULL ON CONFLICT(user_id) DO UPDATE SET credential_uuid=EXCLUDED.credential_uuid WHERE node_user_credentials.tenant_id=sevenboard_tenant_or_null()").bind(user_id).bind(credential).execute(&mut *tx).await.map_err(|_|"database_unavailable")?;
    if done.rows_affected() != 1 {
        return Err("credential_write_failed");
    }
    audit_user_action(
        &mut tx,
        admin_id,
        "user.resetSecret",
        Some(&user_id.to_string()),
        json!({"sessions_revoked":sessions,"subscription_tokens_revoked":tokens}),
    )
    .await
    .map_err(|_| "audit_write_failed")?;
    tx.commit().await.map_err(|_| "database_unavailable")?;
    Ok(json!({"id":user_id,"uuid":credential}))
}
pub(crate) async fn xboard_admin_user_reset_secret(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return user_failure("database_unavailable");
    };
    let actor = match user_admin(pool, &headers).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let map = match user_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return user_failure(e),
    };
    let Some(value) = map.get("id") else {
        return user_failure("id_required");
    };
    let mut tx = match pool.begin().await {
        Ok(v) => v,
        Err(_) => return user_failure("database_unavailable"),
    };
    let id = match admin_user_reference(&mut tx, "users", value).await {
        Ok(v) => v,
        Err(e) => return user_failure(e),
    };
    drop(tx);
    match admin_user_reset_secret(pool, id, actor).await {
        Ok(v) => passport_ok(v),
        Err(e) => user_failure(e),
    }
}
/// dumpCSV alone accepts the upstream sort:string + sort_type and the legacy array.
/// Normalize into the existing whitelist parser; never interpolate request SQL.
fn normalize_dump_csv_sort(map: &mut serde_json::Map<String, Value>) -> Result<(), &'static str> {
    let direction = match map.get("sort_type") {
        None => "DESC",
        Some(Value::String(value)) if matches!(value.as_str(), "ASC" | "DESC") => value,
        Some(_) => return Err("sort_invalid"),
    };
    if let Some(Value::String(column)) = map.get("sort") {
        if user_filter_column(column).is_none() {
            return Err("sort_field_unsupported");
        }
        let sort = json!([{"id": column, "desc": direction == "DESC"}]);
        map.insert("sort".into(), sort);
    }
    let mut validation = sqlx_core::query_builder::QueryBuilder::<sqlx_postgres::Postgres>::new("");
    push_user_sort(&mut validation, map)
}

/// GET 显式解析查询参数，与 POST 共享导出入口，不能把带查询的请求误当成全量导出。
pub(crate) async fn xboard_admin_user_dump_csv_get(
    State(state): State<AppState>,
    mut headers: HeaderMap,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let mut map = serde_json::Map::new();
    for (key, value) in query {
        if key == "sort" {
            // Browsers send sort=id without JSON quotes; old clients send a JSON array.
            let value = serde_json::from_str::<Value>(&value).unwrap_or(Value::String(value));
            map.insert(key, value);
        } else if matches!(key.as_str(), "filter" | "user_ids") {
            match serde_json::from_str::<Value>(&value) {
                Ok(value) => {
                    map.insert(key, value);
                }
                Err(_) => return user_failure("query_invalid"),
            }
        } else {
            map.insert(
                if key == "search" { "email".into() } else { key },
                json!(value),
            );
        }
    }
    let body = match serde_json::to_vec(&map) {
        Ok(value) => Bytes::from(value),
        Err(_) => return user_failure("query_invalid"),
    };
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    xboard_admin_user_dump_csv(State(state), headers, body).await
}

pub(crate) async fn xboard_admin_user_dump_csv(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(pool) = &state.pool else {
        return user_failure("database_unavailable");
    };
    if let Err(r) = user_admin(pool, &headers).await {
        return r;
    }
    let mut map = match user_body(&headers, &body) {
        Ok(v) => v,
        Err(e) => return user_failure(e),
    };
    if let Err(error) = normalize_dump_csv_sort(&mut map) {
        return user_failure(error);
    }
    let mut tx = match pool.begin().await {
        Ok(v) => v,
        Err(_) => return user_failure("database_unavailable"),
    };
    let (_, ids) = match selected_users(&mut tx, &map).await {
        Ok(v) => v,
        Err(e) => return user_failure(e),
    };
    let mut q = sqlx_core::query_builder::QueryBuilder::<sqlx_postgres::Postgres>::new(USER_SELECT);
    q.push(USER_FROM)
        .push(" AND u.id=ANY(")
        .push_bind(ids)
        .push(")");
    if field(&map, "scope") == "filtered" || field(&map, "scope").is_empty() {
        if let Err(e) = push_user_sort(&mut q, &map) {
            return user_failure(e);
        }
    } else {
        q.push(" ORDER BY u.id");
    }
    let rows = match q.build().fetch_all(&mut *tx).await {
        Ok(v) => v,
        Err(_) => return user_failure("database_unavailable"),
    };
    let mut out = String::from(
        "\u{feff}email,balance_minor,commission_balance_minor,traffic_limit_bytes,traffic_used_bytes,u,d,expired_at,plan\r\n",
    );
    for row in &rows {
        let v = match user_json(row) {
            Ok(v) => v,
            Err(e) => return user_failure(e),
        };
        let cells = [
            v["email"].as_str().unwrap_or_default().to_owned(),
            v["balance"].to_string(),
            v["commission_balance"].to_string(),
            v["transfer_enable"].to_string(),
            v["total_used"].to_string(),
            v["u"].to_string(),
            v["d"].to_string(),
            v["expired_at"].to_string(),
            v["plan"]["name"].as_str().unwrap_or("无订阅").to_owned(),
        ];
        out.push_str(
            &cells
                .iter()
                .map(|v| csv_safe(v))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push_str("\r\n");
    }
    let mut response = out.into_response();
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    response.headers_mut().insert(
        axum::http::header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=users.csv"),
    );
    response
}
#[derive(Deserialize)]
pub(crate) struct AdminUserHistoryQuery {
    pub(crate) user_id: Option<String>,
    pub(crate) id: Option<String>,
    pub(crate) current: Option<i64>,
    #[serde(rename = "pageSize")]
    pub(crate) page_size: Option<i64>,
}
pub(crate) async fn xboard_admin_user_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminUserHistoryQuery>,
) -> Response {
    let Some(pool) = &state.pool else {
        return user_failure("database_unavailable");
    };
    if let Err(r) = user_admin(pool, &headers).await {
        return r;
    }
    let Some(id) = query.user_id.or(query.id) else {
        return user_failure("user_id_required");
    };
    let mut tx = match pool.begin().await {
        Ok(v) => v,
        Err(_) => return user_failure("database_unavailable"),
    };
    // 删除后UUID主键仍可追溯审计；数字兼容ID需用户映射，删除后的历史请使用native_id。
    let id = if let Ok(uuid) = Uuid::parse_str(&id) {
        uuid
    } else {
        match admin_user_reference(&mut tx, "users", &json!(id)).await {
            Ok(v) => v,
            Err(e) => return user_failure(e),
        }
    };
    let page = query.current.unwrap_or(1);
    let size = query.page_size.unwrap_or(20);
    if !(1..=1_000_000).contains(&page) || !(1..=200).contains(&size) {
        return user_failure("pagination_invalid");
    }
    let total=match db_query("SELECT COUNT(*)::bigint AS total FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND resource_type='user' AND resource_id=$1").bind(id.to_string()).fetch_one(&mut *tx).await{Ok(r)=>r.try_get::<i64,_>("total").unwrap_or_default(),Err(_)=>return user_failure("database_unavailable")};
    let rows=match db_query("SELECT id,action,actor_admin_id,outcome,details,FLOOR(EXTRACT(EPOCH FROM created_at))::bigint AS created FROM audit_events WHERE tenant_id=sevenboard_tenant_or_null() AND resource_type='user' AND resource_id=$1 ORDER BY id DESC LIMIT $2 OFFSET $3").bind(id.to_string()).bind(size).bind((page-1)*size).fetch_all(&mut *tx).await{Ok(v)=>v,Err(_)=>return user_failure("database_unavailable")};
    let data:Vec<Value>=rows.iter().map(|r|json!({"id":r.try_get::<i64,_>("id").ok(),"action":r.try_get::<String,_>("action").ok(),"actor_admin_id":r.try_get::<Option<i64>,_>("actor_admin_id").ok().flatten(),"outcome":r.try_get::<String,_>("outcome").ok(),"details":r.try_get::<Value,_>("details").ok(),"created_at":r.try_get::<i64,_>("created").ok()})).collect();
    passport_ok(json!({"data":data,"total":total,"current":page,"pageSize":size}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn admin_paths_are_single_literal_segments() {
        for p in ["control_123", "ops-private", "admin", "ADMIN"] {
            assert!(valid_admin_path(p));
        }
        for p in [
            "", "../admin", "a/b", "%2f", "{admin}", "api", "healthz", "a b",
        ] {
            assert!(!valid_admin_path(p));
        }
        assert!(!valid_admin_path(&"a".repeat(65)));
    }
    #[test]
    fn permissions_require_exact_strings_in_an_array() {
        assert!(has_admin_permission(&json!(["owner"]), "tickets.manage"));
        assert!(has_admin_permission(
            &json!(["content.manage"]),
            "content.manage"
        ));
        for roles in [
            json!([]),
            json!(["staff"]),
            json!(["content.manage"]),
            json!(["owner "]),
            json!("owner"),
            json!({"owner":true}),
            json!(null),
        ] {
            assert!(!has_admin_permission(&roles, "tickets.manage"));
        }
    }
}
